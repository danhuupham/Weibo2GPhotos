use std::sync::Mutex;
use std::time::{Duration, Instant};

use reqwest::header::{HeaderMap, RETRY_AFTER};
use w2g_core::pacing::{MAX_RETRY_AFTER_SECONDS, parse_retry_after};
use w2g_core::shutdown::StopEvent;

use crate::models::WeiboError;

#[derive(Debug, Default)]
struct ApiThrottleState {
    cooldown_until: Option<Instant>,
    consecutive_throttles: u32,
}

#[derive(Debug)]
pub(super) struct ApiThrottleGate {
    cooldown_base: Duration,
    cooldown_max: Duration,
    state: Mutex<ApiThrottleState>,
}

impl ApiThrottleGate {
    pub(super) fn new(cooldown_base: Duration, cooldown_max: Duration) -> Self {
        let clamped_max = cooldown_max.max(cooldown_base);
        Self {
            cooldown_base,
            cooldown_max: clamped_max,
            state: Mutex::new(ApiThrottleState::default()),
        }
    }

    pub(super) fn wait_if_throttled(
        &self,
        stop_event: Option<&StopEvent>,
    ) -> Result<(), WeiboError> {
        if self.cooldown_max.is_zero() {
            return Ok(());
        }
        loop {
            let remaining = {
                let mut guard = w2g_core::lock_mutex(&self.state);
                let now = Instant::now();
                match guard.cooldown_until {
                    Some(cd) if cd > now => Some(cd.saturating_duration_since(now)),
                    Some(_) => {
                        guard.cooldown_until = None;
                        None
                    }
                    None => None,
                }
            };
            let Some(wait_dur) = remaining else {
                return Ok(());
            };
            if let Some(stop) = stop_event {
                if stop.wait_timeout(wait_dur) {
                    return Err(WeiboError::aborted(
                        "Weibo API request aborted during throttle cooldown.",
                    ));
                }
            } else {
                std::thread::sleep(wait_dur);
            }
        }
    }

    pub(super) fn record_throttle(&self, retry_after_secs: Option<f64>) -> Option<f64> {
        if self.cooldown_max.is_zero() {
            return None;
        }
        let mut guard = w2g_core::lock_mutex(&self.state);
        let now = Instant::now();
        let in_active_cooldown = guard.cooldown_until.is_some_and(|cd| cd > now);
        // Only escalate once per cooldown window so concurrent in-flight 418s from one burst do
        // not double the backoff multiple times.
        let shift = if in_active_cooldown {
            guard.consecutive_throttles.saturating_sub(1).min(10)
        } else {
            let s = guard.consecutive_throttles.min(10);
            guard.consecutive_throttles = guard.consecutive_throttles.saturating_add(1);
            s
        };
        let base_secs = (self.cooldown_base.as_secs_f64() * 2.0_f64.powi(shift.cast_signed()))
            .min(self.cooldown_max.as_secs_f64());
        let delay_secs = match retry_after_secs {
            Some(ra) if ra.is_finite() && ra > 0.0 => base_secs.max(ra),
            _ => base_secs,
        };
        let target = now + Duration::from_secs_f64(delay_secs.max(0.0));
        let prev = guard.cooldown_until;
        prev.is_none_or(|p| target > p).then(|| {
            guard.cooldown_until = Some(target);
            delay_secs
        })
    }

    pub(super) fn record_success(&self) {
        if self.cooldown_max.is_zero() {
            return;
        }
        let mut guard = w2g_core::lock_mutex(&self.state);
        guard.consecutive_throttles = 0;
        if guard.cooldown_until.is_some_and(|cd| cd <= Instant::now()) {
            guard.cooldown_until = None;
        }
    }
}

pub(super) fn extract_retry_after_from_headers(headers: &HeaderMap) -> Option<f64> {
    headers
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| parse_retry_after(s, MAX_RETRY_AFTER_SECONDS))
}
