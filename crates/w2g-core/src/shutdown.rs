//! Pure cooperative cancellation primitives (`StopEvent` and `GracefulShutdown` state).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::logging::{LogFieldValue, log_info, log_warn};

#[derive(Debug, Default)]
struct StopEventInner {
    flag: AtomicBool,
    state: Mutex<bool>,
    cvar: Condvar,
}

/// Thread-safe manual-reset event for cooperative cancellation.
#[derive(Debug, Clone, Default)]
pub struct StopEvent {
    inner: Arc<StopEventInner>,
}

impl StopEvent {
    /// Create an unset event.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Return the underlying atomic boolean for lock-free cancellation polling.
    #[must_use]
    pub fn flag(&self) -> &AtomicBool {
        &self.inner.flag
    }

    /// Set the event and wake all waiting threads.
    pub fn set(&self) {
        let _ = self.set_once();
    }

    /// Set the event, returning `true` only for the caller that transitioned it
    /// from unset to set (exactly one caller wins, even under concurrency).
    #[must_use]
    pub fn set_once(&self) -> bool {
        let mut guard = crate::lock_mutex(&self.inner.state);
        if *guard {
            return false;
        }
        self.inner.flag.store(true, Ordering::Release);
        *guard = true;
        drop(guard);
        self.inner.cvar.notify_all();
        true
    }

    /// Clear the event.
    pub fn clear(&self) {
        let mut guard = crate::lock_mutex(&self.inner.state);
        self.inner.flag.store(false, Ordering::Release);
        *guard = false;
    }

    /// Return true if the event is currently set.
    #[must_use]
    pub fn is_set(&self) -> bool {
        self.inner.flag.load(Ordering::Acquire)
    }

    /// Block until the event is set or `timeout` elapses. Returns true if set.
    #[must_use]
    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        if self.is_set() {
            return true;
        }
        if timeout.is_zero() {
            return *crate::lock_mutex(&self.inner.state);
        }
        let deadline = Instant::now() + timeout;
        let mut guard = crate::lock_mutex(&self.inner.state);
        while !*guard {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (next_guard, wait_res) =
                crate::wait_condvar_timeout(&self.inner.cvar, guard, remaining);
            guard = next_guard;
            if wait_res.timed_out() {
                break;
            }
        }
        *guard
    }
}

/// Escalation stage produced by [`GracefulShutdown::record_signal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalStage {
    /// First signal: complete in-flight batch work before stopping.
    Graceful,
    /// Second or later signal: abort immediately.
    Force,
}

/// Coordinates two-stage graceful/forced termination across threads and pipeline stages.
#[derive(Debug)]
pub struct GracefulShutdown {
    pub stop_event: StopEvent,
    pub force_event: StopEvent,
    signal_count: AtomicUsize,
}

impl Default for GracefulShutdown {
    fn default() -> Self {
        Self::new()
    }
}

impl GracefulShutdown {
    /// Create a fresh shutdown coordinator with unset stop/force events.
    #[must_use]
    pub fn new() -> Self {
        Self {
            stop_event: StopEvent::new(),
            force_event: StopEvent::new(),
            signal_count: AtomicUsize::new(0),
        }
    }

    /// Trigger graceful shutdown: complete current in-flight batch then exit.
    ///
    /// The event is set before logging: signal/window handlers call this from
    /// contexts where synchronous logging must never delay the stop itself.
    pub fn request_stop(&self, reason: &str) {
        if self.stop_event.set_once() {
            log_info(
                "shutdown",
                Some("shutdown"),
                &[
                    ("mode", LogFieldValue::from("graceful")),
                    ("reason", LogFieldValue::from(reason)),
                ],
                &format!(
                    "Graceful shutdown initiated ({reason}). \
                     Completing in-flight batch processing and committing to database before stopping..."
                ),
            );
        }
    }

    /// Set the graceful-stop event without logging, for contexts that must
    /// answer the OS immediately (e.g. a window procedure during session end)
    /// and cannot risk blocking on the synchronous logger. The run still logs
    /// its interrupted finalization from its own threads.
    pub fn request_stop_quiet(&self) {
        self.stop_event.set();
    }

    /// Trigger immediate hard stop: abort all operations.
    pub fn request_force_stop(&self, reason: &str) {
        self.stop_event.set();
        self.force_event.set();
        log_warn(
            "shutdown",
            Some("shutdown"),
            &[
                ("mode", LogFieldValue::from("force")),
                ("reason", LogFieldValue::from(reason)),
            ],
            &format!("Forced abort initiated ({reason}). Terminating immediately..."),
        );
    }

    /// Return true if graceful or forced shutdown has been requested.
    #[must_use]
    pub fn is_stopping(&self) -> bool {
        self.stop_event.is_set()
    }

    /// Record one termination signal and return the resulting [`SignalStage`].
    pub fn record_signal(&self, reason: &str) -> SignalStage {
        let count = self.signal_count.fetch_add(1, Ordering::SeqCst) + 1;
        if count == 1 {
            self.request_stop(reason);
            SignalStage::Graceful
        } else {
            self.request_force_stop(reason);
            SignalStage::Force
        }
    }
}
