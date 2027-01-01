use super::super::outcome::DesktopJobError;
use super::super::slots::{JobSlotTarget, MaintLane};
use super::*;

#[test]
fn active_snapshot_keeps_each_accepted_lane_and_its_real_lifecycle() {
    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let kinds = [
        JobKind::CheckDb,
        JobKind::SearchAndTrash,
        JobKind::ArchiveToTrash,
    ];
    let slots = [
        (MaintLane::CheckDb, kinds[0], JobPhase::CheckDb),
        (MaintLane::SearchDryRun, kinds[1], JobPhase::SearchAndTrash),
        (MaintLane::ArchiveTrash, kinds[2], JobPhase::ArchiveToTrash),
    ];
    let mut release = Vec::new();
    for (lane, kind, phase) in slots {
        let dry_run = lane == MaintLane::SearchDryRun;
        let slot = runner
            .reserve_slot(JobSlotTarget::Maint { lane, kind }, dry_run)
            .unwrap();
        let queued = runner.snapshot_for_app_state();
        assert!(!queued.holds_process_lock);
        let job = queued.active_jobs.last().unwrap();
        assert_eq!(job.progress.phase, JobPhase::Queued);
        assert_eq!(job.progress.message, "");
        assert_eq!(queued.maintenance_job.as_ref(), Some(job));
        assert_eq!(queued.active_job.as_ref(), Some(job));
        assert!(
            runner
                .reserve_slot(JobSlotTarget::Maint { lane, kind }, false)
                .is_err()
        );
        assert_eq!(
            runner.snapshot_for_app_state().active_jobs.len(),
            release.len() + 1
        );
        release.push(start_held_fixture(&runner, slot, kind, phase, || {
            Ok("fake job completed".to_owned().into())
        }));
    }

    let snapshot = runner.snapshot_for_app_state();
    assert!(!snapshot.holds_process_lock);
    let active = snapshot.active_jobs;
    assert!(active.iter().map(|job| job.kind).eq(kinds));
    assert!(
        active
            .iter()
            .map(|job| job.progress.phase)
            .eq(slots.map(|(_, _, phase)| phase))
    );
    runner.begin_shutdown();
    assert!(
        runner
            .snapshot_for_app_state()
            .active_jobs
            .iter()
            .all(|job| { job.stop_requested && job.progress.phase == JobPhase::Stopping })
    );
    for signal in release {
        signal.send(()).unwrap();
    }
    runner.drain_worker_blocking();
    let final_snapshot = runner.snapshot_for_app_state();
    assert_eq!(final_snapshot.active_jobs.as_slice(), &[]);
    let outcome = final_snapshot.last_outcome.unwrap();
    assert_eq!(outcome.outcome_kind(), JobOutcomeKind::Completed);
    assert!(slots.into_iter().any(|(_, kind, phase)| {
        outcome.kind == kind && outcome.details.unwrap().phase == Some(phase)
    }));
}

#[test]
fn offline_login_is_typed_without_publishing_raw_details() {
    use w2g_gphotos::rpc::client::GPhotosClient;

    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let failures = runner.subscribe_job_failures();
    // The real constructor rejects the absent credential before building a remote client.
    let error = GPhotosClient::new("", "", "", None).unwrap_err();
    runner.finish_job_slot(
        1,
        JobKind::SearchAndArchive,
        "fixture".into(),
        Err(MaintError::from(error).into()),
    );
    let blocked = runner.snapshot_for_app_state().last_outcome.unwrap();
    assert_eq!(blocked.outcome_kind(), JobOutcomeKind::LoginRequired);
    assert_eq!(blocked.details.unwrap().counts, JobOutcomeCounts::default());
    assert_eq!(
        failures.try_recv().unwrap().reason,
        "Google Photos login required; check auth status."
    );
}

#[test]
fn mixed_pass_errors_keep_both_facts_without_reporting_a_false_total() {
    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let cause = MaintError::Other("fixture".into())
        .incomplete_apply("Archive", 50)
        .incomplete_apply("Scheduled cleanup Search pass", 1);
    runner.finish_job_slot(
        1,
        JobKind::SearchAndTrash,
        "fixture".into(),
        Err(cause.into()),
    );
    let outcome = runner.snapshot_for_app_state().last_outcome.unwrap();
    assert_eq!(outcome.outcome_kind(), JobOutcomeKind::ApplyIncomplete);
    assert!(
        outcome
            .summary
            .contains("Search pass did not finish (1 changes confirmed locally)")
    );
    assert!(
        outcome
            .summary
            .contains("Archive did not finish (50 changes confirmed locally)")
    );
    assert_eq!(outcome.details.unwrap().counts.processed, None);
    assert!(outcome.is_failure());
}

#[test]
fn sync_history_preserves_scoped_preflight_failures_and_never_duplicates_audited_runs() {
    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let db = SyncDatabase::open(&runner.db_path).unwrap();
    for (preview, audited) in [(false, false), (true, false), (false, true)] {
        let activity = RunActivity::new();
        let slot = runner
            .reserve_slot_with_scope(
                JobSlotTarget::Sync {
                    batch_progress: BatchProgress::new(),
                    activity: activity.clone(),
                },
                preview,
                Some("Fixture".into()),
            )
            .unwrap();
        if audited {
            activity.set_run_id(Some(db.runs.start_sync_run(Some("sync")).unwrap()));
        }
        let release = start_held_fixture(&runner, slot, JobKind::Sync, JobPhase::Starting, || {
            Err(DesktopJobError::Message("fixture failure".into()))
        });
        release.send(()).unwrap();
        runner.drain_worker_blocking();
    }
    let rows = db.job_runs.recent(10).unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows[0].dry_run);
    assert!(!rows[1].dry_run);
    assert_eq!(rows[1].scope.as_deref(), Some("Fixture"));
    assert_eq!(rows[1].phase.as_deref(), Some("starting"));
    assert_eq!(rows[1].error.as_deref(), Some("fixture failure"));
    assert_eq!(rows[1].summary, "");
}

#[test]
fn incompatible_schema_stops_sync_and_history_writes() {
    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    w2g_db::demo::create_v20(&runner.db_path).unwrap();
    assert!(!runner.has_due_repairs());
    runner
        .start_job(crate::types::JobStartReq::CheckDb)
        .unwrap();
    runner.drain_worker_blocking();
    assert_eq!(w2g_db::read_user_version(&runner.db_path), Some(20));

    let request = SyncStartReq {
        album: Some("Aster Vale".into()),
        dry_run: true,
        wall_pages: Some(1),
        uids: None,
    };
    let err = runner.start_sync_checked(&request, Some(&[])).unwrap_err();
    assert!(err.message.contains("schema v20"), "{err:?}");
    assert_eq!(w2g_db::read_user_version(&runner.db_path), Some(20));
}

#[test]
fn finished_job_never_resurrects_a_missing_database() {
    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let slot = runner
        .reserve_slot(
            JobSlotTarget::Maint {
                lane: MaintLane::ExclusiveDb,
                kind: JobKind::Vacuum,
            },
            false,
        )
        .unwrap();
    runner.finish_job_slot(
        slot.id,
        JobKind::Vacuum,
        slot.started_at,
        Ok("done".to_owned().into()),
    );
    assert!(
        !runner.db_path.exists(),
        "history must not create a deleted database"
    );
    assert!(runner.snapshot_for_app_state().last_outcome.is_some());
}

#[test]
fn finished_job_stores_the_reserved_utc_instant_verbatim() {
    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    SyncDatabase::open(&runner.db_path)
        .expect("open the fixture database")
        .close();
    let slot = runner
        .reserve_slot(
            JobSlotTarget::Maint {
                lane: MaintLane::CheckDb,
                kind: JobKind::CheckDb,
            },
            false,
        )
        .expect("reserve the maintenance slot");
    let started_utc = {
        let state = runner.state.lock().expect("lock job state");
        state
            .maint_jobs
            .values()
            .next()
            .expect("the reserved job")
            .started_utc
            .clone()
    };
    // A sentinel no local->UTC conversion can produce, so the assertion
    // below fails if the verbatim path regresses (even on UTC hosts).
    let sentinel = "2000-01-01 00:00:00";
    let mut state = runner.state.lock().expect("lock job state");
    state
        .maint_jobs
        .values_mut()
        .next()
        .expect("the reserved job")
        .started_utc = sentinel.to_owned();
    drop(state);
    let release = start_held_fixture(&runner, slot, JobKind::CheckDb, JobPhase::CheckDb, || {
        Ok("done".to_owned().into())
    });
    release.send(()).expect("release the fixture job");
    runner.drain_worker_blocking();

    let db = SyncDatabase::open(&runner.db_path).expect("reopen the database");
    let rows = db.job_runs.recent(10).expect("read history");
    assert_eq!(rows.len(), 1);
    // The exact instant reserved for the job is stored, not a DST guess
    // reconstructed from the local display stamp.
    assert_ne!(started_utc, sentinel);
    assert_eq!(rows[0].started_at, sentinel);
}

#[test]
fn interrupted_sync_is_not_a_failure_or_a_no_change_cleanup_cancel() {
    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let failures = runner.subscribe_job_failures();
    for result in [
        Err(SyncError::Interrupted("fixture stopped".into()).into()),
        Err(DesktopJobError::outcome(
            "fixture partially completed".into(),
            JobOutcomeKind::Interrupted,
            JobOutcomeCounts {
                processed: Some(2),
                ..Default::default()
            },
        )),
    ] {
        runner.finish_job_slot(1, JobKind::Sync, "fixture".into(), result);
        let outcome = runner.snapshot_for_app_state().last_outcome.unwrap();
        assert_eq!(outcome.outcome_kind(), JobOutcomeKind::Interrupted);
        assert!(!outcome.ok && !outcome.interrupted && !outcome.is_failure());
        assert_eq!(
            runner.tray_snapshot(&LiveWatchStatusDto::default()).visual,
            TrayVisualState::Idle
        );
        assert!(failures.try_recv().is_err());
    }
}

#[test]
fn named_album_job_keeps_reviewed_scope_and_confirmed_effects() {
    use w2g_sync::maint::set_sort_order::SetSortOrderSummary;

    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let kind = JobKind::SetSortOrder;
    let album = "fixture private album";
    let slot = runner
        .reserve_slot_with_scope(
            JobSlotTarget::Maint {
                lane: MaintLane::SetSortOrder,
                kind,
            },
            false,
            Some(album.to_owned()),
        )
        .unwrap();
    assert_eq!(
        runner.snapshot_for_app_state().active_jobs[0]
            .scope
            .as_deref(),
        Some(album)
    );
    let all_targets = vec![
        ("first".to_owned(), "id1".to_owned()),
        ("second".to_owned(), "id2".to_owned()),
    ];
    let summary = SetSortOrderSummary {
        targets: all_targets,
        updated: vec!["first".to_owned()],
        failed: vec!["second".to_owned()],
        missing_album_ids: Vec::new(),
    };
    let release = start_held_fixture(&runner, slot, kind, JobPhase::SetSortOrder, move || {
        JobRunner::sort_order_job_result(&summary, false)
    });
    release.send(()).unwrap();
    runner.drain_worker_blocking();
    let outcome = runner.snapshot_for_app_state().last_outcome.unwrap();
    assert_eq!(outcome.scope.as_deref(), Some(album));
    assert_eq!(outcome.outcome_kind(), JobOutcomeKind::ApplyIncomplete);
    let details = outcome.details.unwrap();
    assert_eq!(details.phase, Some(JobPhase::SetSortOrder));
    assert_eq!(details.counts.processed, Some(1));
    assert_eq!(details.counts.failed, Some(1));
}

#[test]
fn scoped_sync_retains_the_requested_album_not_the_current_progress_album() {
    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let slot = runner
        .reserve_slot_with_scope(
            JobSlotTarget::Sync {
                batch_progress: BatchProgress::default(),
                activity: RunActivity::default(),
            },
            false,
            Some("requested scope".to_owned()),
        )
        .unwrap();
    w2g_core::lock_mutex(&slot.progress).album = Some("currently uploading".to_owned());
    let release = start_held_fixture(&runner, slot, JobKind::Sync, JobPhase::Uploading, || {
        Ok("fixture completed".to_owned().into())
    });
    let active = runner.snapshot_for_app_state().active_job.unwrap();
    assert_eq!(active.scope.as_deref(), Some("requested scope"));
    assert_eq!(
        active.progress.album.as_deref(),
        Some("currently uploading")
    );
    release.send(()).unwrap();
    runner.drain_worker_blocking();
    let last = runner.snapshot_for_app_state().last_outcome.unwrap();
    assert_eq!(last.scope.as_deref(), Some("requested scope"));
}

#[test]
fn active_job_run_id_round_trips_and_defaults_to_none() {
    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let activity = RunActivity::new();
    let _slot = runner
        .reserve_slot(
            JobSlotTarget::Sync {
                batch_progress: BatchProgress::new(),
                activity: activity.clone(),
            },
            false,
        )
        .unwrap();
    for run_id in [None, Some(42)] {
        activity.set_run_id(run_id);
        let snapshot = runner.snapshot_for_app_state();
        assert_eq!(snapshot.active_jobs[0].run_id, run_id);
        let job = snapshot.active_job.unwrap();
        assert_eq!(job.run_id, run_id);
        assert_eq!(job.progress.phase, JobPhase::Queued);
        assert_eq!(&job, &snapshot.active_jobs[0]);
        let json = serde_json::to_value(&job).unwrap();
        assert_eq!(json.get("run_id").is_some(), run_id.is_some());
        assert_eq!(serde_json::from_value::<ActiveJobDto>(json).unwrap(), job);
    }
}

#[test]
fn old_job_outcome_json_retains_its_meaning_without_new_fields() {
    let json = serde_json::json!({
        "id": 1,
        "kind": "sync",
        "ok": false,
        "started_at": "before",
        "finished_at": "after",
        "summary": "fixture",
        "error": "fixture"
    });
    let old: LastJobOutcomeDto = serde_json::from_value(json).unwrap();
    assert_eq!(old.outcome_kind(), JobOutcomeKind::Failed);
    assert!(old.is_failure() && old.details.is_none());
    assert!(serde_json::to_value(old).unwrap().get("details").is_none());
}

#[test]
fn update_refuses_a_lock_free_worker_without_requesting_its_stop() {
    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let slot = runner
        .reserve_slot(
            JobSlotTarget::Maint {
                lane: MaintLane::CheckDb,
                kind: JobKind::CheckDb,
            },
            true,
        )
        .unwrap();
    // A reserved slot blocks the update even before its OS thread is published.
    assert_eq!(
        runner.reserve_update_restart().unwrap_err().kind,
        BackendErrorKind::Conflict
    );
    let finish = start_held_fixture(&runner, slot, JobKind::CheckDb, JobPhase::CheckDb, || {
        Ok("fixture completed".to_owned().into())
    });
    assert_eq!(
        runner.reserve_update_restart().unwrap_err().kind,
        BackendErrorKind::Conflict
    );
    assert!(!runner.snapshot_for_app_state().active_jobs[0].stop_requested);
    finish.send(()).unwrap();
    runner.drain_worker_blocking();
    runner.reserve_update_restart().unwrap();
    assert!(runner.scheduler_slots().sync.is_busy());
    assert!(runner.scheduler_slots().trash.is_busy());
    runner.cancel_update_restart();
    assert!(!runner.scheduler_slots().sync.is_busy());
}

#[test]
fn update_waits_for_the_worker_even_after_its_slot_has_disappeared() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = TempDir::new().unwrap();
    let pause = Arc::new(AtomicBool::new(false));
    let pause_at_finish = Arc::clone(&pause);
    let (entered, waiting) = mpsc::channel();
    let (resume, released) = mpsc::channel();
    let released = Mutex::new(released);
    let runner = make_test_runner_with_notify(
        dir.path(),
        Arc::new(move || {
            // Final notification runs on the worker after its slot was cleared.
            if pause_at_finish.swap(false, Ordering::AcqRel) {
                entered.send(()).unwrap();
                w2g_core::lock_mutex(&released)
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
            }
        }),
    );
    let slot = runner
        .reserve_slot(
            JobSlotTarget::Maint {
                lane: MaintLane::CheckDb,
                kind: JobKind::CheckDb,
            },
            true,
        )
        .unwrap();
    let finish = start_held_fixture(&runner, slot, JobKind::CheckDb, JobPhase::CheckDb, || {
        Ok("synthetic worker completed".to_owned().into())
    });
    pause.store(true, Ordering::Release);
    finish.send(()).unwrap();
    waiting.recv_timeout(Duration::from_secs(5)).unwrap();
    let no_slots = runner.snapshot_for_app_state().active_jobs.is_empty();
    let refused = runner.reserve_update_restart();
    resume.send(()).unwrap();
    runner.drain_worker_blocking();
    assert!(no_slots);
    assert_eq!(refused.unwrap_err().kind, BackendErrorKind::Conflict);
    runner.reserve_update_restart().unwrap();
}

#[test]
fn sync_admission_distinguishes_held_wipe_discovery_reset_and_preview() {
    use crate::jobs::maintenance::MaintJobReq;

    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let _db = SyncDatabase::open(&runner.db_path).unwrap();
    let watch = LiveWatchStatusDto::default();
    let probe = ProcessLock::new(runner.config.lock_path_default());
    for (wipe, dry_run, blocked) in [
        (true, false, true),
        (false, false, false),
        (true, true, false),
    ] {
        let (lane, lock) = runner
            .classify_and_lock_maint_job(
                &MaintJobReq::ResetAccount {
                    uid: "101".into(),
                    wipe,
                    dry_run,
                },
                JobKind::ResetAccount,
            )
            .unwrap();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (finish_tx, finish_rx) = mpsc::channel();
        runner
            .spawn_maint_lane_job(
                lane,
                JobKind::ResetAccount,
                dry_run,
                lock,
                None,
                move |_, _, _| {
                    entered_tx
                        .send(())
                        .map_err(|e| DesktopJobError::Message(e.to_string()))?;
                    finish_rx
                        .recv_timeout(Duration::from_secs(3))
                        .map_err(|e| DesktopJobError::Message(e.to_string()))?;
                    Ok("synthetic held reset lane".to_owned().into())
                },
            )
            .unwrap();
        entered_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let app = runner.snapshot_for_app_state();
        let tray = runner.tray_snapshot(&watch);
        let held = probe.probe();
        finish_tx.send(()).unwrap();
        runner.drain_worker_blocking();
        assert_eq!(app.holds_process_lock, blocked);
        assert_eq!(app.sync_start_blocked, blocked);
        assert_eq!(tray.sync_start_blocked, blocked);
        assert_eq!(held, blocked);
        assert!(!runner.snapshot_for_app_state().sync_start_blocked);
        assert!(!runner.tray_snapshot(&watch).sync_start_blocked);
    }
    let external = runner.config.acquire_run_lock().unwrap();
    assert!(!runner.snapshot_for_app_state().sync_start_blocked);
    assert!(runner.tray_snapshot(&watch).sync_start_blocked);
    drop(external);
    assert!(!runner.tray_snapshot(&watch).sync_start_blocked);
}
