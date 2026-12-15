//! Unified abort and channel-waker coordinator shared across all sync pipeline threads.

use std::fmt;
use std::sync::{Arc, Mutex};

use w2g_core::lock_mutex;
use w2g_core::shutdown::{GracefulShutdown, StopEvent};

use crate::error::SyncError;

type WakerFn = Arc<dyn Fn() + Send + Sync>;

/// Shared run-wide stop/abort controller that propagates fatal errors and notifies `WakeSignal` / channel wakers.
pub struct RunAbort {
    shutdown: Arc<GracefulShutdown>,
    abort_error: Mutex<Option<SyncError>>,
    wakers: Mutex<Vec<WakerFn>>,
}

impl fmt::Debug for RunAbort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunAbort")
            .field("is_stopping", &self.is_stopping())
            .field("is_force_stopping", &self.is_force_stopping())
            .field("has_abort_error", &self.has_abort_error())
            .finish_non_exhaustive()
    }
}

impl RunAbort {
    /// Construct a new abort coordinator wrapping the run's [`GracefulShutdown`].
    #[must_use]
    pub fn new(shutdown: Arc<GracefulShutdown>) -> Self {
        Self {
            shutdown,
            abort_error: Mutex::new(None),
            wakers: Mutex::new(Vec::new()),
        }
    }

    /// Register a callback invoked whenever [`Self::signal_stop`] or [`Self::wake_all`] fires.
    pub fn register_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        lock_mutex(&self.wakers).push(Arc::new(waker));
    }

    /// Notify every registered `WakeSignal` / channel waker without holding any internal lock.
    pub fn wake_all(&self) {
        let callbacks: Vec<WakerFn> = lock_mutex(&self.wakers).clone();
        for cb in callbacks {
            cb();
        }
    }

    /// Set the shared stop event and notify every registered `WakeSignal` / channel waker immediately.
    pub fn signal_stop(&self) {
        self.shutdown.stop_event.set();
        self.wake_all();
    }

    /// Record the first fatal run error (if none is stored yet) and wake waiters.
    pub fn set_abort_error_if_empty(&self, err: SyncError) {
        {
            let mut guard = lock_mutex(&self.abort_error);
            if guard.is_none() {
                *guard = Some(err);
            }
        }
        self.wake_all();
    }

    /// Record the first fatal run error and immediately trigger stop + wakeups.
    pub fn record_fatal_abort(&self, err: SyncError) {
        self.set_abort_error_if_empty(err);
        self.signal_stop();
    }

    /// Take the stored fatal run error, if any.
    #[must_use]
    pub fn take_abort_error(&self) -> Option<SyncError> {
        lock_mutex(&self.abort_error).take()
    }

    /// Return `true` when a fatal abort error has been recorded.
    #[must_use]
    pub fn has_abort_error(&self) -> bool {
        lock_mutex(&self.abort_error).is_some()
    }

    /// Return `true` when graceful or forced shutdown has been requested.
    #[must_use]
    pub fn is_stopping(&self) -> bool {
        self.shutdown.is_stopping()
    }

    /// Return `true` when immediate forced shutdown has been requested.
    #[must_use]
    pub fn is_force_stopping(&self) -> bool {
        self.shutdown.force_event.is_set()
    }

    /// Return `true` when workers should stop accepting or staging new work.
    #[must_use]
    pub fn should_abort(&self) -> bool {
        self.is_stopping() || self.has_abort_error()
    }

    /// Borrow the underlying stop event.
    #[must_use]
    pub fn stop_event(&self) -> &StopEvent {
        &self.shutdown.stop_event
    }

    /// Borrow the underlying force-stop event.
    #[must_use]
    pub fn force_event(&self) -> &StopEvent {
        &self.shutdown.force_event
    }
}
