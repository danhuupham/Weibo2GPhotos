//! Built-in wall-clock and repeating-interval scheduler for Desktop Studio automatic sync and search-and-trash runs.

use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::desktop::types::{BackendError, BackendErrorKind, SyncStartReq};
use jiff::{
    SignedDuration, Timestamp,
    civil::{DateTime, Time},
};
use w2g_core::datetime::local_time_zone;
use w2g_core::logging::log_warn;
use w2g_core::shutdown::StopEvent;
use w2g_sync::run_plan::PlanOrigin;

use crate::desktop::config_service::ConfigService;
use crate::desktop::jobs::JobRunner;
use crate::platform::desktop_config::{DesktopSettings, MAX_INTERVAL_HOURS, validate_hhmm};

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
mod tests {
    use jiff::civil::Date;

    use super::*;

    fn dt(y: i16, m: i8, d: i8, hh: i8, mm: i8, ss: i8) -> DateTime {
        Date::new(y, m, d).unwrap().at(hh, mm, ss, 0)
    }

    fn settings(
        sync_on: bool,
        sync_times: &[&str],
        sync_hours: u32,
        trash_on: bool,
        trash_times: &[&str],
        trash_hours: u32,
    ) -> DesktopSettings {
        DesktopSettings {
            close_to_tray: true,
            auto_sync_enabled: sync_on,
            auto_sync_times: sync_times.iter().map(|s| (*s).to_owned()).collect(),
            auto_sync_interval_hours: sync_hours,
            auto_trash_enabled: trash_on,
            auto_trash_times: trash_times.iter().map(|s| (*s).to_owned()).collect(),
            auto_trash_interval_hours: trash_hours,
            ..DesktopSettings::default()
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn scheduler_observes_system_zone_change_before_next_wall_clock_slot() {
        const CHILD: &str = "W2G_TEST_SCHEDULER_ZONE_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let zone_dir = tempfile::tempdir().unwrap();
            let zone_file = zone_dir.path().join("zone.tzif");
            std::fs::copy("/usr/share/zoneinfo/UTC", &zone_file).unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "desktop::scheduler::tests::scheduler_observes_system_zone_change_before_next_wall_clock_slot",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("TZ", &zone_file)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
            return;
        }
        let instant: Timestamp = "2024-01-01T12:00:00Z".parse().unwrap();
        let desktop = settings(true, &["07:00"], 0, false, &[], 0);
        let mut tracker = SchedulerTracker::default();
        let before = scheduler_local_time(instant);
        assert_eq!(before, dt(2024, 1, 1, 12, 0, 0));
        assert!(!tracker.poll(&desktop, false, before, IDLE).sync);
        let zone_file = std::env::var_os("TZ").unwrap();
        std::fs::copy("/usr/share/zoneinfo/America/New_York", zone_file).unwrap();
        let after = scheduler_local_time(instant);
        assert_eq!(after, dt(2024, 1, 1, 7, 0, 0));
        assert!(tracker.poll(&desktop, false, after, IDLE).sync);
    }

    const IDLE: ActiveSlots = ActiveSlots {
        sync: LaneOccupancy::Idle,
        trash: LaneOccupancy::Idle,
    };
    const SYNC_RUNNING: ActiveSlots = ActiveSlots {
        sync: LaneOccupancy::RunningSame,
        trash: LaneOccupancy::Idle,
    };
    const TRASH_RUNNING: ActiveSlots = ActiveSlots {
        sync: LaneOccupancy::Idle,
        trash: LaneOccupancy::RunningSame,
    };
    const GPHOTOS_BUSY: ActiveSlots = ActiveSlots {
        sync: LaneOccupancy::Idle,
        trash: LaneOccupancy::BlockedOther,
    };
    const SYNC_BLOCKED: ActiveSlots = ActiveSlots {
        sync: LaneOccupancy::BlockedOther,
        trash: LaneOccupancy::Idle,
    };
    const NONE_DUE: DueActions = DueActions {
        sync: false,
        search_and_trash: false,
    };
    const SYNC_DUE: DueActions = DueActions {
        sync: true,
        search_and_trash: false,
    };
    const TRASH_DUE: DueActions = DueActions {
        sync: false,
        search_and_trash: true,
    };
    const BOTH_DUE: DueActions = DueActions {
        sync: true,
        search_and_trash: true,
    };

    #[test]
    fn civil_slots_keep_nominal_gap_and_repeated_fold_labels() {
        let gap = vec!["02:30".to_owned()];
        let before = dt(2024, 3, 10, 1, 59, 59);
        let after = dt(2024, 3, 10, 3, 0, 0);
        assert_eq!(
            next_scheduled_run(&gap, before),
            Some(dt(2024, 3, 10, 2, 30, 0))
        );
        assert_eq!(due_schedule_slot(&gap, before, None), None);
        assert_eq!(due_schedule_slot(&gap, after, None), None);
        assert_eq!(
            next_scheduled_run(&gap, after),
            Some(dt(2024, 3, 11, 2, 30, 0))
        );

        // These two actual instants are the two local 01:30 occurrences in a
        // DST fold. The scheduler deliberately consumes civil wall time.
        let first = "2024-11-03T01:30:00-04:00"
            .parse::<Timestamp>()
            .unwrap()
            .to_zoned_datetime(jiff::tz::offset(-4).to_time_zone());
        let second = "2024-11-03T01:30:00-05:00"
            .parse::<Timestamp>()
            .unwrap()
            .to_zoned_datetime(jiff::tz::offset(-5).to_time_zone());
        assert_eq!(
            second
                .timestamp()
                .duration_since(first.timestamp())
                .as_secs(),
            3600
        );
        let fold = vec!["01:30".to_owned()];
        let fired = due_schedule_slot(&fold, first.datetime(), None).unwrap();
        assert_eq!(fired, "2024-11-03 01:30");
        assert_eq!(
            due_schedule_slot(&fold, second.datetime(), Some(&fired)),
            None
        );
        assert_eq!(
            next_scheduled_run(&fold, second.datetime()),
            Some(dt(2024, 11, 4, 1, 30, 0))
        );
    }

    #[test]
    fn foreground_dispatch_requires_maintenance_opt_in() {
        let scheduler = ScheduleLoop::new();
        let cfg = settings(true, &["16:35"], 0, true, &["16:35"], 0);
        let due = SchedulerTracker::default().poll(&cfg, true, dt(2026, 5, 1, 16, 35, 0), IDLE);
        assert_eq!(due, BOTH_DUE);

        // The mock has a repair queued on each tick and records the jobs it starts.
        let dispatch = |due, slots, allow_maintenance, mut last_repair_check| {
            let mut jobs = Vec::new();
            let mut repair_queued = true;
            scheduler.dispatch_due(
                due,
                slots,
                allow_maintenance,
                &mut last_repair_check,
                |job| {
                    if job != ScheduledJob::Repair || std::mem::take(&mut repair_queued) {
                        jobs.push(job);
                    }
                    Ok(())
                },
            );
            (jobs, repair_queued)
        };

        assert_eq!(
            dispatch(due, IDLE, false, None),
            (vec![ScheduledJob::Sync], true)
        );
        // A recent repair check lets us test scheduled trash without contending for its lane.
        assert_eq!(
            dispatch(due, IDLE, true, Some(Instant::now())),
            (vec![ScheduledJob::Sync, ScheduledJob::SearchAndTrash], true)
        );
        assert_eq!(
            dispatch(NONE_DUE, IDLE, true, None),
            (vec![ScheduledJob::Repair], false)
        );
        assert_eq!(dispatch(NONE_DUE, GPHOTOS_BUSY, true, None), (vec![], true));
        assert_eq!(dispatch(NONE_DUE, SYNC_RUNNING, true, None), (vec![], true));
    }

    #[test]
    fn scheduled_cleanup_retries_when_sync_finishes() {
        let scheduler = ScheduleLoop::new();
        let cfg = settings(true, &["16:35"], 0, true, &["16:35"], 0);
        let poll = |sec, slots| {
            w2g_core::lock_mutex(&scheduler.tracker).poll(
                &cfg,
                true,
                dt(2026, 5, 1, 16, 35, sec),
                slots,
            )
        };
        let due = poll(0, IDLE);
        assert_eq!(due, BOTH_DUE);
        let mut checks = Some(Instant::now());
        let mut attempts = Vec::new();
        scheduler.dispatch_due(due, IDLE, true, &mut checks, |job| {
            attempts.push(job);
            match job {
                ScheduledJob::SearchAndTrash => Err(BackendError::conflict("Sync owns the DB")),
                _ => Ok(()),
            }
        });
        assert_eq!(attempts, [ScheduledJob::Sync, ScheduledJob::SearchAndTrash]);
        assert_eq!(poll(5, SYNC_RUNNING), NONE_DUE);
        assert_eq!(poll(10, SYNC_BLOCKED), NONE_DUE);
        let due = poll(15, IDLE);
        assert_eq!(due, TRASH_DUE);
        let mut started = Vec::new();
        scheduler.dispatch_due(due, IDLE, true, &mut checks, |job| {
            started.push(job);
            Ok(())
        });
        assert_eq!(started, [ScheduledJob::SearchAndTrash]);
        assert_eq!(poll(20, IDLE), NONE_DUE);
    }

    #[test]
    fn test_sync_only_enabled_fires_sync_and_never_trash() {
        let mut tracker = SchedulerTracker::default();
        let cfg = settings(true, &["16:35"], 0, false, &["16:35"], 0);
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 16, 35, 10), IDLE),
            SYNC_DUE
        );
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 16, 35, 30), IDLE),
            NONE_DUE
        );
    }

    #[test]
    fn requeued_sync_fires_again_on_next_tick() {
        let mut tracker = SchedulerTracker::default();
        let cfg = settings(true, &["16:35"], 0, false, &["16:35"], 0);
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 16, 35, 10), IDLE),
            SYNC_DUE
        );
        // Start lost a lock race: requeue fires again next tick, then settles.
        tracker.requeue_sync();
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 16, 35, 30), IDLE),
            SYNC_DUE
        );
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 16, 35, 50), IDLE),
            NONE_DUE
        );
    }

    #[test]
    fn test_trash_only_enabled_fires_independently() {
        let mut tracker = SchedulerTracker::default();
        let cfg = settings(false, &["16:35"], 0, true, &["20:00"], 0);
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 16, 35, 0), IDLE),
            NONE_DUE
        );
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 20, 0, 5), IDLE),
            TRASH_DUE
        );
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 20, 0, 25), IDLE),
            NONE_DUE
        );
    }

    #[test]
    fn test_trash_skipped_without_targets() {
        let mut tracker = SchedulerTracker::default();
        let cfg = settings(false, &[], 0, true, &["20:00"], 0);
        assert_eq!(
            tracker.poll(&cfg, false, dt(2026, 5, 1, 20, 0, 10), IDLE),
            NONE_DUE
        );
        // Enabling targets later in the same minute triggers once.
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 20, 0, 30), IDLE),
            TRASH_DUE
        );
    }

    #[test]
    fn test_distinct_times_fire_independently() {
        let mut tracker = SchedulerTracker::default();
        let cfg = settings(true, &["16:35"], 0, true, &["20:00"], 0);
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 16, 35, 0), IDLE),
            SYNC_DUE
        );
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 20, 0, 0), IDLE),
            TRASH_DUE
        );
    }

    #[test]
    fn test_scheduled_trash_waits_until_both_lanes_are_idle() {
        let mut tracker = SchedulerTracker::default();
        let cfg = settings(true, &["16:35"], 0, true, &["20:00"], 0);

        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 20, 0, 15), SYNC_RUNNING),
            NONE_DUE
        );
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 20, 1, 0), GPHOTOS_BUSY),
            NONE_DUE
        );
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 20, 1, 15), IDLE),
            TRASH_DUE
        );

        // A scheduled cleanup holds the database lock; a due Sync waits too.
        let scheduled_trash_running = ActiveSlots {
            sync: LaneOccupancy::BlockedOther,
            ..TRASH_RUNNING
        };
        assert_eq!(
            tracker.poll(
                &cfg,
                true,
                dt(2026, 5, 2, 16, 35, 10),
                scheduled_trash_running
            ),
            NONE_DUE
        );
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 2, 16, 36, 0), IDLE),
            SYNC_DUE
        );
        // Other maintenance that does not hold the DB lock keeps its separate lane.
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 3, 16, 35, 10), GPHOTOS_BUSY),
            SYNC_DUE
        );
    }

    #[test]
    fn test_same_minute_marks_both_jobs_due_once() {
        let mut tracker = SchedulerTracker::default();
        let cfg = settings(true, &["20:00"], 0, true, &["20:00"], 0);

        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 20, 0, 5), IDLE),
            BOTH_DUE
        );
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 20, 0, 20), IDLE),
            NONE_DUE
        );
    }

    #[test]
    fn test_due_slot_for_already_running_job_kind_does_not_queue_duplicate() {
        let mut tracker = SchedulerTracker::default();
        let cfg = settings(true, &["16:35"], 0, true, &["20:00"], 0);

        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 16, 35, 10), SYNC_RUNNING),
            NONE_DUE
        );
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 16, 36, 0), IDLE),
            NONE_DUE
        );

        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 20, 0, 10), TRASH_RUNNING),
            NONE_DUE
        );
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 20, 1, 0), IDLE),
            NONE_DUE
        );
    }

    #[test]
    fn test_disabling_schedule_clears_pending_trigger() {
        let mut tracker = SchedulerTracker::default();
        let enabled = settings(true, &["16:35"], 0, true, &["20:00"], 0);

        assert_eq!(
            tracker.poll(
                &enabled,
                true,
                dt(2026, 5, 1, 16, 35, 5),
                ActiveSlots {
                    sync: LaneOccupancy::BlockedOther,
                    trash: LaneOccupancy::BlockedOther,
                }
            ),
            NONE_DUE
        );
        assert_eq!(
            tracker.poll(
                &enabled,
                true,
                dt(2026, 5, 1, 20, 0, 5),
                ActiveSlots {
                    sync: LaneOccupancy::BlockedOther,
                    trash: LaneOccupancy::BlockedOther,
                }
            ),
            NONE_DUE
        );

        let disabled = settings(false, &["16:35"], 0, false, &["20:00"], 0);
        assert_eq!(
            tracker.poll(&disabled, true, dt(2026, 5, 1, 20, 1, 0), IDLE),
            NONE_DUE
        );
    }

    #[test]
    fn test_same_minute_deduplicates_and_next_day_fires_again() {
        let mut tracker = SchedulerTracker::default();
        let cfg = settings(true, &["16:35"], 0, true, &["20:00"], 0);

        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 16, 35, 10), IDLE),
            SYNC_DUE
        );
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 16, 35, 40), IDLE),
            NONE_DUE
        );
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 2, 16, 35, 10), IDLE),
            SYNC_DUE
        );

        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 20, 0, 10), IDLE),
            TRASH_DUE
        );
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 20, 0, 45), IDLE),
            NONE_DUE
        );
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 2, 20, 0, 10), IDLE),
            TRASH_DUE
        );
    }

    #[test]
    fn test_interval_only_sync_fires_and_resets_after_sleep_jump() {
        let mut tracker = SchedulerTracker::default();
        let cfg = settings(true, &[], 6, false, &[], 0);

        // Enabling sets anchor without firing immediately.
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 10, 0, 0), IDLE),
            NONE_DUE
        );
        assert_eq!(tracker.anchors().0, Some(dt(2026, 5, 1, 10, 0, 0)));

        // Just before +6h does not fire.
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 15, 59, 45), IDLE),
            NONE_DUE
        );

        // At +6h fires and resets anchor to 16:00.
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 16, 0, 0), IDLE),
            SYNC_DUE
        );
        assert_eq!(tracker.anchors().0, Some(dt(2026, 5, 1, 16, 0, 0)));

        // At +12h fires again.
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 22, 0, 5), IDLE),
            SYNC_DUE
        );
        assert_eq!(tracker.anchors().0, Some(dt(2026, 5, 1, 22, 0, 5)));

        // Sleep jump (+15h) fires once and resets anchor to wake time.
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 2, 13, 0, 0), IDLE),
            SYNC_DUE
        );
        assert_eq!(tracker.anchors().0, Some(dt(2026, 5, 2, 13, 0, 0)));
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 2, 13, 0, 15), IDLE),
            NONE_DUE
        );
    }

    #[test]
    fn test_interval_only_trash_fires_independently() {
        let mut tracker = SchedulerTracker::default();
        let cfg = settings(false, &[], 0, true, &[], 12);

        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 8, 0, 0), IDLE),
            NONE_DUE
        );
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 19, 59, 0), IDLE),
            NONE_DUE
        );
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 20, 0, 0), IDLE),
            TRASH_DUE
        );
        assert_eq!(tracker.anchors().1, Some(dt(2026, 5, 1, 20, 0, 0)));
    }

    #[test]
    fn test_changing_trash_preserves_sync_anchor_and_changing_sync_resets_it() {
        let mut tracker = SchedulerTracker::default();
        let cfg1 = settings(true, &[], 6, false, &[], 0);
        tracker.sync_anchors(&cfg1, dt(2026, 5, 1, 10, 0, 0));
        assert_eq!(tracker.anchors(), (Some(dt(2026, 5, 1, 10, 0, 0)), None));

        // Enabling trash preserves sync's anchor.
        let cfg2 = settings(true, &[], 6, true, &[], 12);
        tracker.sync_anchors(&cfg2, dt(2026, 5, 1, 13, 0, 0));
        assert_eq!(
            tracker.anchors(),
            (
                Some(dt(2026, 5, 1, 10, 0, 0)),
                Some(dt(2026, 5, 1, 13, 0, 0))
            )
        );

        // Changing sync interval_hours resets sync's anchor while preserving trash's anchor.
        let cfg3 = settings(true, &[], 4, true, &[], 12);
        tracker.sync_anchors(&cfg3, dt(2026, 5, 1, 14, 0, 0));
        assert_eq!(
            tracker.anchors(),
            (
                Some(dt(2026, 5, 1, 14, 0, 0)),
                Some(dt(2026, 5, 1, 13, 0, 0))
            )
        );
    }

    #[test]
    fn test_interval_due_while_busy_defers_for_locking_job_and_skips_same_job() {
        let mut tracker = SchedulerTracker::default();
        let cfg = settings(true, &[], 6, true, &[], 11);
        tracker.sync_anchors(&cfg, dt(2026, 5, 1, 10, 0, 0));

        // Sync interval due while Vacuum holds lock -> deferred until idle.
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 16, 0, 0), SYNC_BLOCKED),
            NONE_DUE
        );
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 16, 1, 0), IDLE),
            SYNC_DUE
        );

        // Trash interval due at +11h (21:00, before sync's next 22:00 slot) while SearchAndTrash runs
        // -> advances anchor without queueing a duplicate run.
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 21, 0, 0), TRASH_RUNNING),
            NONE_DUE
        );
        assert_eq!(tracker.anchors().1, Some(dt(2026, 5, 1, 21, 0, 0)));
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 21, 1, 0), IDLE),
            NONE_DUE
        );
    }

    #[test]
    fn test_combined_clock_times_and_interval_both_trigger() {
        let mut tracker = SchedulerTracker::default();
        let cfg = settings(true, &["09:00"], 6, false, &[], 0);
        tracker.sync_anchors(&cfg, dt(2026, 5, 1, 8, 0, 0));

        // Clock time 09:00 triggers first.
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 9, 0, 5), IDLE),
            SYNC_DUE
        );
        // Repeating 6h interval from 08:00 triggers at 14:00.
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 14, 0, 0), IDLE),
            SYNC_DUE
        );
    }

    #[test]
    fn test_overdue_trash_interval_without_targets_advances_anchor() {
        let mut tracker = SchedulerTracker::default();
        let cfg = settings(false, &[], 0, true, &[], 12);
        tracker.sync_anchors(&cfg, dt(2026, 5, 1, 8, 0, 0));

        // Overdue at 20:00 with no targets -> skips and advances anchor to 20:00.
        assert_eq!(
            tracker.poll(&cfg, false, dt(2026, 5, 1, 20, 0, 0), IDLE),
            NONE_DUE
        );
        assert_eq!(tracker.anchors().1, Some(dt(2026, 5, 1, 20, 0, 0)));

        // Adding targets shortly after does not fire immediately.
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 20, 5, 0), IDLE),
            NONE_DUE
        );
    }

    #[test]
    fn test_out_of_range_interval_hours_ignored_without_panic() {
        let mut tracker = SchedulerTracker::default();
        let cfg = settings(true, &[], u32::MAX, true, &[], MAX_INTERVAL_HOURS + 1);
        tracker.sync_anchors(&cfg, dt(2026, 5, 1, 10, 0, 0));
        assert_eq!(tracker.anchors(), (None, None));
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, 10, 0, 15), IDLE),
            NONE_DUE
        );
        assert_eq!(tracker.anchors(), (None, None));
    }
}
