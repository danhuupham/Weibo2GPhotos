//! Immutable progress snapshots and duration formatting helpers.

/// Snapshot of the current in-flight upload batch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BatchSnapshot {
    pub album: String,
    pub number: usize,
    pub total: usize,
}

/// Snapshot of account discovery progress and live run counters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivitySnapshot {
    /// Set once this attempt owns a committed row in `sync_runs`.
    pub run_id: Option<i64>,
    pub total_uids: usize,
    pub done_uids: usize,
    pub discovering: bool,
    pub photos_rejected: u64,
    pub photos_failed: u64,
}

/// Format a duration compactly: `2h05m`, `4m12s`, or `9s`.
#[must_use]
pub fn format_duration(seconds: f64) -> String {
    let total = if seconds.is_finite() && seconds > 0.0 {
        seconds.floor() as u64
    } else {
        0
    };
    let hours = total / 3600;
    let rest = total % 3600;
    let minutes = rest / 60;
    let secs = rest % 60;
    if hours > 0 {
        format!("{hours}h{minutes:02}m")
    } else if minutes > 0 {
        format!("{minutes}m{secs:02}s")
    } else {
        format!("{secs}s")
    }
}
