use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

const LOG_READ_TAIL_BYTES: u64 = 2 * 1024 * 1024;

static STRUCTURED_RECORD_RE: LazyLock<Regex> = LazyLock::new(|| {
    crate::compile_regex(
        r"^\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}\S*\s+(?:DEBUG|INFO|WARNING|ERROR)\b",
    )
});

static STRUCTURED_NON_DEBUG_RE: LazyLock<Regex> = LazyLock::new(|| {
    crate::compile_regex(r"^\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}\S*\s+(?:INFO|WARNING|ERROR)\b")
});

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

/// Parse one structured log line emitted by [`super::format_structured_line`].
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
