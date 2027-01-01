use std::borrow::Cow;
use std::cell::RefCell;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::{LazyLock, Mutex};

use jiff::Timestamp;

use super::rotation::LOG_BACKUP_COUNT;
use super::{FileLogger, LogLevel, redact_url_query};
use crate::datetime::{local_now, local_time_zone};

static SINGLETON_THREADS: LazyLock<Mutex<Vec<String>>> =
    LazyLock::new(|| Mutex::new(vec!["main".to_owned()]));

/// Register thread names whose `thread=` field is omitted from structured log lines.
pub fn set_singleton_threads<I, S>(names: I)
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut guard = crate::lock_mutex(&SINGLETON_THREADS);
    *guard = names.into_iter().map(Into::into).collect();
}

fn is_singleton_thread(name: &str) -> bool {
    crate::lock_mutex(&SINGLETON_THREADS)
        .iter()
        .any(|s| s == name)
}

/// Typed value formatted into a structured `key=value` log token.
#[derive(Debug, Clone, PartialEq)]
pub enum LogFieldValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
}

impl From<bool> for LogFieldValue {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}

impl From<i64> for LogFieldValue {
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}

impl From<u64> for LogFieldValue {
    fn from(v: u64) -> Self {
        match i64::try_from(v) {
            Ok(i) => Self::Int(i),
            Err(_) => Self::Str(v.to_string()),
        }
    }
}

impl From<usize> for LogFieldValue {
    fn from(v: usize) -> Self {
        match i64::try_from(v) {
            Ok(i) => Self::Int(i),
            Err(_) => Self::Str(v.to_string()),
        }
    }
}

impl From<f64> for LogFieldValue {
    fn from(v: f64) -> Self {
        Self::Float(v)
    }
}

impl From<&str> for LogFieldValue {
    fn from(v: &str) -> Self {
        Self::Str(v.to_owned())
    }
}

impl From<String> for LogFieldValue {
    fn from(v: String) -> Self {
        Self::Str(v)
    }
}

/// Format a single structured field value (bare for numbers/simple tokens, quoted otherwise).
#[must_use]
pub fn format_field_value(value: &LogFieldValue) -> String {
    match value {
        LogFieldValue::Bool(b) => {
            if *b {
                "true".to_owned()
            } else {
                "false".to_owned()
            }
        }
        LogFieldValue::Int(i) => i.to_string(),
        LogFieldValue::Float(f) => f.to_string(),
        LogFieldValue::Str(text) => {
            let text = sanitized_text(text);
            let needs_quotes = text.is_empty()
                || text
                    .chars()
                    .any(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '"' | '=' | '\\'));
            if needs_quotes {
                let escaped = text
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('\n', "\\n")
                    .replace('\r', "\\r");
                format!("\"{escaped}\"")
            } else {
                text.into_owned()
            }
        }
    }
}

#[derive(Debug, Clone)]
struct RunState {
    run_id: Option<String>,
    job: String,
}

impl Default for RunState {
    fn default() -> Self {
        Self {
            run_id: None,
            job: "cli".to_owned(),
        }
    }
}

static RUN_STATE: LazyLock<Mutex<RunState>> = LazyLock::new(|| Mutex::new(RunState::default()));

/// Attach the active sync run ID to all subsequent log lines, or clear it with `None`.
pub fn set_log_run_id(run_id: Option<i64>) {
    let mut state = crate::lock_mutex(&RUN_STATE);
    state.run_id = run_id.map(|id| id.to_string());
}

/// Set the fallback `job=<name>` label used outside an active sync run.
pub fn set_log_job(job: Option<&str>) {
    let mut state = crate::lock_mutex(&RUN_STATE);
    let cleaned = job.unwrap_or("").trim();
    state.job = if cleaned.is_empty() {
        "cli".to_owned()
    } else {
        cleaned.to_owned()
    };
}

thread_local! {
    static LOG_CONTEXT: RefCell<Vec<(String, LogFieldValue)>> = const { RefCell::new(Vec::new()) };
    static THREAD_LOG_JOB: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Override the `job=<name>` field on the current thread (bypassing any global `run=<id>`), or clear with `None`.
pub fn set_thread_log_job(job: Option<&str>) {
    let cleaned = job
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    THREAD_LOG_JOB.with(|slot| {
        *slot.borrow_mut() = cleaned;
    });
}

struct ThreadLogJobGuard(Option<String>);

impl Drop for ThreadLogJobGuard {
    fn drop(&mut self) {
        THREAD_LOG_JOB.with(|slot| {
            *slot.borrow_mut() = self.0.take();
        });
    }
}

/// Temporarily label records on the caller thread, suppressing any unrelated
/// global sync run ID, then restore its previous label even on unwind.
pub fn with_thread_log_job<R>(job: &str, f: impl FnOnce() -> R) -> R {
    let previous = THREAD_LOG_JOB.with(|slot| slot.borrow().clone());
    let _guard = ThreadLogJobGuard(previous);
    set_thread_log_job(Some(job));
    f()
}

struct LogContextGuard(Vec<(String, LogFieldValue)>);

impl Drop for LogContextGuard {
    fn drop(&mut self) {
        LOG_CONTEXT.with(|ctx| {
            *ctx.borrow_mut() = std::mem::take(&mut self.0);
        });
    }
}

/// Bind `key=value` fields on the current thread for the duration of `f`.
pub fn with_log_context<R>(fields: &[(&str, LogFieldValue)], f: impl FnOnce() -> R) -> R {
    let previous = LOG_CONTEXT.with(|ctx| {
        let mut map = ctx.borrow_mut();
        let prev = map.clone();
        for (k, v) in fields {
            if let Some((_, existing)) = map.iter_mut().find(|(ek, _)| ek == k) {
                *existing = v.clone();
            } else {
                map.push(((*k).to_owned(), v.clone()));
            }
        }
        prev
    });
    let _guard = LogContextGuard(previous);
    f()
}

fn current_thread_context() -> Vec<(String, LogFieldValue)> {
    LOG_CONTEXT.with(|ctx| ctx.borrow().clone())
}

fn short_logger_name(src: &str) -> &str {
    if src == "weibo2gphotos" || src == "w2g" {
        return "root";
    }
    src.strip_prefix("weibo2gphotos.").unwrap_or(src)
}

impl FileLogger {
    /// Open or create `{log_dir}/weibo2gphotos.log` for appending.
    pub fn open(log_dir: &Path, file_level: LogLevel, enable_stderr: bool) -> io::Result<Self> {
        fs::create_dir_all(log_dir)?;
        let log_path = log_dir.join("weibo2gphotos.log");
        let active_date = fs::metadata(&log_path)
            .ok()
            .filter(|meta| meta.len() > 0)
            .and_then(|meta| meta.modified().ok())
            .and_then(|mtime| Timestamp::try_from(mtime).ok())
            .map_or_else(
                || local_now().date(),
                |stamp| stamp.to_zoned_datetime(local_time_zone()).date(),
            );
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)?;
        Ok(Self {
            log_path,
            file_level,
            enable_stderr,
            backup_count: LOG_BACKUP_COUNT,
            active_date,
            file: Some(file),
        })
    }

    /// Return the path to the active log file.
    #[must_use]
    pub fn log_path(&self) -> &Path {
        &self.log_path
    }

    #[must_use]
    pub(super) const fn min_active_level(&self) -> LogLevel {
        if self.enable_stderr && (LogLevel::Info as u8) < (self.file_level as u8) {
            LogLevel::Info
        } else {
            self.file_level
        }
    }

    pub(super) fn write_file_and_format_stderr(
        &mut self,
        level: LogLevel,
        src: &str,
        event: Option<&str>,
        fields: &[(&str, LogFieldValue)],
        message: &str,
        structured_only: bool,
    ) -> (Option<String>, Option<String>) {
        let write_file = level >= self.file_level;
        let write_stderr = self.enable_stderr && level >= LogLevel::Info;
        if !write_file && !write_stderr {
            return (None, None);
        }

        let now = local_now();
        let _ = self.rotate_if_needed(now.date());
        if self.file.is_none() {
            // Rotation closed the handle but failed to reopen it; keep appending instead of
            // silently dropping the record.
            self.file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.log_path)
                .ok();
        }
        let stamp = now.strftime("%Y-%m-%d %H:%M:%S");

        // Notify live listeners only for a line whose file write and flush succeeded.
        let written_line = write_file
            .then(|| {
                format_structured_line(
                    &stamp.to_string(),
                    level,
                    src,
                    event,
                    fields,
                    message,
                    structured_only,
                )
            })
            .filter(|line| {
                self.file
                    .as_mut()
                    .is_some_and(|f| writeln!(f, "{line}").and_then(|()| f.flush()).is_ok())
            });

        let stderr_line = write_stderr.then(|| {
            let module = short_logger_name(src).rsplit('.').next().unwrap_or(src);
            let single_msg = sanitized_message(message);
            format!("{stamp} [{level}] {module}: {single_msg}")
        });

        (written_line, stderr_line)
    }

    /// Format and write one structured record, returning the written file line if emitted.
    pub fn write_record(
        &mut self,
        level: LogLevel,
        src: &str,
        event: Option<&str>,
        fields: &[(&str, LogFieldValue)],
        message: &str,
        structured_only: bool,
    ) -> Option<String> {
        let (written_line, stderr_line) =
            self.write_file_and_format_stderr(level, src, event, fields, message, structured_only);
        if let Some(line) = stderr_line {
            write_stderr_line(&line);
        }
        written_line
    }
}

fn sanitized_text(text: &str) -> Cow<'_, str> {
    // Existing URL/Scotty redaction needs at least one of these separators.
    // Avoid regex and allocation for the common identifiers/counts.
    if text.contains(['/', '?', '&']) {
        Cow::Owned(redact_url_query(text))
    } else {
        Cow::Borrowed(text)
    }
}

fn sanitized_message(message: &str) -> String {
    let single = message.split_whitespace().collect::<Vec<_>>().join(" ");
    match sanitized_text(&single) {
        Cow::Owned(sanitized) => sanitized,
        Cow::Borrowed(_) => single,
    }
}

pub(super) fn write_stderr_line(line: &str) {
    let mut stderr = io::stderr().lock();
    let _ = writeln!(stderr, "{line}");
    let _ = stderr.flush();
}

/// Format a single structured file log line without trailing newline.
#[must_use]
pub fn format_structured_line(
    stamp: &str,
    level: LogLevel,
    src: &str,
    event: Option<&str>,
    extra_fields: &[(&str, LogFieldValue)],
    message: &str,
    structured_only: bool,
) -> String {
    let mut ordered: Vec<(String, LogFieldValue)> = Vec::new();
    if let Some(tjob) = THREAD_LOG_JOB.with(|slot| slot.borrow().clone()) {
        ordered.push(("job".to_owned(), LogFieldValue::Str(tjob)));
    } else {
        let state = crate::lock_mutex(&RUN_STATE);
        if let Some(ref run_id) = state.run_id {
            ordered.push(("run".to_owned(), LogFieldValue::Str(run_id.clone())));
        } else {
            ordered.push(("job".to_owned(), LogFieldValue::Str(state.job.clone())));
        }
    }
    ordered.push((
        "src".to_owned(),
        LogFieldValue::Str(short_logger_name(src).to_owned()),
    ));

    let current_thread = std::thread::current();
    if let Some(tname) = current_thread.name()
        && !tname.is_empty()
        && !is_singleton_thread(tname)
    {
        ordered.push(("thread".to_owned(), LogFieldValue::Str(tname.to_owned())));
    }

    let mut merged: Vec<(String, LogFieldValue)> = Vec::new();
    for (k, v) in current_thread_context() {
        if let Some((_, slot)) = merged.iter_mut().find(|(ek, _)| *ek == k) {
            *slot = v;
        } else {
            merged.push((k, v));
        }
    }
    for (k, v) in extra_fields {
        if let Some((_, slot)) = merged.iter_mut().find(|(ek, _)| ek == *k) {
            *slot = v.clone();
        } else {
            merged.push(((*k).to_owned(), v.clone()));
        }
    }

    let event_pos = merged.iter().position(|(k, _)| k == "event");
    if let Some(ev) = event {
        if let Some(pos) = event_pos {
            merged.remove(pos);
        }
        ordered.push(("event".to_owned(), LogFieldValue::Str(ev.to_owned())));
    } else if let Some(pos) = event_pos {
        let (_, ev_val) = merged.remove(pos);
        ordered.push(("event".to_owned(), ev_val));
    }
    ordered.extend(merged);

    let fields_text = ordered
        .iter()
        .map(|(k, v)| format!("{k}={}", format_field_value(v)))
        .collect::<Vec<_>>()
        .join(" ");

    if structured_only {
        return if fields_text.is_empty() {
            format!("{stamp} {level}")
        } else {
            format!("{stamp} {level} {fields_text}")
        };
    }

    let single_msg = sanitized_message(message);
    if single_msg.is_empty() {
        format!("{stamp} {level} {fields_text}")
    } else {
        format!("{stamp} {level} {fields_text} | {single_msg}")
    }
}
