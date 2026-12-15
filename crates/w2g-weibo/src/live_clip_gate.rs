//! Concurrency semaphore, start-interval pacer, and HTTP 418/429 cooldown gate for Live Photo clips.

use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use w2g_core::shutdown::StopEvent;
use w2g_core::{lock_mutex, wait_condvar_timeout};

use crate::cdn::MediaFetchError;

pub const LIVE_CLIP_MAX_IN_FLIGHT: usize = 2;
pub const LIVE_CLIP_MIN_INTERVAL: Duration = Duration::from_millis(400);
pub const LIVE_CLIP_COOLDOWN_BASE_SECS: f64 = 6.0;
pub const LIVE_CLIP_COOLDOWN_MAX_SECS: f64 = 20.0;
pub const LIVE_CLIP_STOP_POLL_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug)]
struct LiveClipGateState {
    in_flight: usize,
    last_start: Option<Instant>,
    cooldown_until: Option<Instant>,
    consecutive_throttles: u32,
}

/// Shared concurrency semaphore, start-interval pacer, and HTTP 418/429 cooldown gate for Live Photo clips.
#[derive(Debug)]
pub struct LiveClipGate {
    max_in_flight: usize,
    min_interval: Duration,
    cooldown_base: Duration,
    cooldown_max: Duration,
    stop_poll_interval: Duration,
    state: Mutex<LiveClipGateState>,
    condvar: Condvar,
}

/// RAII permit releasing one Live Photo concurrency slot on drop.
#[derive(Debug)]
pub struct LiveClipPermit<'a> {
    gate: &'a LiveClipGate,
}

impl Drop for LiveClipPermit<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.gate.state.lock() {
            guard.in_flight = guard.in_flight.saturating_sub(1);
            self.gate.condvar.notify_all();
        }
    }
}

impl Default for LiveClipGate {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveClipGate {
    /// Create a gate with production defaults (2 concurrent, 400ms spacing, 6s..20s cooldown).
    #[must_use]
    pub fn new() -> Self {
        Self::with_timings(
            LIVE_CLIP_MAX_IN_FLIGHT,
            LIVE_CLIP_MIN_INTERVAL,
            Duration::from_secs_f64(LIVE_CLIP_COOLDOWN_BASE_SECS),
            Duration::from_secs_f64(LIVE_CLIP_COOLDOWN_MAX_SECS),
            LIVE_CLIP_STOP_POLL_INTERVAL,
        )
    }

    /// Create a gate with custom timings (for fast offline tests).
    #[must_use]
    pub fn with_timings(
        max_in_flight: usize,
        min_interval: Duration,
        cooldown_base: Duration,
        cooldown_max: Duration,
        stop_poll_interval: Duration,
    ) -> Self {
        Self {
            max_in_flight: max_in_flight.max(1),
            min_interval,
            cooldown_base,
            cooldown_max: cooldown_max.max(cooldown_base),
            stop_poll_interval: stop_poll_interval.max(Duration::from_millis(1)),
            state: Mutex::new(LiveClipGateState {
                in_flight: 0,
                last_start: None,
                cooldown_until: None,
                consecutive_throttles: 0,
            }),
            condvar: Condvar::new(),
        }
    }

    /// Acquire a Live Photo clip fetch permit, honoring concurrency cap, spacing, and active cooldown.
    ///
    /// # Errors
    /// Returns [`MediaFetchError::Aborted`] if `stop_event` is set while waiting.
    ///
    /// # Panics
    /// Panics if the internal gate mutex is poisoned by a prior thread panic.
    pub fn acquire(
        &self,
        stop_event: Option<&StopEvent>,
    ) -> Result<LiveClipPermit<'_>, MediaFetchError> {
        if stop_event.is_some_and(StopEvent::is_set) {
            return Err(MediaFetchError::Aborted);
        }
        let mut guard = lock_mutex(&self.state);
        while guard.in_flight >= self.max_in_flight {
            if stop_event.is_some_and(StopEvent::is_set) {
                return Err(MediaFetchError::Aborted);
            }
            let (next_guard, _) =
                wait_condvar_timeout(&self.condvar, guard, self.stop_poll_interval);
            guard = next_guard;
        }
        if stop_event.is_some_and(StopEvent::is_set) {
            return Err(MediaFetchError::Aborted);
        }
        guard.in_flight += 1;
        drop(guard);

        let permit = LiveClipPermit { gate: self };
        let mut guard = lock_mutex(&self.state);
        loop {
            if stop_event.is_some_and(StopEvent::is_set) {
                return Err(MediaFetchError::Aborted);
            }
            let now = Instant::now();
            if let Some(cd) = guard.cooldown_until
                && cd <= now
            {
                guard.cooldown_until = None;
            }
            let mut wait_until: Option<Instant> = None;
            if let Some(last) = guard.last_start {
                let next_start = last + self.min_interval;
                if next_start > now {
                    wait_until = Some(next_start);
                }
            }
            if let Some(cd) = guard.cooldown_until
                && cd > now
            {
                wait_until = Some(wait_until.map_or(cd, |w| w.max(cd)));
            }
            let Some(target) = wait_until else {
                guard.last_start = Some(now);
                return Ok(permit);
            };
            let wait_dur = target
                .saturating_duration_since(now)
                .min(self.stop_poll_interval);
            let (next_guard, _) = wait_condvar_timeout(&self.condvar, guard, wait_dur);
            guard = next_guard;
        }
    }

    /// Record an HTTP 418/429 response, advancing the shared cooldown window.
    ///
    /// # Panics
    /// Panics if the internal gate mutex is poisoned by a prior thread panic.
    pub fn record_throttle(&self, retry_after_secs: Option<f64>) {
        let mut guard = lock_mutex(&self.state);
        let shift = guard.consecutive_throttles.min(10);
        guard.consecutive_throttles = guard.consecutive_throttles.saturating_add(1);
        let base_secs = (self.cooldown_base.as_secs_f64() * 2.0_f64.powi(shift.cast_signed()))
            .min(self.cooldown_max.as_secs_f64());
        let delay_secs = match retry_after_secs {
            Some(ra) if ra.is_finite() && ra > 0.0 => base_secs.max(ra),
            _ => base_secs,
        };
        let target = Instant::now() + Duration::from_secs_f64(delay_secs.max(0.0));
        guard.cooldown_until = Some(guard.cooldown_until.map_or(target, |prev| prev.max(target)));
        drop(guard);
        self.condvar.notify_all();
    }

    /// Reset consecutive throttle count after a `200 OK` video response.
    ///
    /// # Panics
    /// Panics if the internal gate mutex is poisoned by a prior thread panic.
    pub fn record_success(&self) {
        let mut guard = lock_mutex(&self.state);
        guard.consecutive_throttles = 0;
    }

    /// Return current consecutive throttle counter (for diagnostics/tests).
    ///
    /// # Panics
    /// Panics if the internal gate mutex is poisoned by a prior thread panic.
    #[must_use]
    pub fn consecutive_throttles(&self) -> u32 {
        lock_mutex(&self.state).consecutive_throttles
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn test_live_clip_gate_concurrency_cap_and_cooldown() {
        let gate = Arc::new(LiveClipGate::with_timings(
            2,
            Duration::from_millis(2),
            Duration::from_millis(12),
            Duration::from_millis(24),
            Duration::from_millis(2),
        ));

        // 1. Concurrency cap of 2 across 4 worker threads.
        let active = Arc::new(AtomicUsize::new(0));
        let max_seen = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let g = Arc::clone(&gate);
            let a = Arc::clone(&active);
            let m = Arc::clone(&max_seen);
            handles.push(std::thread::spawn(move || {
                let _permit = g.acquire(None).unwrap();
                let cur = a.fetch_add(1, Ordering::SeqCst) + 1;
                m.fetch_max(cur, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(8));
                a.fetch_sub(1, Ordering::SeqCst);
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert!(max_seen.load(Ordering::SeqCst) <= 2);

        // 2. Shared cooldown doubles up to cooldown_max, honors Retry-After when larger, resets on 200 OK.
        gate.record_throttle(None);
        let st = gate.state.lock().unwrap();
        assert_eq!(st.consecutive_throttles, 1);
        assert!(st.cooldown_until.is_some());
        drop(st);

        let waited_start = Instant::now();
        let permit = gate.acquire(None).unwrap();
        assert!(waited_start.elapsed() >= Duration::from_millis(8));
        drop(permit);

        gate.record_throttle(None);
        gate.record_throttle(Some(0.03));
        let st = gate.state.lock().unwrap();
        assert_eq!(st.consecutive_throttles, 3);
        let remaining = st
            .cooldown_until
            .unwrap()
            .saturating_duration_since(Instant::now());
        assert!(remaining > Duration::from_millis(15));
        drop(st);

        gate.record_success();
        assert_eq!(gate.consecutive_throttles(), 0);

        // 3. stop_event aborts waiting on a long cooldown immediately (<100ms).
        let long_gate = Arc::new(LiveClipGate::with_timings(
            2,
            Duration::from_millis(1),
            Duration::from_secs(5),
            Duration::from_secs(20),
            Duration::from_millis(2),
        ));
        long_gate.record_throttle(None);
        let stop = StopEvent::new();
        let stop_bg = stop.clone();
        let killer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            stop_bg.set();
        });
        let abort_start = Instant::now();
        let res = long_gate.acquire(Some(&stop));
        killer.join().unwrap();
        assert!(matches!(res, Err(MediaFetchError::Aborted)));
        assert!(abort_start.elapsed() < Duration::from_millis(100));
    }
}
