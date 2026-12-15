//! Priority mutation gate coordinating commit/album calls against background metadata RPCs.

use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use w2g_core::shutdown::StopEvent;
use w2g_core::{lock_mutex, wait_condvar_timeout};

pub const PRIORITY_DRAIN_WAIT_SECS: f64 = 4.0;
pub const PRIORITY_MUTATION_WAIT_SECS: f64 = 65.0;

#[derive(Debug, Default)]
struct GateCounts {
    priority: usize,
    background: usize,
}

/// Condvar gate coordinating priority mutations (commit/album) vs background metadata calls.
#[derive(Debug)]
pub struct PriorityGate {
    counts: Mutex<GateCounts>,
    cond: Condvar,
    priority_drain_wait: Duration,
    priority_mutation_wait: Duration,
}

impl Default for PriorityGate {
    fn default() -> Self {
        Self {
            counts: Mutex::new(GateCounts::default()),
            cond: Condvar::new(),
            priority_drain_wait: Duration::from_secs_f64(PRIORITY_DRAIN_WAIT_SECS),
            priority_mutation_wait: Duration::from_secs_f64(PRIORITY_MUTATION_WAIT_SECS),
        }
    }
}

impl PriorityGate {
    /// Enter a priority mutation scope, waiting up to `priority_drain_wait` for active background calls.
    pub fn enter_priority(&self) -> PriorityGuard<'_> {
        let mut guard = lock_mutex(&self.counts);
        guard.priority += 1;
        if guard.priority == 1 {
            let deadline = Instant::now() + self.priority_drain_wait;
            while guard.background > 0 {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let (next_guard, _) = wait_condvar_timeout(&self.cond, guard, deadline - now);
                guard = next_guard;
            }
        }
        PriorityGuard { gate: self }
    }

    /// Enter a background metadata scope, waiting up to `priority_mutation_wait` while priority calls run.
    pub fn enter_background(&self) -> BackgroundGuard<'_> {
        let mut guard = lock_mutex(&self.counts);
        let deadline = Instant::now() + self.priority_mutation_wait;
        while guard.priority > 0 {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let (next_guard, _) = wait_condvar_timeout(&self.cond, guard, deadline - now);
            guard = next_guard;
        }
        guard.background += 1;
        BackgroundGuard { gate: self }
    }

    /// Override gate wait durations (for fast unit tests).
    pub fn set_timeouts(&mut self, drain_wait: Duration, mutation_wait: Duration) {
        self.priority_drain_wait = drain_wait;
        self.priority_mutation_wait = mutation_wait;
    }
}

/// RAII guard for [`PriorityGate::enter_priority`].
#[derive(Debug)]
pub struct PriorityGuard<'a> {
    gate: &'a PriorityGate,
}

impl Drop for PriorityGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.gate.counts.lock() {
            guard.priority = guard.priority.saturating_sub(1);
            if guard.priority == 0 {
                self.gate.cond.notify_all();
            }
        }
    }
}

/// RAII guard for [`PriorityGate::enter_background`].
#[derive(Debug)]
pub struct BackgroundGuard<'a> {
    gate: &'a PriorityGate,
}

impl Drop for BackgroundGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.gate.counts.lock() {
            guard.background = guard.background.saturating_sub(1);
            if guard.background == 0 {
                self.gate.cond.notify_all();
            }
        }
    }
}

#[derive(Debug, Default)]
struct UploadGateState {
    in_flight: usize,
    retry_active: usize,
}

/// Process-wide Scotty upload concurrency limiter with retry priority.
#[derive(Debug, Default)]
pub struct UploadConcurrencyGate {
    state: Mutex<UploadGateState>,
    cond: Condvar,
}

impl UploadConcurrencyGate {
    /// Mark an active retry pass so new non-retry Stage 1 uploads yield until retries finish.
    pub fn enter_retry(&self) -> UploadRetryGuard<'_> {
        let mut guard = lock_mutex(&self.state);
        guard.retry_active += 1;
        UploadRetryGuard { gate: self }
    }

    /// Acquire one upload slot up to `max_concurrent`, returning `None` if `stop_event` fires.
    pub fn acquire(
        &self,
        max_concurrent: usize,
        is_retry: bool,
        stop_event: Option<&StopEvent>,
    ) -> Option<UploadPermit<'_>> {
        let limit = max_concurrent.max(1);
        let mut guard = lock_mutex(&self.state);
        loop {
            if stop_event.is_some_and(StopEvent::is_set) {
                return None;
            }
            if (is_retry || guard.retry_active == 0) && guard.in_flight < limit {
                guard.in_flight += 1;
                return Some(UploadPermit { gate: self });
            }
            guard = wait_condvar_timeout(&self.cond, guard, Duration::from_millis(50)).0;
        }
    }
}

/// RAII permit representing one in-flight Scotty `PUT` upload.
#[derive(Debug)]
pub struct UploadPermit<'a> {
    gate: &'a UploadConcurrencyGate,
}

impl Drop for UploadPermit<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.gate.state.lock() {
            guard.in_flight = guard.in_flight.saturating_sub(1);
            self.gate.cond.notify_all();
        }
    }
}

/// RAII guard keeping retry priority active until a retry upload pass finishes Stage 1.
#[derive(Debug)]
pub struct UploadRetryGuard<'a> {
    gate: &'a UploadConcurrencyGate,
}

impl Drop for UploadRetryGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.gate.state.lock() {
            guard.retry_active = guard.retry_active.saturating_sub(1);
            self.gate.cond.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn priority_and_background_guards_do_not_panic_when_mutex_is_poisoned() {
        let gate = Arc::new(PriorityGate::default());
        let p_guard = PriorityGuard { gate: &gate };
        let b_guard = BackgroundGuard { gate: &gate };
        let gate_poison = Arc::clone(&gate);
        let _ = std::thread::spawn(move || {
            let _held = gate_poison.counts.lock();
            panic!("intentional poison");
        })
        .join();
        assert!(gate.counts.is_poisoned());
        drop(p_guard);
        drop(b_guard);
    }
}
