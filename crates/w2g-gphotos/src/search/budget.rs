use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread;
use std::time::Duration;

use w2g_core::logging::{LogFieldValue, log_debug, log_warn};
use w2g_core::paths::write_json_compact_atomic;

use super::{SEARCH_RPC_LIMIT, SEARCH_RPC_WINDOW_SEC};

const BUDGET_LOCK_ATTEMPTS: usize = 250;
const BUDGET_LOCK_SLEEP: Duration = Duration::from_millis(10);

static BUDGET_FILE_MUTEX: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

struct BudgetLockGuard(File);

impl Drop for BudgetLockGuard {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn try_acquire_budget_lock(state_path: &Path) -> Option<BudgetLockGuard> {
    let lock_path = state_path.with_extension("lock");
    for _ in 0..BUDGET_LOCK_ATTEMPTS {
        let file = match OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
        {
            Ok(file) => file,
            Err(err) if err.kind() == ErrorKind::PermissionDenied => {
                // Retry; the timeout warning below covers persistent permission failures.
                thread::sleep(BUDGET_LOCK_SLEEP);
                continue;
            }
            Err(err) => {
                log_warn(
                    "mobile.search",
                    Some("budget_lock_open_failed"),
                    &[
                        ("path", LogFieldValue::from(lock_path.display().to_string())),
                        ("error", LogFieldValue::from(err.to_string())),
                    ],
                    &format!(
                        "Cannot open search RPC budget lock {}: {err}",
                        lock_path.display()
                    ),
                );
                return None;
            }
        };
        match file.try_lock() {
            Ok(()) => return Some(BudgetLockGuard(file)),
            Err(TryLockError::WouldBlock) => {
                drop(file);
                thread::sleep(BUDGET_LOCK_SLEEP);
            }
            Err(TryLockError::Error(err)) => {
                log_warn(
                    "mobile.search",
                    Some("budget_lock_failed"),
                    &[
                        ("path", LogFieldValue::from(lock_path.display().to_string())),
                        ("error", LogFieldValue::from(err.to_string())),
                    ],
                    &format!(
                        "Failed to lock search RPC budget file {}: {err}",
                        lock_path.display()
                    ),
                );
                return None;
            }
        }
    }
    log_warn(
        "mobile.search",
        Some("budget_lock_timeout"),
        &[("path", LogFieldValue::from(lock_path.display().to_string()))],
        "Timed out waiting for search RPC budget lock; refusing to consume a budget slot.",
    );
    None
}

/// Run `f` under the cross-process budget lock; return `None` when the lock cannot be acquired.
fn with_budget_file_lock<R>(state_path: &Path, f: impl FnOnce() -> R) -> Option<R> {
    let _proc_guard = w2g_core::lock_mutex(&BUDGET_FILE_MUTEX);
    let parent_ok = state_path
        .parent()
        .is_none_or(|p| p.as_os_str().is_empty() || p.exists());
    if !parent_ok {
        // No state file can be persisted at this path; keep the existing in-memory-only behavior.
        return Some(f());
    }
    let _file_guard = try_acquire_budget_lock(state_path)?;
    Some(f())
}

pub type ClockFn = Arc<dyn Fn() -> f64 + Send + Sync>;

fn system_clock() -> f64 {
    w2g_core::datetime::now_unix_seconds_f64()
}

/// Rolling-window counter keeping search RPC calls under Google Photos' 60-call / 45-min ceiling.
pub struct RpcBudget {
    pub limit: usize,
    pub window_sec: f64,
    pub exhausted: bool,
    /// Set by `try_consume` when the cross-process budget lock could not be acquired.
    pub lock_failed: bool,
    state_path: Option<PathBuf>,
    clock: ClockFn,
    timestamps: Vec<f64>,
}

impl std::fmt::Debug for RpcBudget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RpcBudget")
            .field("limit", &self.limit)
            .field("window_sec", &self.window_sec)
            .field("exhausted", &self.exhausted)
            .field("lock_failed", &self.lock_failed)
            .field("state_path", &self.state_path)
            .field("timestamps_len", &self.timestamps.len())
            .finish_non_exhaustive()
    }
}

impl RpcBudget {
    /// Construct a rolling budget counter optionally backed by `state_path`.
    pub fn new(
        limit: usize,
        window_sec: f64,
        state_path: Option<PathBuf>,
        clock: Option<ClockFn>,
    ) -> Self {
        let clock_fn = clock.unwrap_or_else(|| Arc::new(system_clock));
        let timestamps = state_path.as_deref().map_or_default(Self::load_from_path);
        Self {
            limit,
            window_sec,
            exhausted: false,
            lock_failed: false,
            state_path,
            clock: clock_fn,
            timestamps,
        }
    }

    /// Construct a rolling budget counter with the default 55-call / 45-minute limit.
    #[must_use]
    pub fn default_at(state_path: Option<PathBuf>) -> Self {
        Self::new(SEARCH_RPC_LIMIT, SEARCH_RPC_WINDOW_SEC, state_path, None)
    }

    fn load_from_path(path: &Path) -> Vec<f64> {
        let Ok(text) = fs::read_to_string(path) else {
            return Vec::new();
        };
        serde_json::from_str::<Vec<f64>>(&text).unwrap_or_default()
    }

    fn save(&self) {
        let Some(path) = &self.state_path else {
            return;
        };
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
            && !parent.exists()
        {
            return;
        }
        if let Err(err) = write_json_compact_atomic(path, &self.timestamps) {
            log_debug(
                "mobile.search",
                Some("budget_save_failed"),
                &[
                    ("path", LogFieldValue::from(path.display().to_string())),
                    ("error", LogFieldValue::from(err.to_string())),
                ],
                &format!(
                    "Could not persist search RPC budget to {}: {err}",
                    path.display()
                ),
            );
        }
    }

    fn prune(&mut self, now: f64) {
        let cutoff = now - self.window_sec;
        self.timestamps.retain(|&ts| ts > cutoff);
    }

    /// Return the number of active calls recorded within the rolling window.
    pub fn used(&mut self) -> usize {
        let now = (self.clock)();
        if let Some(path) = self.state_path.clone() {
            let _ = with_budget_file_lock(&path, || {
                if path.exists() {
                    self.timestamps = Self::load_from_path(&path);
                }
            });
        }
        self.prune(now);
        self.timestamps.len()
    }

    /// Return the remaining call quota in the current rolling window.
    pub fn remaining(&mut self) -> usize {
        self.limit.saturating_sub(self.used())
    }

    /// Return `true` when at least one RPC call remains in the rolling window.
    pub fn has_room(&mut self) -> bool {
        if self.remaining() > 0 {
            true
        } else {
            self.exhausted = true;
            false
        }
    }

    fn try_record_slot(
        timestamps: &mut Vec<f64>,
        now: f64,
        window_sec: f64,
        limit: usize,
        reserve: usize,
        exhausted: &mut bool,
    ) -> bool {
        let cutoff = now - window_sec;
        timestamps.retain(|&ts| ts > cutoff);
        if timestamps.len() >= limit {
            *exhausted = true;
            return false;
        }
        if timestamps.len() >= limit.saturating_sub(reserve) {
            return false;
        }
        timestamps.push(now);
        true
    }

    /// Reserve one call slot in the rolling window and persist, or mark exhausted.
    pub fn try_consume(&mut self) -> bool {
        self.try_consume_reserving(0)
    }

    /// Reserve one call slot only if at least `reserve` slots remain untouched afterward.
    ///
    /// Enforces the reserve floor inside the cross-process budget file lock so retries and
    /// concurrent processes cannot spend into reserved slots. Marks `exhausted` only when
    /// the overall window `limit` is reached.
    pub fn try_consume_reserving(&mut self, reserve: usize) -> bool {
        let now = (self.clock)();
        let window_sec = self.window_sec;
        let limit = self.limit;
        self.lock_failed = false;
        if let Some(path) = self.state_path.clone() {
            // Fail closed: without the cross-process lock another instance may consume the same slot.
            let Some(consumed) = with_budget_file_lock(&path, || {
                if path.exists() {
                    self.timestamps = Self::load_from_path(&path);
                }
                if !Self::try_record_slot(
                    &mut self.timestamps,
                    now,
                    window_sec,
                    limit,
                    reserve,
                    &mut self.exhausted,
                ) {
                    return false;
                }
                self.save();
                true
            }) else {
                self.lock_failed = true;
                return false;
            };
            return consumed;
        }
        Self::try_record_slot(
            &mut self.timestamps,
            now,
            window_sec,
            limit,
            reserve,
            &mut self.exhausted,
        )
    }
}
