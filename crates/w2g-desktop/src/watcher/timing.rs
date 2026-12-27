use super::{LiveWatchLoop, WatcherDeps, WatcherSession};
use crate::types::LiveWatchState;
use jiff::{SignedDuration, Timestamp};
use rand::RngExt;
use std::time::Duration;
use w2g_core::config_profiles::{MAX_WATCH_INTERVAL_MINUTES, MIN_WATCH_INTERVAL_MINUTES};
use w2g_core::datetime::{local_now, local_time_zone};
use w2g_core::{lock_mutex, wait_condvar_timeout};

pub(super) const INITIAL_SETTLE_DELAY: Duration = Duration::from_secs(5);
pub(super) const DISABLED_IDLE_SLICE: Duration = Duration::from_secs(15);
pub(super) const DEFERRED_RETRY_DELAY: Duration = Duration::from_secs(60);
const MIN_DELAY_SECS: f64 = 5.0;
const MAX_BACKOFF_CAP_SECS: f64 = 3_600.0;

/// Compute the next watcher sleep duration with exponential error backoff and bounded jitter.
#[must_use]
pub(crate) fn compute_next_watch_delay(
    interval_minutes: u32,
    consecutive_errors: u32,
    jitter_factor: f64,
) -> Duration {
    let clamped_mins =
        interval_minutes.clamp(MIN_WATCH_INTERVAL_MINUTES, MAX_WATCH_INTERVAL_MINUTES);
    let base_secs = f64::from(clamped_mins) * 60.0;
    let jitter = jitter_factor.clamp(0.9, 1.1);
    let scaled = if consecutive_errors == 0 {
        base_secs
    } else {
        let exp = consecutive_errors.min(3);
        let mult = f64::from(1_u32 << exp);
        let cap_secs = base_secs.max(MAX_BACKOFF_CAP_SECS);
        (base_secs * mult).min(cap_secs)
    };
    Duration::from_secs_f64((scaled * jitter).max(MIN_DELAY_SECS))
}

pub(super) fn random_watch_jitter() -> f64 {
    rand::rng().random_range(0.9..=1.1)
}

pub(super) fn format_local_now() -> String {
    local_now().strftime("%Y-%m-%d %H:%M:%S").to_string()
}

pub(super) fn format_next_check_at(delay: Duration) -> String {
    let secs = i64::try_from(delay.as_secs()).unwrap_or(60);
    (Timestamp::now() + SignedDuration::from_secs(secs))
        .to_zoned_datetime(local_time_zone())
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string()
}

impl LiveWatchLoop {
    pub(super) fn wait_slice(&self, delay: Duration, seen_wake_seq: u64) -> (bool, bool) {
        let mut ctrl = lock_mutex(&self.control);
        if ctrl.stop || self.stop_event.is_set() {
            return (true, false);
        }
        if ctrl.check_now {
            ctrl.check_now = false;
            return (false, true);
        }
        if ctrl.wake_seq != seen_wake_seq {
            return (false, false);
        }
        let (mut next_ctrl, _) = wait_condvar_timeout(&self.cv, ctrl, delay);
        let stopped = next_ctrl.stop || self.stop_event.is_set();
        let forced = if next_ctrl.check_now {
            next_ctrl.check_now = false;
            true
        } else {
            false
        };
        (stopped, forced)
    }

    pub(super) fn record_backoff(
        &self,
        deps: &WatcherDeps<'_>,
        session: &mut WatcherSession,
        interval_minutes: u32,
        stamp: Option<String>,
        msg: String,
    ) -> Duration {
        session.consecutive_errors = session.consecutive_errors.saturating_add(1);
        self.update_status(deps.notify_ui, |st| {
            st.state = LiveWatchState::Backoff;
            if let Some(ts) = stamp {
                st.last_check_at = Some(ts);
            }
            st.last_error = Some(msg);
        });
        compute_next_watch_delay(
            interval_minutes,
            session.consecutive_errors,
            random_watch_jitter(),
        )
    }
}
