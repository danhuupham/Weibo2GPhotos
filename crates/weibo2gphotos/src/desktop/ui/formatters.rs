//! Pure-Rust formatting, status metadata, and chart axis helpers for Desktop Studio UI.

use crate::desktop::types::{ConnectionStatus, JobKind, JobPhase};
use chrono::Local;
use w2g_core::datetime::{format_weibo_datetime, parse_stored_datetime};

/// Semantic visual tone used across badges, banners, and status rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Accent,
    Ok,
    Warn,
    Danger,
    Info,
}

impl ConnectionStatus {
    pub(super) const fn tone(self) -> Tone {
        match self {
            Self::Checking => Tone::Neutral,
            Self::Configured => Tone::Ok,
            Self::Visitor => Tone::Info,
            Self::Missing => Tone::Warn,
            Self::Invalid
            | Self::InvalidCookie
            | Self::Expired
            | Self::LoginRequired
            | Self::ReadError => Tone::Danger,
        }
    }
}

/// Human-readable label and visual tone for a photo row status token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusMeta {
    pub key: String,
    pub label: String,
    pub tone: Tone,
}

/// Canonical photo statuses displayed in Photos and Status Breakdown.
pub const KNOWN_PHOTO_STATUSES: &[&str] = &[
    "uploaded",
    "pending",
    "no_face",
    "multi_face",
    "duplicate",
    "invalid_ratio",
    "gif",
    "failed",
    "trashed",
];

/// Format an `i64` with US-English comma grouping (`1,621,307`).
#[must_use]
pub fn format_int(value: i64) -> String {
    let grouped = format_u64(value.unsigned_abs());
    if value < 0 {
        format!("-{grouped}")
    } else {
        grouped
    }
}

pub use crate::formatting::format_u64;

/// Format a byte count into `B`, `KB`, `MB`, `GB`, or `TB` (`"—"` when `None`).
#[must_use]
pub fn format_bytes(bytes: Option<u64>) -> String {
    let Some(b) = bytes else {
        return "—".to_owned();
    };
    if b < 1024 {
        return format!("{b} B");
    }
    let units = ["KB", "MB", "GB", "TB"];
    let mut val = (b as f64) / 1024.0;
    let mut idx = 0usize;
    while val >= 1024.0 && idx + 1 < units.len() {
        val /= 1024.0;
        idx += 1;
    }
    if val >= 100.0 {
        format!("{val:.0} {}", units[idx])
    } else if val >= 10.0 {
        format!("{val:.1} {}", units[idx])
    } else {
        format!("{val:.2} {}", units[idx])
    }
}

/// Format a signed byte count (`None` or `< 0` renders `"—"`).
#[must_use]
pub fn format_bytes_i64(bytes: Option<i64>) -> String {
    format_bytes(bytes.and_then(|v| u64::try_from(v).ok()))
}

/// Format elapsed seconds into `"5.2s"`, `"42s"`, `"3m 12s"`, or `"2h 15m"`.
#[must_use]
pub fn format_duration(seconds: Option<f64>) -> String {
    let Some(sec) = seconds.filter(|s| s.is_finite() && *s >= 0.0) else {
        return "—".to_owned();
    };
    if sec < 60.0 {
        return if sec < 10.0 {
            format!("{sec:.1}s")
        } else {
            format!("{sec:.0}s")
        };
    }
    let total = sec.round() as u64;
    let hrs = total / 3600;
    let mins = (total % 3600) / 60;
    let secs = total % 60;
    if hrs > 0 {
        format!("{hrs}h {mins}m")
    } else {
        format!("{mins}m {secs}s")
    }
}

/// Format an ISO/database timestamp to `YYYY-MM-DD HH:MM` (or `"—"` if missing/empty).
#[must_use]
pub fn format_stamp(raw: Option<&str>) -> String {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "—".to_owned();
    };
    let normalized = s.replace('T', " ");
    if let Some(prefix) = normalized.get(..16) {
        prefix.to_owned()
    } else {
        normalized
    }
}

/// Show photo times in the same zone as captions and album years.
#[must_use]
pub fn format_weibo_stamp(raw: Option<&str>) -> String {
    raw.and_then(format_weibo_datetime)
        .unwrap_or_else(|| format_stamp(raw))
}

/// Show stored app activity in system time. Schedule previews already hold local wall time.
#[must_use]
pub fn format_db_stamp(raw: Option<&str>) -> String {
    let Some(dt) = raw.and_then(parse_stored_datetime) else {
        return format_stamp(raw);
    };
    dt.with_timezone(&Local)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

/// Shorten a bucket key (`YYYY-MM-DD HH:MM` -> `MM-DD HH:MM`, `YYYY-MM-DD` -> `MM-DD`).
#[must_use]
pub fn format_short_bucket_label(raw: &str) -> String {
    if let (Some(date), Some(time)) = (raw.get(5..10), raw.get(11..16)) {
        format!("{date} {time}")
    } else if let Some(date) = raw.get(5..10) {
        date.to_owned()
    } else {
        raw.to_owned()
    }
}

/// Format backlog ETA in days (`"~4h"`, `"~2.5d"`, or `"—"`).
#[must_use]
pub fn format_eta_days(eta_days: Option<f64>) -> String {
    let Some(d) = eta_days.filter(|v| v.is_finite() && *v >= 0.0) else {
        return "—".to_owned();
    };
    if d < 1.0 {
        let hrs = (d * 24.0).round().max(1.0) as i64;
        format!("~{hrs}h")
    } else {
        format!("~{d:.1}d")
    }
}

/// Format 7-day daily processing pace.
#[must_use]
pub fn format_daily_pace(rate: f64) -> String {
    if !rate.is_finite() || rate <= 0.0 {
        return "0".to_owned();
    }
    if rate >= 100.0 {
        format_int(rate.round() as i64)
    } else {
        format!("{rate:.1}")
    }
}

/// Resolve display metadata and tone for a photo `status` value.
#[must_use]
pub fn status_meta(status: &str) -> StatusMeta {
    let (label, tone) = match status {
        "uploaded" => ("Uploaded", Tone::Ok),
        "pending" => ("Pending", Tone::Warn),
        "no_face" => ("No Face", Tone::Neutral),
        "multi_face" => ("Multi-Face", Tone::Neutral),
        "duplicate" => ("Duplicate", Tone::Info),
        "invalid_ratio" => ("Invalid Ratio", Tone::Neutral),
        "gif" => ("GIF Skip", Tone::Neutral),
        "failed" => ("Failed", Tone::Danger),
        "trashed" => ("Trashed", Tone::Danger),
        other => (other, Tone::Neutral),
    };
    StatusMeta {
        key: status.to_owned(),
        label: label.to_owned(),
        tone,
    }
}

/// Human-readable label for a [`JobKind`].
#[must_use]
pub const fn format_job_kind(kind: JobKind) -> &'static str {
    match kind {
        JobKind::Sync => "Sync Pipeline",
        JobKind::SetCovers => "Apply Covers",
        JobKind::SetSortOrder => "Album Sort Order",
        JobKind::SearchAndTrash => "Search & Trash",
        JobKind::SearchAndArchive => "Search & Archive",
        JobKind::ArchiveToTrash => "Archive to Trash",
        JobKind::RestoreTrash => "Restore Trash",
        JobKind::CheckDb => "Database Check",
        JobKind::Vacuum => "Vacuum DB",
        JobKind::ResetAccount => "Reset Account",
        JobKind::AlbumRepair => "Album Repair",
    }
}

/// Human-readable label for a [`JobPhase`].
#[must_use]
pub const fn format_job_phase(phase: JobPhase) -> &'static str {
    match phase {
        JobPhase::Starting => "starting",
        JobPhase::Discovering => "discovering",
        JobPhase::Uploading => "uploading",
        JobPhase::SetCovers => "set covers",
        JobPhase::SetSortOrder => "set sort order",
        JobPhase::SearchAndTrash => "search and trash",
        JobPhase::SearchAndArchive => "search and archive",
        JobPhase::ArchiveToTrash => "archive to trash",
        JobPhase::RestoreTrash => "restore trash",
        JobPhase::CheckDb => "check db",
        JobPhase::Vacuum => "vacuum",
        JobPhase::ResetAccount => "reset account",
        JobPhase::AlbumRepair => "album repair",
        JobPhase::Stopping => "stopping",
    }
}

pub use w2g_core::config_profiles::split_comma_tokens;

/// Compute a rounded Y-axis ceiling and reference tick marks for the throughput bar chart.
#[must_use]
pub fn compute_nice_y_axis(raw_max: i64) -> (i64, Vec<i64>) {
    if raw_max <= 0 {
        return (1, vec![0, 1]);
    }
    if raw_max <= 4 {
        let ticks: Vec<i64> = (0..=raw_max).collect();
        return (raw_max, ticks);
    }
    let rough_step = (raw_max as f64) / 4.0;
    let mag = 10_f64.powf(rough_step.log10().floor());
    let residual = rough_step / mag;
    let nice_factor = if mag < 10.0 {
        if residual <= 1.0 {
            1.0
        } else if residual <= 2.0 {
            2.0
        } else if residual <= 5.0 {
            5.0
        } else {
            10.0
        }
    } else if residual <= 1.0 {
        1.0
    } else if residual <= 2.0 {
        2.0
    } else if residual <= 2.5 {
        2.5
    } else if residual <= 5.0 {
        5.0
    } else {
        10.0
    };
    let step = ((nice_factor * mag).round() as i64).max(1);
    let y_max = ((raw_max + step - 1) / step) * step;
    let mut ticks = Vec::new();
    let mut v = 0;
    while v <= y_max {
        ticks.push(v);
        v += step;
    }
    if ticks.last().copied() != Some(y_max) {
        ticks.push(y_max);
    }
    (y_max, ticks)
}

/// Format a Y-axis tick label compactly (`0`, `1.5k`, `2M`, or grouped integer).
#[must_use]
pub fn format_y_axis_tick(value: i64, y_max: i64) -> String {
    if value == 0 {
        return "0".to_owned();
    }
    if y_max >= 1_000_000 {
        let m = (value as f64) / 1_000_000.0;
        if (m - m.round()).abs() < 1e-6 {
            return format!("{m:.0}M");
        }
        return format!("{m:.1}M");
    }
    if y_max >= 10_000 && value % 500 == 0 {
        let k = (value as f64) / 1_000.0;
        if (k - k.round()).abs() < 1e-6 {
            return format!("{}k", format_int(k.round() as i64));
        }
        return format!("{k:.1}k");
    }
    format_int(value)
}

/// Compute how many cover columns fit the available stage width.
#[must_use]
pub fn compute_contact_grid_columns(width: f32, min_cell_width: f32, gap: f32) -> usize {
    if !width.is_finite() || width <= 0.0 {
        return 6;
    }
    let denom = (min_cell_width + gap).max(64.0);
    let cols = ((width + gap) / denom).floor() as usize;
    cols.clamp(2, 10)
}
