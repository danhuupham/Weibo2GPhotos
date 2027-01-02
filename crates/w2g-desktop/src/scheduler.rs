//! Built-in wall-clock and repeating-interval scheduler for Desktop Studio automatic sync and search-and-trash runs.

use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::types::{BackendError, BackendErrorKind, SyncStartReq};

mod claims;
use jiff::{
    SignedDuration, Timestamp,
    civil::{DateTime, Time},
};
use w2g_core::config_profiles::{
    ConfigDocument, ConfigError, SearchTrashConfig, validate_config_doc, validate_interval_start,
};
use w2g_core::datetime::local_time_zone;
use w2g_core::logging::log_warn;
use w2g_core::shutdown::StopEvent;
use w2g_sync::run_plan::PlanOrigin;

use crate::config_service::ConfigService;
use crate::jobs::JobRunner;
use w2g_platform::desktop_config::{DesktopSettings, MAX_INTERVAL_HOURS, validate_hhmm};

const SCHEDULER_POLL_INTERVAL: Duration = Duration::from_secs(15);
const CLEANUP_CLOCK_CHANGED: &str =
    "Saved cleanup schedule or scope changed. Skipped this occurrence.";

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

/// Absolute recurring slots keep elapsed-hour cadence even across civil offset changes.
fn anchored_slot(start: &str, hours: u32, now: Timestamp, future: bool) -> Option<Timestamp> {
    if !(1..=MAX_INTERVAL_HOURS).contains(&hours) {
        return None;
    }
    let start = start.parse::<Timestamp>().ok()?.as_second();
    let step = i64::from(hours) * 3600;
    let elapsed = now.as_second() - start;
    if elapsed < 0 {
        return future.then(|| Timestamp::from_second(start).ok()).flatten();
    }
    let n = elapsed / step;
    let slot = start + n * step;
    let second = if future && slot <= now.as_second() {
        slot + step
    } else {
        slot
    };
    Timestamp::from_second(second).ok()
}

/// Three nominal future slots. Legacy interval predictions remain estimates.
pub(crate) fn upcoming_runs(
    times: &[String],
    hours: u32,
    start: Option<&str>,
    legacy_anchor: Option<DateTime>,
    now: DateTime,
    stamp: Timestamp,
) -> Vec<String> {
    if let Some(start) = start {
        let Some(first) = anchored_slot(start, hours, stamp, true) else {
            return Vec::new();
        };
        let step = i64::from(hours) * 3600;
        let zone = local_time_zone();
        return (0..3)
            .filter_map(|n| Timestamp::from_second(first.as_second() + n * step).ok())
            .map(|stamp| {
                stamp
                    .to_zoned_datetime(zone.clone())
                    .strftime("%Y-%m-%d %H:%M %:z")
                    .to_string()
            })
            .collect();
    }
    let mut cursor = now;
    let mut anchor = legacy_anchor.or(Some(now));
    let mut result = Vec::new();
    for _ in 0..3 {
        let daily = next_scheduled_run(times, cursor);
        let interval = next_interval_run(hours, anchor, cursor);
        let Some(next) = next_combined_run(times, hours, anchor, cursor) else {
            break;
        };
        result.push(next.strftime("%Y-%m-%d %H:%M").to_string());
        if interval.is_some_and(|i| daily.is_none_or(|d| i <= d)) {
            anchor = Some(next);
        }
        cursor = next;
    }
    result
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
    configured: Option<(Vec<String>, u32, Option<String>)>,
    last_anchored: Option<Timestamp>,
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

    fn configure(&mut self, enabled: bool, times: &[String], hours: u32, start: Option<&str>) {
        let key = enabled.then(|| (times.to_vec(), hours, start.map(str::to_owned)));
        if self.configured != key {
            self.pending = false;
            self.last_anchored = None;
            self.configured = key;
        }
    }

    fn evaluate_anchored(
        &mut self,
        can_run: bool,
        start: &str,
        hours: u32,
        stamp: Timestamp,
        is_same_job_active: bool,
        claim: impl FnOnce(Timestamp) -> bool,
    ) {
        // Anchor is durable; no app-start-relative timer is used. A current
        // occurrence is actionable only during its minute, never backfilled.
        self.interval_anchor = None;
        self.interval_hours = 0;
        if !can_run || is_same_job_active {
            self.pending = false;
        }
        if let Some(slot) = anchored_slot(start, hours, stamp, false)
            && stamp.as_second() - slot.as_second() < 60
            && self.last_anchored.is_none_or(|last| slot > last)
        {
            self.last_anchored = Some(slot);
            // An unauthorized scheduler must not consume another scheduler's
            // occurrence. Record same-kind work when authorized, though, so
            // reopening the app in this minute cannot launch it again.
            if can_run && claim(slot) {
                if !is_same_job_active {
                    self.pending = true;
                }
            } else {
                self.pending = false;
            }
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
        // A manual start can satisfy an occurrence already pending behind a lock.
        if is_same_job_active {
            self.pending = false;
        }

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

/// Binds a clock occurrence to the exact authorized cleanup rules and timing.
/// Daily times are a set, while keyword order controls shared search quota priority.
#[derive(Clone, Debug)]
pub(crate) struct CleanupScheduleSnapshot {
    enabled: bool,
    times: Vec<String>,
    hours: u32,
    start: Option<String>,
    rules: SearchTrashConfig,
}

impl CleanupScheduleSnapshot {
    pub(crate) fn from_doc(doc: &ConfigDocument) -> Result<Self, ConfigError> {
        let desktop = &doc.desktop;
        let rules = validate_config_doc(doc)?.search_trash;
        let mut times = desktop
            .auto_trash_times
            .iter()
            .map(|time| validate_hhmm(time))
            .collect::<Result<Vec<_>, _>>()?;
        times.sort_unstable();
        times.dedup();
        let start = validate_interval_start(
            &times,
            desktop.auto_trash_interval_hours,
            desktop.auto_trash_interval_start.as_deref(),
        )?;
        Ok(Self {
            enabled: desktop.auto_trash_enabled,
            times,
            hours: desktop.auto_trash_interval_hours,
            start,
            rules,
        })
    }

    fn matches(&self, current: &Self) -> bool {
        self.enabled == current.enabled
            && self.times == current.times
            && self.hours == current.hours
            && self.start == current.start
            && JobRunner::same_cleanup_scope(&self.rules, &current.rules)
    }

    pub(crate) fn verify(&self, doc: &ConfigDocument) -> Result<(), BackendError> {
        let current = Self::from_doc(doc).map_err(|e| BackendError::bad_request(e.to_string()))?;
        if !current.enabled || !self.matches(&current) {
            // Not a transient lane-lock conflict: never requeue on these changed settings.
            return Err(BackendError::bad_request(CLEANUP_CLOCK_CHANGED));
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
pub(crate) struct SchedulerTracker {
    sync: ScheduleTrack,
    trash: ScheduleTrack,
    cleanup_snapshot: Option<CleanupScheduleSnapshot>,
}

impl SchedulerTracker {
    fn bind_cleanup_snapshot(&mut self, snapshot: &CleanupScheduleSnapshot) {
        if self
            .cleanup_snapshot
            .as_ref()
            .is_some_and(|old| !old.matches(snapshot))
        {
            self.trash.pending = false;
        }
        self.cleanup_snapshot = Some(snapshot.clone());
    }

    /// Synchronize interval anchors with updated schedule settings without firing jobs.
    pub(crate) fn sync_anchors(&mut self, desktop: &DesktopSettings, now: DateTime) {
        self.sync.sync_anchor(
            desktop.auto_sync_enabled,
            if desktop.auto_sync_interval_start.is_some() {
                0
            } else {
                desktop.auto_sync_interval_hours
            },
            now,
        );
        self.trash.sync_anchor(
            desktop.auto_trash_enabled,
            if desktop.auto_trash_interval_start.is_some() {
                0
            } else {
                desktop.auto_trash_interval_hours
            },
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
    #[cfg(test)]
    pub(crate) fn poll(
        &mut self,
        desktop: &DesktopSettings,
        has_trash_targets: bool,
        now: DateTime,
        slots: ActiveSlots,
    ) -> DueActions {
        self.poll_at(desktop, has_trash_targets, now, Timestamp::now(), slots)
    }

    #[cfg(test)]
    pub(crate) fn poll_at(
        &mut self,
        desktop: &DesktopSettings,
        has_trash_targets: bool,
        now: DateTime,
        stamp: Timestamp,
        slots: ActiveSlots,
    ) -> DueActions {
        self.poll_with_claims(
            desktop,
            has_trash_targets,
            now,
            stamp,
            slots,
            |_, _, _, _| true,
        )
    }

    fn poll_with_claims(
        &mut self,
        desktop: &DesktopSettings,
        has_trash_targets: bool,
        now: DateTime,
        stamp: Timestamp,
        slots: ActiveSlots,
        mut claim: impl FnMut(claims::ClaimKind, &str, u32, Timestamp) -> bool,
    ) -> DueActions {
        self.sync.configure(
            desktop.auto_sync_enabled,
            &desktop.auto_sync_times,
            desktop.auto_sync_interval_hours,
            desktop.auto_sync_interval_start.as_deref(),
        );
        self.trash.configure(
            desktop.auto_trash_enabled,
            &desktop.auto_trash_times,
            desktop.auto_trash_interval_hours,
            desktop.auto_trash_interval_start.as_deref(),
        );
        if let Some(start) = desktop
            .auto_sync_interval_start
            .as_deref()
            .filter(|_| desktop.auto_sync_enabled)
        {
            self.sync.evaluate_anchored(
                true,
                start,
                desktop.auto_sync_interval_hours,
                stamp,
                slots.sync.is_running_same(),
                |slot| {
                    claim(
                        claims::ClaimKind::Sync,
                        start,
                        desktop.auto_sync_interval_hours,
                        slot,
                    )
                },
            );
        } else {
            self.sync.evaluate(
                desktop.auto_sync_enabled,
                true,
                &desktop.auto_sync_times,
                desktop.auto_sync_interval_hours,
                now,
                slots.sync.is_running_same(),
            );
        }
        if let Some(start) = desktop
            .auto_trash_interval_start
            .as_deref()
            .filter(|_| desktop.auto_trash_enabled)
        {
            self.trash.evaluate_anchored(
                has_trash_targets,
                start,
                desktop.auto_trash_interval_hours,
                stamp,
                slots.trash.is_running_same(),
                |slot| {
                    claim(
                        claims::ClaimKind::Cleanup,
                        start,
                        desktop.auto_trash_interval_hours,
                        slot,
                    )
                },
            );
        } else {
            self.trash.evaluate(
                desktop.auto_trash_enabled,
                has_trash_targets,
                &desktop.auto_trash_times,
                desktop.auto_trash_interval_hours,
                now,
                slots.trash.is_running_same(),
            );
        }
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
        let claim_path = config.schedule_claims_path();
        loop {
            if self.stop.wait_timeout(SCHEDULER_POLL_INTERVAL) {
                break;
            }
            let (doc, config_error) = config.load_cached();
            if config_error.is_some() {
                w2g_core::lock_mutex(&self.tracker).trash.pending = false;
                continue;
            }
            let Ok(cleanup) = CleanupScheduleSnapshot::from_doc(&doc) else {
                w2g_core::lock_mutex(&self.tracker).trash.pending = false;
                continue;
            };
            let has_trash_targets = allow_maintenance && config.has_trash_targets(&doc);
            let stamp = Timestamp::now();
            let now = scheduler_local_time(stamp);
            let slots = jobs.scheduler_slots();
            let mut desktop = doc.desktop;
            desktop.auto_trash_times.clone_from(&cleanup.times);
            desktop.auto_trash_interval_start.clone_from(&cleanup.start);
            let due = {
                let mut tracker = w2g_core::lock_mutex(&self.tracker);
                tracker.bind_cleanup_snapshot(&cleanup);
                tracker.poll_with_claims(
                    &desktop,
                    has_trash_targets,
                    now,
                    stamp,
                    slots,
                    |kind, start, hours, slot| match claims::claim(&claim_path, kind, start, hours, slot) {
                        Ok(claimed) => claimed,
                        Err(error) => {
                            log_warn(
                                "desktop.scheduler",
                                Some("scheduler_claim_failed"),
                                &[],
                                &format!("Scheduled {kind:?} occurrence skipped: could not persist claim: {error}"),
                            );
                            false
                        }
                    },
                )
            };

            self.dispatch_due(
                due,
                slots,
                allow_maintenance,
                &mut last_repair_check,
                |job| match job {
                    ScheduledJob::Sync => jobs
                        .start_sync_from(&SyncStartReq::default(), None, PlanOrigin::Schedule)
                        .map(drop),
                    ScheduledJob::SearchAndTrash => {
                        jobs.start_auto_trash(cleanup.clone()).map(drop)
                    }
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
                &format!("Scheduled Cleanup could not start: {}", err.message),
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
