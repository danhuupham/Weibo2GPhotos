//! Structured single-line file logger, local-midnight gzip rotation, redaction, and log parser.

mod parser;
mod redact;
mod rotation;
#[cfg(test)]
mod tests;
mod writer;

use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use jiff::civil::Date;

use writer::write_stderr_line;

pub use parser::{
    LogSeverity, ParsedLogEntry, ParsedLogTail, parse_log_line, read_parsed_log_entries, tail_log,
};
pub use redact::{compact_error_text, redact_url_query};
pub use writer::{
    LogFieldValue, format_field_value, format_structured_line, set_log_job, set_log_run_id,
    set_singleton_threads, set_thread_log_job, with_log_context, with_thread_log_job,
};

/// Default log file path relative to the workspace root.
pub const DEFAULT_LOG_FILE: &str = "logs/weibo2gphotos.log";
const LOG_DISABLED_LEVEL: u8 = u8::MAX;

static ACTIVE_LOG_LEVEL: AtomicU8 = AtomicU8::new(LOG_DISABLED_LEVEL);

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

/// Local-midnight rotating file logger with gzip compression and 14-backup retention.
#[derive(Debug)]
pub struct FileLogger {
    log_path: PathBuf,
    file_level: LogLevel,
    enable_stderr: bool,
    backup_count: usize,
    active_date: Date,
    file: Option<File>,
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
    let env_level = std::env::var("W2G_LOG_LEVEL").unwrap_or_default();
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
