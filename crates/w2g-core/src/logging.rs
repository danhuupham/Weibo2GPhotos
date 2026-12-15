//! Structured single-line file logger, local-midnight gzip rotation, redaction, and log parser.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use chrono::{Local, NaiveDate};
use flate2::Compression;
use flate2::write::GzEncoder;
use regex::Regex;

use crate::paths::load_dotenv_into;

/// Default log file path relative to the workspace root.
pub const DEFAULT_LOG_FILE: &str = "logs/weibo2gphotos.log";

const LOG_BACKUP_COUNT: usize = 14;
const MAX_ERR_CHARS: usize = 300;
const LOG_DISABLED_LEVEL: u8 = u8::MAX;
const LOG_READ_TAIL_BYTES: u64 = 2 * 1024 * 1024;

static ACTIVE_LOG_LEVEL: AtomicU8 = AtomicU8::new(LOG_DISABLED_LEVEL);

static URL_QUERY_RE: LazyLock<Regex> =
    LazyLock::new(|| crate::compile_regex(r#"(https?://[^\s'"<>?#)\];]+)\?[^\s'"<>#)\];]*"#));
static UPLOAD_ID_PARAM_RE: LazyLock<Regex> =
    LazyLock::new(|| crate::compile_regex(r#"(?i)([?&]upload_id=)[^&\s'"<>#)\];]+"#));
static SCOTTY_SESSION_PATH_RE: LazyLock<Regex> = LazyLock::new(|| {
    crate::compile_regex(r"(?i)(https?://photosdata-pa\.googleapis\.com)/\d+/\d+\b")
});
static STRUCTURED_RECORD_RE: LazyLock<Regex> = LazyLock::new(|| {
    crate::compile_regex(
        r"^\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}\S*\s+(?:DEBUG|INFO|WARNING|ERROR)\b",
    )
});
static STRUCTURED_NON_DEBUG_RE: LazyLock<Regex> = LazyLock::new(|| {
    crate::compile_regex(r"^\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}\S*\s+(?:INFO|WARNING|ERROR)\b")
});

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

/// Error returned when parsing a log level string fails.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown log level: {0}")]
pub struct ParseLogLevelError(pub String);

/// Log severity ordered from lowest to highest.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    Debug = 0,
    Info = 1,
    Warning = 2,
    Error = 3,
}

impl LogLevel {
    /// Canonical uppercase label stored in `logs/weibo2gphotos.log`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warning => "WARNING",
            Self::Error => "ERROR",
        }
    }

    /// Resolve log level from `W2G_LOG_LEVEL` string (defaults to `Info`).
    #[must_use]
    pub fn from_env_str(raw: &str) -> Self {
        raw.parse().unwrap_or(Self::Info)
    }
}

impl fmt::Display for LogLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for LogLevel {
    type Err = ParseLogLevelError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_uppercase().as_str() {
            "DEBUG" => Ok(Self::Debug),
            "INFO" => Ok(Self::Info),
            "WARNING" | "WARN" => Ok(Self::Warning),
            "ERROR" => Ok(Self::Error),
            other => Err(ParseLogLevelError(other.to_owned())),
        }
    }
}

/// Ordered severity levels for structured log parsing and UI level filtering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogSeverity {
    Debug = 10,
    Info = 20,
    Warn = 30,
    Error = 40,
}

impl LogSeverity {
    /// Parse a log label case-insensitively, defaulting unknown strings to [`Self::Info`].
    #[must_use]
    pub fn parse_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_uppercase().as_str() {
            "DEBUG" => Self::Debug,
            "WARN" | "WARNING" => Self::Warn,
            "ERROR" | "CRITICAL" => Self::Error,
            _ => Self::Info,
        }
    }

    /// Return the canonical uppercase display label (`DEBUG`, `INFO`, `WARN`, `ERROR`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }
}

/// One parsed line read from the structured log file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedLogEntry {
    pub timestamp: String,
    pub level: LogSeverity,
    pub target: String,
    pub message: String,
}

/// Bounded tail of parsed structured log entries plus total filtered count.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedLogTail {
    pub entries: Vec<ParsedLogEntry>,
    pub total: usize,
}

/// Parse one structured log line emitted by [`format_structured_line`].
#[must_use]
pub fn parse_log_line(line: &str) -> ParsedLogEntry {
    // Expected: "2026-11-26 08:15:00 INFO key=val src=foo | message"
    let mut parts = line.splitn(4, ' ');
    let (Some(date), Some(time), Some(raw_lvl), Some(rest)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return ParsedLogEntry {
            timestamp: String::new(),
            level: LogSeverity::Info,
            target: String::new(),
            message: line.to_owned(),
        };
    };
    if date.len() != 10 || time.len() != 8 {
        return ParsedLogEntry {
            timestamp: String::new(),
            level: LogSeverity::Info,
            target: String::new(),
            message: line.to_owned(),
        };
    }

    let level = LogSeverity::parse_lossy(raw_lvl);
    let timestamp = format!("{date} {time}");
    let (meta, msg) = match rest.split_once(" | ") {
        Some((m, body)) => (m, body.trim()),
        None => (rest, rest),
    };
    let mut target = String::new();
    for tok in meta.split_whitespace() {
        if let Some(src) = tok.strip_prefix("src=") {
            src.clone_into(&mut target);
            break;
        }
    }
    ParsedLogEntry {
        timestamp,
        level,
        target,
        message: msg.to_owned(),
    }
}

fn read_tail_bytes(log_path: &Path, max_bytes: u64) -> Option<Vec<u8>> {
    let mut file = File::open(log_path).ok()?;
    let size = file.seek(SeekFrom::End(0)).ok()?;
    if size <= max_bytes {
        return fs::read(log_path).ok();
    }
    file.seek(SeekFrom::Start(size - max_bytes)).ok()?;
    let mut buf = Vec::new();
    file.take(max_bytes).read_to_end(&mut buf).ok()?;
    if let Some(nl) = buf.iter().position(|&b| b == b'\n') {
        buf.drain(..=nl);
    }
    Some(buf)
}

/// Parse structured log entries from `log_path`, optionally filtering by minimum severity.
#[must_use]
pub fn read_parsed_log_entries(
    log_path: &Path,
    limit: usize,
    min_level: Option<LogSeverity>,
) -> ParsedLogTail {
    let Some(buf) = read_tail_bytes(log_path, LOG_READ_TAIL_BYTES) else {
        return ParsedLogTail::default();
    };

    let text = String::from_utf8_lossy(&buf);
    let mut parsed: Vec<ParsedLogEntry> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let entry = parse_log_line(line);
        if let Some(min_s) = min_level
            && entry.level < min_s
        {
            continue;
        }
        parsed.push(entry);
    }

    let total = parsed.len();
    let entries = if total > limit {
        parsed.split_off(total - limit)
    } else {
        parsed
    };
    ParsedLogTail { entries, total }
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
                text.clone()
            }
        }
    }
}

/// Strip URL query strings, redact `upload_id` params, and collapse Scotty session IDs.
#[must_use]
pub fn redact_url_query(text: &str) -> String {
    let step1 = URL_QUERY_RE.replace_all(text, "$1");
    let step2 = UPLOAD_ID_PARAM_RE.replace_all(&step1, "${1}<redacted>");
    SCOTTY_SESSION_PATH_RE
        .replace_all(&step2, "$1/<session>")
        .into_owned()
}

/// Collapse whitespace, redact URLs/Scotty paths, and cap at 300 chars.
#[must_use]
pub fn compact_error_text(raw: &str) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let redacted = redact_url_query(&collapsed);
    if redacted.chars().count() > MAX_ERR_CHARS {
        let mut out: String = redacted.chars().take(MAX_ERR_CHARS - 3).collect();
        out.push_str("...");
        out
    } else {
        redacted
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

/// Local-midnight rotating file logger with gzip compression and 14-backup retention.
#[derive(Debug)]
pub struct FileLogger {
    log_path: PathBuf,
    file_level: LogLevel,
    enable_stderr: bool,
    backup_count: usize,
    active_date: NaiveDate,
    file: Option<File>,
}

/// Return true when the active log has no records newer than `rolled_date`.
///
/// Unreadable mtime counts as not stale so a concurrent writer's records are never discarded.
fn log_is_stale_for_date(path: &Path, rolled_date: NaiveDate) -> bool {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .is_ok_and(|mtime| chrono::DateTime::<Local>::from(mtime).date_naive() <= rolled_date)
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
            .map_or_else(
                || Local::now().date_naive(),
                |mtime| chrono::DateTime::<Local>::from(mtime).date_naive(),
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
    const fn min_active_level(&self) -> LogLevel {
        if self.enable_stderr && (LogLevel::Info as u8) < (self.file_level as u8) {
            LogLevel::Info
        } else {
            self.file_level
        }
    }

    /// Rotate if local date changed, or rotate explicitly against `rolled_date`.
    pub fn rotate_if_needed(&mut self, today: NaiveDate) -> io::Result<()> {
        if today <= self.active_date {
            return Ok(());
        }
        let rolled_date = self.active_date;
        let rotated = self.rotate_for_date(rolled_date)?;
        self.active_date = today;
        if !rotated {
            self.warn_rotation_failed(rolled_date);
        }
        Ok(())
    }

    /// Record a failed rotation in the fresh log file (date still advances so
    /// every later line does not retry the same failing compression).
    fn warn_rotation_failed(&mut self, rolled_date: NaiveDate) {
        let Some(file) = self.file.as_mut() else {
            return;
        };
        let stamp = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        let line = format_structured_line(
            &stamp,
            LogLevel::Warning,
            "logging",
            Some("log_rotation_failed"),
            &[("rolled_date", LogFieldValue::from(rolled_date.to_string()))],
            "previous log rotation failed; plaintext log was not compressed or cleared",
            false,
        );
        let _ = writeln!(file, "{line}");
        let _ = file.flush();
    }

    /// Compress the active log to `weibo2gphotos.log.<YYYY-MM-DD>.gz` and enforce retention.
    /// Returns whether rotation fully succeeded (compressed or handled by
    /// another process); `false` means compression/clearing failed and the
    /// plaintext file was left in place.
    pub fn rotate_for_date(&mut self, rolled_date: NaiveDate) -> io::Result<bool> {
        // Close our active handle before compressing/unlinking on Windows.
        self.file.take();

        let date_suffix = rolled_date.format("%Y-%m-%d");
        let file_name = self.log_path.file_name().map_or_else(
            || "weibo2gphotos.log".to_owned(),
            |n| n.to_string_lossy().into_owned(),
        );
        let gz_name = format!("{file_name}.{date_suffix}.gz");
        let dest_path = self.log_path.with_file_name(&gz_name);
        let mut rotation_ok = true;

        if self.log_path.exists() {
            let should_clear = if dest_path.exists() {
                // Another process already rotated this log. Only discard the active file when it
                // still holds records from the rolled date; a newer mtime means records written
                // after the rotation must be preserved.
                log_is_stale_for_date(&self.log_path, rolled_date)
            } else {
                let compress_res = (|| -> io::Result<bool> {
                    let parent = dest_path
                        .parent()
                        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
                    let tmp = tempfile::Builder::new()
                        .prefix(&format!("{gz_name}."))
                        .suffix(".tmp")
                        .tempfile_in(&parent)?;
                    let mut src = File::open(&self.log_path)?;
                    let mut encoder = GzEncoder::new(tmp, Compression::new(6));
                    io::copy(&mut src, &mut encoder)?;
                    let tmp = encoder.finish()?;
                    drop(src);
                    match tmp.persist_noclobber(&dest_path) {
                        Ok(_) => Ok(true),
                        Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
                        Err(err) => Err(err.error),
                    }
                })();
                let compress_failed = compress_res.is_err();
                let won = compress_res.unwrap_or(false);
                if won {
                    self.prune_old_backups(&file_name);
                    true
                } else if dest_path.exists() && log_is_stale_for_date(&self.log_path, rolled_date) {
                    true
                } else {
                    // Only real IO failures count; a lost rename race against a
                    // newer dest is handled by preserving the active file.
                    rotation_ok = !compress_failed;
                    false
                }
            };
            if should_clear {
                match fs::remove_file(&self.log_path) {
                    Ok(()) => {}
                    Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                        let truncated = OpenOptions::new()
                            .read(true)
                            .write(true)
                            .open(&self.log_path)
                            .and_then(|handle| handle.set_len(0));
                        if truncated.is_err() {
                            rotation_ok = false;
                        }
                    }
                    Err(_) => rotation_ok = false,
                }
            }
        }

        self.file = Some(
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.log_path)?,
        );
        Ok(rotation_ok)
    }

    fn prune_old_backups(&self, base_name: &str) {
        let Some(parent) = self.log_path.parent() else {
            return;
        };
        let prefix = format!("{base_name}.");
        let Ok(entries) = fs::read_dir(parent) else {
            return;
        };
        let mut backups: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(&prefix))
                    && p.extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("gz"))
            })
            .collect();
        backups.sort();
        if backups.len() > self.backup_count {
            let remove_count = backups.len() - self.backup_count;
            for old in backups.into_iter().take(remove_count) {
                let _ = fs::remove_file(old);
            }
        }
    }

    fn write_file_and_format_stderr(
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

        let now = Local::now();
        let _ = self.rotate_if_needed(now.date_naive());
        if self.file.is_none() {
            // Rotation closed the handle but failed to reopen it; keep appending instead of
            // silently dropping the record.
            self.file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.log_path)
                .ok();
        }
        let stamp = now.format("%Y-%m-%d %H:%M:%S");

        let written_line = write_file.then(|| {
            let line = format_structured_line(
                &stamp.to_string(),
                level,
                src,
                event,
                fields,
                message,
                structured_only,
            );
            if let Some(ref mut f) = self.file {
                let _ = writeln!(f, "{line}");
                let _ = f.flush();
            }
            line
        });

        let stderr_line = write_stderr.then(|| {
            let module = short_logger_name(src).rsplit('.').next().unwrap_or(src);
            let single_msg = message.split_whitespace().collect::<Vec<_>>().join(" ");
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

fn write_stderr_line(line: &str) {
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

    let single_msg = message.split_whitespace().collect::<Vec<_>>().join(" ");
    if single_msg.is_empty() {
        format!("{stamp} {level} {fields_text}")
    } else {
        format!("{stamp} {level} {fields_text} | {single_msg}")
    }
}

static GLOBAL_LOGGER: LazyLock<Mutex<Option<FileLogger>>> = LazyLock::new(|| Mutex::new(None));

/// Callback invoked outside logger locks for each structured line written to the active log file.
pub type LogListener = Arc<dyn Fn(ParsedLogEntry) + Send + Sync>;

static LOG_LISTENER: LazyLock<Mutex<Option<LogListener>>> = LazyLock::new(|| Mutex::new(None));
static HAS_LOG_LISTENER: AtomicBool = AtomicBool::new(false);

/// Install or clear a live listener notified whenever a structured file log record is written.
pub fn set_log_listener(listener: Option<LogListener>) {
    let has_listener = listener.is_some();
    *crate::lock_mutex(&LOG_LISTENER) = listener;
    HAS_LOG_LISTENER.store(has_listener, Ordering::Release);
}

/// Options for initializing the process-wide rotating file logger via [`setup_logging`].
#[derive(Debug, Clone, Copy, Default)]
pub struct LoggerInitOptions<'a> {
    pub log_dir: Option<&'a Path>,
    pub job: Option<&'a str>,
    pub enable_stderr: bool,
    pub dotenv_path: Option<&'a Path>,
    pub singleton_threads: Option<&'a [&'a str]>,
}

/// Configure the global rotating file logger with explicit options and singleton thread names.
pub fn setup_logging(opts: &LoggerInitOptions<'_>) -> io::Result<PathBuf> {
    if let Some(threads) = opts.singleton_threads {
        set_singleton_threads(threads.iter().copied());
    }
    let dir = opts.log_dir.unwrap_or_else(|| Path::new("logs"));
    set_log_run_id(None);
    if let Some(j) = opts.job {
        set_log_job(Some(j));
    }
    let mut env_level = std::env::var("W2G_LOG_LEVEL").unwrap_or_default();
    if env_level.trim().is_empty()
        && let Some(dotenv) = opts.dotenv_path
    {
        let mut map = HashMap::new();
        let _ = load_dotenv_into(dotenv, &mut map);
        if let Some(v) = map.get("W2G_LOG_LEVEL") {
            env_level.clone_from(v);
        }
    }
    let level = LogLevel::from_env_str(&env_level);
    let logger = FileLogger::open(dir, level, opts.enable_stderr)?;
    let path = logger.log_path().to_path_buf();
    let min_level = logger.min_active_level() as u8;
    *crate::lock_mutex(&GLOBAL_LOGGER) = Some(logger);
    ACTIVE_LOG_LEVEL.store(min_level, Ordering::Release);
    Ok(path)
}

/// Tear down the active global file logger (closing its file handle on Windows) and clear any live listener.
pub fn shutdown_logging() {
    ACTIVE_LOG_LEVEL.store(LOG_DISABLED_LEVEL, Ordering::Release);
    HAS_LOG_LISTENER.store(false, Ordering::Release);
    let mut guard = crate::lock_mutex(&GLOBAL_LOGGER);
    *guard = None;
    drop(guard);
    *crate::lock_mutex(&LOG_LISTENER) = None;
}

/// Emit a structured log record to the global logger (no-op if not configured or suppressed).
pub fn log_record(
    level: LogLevel,
    src: &str,
    event: Option<&str>,
    fields: &[(&str, LogFieldValue)],
    message: &str,
    structured_only: bool,
) {
    if (level as u8) < ACTIVE_LOG_LEVEL.load(Ordering::Acquire) {
        return;
    }
    let (written_line, stderr_line) = {
        let mut guard = crate::lock_mutex(&GLOBAL_LOGGER);
        guard.as_mut().map_or((None, None), |logger| {
            logger.write_file_and_format_stderr(level, src, event, fields, message, structured_only)
        })
    };
    if let Some(line) = stderr_line {
        write_stderr_line(&line);
    }
    if let Some(line) = written_line
        && HAS_LOG_LISTENER.load(Ordering::Acquire)
    {
        let listener = crate::lock_mutex(&LOG_LISTENER).as_ref().map(Arc::clone);
        if let Some(cb) = listener {
            cb(parse_log_line(&line));
        }
    }
}

pub fn log_debug(src: &str, event: Option<&str>, fields: &[(&str, LogFieldValue)], message: &str) {
    log_record(LogLevel::Debug, src, event, fields, message, false);
}

pub fn log_info(src: &str, event: Option<&str>, fields: &[(&str, LogFieldValue)], message: &str) {
    log_record(LogLevel::Info, src, event, fields, message, false);
}

pub fn log_warn(src: &str, event: Option<&str>, fields: &[(&str, LogFieldValue)], message: &str) {
    log_record(LogLevel::Warning, src, event, fields, message, false);
}

pub fn log_error(src: &str, event: Option<&str>, fields: &[(&str, LogFieldValue)], message: &str) {
    log_record(LogLevel::Error, src, event, fields, message, false);
}

/// Read up to `max_lines` trailing non-DEBUG structured log records in read-only mode.
#[must_use]
pub fn tail_log(log_path: &Path, max_lines: usize, max_bytes: usize) -> Vec<String> {
    let Some(buf) = read_tail_bytes(log_path, max_bytes as u64) else {
        return Vec::new();
    };

    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToOwned::to_owned)
        .collect();

    if lines.iter().any(|l| STRUCTURED_RECORD_RE.is_match(l)) {
        lines.retain(|l| STRUCTURED_NON_DEBUG_RE.is_match(l));
    }

    if lines.len() > max_lines {
        lines.split_off(lines.len() - max_lines)
    } else {
        lines
    }
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn rotation_race_preserves_records_written_after_the_rolled_date() {
        let dir = tempdir().unwrap();
        let mut logger = FileLogger::open(dir.path(), LogLevel::Debug, false).unwrap();
        logger.write_record(LogLevel::Info, "test", None, &[], "first record", false);
        let log_path = logger.log_path().to_path_buf();
        let file_name = log_path.file_name().unwrap().to_string_lossy().into_owned();
        let mtime_date = |path: &Path| {
            chrono::DateTime::<Local>::from(fs::metadata(path).unwrap().modified().unwrap())
                .date_naive()
        };
        let rolled = mtime_date(&log_path).pred_opt().unwrap();

        // A concurrent process already produced yesterday's backup.
        let gz = log_path.with_file_name(format!("{file_name}.{}.gz", rolled.format("%Y-%m-%d")));
        fs::write(&gz, b"backup").unwrap();

        // The active log was written after the rolled date, so rotation must keep it.
        logger.rotate_for_date(rolled).unwrap();
        let content = fs::read_to_string(&log_path).unwrap();
        assert!(content.contains("first record"), "{content}");

        logger.write_record(LogLevel::Info, "test", None, &[], "second record", false);
        let content = fs::read_to_string(&log_path).unwrap();
        assert!(
            content.contains("first record") && content.contains("second record"),
            "{content}"
        );

        // A stale active log (mtime on the rolled date) is cleared as before.
        let current = mtime_date(&log_path);
        let gz_today =
            log_path.with_file_name(format!("{file_name}.{}.gz", current.format("%Y-%m-%d")));
        fs::write(&gz_today, b"backup").unwrap();
        logger.rotate_for_date(current).unwrap();
        assert_eq!(fs::read_to_string(&log_path).unwrap(), "");
    }

    #[cfg(windows)]
    #[test]
    fn rotation_failure_reports_false_and_preserves_plaintext() {
        let dir = tempdir().unwrap();
        let mut logger = FileLogger::open(dir.path(), LogLevel::Debug, false).unwrap();
        logger.write_record(LogLevel::Info, "test", None, &[], "first record", false);
        let log_path = logger.log_path().to_path_buf();
        let rolled =
            chrono::DateTime::<Local>::from(fs::metadata(&log_path).unwrap().modified().unwrap())
                .date_naive()
                .pred_opt()
                .unwrap();

        // Deny creating new files in the log directory (non-inherited write
        // deny for Everyone) so the compression temp file cannot be created;
        // the existing plaintext stays readable and reopenable.
        let deny_write = std::process::Command::new("icacls")
            .arg(dir.path())
            .arg("/deny")
            .arg("*S-1-1-0:(W)")
            .status()
            .unwrap();
        assert!(deny_write.success());
        let rotated = logger.rotate_for_date(rolled).unwrap();
        let remove_deny = std::process::Command::new("icacls")
            .arg(dir.path())
            .arg("/remove:d")
            .arg("*S-1-1-0")
            .status()
            .unwrap();
        assert!(remove_deny.success());

        assert!(!rotated);
        let content = fs::read_to_string(&log_path).unwrap();
        assert!(content.contains("first record"), "{content}");
    }
}
