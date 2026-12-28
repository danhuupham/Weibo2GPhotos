//! Built-in wall-clock and repeating-interval scheduler for Desktop Studio automatic sync and search-and-trash runs.

use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::types::{BackendError, BackendErrorKind, SyncStartReq};
use jiff::{
    SignedDuration, Timestamp,
    civil::{DateTime, Time},
};
use w2g_core::datetime::local_time_zone;
use w2g_core::logging::log_warn;
use w2g_core::shutdown::StopEvent;
use w2g_sync::run_plan::PlanOrigin;

use crate::config_service::ConfigService;
use crate::jobs::JobRunner;
use w2g_platform::desktop_config::{DesktopSettings, MAX_INTERVAL_HOURS, validate_hhmm};

const SCHEDULER_POLL_INTERVAL: Duration = Duration::from_secs(15);

fn scheduler_local_time(stamp: Timestamp) -> DateTime {
    // A civil slot may be only one minute long. Refresh Jiff's cached Unix
    // zone at the existing 15-second scheduler poll, not on every UI render.
    #[cfg(not(windows))]
    jiff::tz::reset_system_time_zone_cache();
    local_time_zone().to_datetime(stamp)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum LaneOccupancy {
    #[default]
    Idle,
    RunningSame,
    BlockedOther,
}

impl LaneOccupancy {
    #[must_use]
    pub(crate) const fn is_running_same(self) -> bool {
        matches!(self, Self::RunningSame)
    }

    #[must_use]
    pub(crate) const fn is_busy(self) -> bool {
        !matches!(self, Self::Idle)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ActiveSlots {
    pub(crate) sync: LaneOccupancy,
    pub(crate) trash: LaneOccupancy,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DueActions {
    pub(crate) sync: bool,
    pub(crate) search_and_trash: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScheduledJob {
    Sync,
    SearchAndTrash,
    Repair,
}

/// Return the next repeating interval `DateTime` for `interval_hours`, or `None` when disabled.
#[must_use]
pub fn next_interval_run(
    interval_hours: u32,
    anchor: Option<DateTime>,
    now: DateTime,
) -> Option<DateTime> {
    if interval_hours == 0 || interval_hours > MAX_INTERVAL_HOURS {
        return None;
    }
    let candidate = anchor.unwrap_or(now) + SignedDuration::from_hours(i64::from(interval_hours));
    Some(candidate.max(now))
}

/// Return the earliest scheduled local `DateTime` from either fixed `HH:MM` times or an hour interval.
#[must_use]
pub fn next_combined_run(
    times: &[String],
    interval_hours: u32,
    anchor: Option<DateTime>,
    now: DateTime,
) -> Option<DateTime> {
    match (
        next_scheduled_run(times, now),
        next_interval_run(interval_hours, anchor, now),
    ) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

/// Return the earliest scheduled local `DateTime` strictly after `now` for `times`.
#[must_use]
pub fn next_scheduled_run(times: &[String], now: DateTime) -> Option<DateTime> {
    times
        .iter()
        .filter_map(|raw| validate_hhmm(raw).ok())
        .filter_map(|valid| Time::strptime("%H:%M", &valid).ok())
        .map(|parsed| {
            let mut candidate = DateTime::from_parts(now.date(), parsed);
            if candidate <= now {
                candidate += SignedDuration::from_hours(24);
            }
            candidate
        })
        .min()
}

/// Return `"YYYY-MM-DD HH:MM"` when `now.strftime("%H:%M")` matches `times` and wasn't already fired.
#[must_use]
pub fn due_schedule_slot(
    times: &[String],
    now: DateTime,
    last_fired_slot: Option<&str>,
) -> Option<String> {
    let hhmm = now.strftime("%H:%M").to_string();
    let matched = times
        .iter()
        .filter_map(|raw| validate_hhmm(raw).ok())
        .any(|valid| valid == hhmm);
    if !matched {
        return None;
    }
    let slot = now.strftime("%Y-%m-%d %H:%M").to_string();
    if last_fired_slot == Some(slot.as_str()) {
        return None;
    }
    Some(slot)
}

#[derive(Debug, Default)]
struct ScheduleTrack {
    last_slot: Option<String>,
    interval_hours: u32,
    interval_anchor: Option<DateTime>,
    pending: bool,
}

impl ScheduleTrack {
    fn sync_anchor(&mut self, enabled: bool, interval_hours: u32, now: DateTime) {
        if !enabled || interval_hours == 0 || interval_hours > MAX_INTERVAL_HOURS {
            self.interval_hours = 0;
            self.interval_anchor = None;
            return;
        }
        if self.interval_anchor.is_none() || self.interval_hours != interval_hours {
            self.interval_hours = interval_hours;
            self.interval_anchor = Some(now);
        }
    }

    fn evaluate(
        &mut self,
        enabled: bool,
        can_run: bool,
        times: &[String],
        interval_hours: u32,
        now: DateTime,
        is_same_job_active: bool,
    ) {
        if !enabled {
            self.pending = false;
            self.interval_hours = 0;
            self.interval_anchor = None;
            return;
        }
        let interval_hours = if interval_hours <= MAX_INTERVAL_HOURS {
            interval_hours
        } else {
            0
        };
        self.sync_anchor(true, interval_hours, now);

        if !can_run {
            self.pending = false;
            if interval_hours > 0
                && let Some(anchor) = self.interval_anchor
                && now >= anchor + SignedDuration::from_hours(i64::from(interval_hours))
            {
                self.interval_anchor = Some(now);
            }
            return;
        }

        if let Some(slot) = due_schedule_slot(times, now, self.last_slot.as_deref()) {
            self.last_slot = Some(slot);
            if !is_same_job_active {
                self.pending = true;
            }
        }

        if interval_hours > 0
            && let Some(anchor) = self.interval_anchor
            && now >= anchor + SignedDuration::from_hours(i64::from(interval_hours))
        {
            self.interval_anchor = Some(now);
            if !is_same_job_active {
                self.pending = true;
            }
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct SchedulerTracker {
    sync: ScheduleTrack,
    trash: ScheduleTrack,
}

impl SchedulerTracker {
    /// Synchronize interval anchors with updated schedule settings without firing jobs.
    pub(crate) fn sync_anchors(&mut self, desktop: &DesktopSettings, now: DateTime) {
        self.sync.sync_anchor(
            desktop.auto_sync_enabled,
            desktop.auto_sync_interval_hours,
            now,
        );
        self.trash.sync_anchor(
            desktop.auto_trash_enabled,
            desktop.auto_trash_interval_hours,
            now,
        );
    }

    /// Re-mark a due sync pending after its start lost a lock race, so the
    /// next tick retries it instead of waiting for the next slot/interval.
    pub(crate) fn requeue_sync(&mut self) {
        self.sync.pending = true;
    }

    /// Re-mark a due search-and-trash pending after a lost start race.
    pub(crate) fn requeue_trash(&mut self) {
        self.trash.pending = true;
    }

    /// Return the active interval anchors `(sync_anchor, trash_anchor)` for next-run previews.
    #[must_use]
    pub(crate) fn anchors(&self) -> (Option<DateTime>, Option<DateTime>) {
        (self.sync.interval_anchor, self.trash.interval_anchor)
    }

    /// Evaluate independent sync and search-and-trash schedules for the current poll tick.
    pub(crate) fn poll(
        &mut self,
        desktop: &DesktopSettings,
        has_trash_targets: bool,
        now: DateTime,
        slots: ActiveSlots,
    ) -> DueActions {
        self.sync.evaluate(
            desktop.auto_sync_enabled,
            true,
            &desktop.auto_sync_times,
            desktop.auto_sync_interval_hours,
            now,
            slots.sync.is_running_same(),
        );
        self.trash.evaluate(
            desktop.auto_trash_enabled,
            has_trash_targets,
            &desktop.auto_trash_times,
            desktop.auto_trash_interval_hours,
            now,
            slots.trash.is_running_same(),
        );

        let sync = if !slots.sync.is_busy() && self.sync.pending {
            self.sync.pending = false;
            true
        } else {
            false
        };
        let search_and_trash =
            if !slots.sync.is_busy() && !slots.trash.is_busy() && self.trash.pending {
                self.trash.pending = false;
                true
            } else {
                false
            };
        DueActions {
            sync,
            search_and_trash,
        }
    }
}

/// Owns the background wall-clock scheduler thread and anchor tracker.
pub(crate) struct ScheduleLoop {
    tracker: Mutex<SchedulerTracker>,
    stop: StopEvent,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl ScheduleLoop {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            tracker: Mutex::new(SchedulerTracker::default()),
            stop: StopEvent::new(),
            thread: Mutex::new(None),
        })
    }

    pub(crate) fn sync_and_anchors(
        &self,
        desktop: &DesktopSettings,
        now: DateTime,
    ) -> (Option<DateTime>, Option<DateTime>) {
        let mut tracker = w2g_core::lock_mutex(&self.tracker);
        tracker.sync_anchors(desktop, now);
        tracker.anchors()
    }

    pub(crate) fn requeue_sync(&self) {
        w2g_core::lock_mutex(&self.tracker).requeue_sync();
    }

    pub(crate) fn requeue_trash(&self) {
        w2g_core::lock_mutex(&self.tracker).requeue_trash();
    }

    /// Start the built-in clock scheduler thread (idempotent).
    pub(crate) fn start(
        self: &Arc<Self>,
        config: Arc<ConfigService>,
        jobs: Arc<JobRunner>,
        allow_maintenance: bool,
    ) -> std::io::Result<()> {
        let mut guard = w2g_core::lock_mutex(&self.thread);
        if guard.is_some() {
            return Ok(());
        }
        self.stop.clear();
        let this = Arc::clone(self);
        *guard = Some(
            thread::Builder::new()
                .name("w2g-desktop-scheduler".to_owned())
                .spawn(move || this.run_loop(&config, &jobs, allow_maintenance))?,
        );
        Ok(())
    }

    pub(crate) fn stop_and_join(&self) {
        self.stop.set();
        let handle = w2g_core::lock_mutex(&self.thread).take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }

    fn run_loop(&self, config: &ConfigService, jobs: &Arc<JobRunner>, allow_maintenance: bool) {
        let mut last_repair_check = None;
        loop {
            if self.stop.wait_timeout(SCHEDULER_POLL_INTERVAL) {
                break;
            }
            let (doc, config_error) = config.load_cached();
            if config_error.is_some() {
                continue;
            }
            let has_trash_targets = allow_maintenance && config.has_trash_targets(&doc);
            let now = scheduler_local_time(Timestamp::now());
            let slots = jobs.scheduler_slots();
            let due = w2g_core::lock_mutex(&self.tracker).poll(
                &doc.desktop,
                has_trash_targets,
                now,
                slots,
            );

            self.dispatch_due(
                due,
                slots,
                allow_maintenance,
                &mut last_repair_check,
                |job| match job {
                    ScheduledJob::Sync => jobs
                        .start_sync_from(&SyncStartReq::default(), None, PlanOrigin::Schedule)
                        .map(drop),
                    ScheduledJob::SearchAndTrash => jobs.start_auto_trash().map(drop),
                    ScheduledJob::Repair if jobs.has_due_repairs() => {
                        jobs.start_repair_job().map(drop)
                    }
                    ScheduledJob::Repair => Ok(()),
                },
            );
        }
    }

    fn dispatch_due(
        &self,
        due: DueActions,
        slots: ActiveSlots,
        allow_maintenance: bool,
        last_repair_check: &mut Option<Instant>,
        mut start: impl FnMut(ScheduledJob) -> Result<(), BackendError>,
    ) {
        if due.sync
            && let Err(err) = start(ScheduledJob::Sync)
        {
            log_warn(
                "desktop.scheduler",
                Some("scheduler_sync_failed"),
                &[],
                &format!("Scheduled sync could not start: {}", err.message),
            );
            if err.kind == BackendErrorKind::Conflict {
                self.requeue_sync();
            }
        }
        if !allow_maintenance {
            return;
        }
        if due.search_and_trash
            && let Err(err) = start(ScheduledJob::SearchAndTrash)
        {
            log_warn(
                "desktop.scheduler",
                Some("scheduler_trash_failed"),
                &[],
                &format!("Scheduled Search & Trash could not start: {}", err.message),
            );
            if err.kind == BackendErrorKind::Conflict {
                self.requeue_trash();
            }
        }

        // Repair holds the DB and maintenance locks, so let an active sync finish first.
        if !slots.sync.is_busy()
            && slots.trash == LaneOccupancy::Idle
            && last_repair_check.is_none_or(|last| last.elapsed() >= Duration::from_secs(60))
        {
            *last_repair_check = Some(Instant::now());
            if let Err(err) = start(ScheduledJob::Repair) {
                log_warn(
                    "desktop.scheduler",
                    Some("scheduler_repair_failed"),
                    &[],
                    &format!("Album repair job could not start: {}", err.message),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests;
