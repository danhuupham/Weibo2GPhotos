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
        auto_sync_interval_start: None,
        auto_trash_enabled: trash_on,
        auto_trash_times: trash_times.iter().map(|s| (*s).to_owned()).collect(),
        auto_trash_interval_hours: trash_hours,
        auto_trash_interval_start: None,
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
                    "scheduler::tests::scheduler_observes_system_zone_change_before_next_wall_clock_slot",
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
    cleanup: None,
    skipped_cleanup: None,
};
const SYNC_DUE: DueActions = DueActions {
    sync: true,
    cleanup: None,
    skipped_cleanup: None,
};
fn trash_due() -> DueActions {
    DueActions {
        cleanup: Some(SearchTrashConfig::default()),
        ..NONE_DUE
    }
}
fn both_due() -> DueActions {
    DueActions {
        sync: true,
        ..trash_due()
    }
}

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
    assert_eq!(due, both_due());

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
        dispatch(due.clone(), IDLE, false, None),
        (vec![ScheduledJob::Sync], true)
    );
    // A recent repair check lets us test scheduled trash without contending for its lane.
    assert_eq!(
        dispatch(due, IDLE, true, Some(Instant::now())),
        (
            vec![
                ScheduledJob::Sync,
                ScheduledJob::SearchAndTrash(SearchTrashConfig::default())
            ],
            true
        )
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
    assert_eq!(due, both_due());
    let mut checks = Some(Instant::now());
    let mut attempts = Vec::new();
    scheduler.dispatch_due(due, IDLE, true, &mut checks, |job| {
        let conflict = matches!(job, ScheduledJob::SearchAndTrash(_));
        attempts.push(job);
        if conflict {
            Err(BackendError::conflict("Sync owns the DB"))
        } else {
            Ok(())
        }
    });
    assert_eq!(
        attempts,
        [
            ScheduledJob::Sync,
            ScheduledJob::SearchAndTrash(SearchTrashConfig::default())
        ]
    );
    assert_eq!(poll(5, SYNC_RUNNING), NONE_DUE);
    assert_eq!(poll(10, SYNC_BLOCKED), NONE_DUE);
    let due = poll(15, IDLE);
    assert_eq!(due, trash_due());
    let mut started = Vec::new();
    scheduler.dispatch_due(due, IDLE, true, &mut checks, |job| {
        started.push(job);
        Ok(())
    });
    assert_eq!(
        started,
        [ScheduledJob::SearchAndTrash(SearchTrashConfig::default())]
    );
    assert_eq!(poll(20, IDLE), NONE_DUE);
}

fn scheduled_search() -> SearchTrashConfig {
    use w2g_core::config_profiles::KeywordScope;
    SearchTrashConfig {
        include_albums: Some(vec!["Fixture".into()]),
        keywords: [
            ("first".into(), KeywordScope::All),
            ("second".into(), KeywordScope::All),
        ]
        .into(),
        ..Default::default()
    }
}

fn poll_cleanup(
    tracker: &mut SchedulerTracker,
    desktop: &DesktopSettings,
    scope: &SearchTrashConfig,
    now: DateTime,
    slots: ActiveSlots,
) -> DueActions {
    tracker.poll_with_claims(
        desktop,
        scope.has_scheduled_targets(),
        scope,
        now,
        jiff::tz::offset(0).to_timestamp(now).unwrap(),
        slots,
        |_, _, _, _| true,
    )
}

#[test]
fn pending_cleanup_scope_change_skips_once_and_preserves_the_next_daily_time() {
    let cfg = settings(false, &[], 0, true, &["09:00", "11:00"], 0);
    let original = scheduled_search();
    let mut both = original.clone();
    both.scheduled_cleanup = ScheduledCleanup::Both;
    both.scheduled_archive_allow_all_albums = true;
    let mut narrowed = original.clone();
    narrowed.include_albums = Some(Vec::new());
    let mut reordered = original.clone();
    reordered.keywords.swap_indices(0, 1);
    assert_eq!(reordered, original); // IndexMap equality alone misses this change.
    let mut filtered = original.clone();
    filtered.exclude_albums.push("Other".into());
    for changed in [both, narrowed, reordered, filtered] {
        let mut tracker = SchedulerTracker::default();
        let at = |minute, second| dt(2027, 1, 1, 9, minute, second);
        assert_eq!(
            poll_cleanup(&mut tracker, &cfg, &original, at(0, 0), SYNC_RUNNING),
            NONE_DUE
        );
        let skip = poll_cleanup(&mut tracker, &cfg, &changed, at(0, 15), GPHOTOS_BUSY);
        assert_eq!(
            skip,
            DueActions {
                skipped_cleanup: Some(ScheduledCleanup::SearchAndTrash),
                ..NONE_DUE
            }
        );
        assert_eq!(
            next_cleanup_at(&cfg, tracker.anchors().1, at(0, 15), Timestamp::UNIX_EPOCH),
            "2027-01-01 11:00"
        );
        // Neither restoring the old rules nor freeing the lane can replay a consumed minute.
        assert_eq!(
            poll_cleanup(&mut tracker, &cfg, &original, at(0, 30), IDLE),
            NONE_DUE
        );
        assert_eq!(
            poll_cleanup(&mut tracker, &cfg, &original, at(5, 0), IDLE),
            NONE_DUE
        );
        assert_eq!(
            poll_cleanup(
                &mut tracker,
                &cfg,
                &original,
                dt(2027, 1, 1, 11, 0, 0),
                IDLE
            )
            .cleanup
            .as_ref(),
            Some(&original)
        );
    }
}

#[test]
fn changed_scope_does_not_replay_a_claim_or_reset_an_interval() {
    let original = scheduled_search();
    let mut changed = original.clone();
    changed.keywords.swap_indices(0, 1);
    for start in [Some("2027-01-01T03:00:00Z".to_owned()), None] {
        let mut cfg = settings(false, &[], 0, true, &[], 6);
        cfg.auto_trash_interval_start = start;
        let mut tracker = SchedulerTracker::default();
        tracker.sync_anchors(&cfg, dt(2027, 1, 1, 3, 0, 0));
        let mut poll = |scope, hour, sec, slots| {
            poll_cleanup(
                &mut tracker,
                &cfg,
                scope,
                dt(2027, 1, 1, hour, 0, sec),
                slots,
            )
        };
        assert_eq!(poll(&original, 9, 0, SYNC_RUNNING), NONE_DUE);
        assert_eq!(
            poll(&changed, 9, 15, IDLE).skipped_cleanup,
            Some(ScheduledCleanup::SearchAndTrash)
        );
        assert_eq!(poll(&changed, 9, 30, IDLE), NONE_DUE);
        assert_eq!(poll(&changed, 10, 0, IDLE), NONE_DUE);
        let due = poll(&changed, 15, 0, IDLE).cleanup.unwrap();
        assert!(JobRunner::same_cleanup_scope(&changed, &due));
    }
}

#[test]
fn cleanup_conflict_retains_the_original_scope_until_a_later_poll() {
    let scheduler = ScheduleLoop::new();
    let mut cfg = settings(false, &[], 0, true, &["09:00"], 0);
    let original = scheduled_search();
    let poll = |cfg: &DesktopSettings, scope: &SearchTrashConfig, second, slots| {
        poll_cleanup(
            &mut w2g_core::lock_mutex(&scheduler.tracker),
            cfg,
            scope,
            dt(2027, 1, 1, 9, 0, second),
            slots,
        )
    };
    assert_eq!(poll(&cfg, &original, 0, SYNC_RUNNING), NONE_DUE);
    cfg.close_to_tray = !cfg.close_to_tray;
    cfg.auto_sync_enabled = true;
    cfg.auto_sync_times.push("10:00".into());
    let due = poll(&cfg, &original, 15, IDLE);
    assert_eq!(due.cleanup.as_ref(), Some(&original));
    scheduler.dispatch_due(due, IDLE, true, &mut Some(Instant::now()), |job| {
        assert_eq!(job, ScheduledJob::SearchAndTrash(original.clone()));
        Err(BackendError::conflict("held run lock"))
    });
    let mut changed = original.clone();
    changed.keywords.swap_indices(0, 1);
    let skipped = poll(&cfg, &changed, 30, IDLE);
    assert_eq!(
        skipped.skipped_cleanup,
        Some(ScheduledCleanup::SearchAndTrash)
    );
    assert!(skipped.cleanup.is_none());
    assert_eq!(poll(&cfg, &changed, 45, IDLE), NONE_DUE);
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
        trash_due()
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
        trash_due()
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
        trash_due()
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
        trash_due()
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
        both_due()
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
fn test_pending_occurrence_is_satisfied_by_running_same_kind() {
    let mut tracker = SchedulerTracker::default();
    let cfg = settings(true, &["16:35"], 0, true, &["20:00"], 0);

    for (hour, minute, blocked, running, due) in [
        (16, 35, SYNC_BLOCKED, SYNC_RUNNING, SYNC_DUE),
        (20, 0, GPHOTOS_BUSY, TRASH_RUNNING, trash_due()),
    ] {
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, hour, minute, 0), blocked),
            NONE_DUE
        );
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, hour, minute + 1, 0), running),
            NONE_DUE
        );
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 1, hour, minute + 2, 0), IDLE),
            NONE_DUE
        );
        assert_eq!(
            tracker.poll(&cfg, true, dt(2026, 5, 2, hour, minute, 0), IDLE),
            due
        );
        tracker = SchedulerTracker::default();
    }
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
        trash_due()
    );
    assert_eq!(
        tracker.poll(&cfg, true, dt(2026, 5, 1, 20, 0, 45), IDLE),
        NONE_DUE
    );
    assert_eq!(
        tracker.poll(&cfg, true, dt(2026, 5, 2, 20, 0, 10), IDLE),
        trash_due()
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
        trash_due()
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

#[test]
fn anchored_interval_keeps_elapsed_slots_across_restart_and_missed_minutes() {
    let mut cfg = settings(true, &[], 25, false, &[], 0);
    cfg.auto_sync_interval_start = Some("2027-01-01T03:00:00Z".into());
    let mut tracker = SchedulerTracker::default();
    let mut poll = |stamp: &str, slots| {
        let stamp = stamp.parse::<Timestamp>().unwrap();
        tracker.poll_at(&cfg, false, scheduler_local_time(stamp), stamp, slots)
    };
    assert_eq!(poll("2027-01-01T02:59:59Z", IDLE), NONE_DUE);
    assert_eq!(poll("2027-01-01T03:00:15Z", IDLE), SYNC_DUE);
    assert_eq!(poll("2027-01-01T03:00:30Z", IDLE), NONE_DUE);
    assert_eq!(poll("2027-01-02T04:01:00Z", IDLE), NONE_DUE);
    assert_eq!(poll("2027-01-03T05:00:00Z", SYNC_RUNNING), NONE_DUE);
    assert_eq!(poll("2027-01-03T05:00:20Z", IDLE), NONE_DUE);
    let stamp = "2027-01-04T06:00:00Z".parse::<Timestamp>().unwrap();
    assert_eq!(
        SchedulerTracker::default().poll_at(&cfg, false, scheduler_local_time(stamp), stamp, IDLE),
        SYNC_DUE
    );
}

#[test]
fn anchored_interval_preserves_due_slot_when_other_job_blocks() {
    let mut cfg = settings(true, &[], 6, false, &[], 0);
    cfg.auto_sync_interval_start = Some("2027-01-01T03:00:00Z".into());
    let mut tracker = SchedulerTracker::default();
    let mut poll = |raw: &str, slots| {
        let stamp = raw.parse::<Timestamp>().unwrap();
        tracker.poll_at(&cfg, false, scheduler_local_time(stamp), stamp, slots)
    };
    assert_eq!(poll("2027-01-01T09:00:15Z", SYNC_BLOCKED), NONE_DUE);
    assert_eq!(poll("2027-01-01T09:06:00Z", IDLE), SYNC_DUE);
    assert_eq!(poll("2027-01-01T09:06:15Z", IDLE), NONE_DUE);
    assert_eq!(poll("2027-01-01T15:00:15Z", IDLE), SYNC_DUE);
}

#[test]
fn anchored_cleanup_discards_blocked_slot_after_schedule_edit_or_same_kind_work() {
    let mut cfg = settings(false, &[], 0, true, &[], 6);
    cfg.auto_trash_interval_start = Some("2027-01-01T03:00:00Z".into());
    let mut tracker = SchedulerTracker::default();
    let poll = |tracker: &mut SchedulerTracker, cfg: &DesktopSettings, raw: &str, slots| {
        let stamp = raw.parse::<Timestamp>().unwrap();
        tracker.poll_at(cfg, true, scheduler_local_time(stamp), stamp, slots)
    };
    assert_eq!(
        poll(&mut tracker, &cfg, "2027-01-01T09:00:15Z", SYNC_RUNNING),
        NONE_DUE
    );
    cfg.auto_trash_interval_hours = 7;
    assert_eq!(
        poll(&mut tracker, &cfg, "2027-01-01T09:05:00Z", IDLE),
        NONE_DUE
    );
    assert_eq!(
        poll(&mut tracker, &cfg, "2027-01-01T10:00:15Z", SYNC_RUNNING),
        NONE_DUE
    );
    assert_eq!(
        poll(&mut tracker, &cfg, "2027-01-01T10:01:00Z", TRASH_RUNNING),
        NONE_DUE
    );
    assert_eq!(
        poll(&mut tracker, &cfg, "2027-01-01T10:05:00Z", IDLE),
        NONE_DUE
    );
    assert_eq!(
        poll(&mut tracker, &cfg, "2027-01-01T17:00:00Z", IDLE),
        trash_due()
    );
}

#[test]
fn upcoming_anchored_slots_show_future_not_current_due_minute() {
    let mut cfg = settings(true, &[], 6, false, &[], 0);
    let start = "2027-01-01T03:00:00Z";
    cfg.auto_sync_interval_start = Some(start.into());
    let stamp = "2027-01-01T09:00:15Z".parse::<Timestamp>().unwrap();
    let now = scheduler_local_time(stamp);
    let expected: Vec<_> = [
        "2027-01-01T15:00:00Z",
        "2027-01-01T21:00:00Z",
        "2027-01-02T03:00:00Z",
    ]
    .into_iter()
    .map(|raw| {
        raw.parse::<Timestamp>()
            .unwrap()
            .to_zoned_datetime(local_time_zone())
            .strftime("%Y-%m-%d %H:%M %:z")
            .to_string()
    })
    .collect();
    assert_eq!(
        upcoming_runs(&[], 6, Some(start), None, now, stamp),
        expected
    );
    assert_eq!(
        SchedulerTracker::default().poll_at(&cfg, false, now, stamp, IDLE),
        SYNC_DUE
    );
}

#[test]
fn anchored_claim_survives_restart_toggle_edit_and_clock_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.sqlite3.schedule-claims.json");
    let mut cfg = settings(true, &[], 6, false, &[], 0);
    cfg.auto_sync_interval_start = Some("2027-01-01T03:00:00Z".into());
    let poll = |tracker: &mut SchedulerTracker, cfg: &DesktopSettings, raw: &str, slots| {
        let stamp = raw.parse::<Timestamp>().unwrap();
        tracker.poll_with_claims(
            cfg,
            true,
            &SearchTrashConfig::default(),
            scheduler_local_time(stamp),
            stamp,
            slots,
            |kind, start, hours, slot| claims::claim(&path, kind, start, hours, slot).unwrap(),
        )
    };

    let mut tracker = SchedulerTracker::default();
    assert_eq!(
        poll(&mut tracker, &cfg, "2027-01-01T09:00:05Z", IDLE),
        SYNC_DUE
    );
    let written = std::fs::read(&path).unwrap();
    // Simulate an entirely new scheduler within the already consumed minute.
    tracker = SchedulerTracker::default();
    assert_eq!(
        poll(&mut tracker, &cfg, "2027-01-01T09:00:15Z", IDLE),
        NONE_DUE
    );
    cfg.auto_sync_enabled = false;
    assert_eq!(
        poll(&mut tracker, &cfg, "2027-01-01T09:00:20Z", IDLE),
        NONE_DUE
    );
    cfg.auto_sync_enabled = true;
    assert_eq!(
        poll(&mut tracker, &cfg, "2027-01-01T09:00:30Z", IDLE),
        NONE_DUE
    );
    // An edited rule with equivalent occurrence time (different anchor and hours)
    // cannot lower the watermark; a clock rollback cannot replay an earlier slot.
    cfg.auto_sync_interval_start = Some("2027-01-01T06:00:00Z".into());
    cfg.auto_sync_interval_hours = 3;
    assert_eq!(
        poll(&mut tracker, &cfg, "2027-01-01T09:00:40Z", IDLE),
        NONE_DUE
    );
    assert_eq!(
        poll(&mut tracker, &cfg, "2027-01-01T06:00:30Z", IDLE),
        NONE_DUE
    );
    assert_eq!(std::fs::read(&path).unwrap(), written);
    assert_eq!(
        poll(&mut tracker, &cfg, "2027-01-01T12:00:15Z", IDLE),
        SYNC_DUE
    );
}

#[test]
fn anchored_claim_skipped_same_job_and_failures_are_not_dispatched() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.sqlite3.schedule-claims.json");
    let mut cfg = settings(true, &[], 6, true, &[], 6);
    cfg.auto_sync_interval_start = Some("2027-01-01T03:00:00Z".into());
    cfg.auto_trash_interval_start = cfg.auto_sync_interval_start.clone();
    let poll = |tracker: &mut SchedulerTracker, raw: &str, slots| {
        let stamp = raw.parse::<Timestamp>().unwrap();
        tracker.poll_with_claims(
            &cfg,
            true,
            &SearchTrashConfig::default(),
            scheduler_local_time(stamp),
            stamp,
            slots,
            |kind, start, hours, slot| {
                claims::claim(&path, kind, start, hours, slot).unwrap_or(false)
            },
        )
    };
    let mut tracker = SchedulerTracker::default();
    assert_eq!(
        poll(&mut tracker, "2027-01-01T09:00:05Z", SYNC_RUNNING),
        NONE_DUE
    );
    // Cleanup may have been pending behind Sync, but Sync may not replay.
    assert_eq!(
        poll(
            &mut SchedulerTracker::default(),
            "2027-01-01T09:00:15Z",
            IDLE
        ),
        NONE_DUE
    );

    // An existing ledger that cannot be parsed never grants a new occurrence.
    std::fs::write(&path, b"invalid ledger").unwrap();
    assert_eq!(poll(&mut tracker, "2027-01-01T15:00:00Z", IDLE), NONE_DUE);
    assert_eq!(std::fs::read(&path).unwrap(), b"invalid ledger");
    assert_eq!(poll(&mut tracker, "2027-01-01T15:00:15Z", IDLE), NONE_DUE);
}

#[test]
fn anchored_claims_are_exclusive_and_fail_closed_on_lock_conflict() {
    use std::sync::Barrier;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.sqlite3.schedule-claims.json");
    let stamp = "2027-01-01T09:00:00Z".parse::<Timestamp>().unwrap();
    let start = "2027-01-01T03:00:00Z";
    let barrier = Barrier::new(2);
    let results = std::thread::scope(|scope| {
        let run = || {
            barrier.wait();
            claims::claim(&path, claims::ClaimKind::Sync, start, 6, stamp)
        };
        let first = scope.spawn(run);
        let second = scope.spawn(run);
        [first.join().unwrap(), second.join().unwrap()]
    });
    assert_eq!(results.iter().filter(|r| matches!(r, Ok(true))).count(), 1);
    assert!(!claims::claim(&path, claims::ClaimKind::Sync, start, 6, stamp).unwrap());
    // Kinds are independent, even when their nominal time is the same.
    assert!(claims::claim(&path, claims::ClaimKind::Cleanup, start, 6, stamp).unwrap());
    let before = std::fs::read(&path).unwrap();
    let mut lock = w2g_platform::lock::ProcessLock::for_resource(
        path.with_extension("json.lock"),
        "schedule claims",
    );
    lock.acquire().unwrap();
    let later = "2027-01-01T15:00:00Z".parse::<Timestamp>().unwrap();
    assert!(claims::claim(&path, claims::ClaimKind::Cleanup, start, 6, later).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn cleanup_without_permission_cannot_consume_another_schedulers_claim() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.sqlite3.schedule-claims.json");
    let mut cfg = settings(false, &[], 0, true, &[], 6);
    cfg.auto_trash_interval_start = Some("2027-01-01T03:00:00Z".into());
    let stamp = "2027-01-01T09:00:00Z".parse::<Timestamp>().unwrap();
    let poll = |tracker: &mut SchedulerTracker, allowed| {
        tracker.poll_with_claims(
            &cfg,
            allowed,
            &SearchTrashConfig::default(),
            scheduler_local_time(stamp),
            stamp,
            IDLE,
            |kind, start, hours, slot| claims::claim(&path, kind, start, hours, slot).unwrap(),
        )
    };
    let mut unprivileged = SchedulerTracker::default();
    assert_eq!(poll(&mut unprivileged, false), NONE_DUE);
    assert!(!path.exists());
    // The unprivileged tracker remembers that it skipped, but cannot keep an
    // independently authorized scheduler from this minute's cleanup.
    assert_eq!(poll(&mut unprivileged, true), NONE_DUE);
    assert_eq!(poll(&mut SchedulerTracker::default(), true), trash_due());
}
