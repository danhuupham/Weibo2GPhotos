//! Shared app-lock probing for resident foreground CLI services (`scheduler` and `watch`).

use std::path::Path;

use serde::Serialize;
use w2g_platform::lock::{LockError, ProcessLock};

use crate::ipc::app_lock_path_for_db;

/// Resident foreground CLI service mode recorded in the app lock metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ForegroundMode {
    Scheduler,
    Watch,
}

impl ForegroundMode {
    /// Metadata token written into the app lock file.
    #[must_use]
    pub const fn marker(self) -> &'static str {
        match self {
            Self::Scheduler => "mode=scheduler",
            Self::Watch => "mode=watch",
        }
    }

    /// Human-readable label for CLI status output.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Scheduler => "Foreground scheduler",
            Self::Watch => "Foreground Live Feed Watch",
        }
    }
}

/// Active foreground CLI service holding the app lock.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct ForegroundService {
    pub mode: ForegroundMode,
    pub pid: u32,
}

fn parse_foreground_holder(holder: &str) -> Option<ForegroundService> {
    let (pid, marker) = holder.trim_end().split_once(' ')?;
    let pid = pid.strip_prefix("pid=")?;
    if !pid.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let pid = pid.parse().ok().filter(|&pid| pid > 0)?;
    let mode = match marker {
        "mode=scheduler" => ForegroundMode::Scheduler,
        "mode=watch" => ForegroundMode::Watch,
        _ => return None,
    };
    Some(ForegroundService { mode, pid })
}

/// Probe `lock_path` for an active foreground `scheduler` or `watch` daemon.
#[must_use]
pub fn probe_foreground_service(lock_path: &Path) -> Option<ForegroundService> {
    let lock = ProcessLock::new(lock_path);
    if !lock.probe() {
        return None;
    }
    let owner = parse_foreground_holder(&lock.read_holder())?;
    // Do not report stale text read just as the holder released or exited.
    lock.probe().then_some(owner)
}

/// Return `true` when a foreground CLI `scheduler` or `watch` daemon holds the app lock for `db_path`.
#[must_use]
pub fn has_running_foreground_service(db_path: &Path) -> bool {
    probe_foreground_service(&app_lock_path_for_db(db_path)).is_some()
}

/// Acquire the app lock on behalf of a foreground CLI `scheduler` or `watch` daemon.
pub fn lock_foreground_app(db_path: &Path, mode: ForegroundMode) -> Result<ProcessLock, LockError> {
    let mut lock = ProcessLock::new(app_lock_path_for_db(db_path));
    match lock.acquire_with_metadata(mode.marker()) {
        Ok(()) => Ok(lock),
        Err(LockError::Contended(_)) => Err(LockError::Contended(
            "Studio or a foreground service is already running.".to_owned(),
        )),
        Err(other) => Err(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreground_holder_requires_a_known_mode_and_positive_pid() {
        for (metadata, mode) in [
            ("pid=123 mode=scheduler\n", ForegroundMode::Scheduler),
            ("pid=321 mode=watch", ForegroundMode::Watch),
        ] {
            let owner = parse_foreground_holder(metadata).unwrap();
            assert_eq!(owner.mode, mode);
            assert!(owner.pid > 0);
        }
        let max_pid = u32::MAX;
        let max_holder = format!("pid={max_pid} mode=watch");
        assert_eq!(parse_foreground_holder(&max_holder).unwrap().pid, max_pid);
        let overflow_holder = format!("pid={} mode=watch", u64::from(max_pid) + 1);
        for metadata in [
            "",
            "pid=0 mode=watch",
            "pid=+1 mode=watch",
            "pid=-1 mode=watch",
            overflow_holder.as_str(),
            "pid=12 mode=other",
            "pid=12",
            "pid=12 mode=watch mode=scheduler",
            "pid=12 mode=watch token=synthetic",
            "pid=12 port=1 token=synthetic",
        ] {
            assert!(parse_foreground_holder(metadata).is_none(), "{metadata}");
        }
    }
}
