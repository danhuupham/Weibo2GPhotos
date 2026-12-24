//! Rate limiting, request pacing, Retry-After parsing, and stop-aware retries.

use std::fmt;
use std::thread;
use std::time::{Duration, Instant};

use crate::datetime::{ArchiveTimestamp, parse_rfc2822_datetime};
use jiff::Timestamp;
use rand::RngExt;

use crate::logging::{LogFieldValue, compact_error_text, log_debug, log_warn};
use crate::shutdown::StopEvent;

/// Upper bound on honoring an HTTP `Retry-After` header.
pub const MAX_RETRY_AFTER_SECONDS: f64 = 120.0;

/// Adaptive rate limiter ensuring a minimum interval between requests with +/-10% jitter.
#[derive(Debug)]
pub struct AdaptivePacer {
    pub base_delay: f64,
    pub last_request_time: Option<Instant>,
    pub stop_event: Option<StopEvent>,
}

impl AdaptivePacer {
    /// Configure the minimum interval between requests and an optional stop event.
    #[must_use]
    pub const fn new(base_delay: f64, stop_event: Option<StopEvent>) -> Self {
        Self {
            base_delay,
            last_request_time: None,
            stop_event,
        }
    }

    /// Wait only the remaining time needed to satisfy `base_delay` with +/-10% jitter.
    ///
    /// Returns the number of seconds actually slept.
    pub fn wait(&mut self, reason: &str) -> f64 {
        let mut rng = rand::rng();
        let target_interval = if self.base_delay.is_finite() && self.base_delay > 0.0 {
            let low = self.base_delay * 0.9;
            let high = self.base_delay * 1.1;
            if high.is_finite() {
                rng.random_range(low..=high).max(0.0)
            } else {
                self.base_delay
            }
        } else {
            0.0
        };
        self.wait_with_target(reason, target_interval, Instant::now())
    }

    /// Deterministic inner wait helper allowing unit tests to inject target interval and clock.
    pub fn wait_with_target(&mut self, reason: &str, target_interval: f64, now: Instant) -> f64 {
        if self.base_delay <= 0.0 || self.stop_event.as_ref().is_some_and(StopEvent::is_set) {
            return 0.0;
        }
        let Some(last) = self.last_request_time else {
            self.last_request_time = Some(now);
            return 0.0;
        };

        let elapsed = now.saturating_duration_since(last).as_secs_f64();
        let remaining = target_interval - elapsed;
        let mut slept = 0.0;

        if remaining > 0.0 {
            if !reason.is_empty() {
                log_debug(
                    "pacing",
                    None,
                    &[],
                    &format!("{reason} (waiting {remaining:.1}s)..."),
                );
            }
            let wait_dur = Duration::try_from_secs_f64(remaining).unwrap_or(Duration::ZERO);
            if let Some(ref evt) = self.stop_event {
                let wait_start = Instant::now();
                let signaled = evt.wait_timeout(wait_dur);
                slept = if signaled {
                    wait_start.elapsed().as_secs_f64()
                } else {
                    wait_dur.as_secs_f64()
                };
            } else {
                thread::sleep(wait_dur);
                slept = wait_dur.as_secs_f64();
            }
        } else if !reason.is_empty() {
            log_debug(
                "pacing",
                None,
                &[],
                &format!(
                    "{reason} (elapsed {elapsed:.1}s >= target {target_interval:.1}s, proceeding immediately)..."
                ),
            );
        }

        self.last_request_time = Some(if slept > 0.0 { Instant::now() } else { now });
        slept
    }
}

/// How one retryable operation spaces its attempts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RetryPolicy {
    /// Total call budget (1 = initial call only, no retries).
    pub attempts: usize,
    pub base_delay: f64,
    pub backoff: f64,
    pub max_delay: f64,
    pub jitter: f64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            attempts: 3,
            base_delay: 3.0,
            backoff: 2.0,
            max_delay: 30.0,
            jitter: 0.0,
        }
    }
}

impl RetryPolicy {
    /// Construct a retry policy with explicit parameters.
    #[must_use]
    pub const fn new(
        attempts: usize,
        base_delay: f64,
        backoff: f64,
        max_delay: f64,
        jitter: f64,
    ) -> Self {
        Self {
            attempts,
            base_delay,
            backoff,
            max_delay,
            jitter,
        }
    }

    /// Return the backoff delay before retry `attempt` (1-based).
    #[must_use]
    pub fn delay_for(&self, attempt: usize) -> f64 {
        let factor = if attempt <= 1 {
            1.0
        } else {
            self.backoff
                .powi(i32::try_from(attempt - 1).unwrap_or(i32::MAX))
        };
        let mut delay = (self.base_delay * factor).min(self.max_delay);
        if self.jitter > 0.0 {
            let j = rand::rng().random_range(-self.jitter..=self.jitter);
            delay += delay * j;
        }
        delay.max(0.0)
    }
}

pub const RETRY_WEIBO_WALL: RetryPolicy = RetryPolicy::new(3, 5.0, 2.0, 20.0, 0.1);
pub const RETRY_WEIBO_POST: RetryPolicy = RetryPolicy::new(3, 5.0, 1.5, 15.0, 0.1);
pub const RETRY_MEDIA: RetryPolicy = RetryPolicy::new(3, 0.5, 2.0, 4.0, 0.2);
pub const RETRY_LIVE_CLIP_PACED: RetryPolicy = RetryPolicy::new(3, 4.0, 2.0, 12.0, 0.25);
pub const RETRY_PREVIEW: RetryPolicy = RetryPolicy::new(3, 0.4, 2.0, 3.0, 0.2);
pub const RETRY_UPLOAD: RetryPolicy = RetryPolicy::new(2, 5.0, 2.0, 15.0, 0.0);
pub const RETRY_MUTATION: RetryPolicy = RetryPolicy::new(3, 3.0, 2.0, 8.0, 0.0);
pub const RETRY_SEARCH: RetryPolicy = RetryPolicy::new(3, 30.0, 2.0, 120.0, 0.1);
pub const RETRY_COVER: RetryPolicy = RetryPolicy::new(3, 15.0, 2.0, 30.0, 0.0);

/// Parse an HTTP `Retry-After` value (numeric seconds or HTTP-date) clamped to `max_seconds`.
#[must_use]
pub fn parse_retry_after(raw: &str, max_seconds: f64) -> Option<f64> {
    parse_retry_after_at(raw, max_seconds, Timestamp::now())
}

/// Deterministic helper for [`parse_retry_after`] using an explicit reference timestamp.
#[must_use]
pub fn parse_retry_after_at(raw: &str, max_seconds: f64, now: Timestamp) -> Option<f64> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    if let Ok(seconds) = text.parse::<f64>() {
        if !seconds.is_finite() || seconds < 0.0 {
            return None;
        }
        return Some(seconds.min(max_seconds));
    }

    let parsed = parse_http_datetime(text)?;
    let delta = parsed
        .duration_since(ArchiveTimestamp::from_timestamp(now))
        .as_millis() as f64
        / 1000.0;
    Some(delta.clamp(0.0, max_seconds))
}

fn parse_http_datetime(text: &str) -> Option<ArchiveTimestamp> {
    if let Ok(st) = httpdate::parse_http_date(text) {
        return Timestamp::try_from(st)
            .ok()
            .map(ArchiveTimestamp::from_timestamp);
    }
    parse_rfc2822_datetime(text)
}

/// Optional retry metadata exposed by error types passed to [`retry`].
pub trait RetryErrorInfo: fmt::Display {
    fn retry_after(&self) -> Option<f64> {
        None
    }
    fn http_status(&self) -> Option<u16> {
        None
    }
    fn err_type(&self) -> &'static str {
        "Error"
    }
}

/// Error returned when [`retry`] aborts early or exhausts its attempt budget.
#[derive(Debug, thiserror::Error)]
pub enum RetryOutcomeError<E> {
    #[error("RetryPolicy.attempts must be at least 1, got {0}")]
    InvalidPolicy(usize),
    #[error("Operation aborted due to shutdown signal: {0}")]
    Aborted(String),
    #[error("Operation aborted during retry backoff: {label}")]
    AbortedDuringBackoff {
        label: String,
        #[source]
        source: E,
    },
    #[error("{0}")]
    Failed(#[source] E),
}

/// Sleep for `seconds` or until `stop_event` is signaled. Returns true if stopped.
#[must_use]
pub fn sleep_with_stop(seconds: f64, stop_event: Option<&StopEvent>) -> bool {
    let dur = Duration::try_from_secs_f64(seconds.max(0.0)).unwrap_or(Duration::ZERO);
    if let Some(evt) = stop_event {
        return evt.wait_timeout(dur);
    }
    if !dur.is_zero() {
        thread::sleep(dur);
    }
    false
}

/// Call `op` up to `policy.attempts` times with backoff, `Retry-After` honoring, and stop awareness.
pub fn retry<T, E, F, Fat>(
    op: F,
    policy: RetryPolicy,
    fatal: Fat,
    label: &str,
    stop_event: Option<&StopEvent>,
    first_attempt_always_runs: bool,
) -> Result<T, RetryOutcomeError<E>>
where
    E: RetryErrorInfo,
    F: FnMut() -> Result<T, E>,
    Fat: FnMut(&E) -> bool,
{
    retry_with_sleeper(
        op,
        policy,
        fatal,
        label,
        stop_event,
        first_attempt_always_runs,
        sleep_with_stop,
    )
}

/// Test-friendly retry driver with an injectable sleeper.
pub fn retry_with_sleeper<T, E, F, Fat, Sleeper>(
    mut op: F,
    policy: RetryPolicy,
    mut fatal: Fat,
    label: &str,
    stop_event: Option<&StopEvent>,
    first_attempt_always_runs: bool,
    mut sleeper: Sleeper,
) -> Result<T, RetryOutcomeError<E>>
where
    E: RetryErrorInfo,
    F: FnMut() -> Result<T, E>,
    Fat: FnMut(&E) -> bool,
    Sleeper: FnMut(f64, Option<&StopEvent>) -> bool,
{
    if policy.attempts < 1 {
        return Err(RetryOutcomeError::InvalidPolicy(policy.attempts));
    }

    let mut attempt = 1_usize;
    loop {
        if stop_event.is_some_and(StopEvent::is_set) && !(attempt == 1 && first_attempt_always_runs)
        {
            return Err(RetryOutcomeError::Aborted(label.to_owned()));
        }

        match op() {
            Ok(val) => {
                if attempt > 1 && !label.is_empty() {
                    log_debug(
                        "pacing",
                        None,
                        &[],
                        &format!("{label} succeeded after {attempt} attempts."),
                    );
                }
                return Ok(val);
            }
            Err(err) => {
                if fatal(&err) || attempt == policy.attempts {
                    if attempt == policy.attempts && policy.attempts > 1 && !label.is_empty() {
                        log_debug(
                            "pacing",
                            None,
                            &[],
                            &format!("{label} failed after {} attempts: {err}", policy.attempts),
                        );
                    }
                    return Err(RetryOutcomeError::Failed(err));
                }

                let mut sleep_time = policy.delay_for(attempt);
                if let Some(ra) = err.retry_after()
                    && ra.is_finite()
                    && ra >= 0.0
                {
                    sleep_time = sleep_time.max(ra.min(MAX_RETRY_AFTER_SECONDS));
                }

                if !label.is_empty() {
                    let compact = compact_error_text(&err.to_string());
                    let attempt_str = format!("{attempt}/{}", policy.attempts);
                    let retry_in = (sleep_time * 10.0).round() / 10.0;
                    let mut fields = vec![
                        ("op", LogFieldValue::from(label)),
                        ("attempt", LogFieldValue::from(attempt_str)),
                        ("retry_in_s", LogFieldValue::from(retry_in)),
                        ("err_type", LogFieldValue::from(err.err_type())),
                    ];
                    if let Some(status) = err.http_status() {
                        fields.push(("http_status", LogFieldValue::from(i64::from(status))));
                    }
                    log_warn(
                        "pacing",
                        Some("retry"),
                        &fields,
                        &format!(
                            "{label} attempt {attempt}/{} failed: {compact}. Retrying in {sleep_time:.1}s...",
                            policy.attempts
                        ),
                    );
                }

                if sleeper(sleep_time, stop_event) {
                    return Err(RetryOutcomeError::AbortedDuringBackoff {
                        label: label.to_owned(),
                        source: err,
                    });
                }
            }
        }
        attempt += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extreme_float_delays_are_safe() {
        assert!(!sleep_with_stop(f64::INFINITY, None));
        assert!(!sleep_with_stop(f64::NAN, None));
        assert!(!sleep_with_stop(-5.0, None));

        let now = Instant::now();
        let mut pacer = AdaptivePacer::new(1.0, None);
        pacer.last_request_time = Some(now);
        assert_eq!(pacer.wait_with_target("", f64::MAX, now), 0.0);

        let mut huge = AdaptivePacer::new(f64::MAX, None);
        assert_eq!(huge.wait(""), 0.0);
        assert_eq!(huge.wait(""), 0.0);
    }
}
