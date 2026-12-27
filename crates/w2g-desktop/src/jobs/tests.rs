use super::outcome::{DesktopJobError, JobCompletion};
use super::slots::{JobSlotTarget, MaintLane, ReservedJobSlot, SpawnJobMeta};
use super::*;
use crate::config_service::AlbumSave;
use crate::types::{AlbumUpsertReq, BackendErrorKind, SyncStartReq};
use crate::types::{JobKind, JobOutcomeCounts, JobOutcomeKind, JobPhase, JobText};
use std::path::Path;
use std::thread;
use std::time::Duration;
use tempfile::TempDir;
use w2g_core::config_profiles::AlbumEntry;
use w2g_core::datetime::parse_offset_datetime;
use w2g_core::models::PostStatus;
use w2g_db::SyncDatabase;
use w2g_platform::lock::acquire_config_lock;
use w2g_platform::lock::{GPHOTOS_MAINT_RESOURCE, ProcessLock, resolve_gphotos_maint_lock_path};
use w2g_sync::SyncError;
use w2g_sync::discovery::watch::{HydratedWatchPost, WatchBatch};
use w2g_sync::discovery::{pending_from_post, post_record_from_post};
use w2g_sync::maint::MaintError;
use w2g_sync::progress::counters::{BatchProgress, RunActivity};
use w2g_weibo::models::Post;

fn sample_watch_post(uid: &str, post_id: &str, pid: &str) -> HydratedWatchPost {
    let post = Post {
        id: post_id.to_owned(),
        user_id: uid.to_owned(),
        created_at: Some(parse_offset_datetime("2026-12-02T18:30:00+08:00").unwrap()),
        is_original: true,
        pic_urls: vec![format!("https://wx1.sinaimg.cn/large/{pid}.jpg")],
        ..Post::default()
    };
    HydratedWatchPost {
        uid: uid.to_owned(),
        post_id: post_id.to_owned(),
        record: post_record_from_post(&post, PostStatus::Pending),
        photos: pending_from_post(&post),
    }
}

#[test]
fn watch_commit_scopes_albums_and_keeps_unattempted_work_until_drained() {
    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let mut settings = Settings::with_defaults(
        vec![
            (
                "Album A".to_owned(),
                vec!["u_a".to_owned(), "same_album_sibling".to_owned()],
            ),
            ("Album B".to_owned(), vec!["u_b".to_owned()]),
        ],
        runner.db_path.clone(),
    );
    let mut scoped = settings.clone();
    let post = sample_watch_post("u_a", "500100", "pid_new_1");
    let (db, commit, attempts) = runner
        .prepare_watch_sync_commit(&mut scoped, WatchBatch::new(&[post]), None)
        .unwrap();
    assert_eq!(commit.photos_inserted, 1);
    assert_eq!(
        commit.fresh_posts,
        [("u_a".to_owned(), "500100".to_owned())]
    );
    assert_eq!(
        scoped.albums,
        [("Album A".to_owned(), vec!["u_a".to_owned()])]
    );
    assert!(scoped.scoped);
    assert!(!attempts.contains_key("same_album_sibling"));
    assert_eq!(
        attempts["u_a"].for_post("500100"),
        0..=WATCH_MAX_PENDING_ATTEMPTS
    );
    assert_eq!(
        attempts["u_a"].for_post("other"),
        1..=WATCH_MAX_PENDING_ATTEMPTS
    );
    assert!(db.discovery.get_feed_watermark().unwrap().is_none());

    // Untouched ordinary backlog in the same album is not a Watch attempt.
    let sibling = sample_watch_post("same_album_sibling", "500099", "sibling_pic");
    db.discovery
        .add_pending(
            &sibling.uid,
            std::slice::from_ref(&sibling.post_id),
            &sibling.photos,
            &[sibling.record],
        )
        .unwrap();
    // A failed worker start leaves the fresh photo available on an idle check.
    let (_, idle, pending) = runner
        .prepare_watch_sync_commit(&mut settings, WatchBatch::new(&[]), None)
        .unwrap();
    assert_eq!(idle.photos_inserted, 0);
    assert_eq!(pending, attempts);
    assert_eq!(settings.albums, scoped.albums);
    assert_eq!(
        db.discovery
            .count_pending_photos(Some("same_album_sibling"))
            .unwrap(),
        1
    );

    // Neither known PIDs nor unconfigured UIDs start new work on their own.
    let restarted = make_test_runner(dir.path());
    let duplicate = sample_watch_post("u_a", "500101", "pid_new_1");
    let unowned = sample_watch_post("u_unconfigured", "500102", "pid_ghost_1");
    let (db, commit, attempts) = restarted
        .prepare_watch_sync_commit(
            &mut scoped,
            WatchBatch::new(&[duplicate, unowned]),
            Some((110_001_234_567_890, 500_101, 1_796_207_400)),
        )
        .unwrap();
    assert_eq!(commit.photos_inserted, 0);
    assert!(attempts.is_empty());
    assert_eq!(scoped.albums, []);
    assert_eq!(
        db.discovery.get_feed_watermark().unwrap().unwrap().post_id,
        500_101
    );
}

#[test]
fn quiet_watch_after_restart_scopes_a_late_pid_without_reopening_its_whole_post() {
    use w2g_db::PendingPhoto;

    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let mut settings = Settings::with_defaults(
        vec![("Album".to_owned(), vec!["u1".to_owned()])],
        runner.db_path.clone(),
    );
    let now = parse_offset_datetime("2026-12-02T18:30:00+08:00")
        .unwrap()
        .timestamp();
    let due = now + 30 * 60;
    let db = SyncDatabase::open(&runner.db_path).unwrap();
    db.albums
        .upsert_album_preserving_metadata(None, "Album", None, vec!["u1".to_owned()])
        .unwrap();
    let album = db.albums.album_num_for_name("Album").unwrap().unwrap();
    let post = sample_watch_post("u1", "500100", "original");
    db.discovery
        .add_watch_discovery("u1", &post.record, &post.photos, now)
        .unwrap();
    let tickets = db
        .read_view()
        .due_watch_rechecks(&HashSet::from(["u1".to_owned()]), due, 1)
        .unwrap();
    let ticket = db
        .discovery
        .claim_watch_recheck(&tickets[0], due)
        .unwrap()
        .unwrap();
    assert_eq!(
        db.discovery
            .commit_watch_recheck(
                &ticket,
                &[PendingPhoto::new("late", "500100", None, 1, 1)],
                due,
                None,
            )
            .unwrap(),
        1
    );
    drop(db);
    drop(runner);

    let restarted = make_test_runner(dir.path());
    let (db, commit, attempts) = restarted
        .prepare_watch_sync_commit(&mut settings, WatchBatch::new(&[]), None)
        .unwrap();
    assert_eq!(commit.photos_inserted, 0);
    assert!(attempts["u1"].fresh_posts.is_empty());
    assert!(
        restarted
            .watch_pending_attempts(&db.read_view(), |_| false)
            .unwrap()
            .is_empty()
    );
    let rows = db
        .discovery
        .collect_album_pending_chunk_filtered(album, 10, &[], Some(&attempts), None)
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1.len(), 1);
    assert_eq!(rows[0].1[0].pid, "late");
}

#[test]
fn watch_retries_survive_restart_join_new_posts_and_stop_at_the_limit() {
    use w2g_db::PhotoFailureParams;

    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let settings = Settings::with_defaults(
        vec![
            ("Album A".to_owned(), vec!["u_retry".to_owned()]),
            ("Album B".to_owned(), vec!["u_fresh".to_owned()]),
            ("Album C".to_owned(), vec!["u_other".to_owned()]),
        ],
        runner.db_path.clone(),
    );
    let post = sample_watch_post("u_retry", "500100", "pid_retry");
    let (db, _, _) = runner
        .prepare_watch_sync_commit(&mut settings.clone(), WatchBatch::new(&[post]), None)
        .unwrap();
    let failure = PhotoFailureParams {
        uid: "u_retry",
        pid: "pid_retry",
        post_id: "500100",
        pic_idx: 1,
        total_pics: 1,
        ext: ".jpg",
        taken_at: None,
        taken_ts: None,
        error: "transient 503",
        live_video_url: None,
    };
    db.photos.record_photo_failure(&failure).unwrap();
    let before = runner
        .watch_pending_attempts(&db.read_view(), |_| true)
        .unwrap();
    assert_eq!(
        before["u_retry"].for_post("500100"),
        1..=WATCH_MAX_PENDING_ATTEMPTS
    );
    assert!(w2g_core::lock_mutex(&runner.watch_fresh_posts).is_empty());
    drop(db);
    drop(runner);

    let restarted = make_test_runner(dir.path());
    let mut scoped = settings.clone();
    let (db, _, idle) = restarted
        .prepare_watch_sync_commit(&mut scoped, WatchBatch::new(&[]), None)
        .unwrap();
    assert_eq!(idle, before);
    assert_eq!(scoped.albums, settings.albums[..1]);
    assert!(
        restarted
            .watch_pending_attempts(&db.read_view(), |_| false)
            .unwrap()
            .is_empty()
    );

    let mut scoped = settings.clone();
    let new = sample_watch_post("u_fresh", "500101", "pid_new");
    let (_, commit, mixed) = restarted
        .prepare_watch_sync_commit(&mut scoped, WatchBatch::new(&[new]), None)
        .unwrap();
    assert_eq!(commit.photos_inserted, 1);
    assert_eq!(scoped.albums, settings.albums[..2]);
    assert_eq!(mixed["u_retry"], before["u_retry"]);
    assert_eq!(
        mixed["u_fresh"].for_post("500101"),
        0..=WATCH_MAX_PENDING_ATTEMPTS
    );

    for _ in 1..WATCH_MAX_PENDING_ATTEMPTS {
        db.photos.record_photo_failure(&failure).unwrap();
    }
    let retries = || {
        restarted
            .watch_pending_attempts(&db.read_view(), |_| true)
            .unwrap()
    };
    assert!(retries().contains_key("u_retry"));
    db.photos.record_photo_failure(&failure).unwrap();
    assert!(!retries().contains_key("u_retry"));
    assert_eq!(
        db.discovery.count_pending_photos(Some("u_retry")).unwrap(),
        1
    );
}

#[test]
fn completed_watch_post_does_not_select_later_backlog_for_the_same_uid() {
    use w2g_core::models::PhotoStatus;
    use w2g_db::{PendingPhoto, PhotoRecord, PostRecord};

    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let mut settings = Settings::with_defaults(
        vec![("Album".to_owned(), vec!["100".to_owned()])],
        runner.db_path.clone(),
    );
    let post = sample_watch_post("100", "500100", "picwatch");
    let (db, _, _) = runner
        .prepare_watch_sync_commit(&mut settings, WatchBatch::new(&[post]), None)
        .unwrap();
    let record = PhotoRecord::new("picwatch", "500100", PhotoStatus::Uploaded);
    db.photos
        .record_batch_sync("100", 1, &["500100"], &[record], Some("Album"), &[])
        .unwrap();
    // A regular sync adds untouched photos before the next idle watch poll.
    db.discovery
        .add_pending(
            "100",
            &["500001"],
            &[PendingPhoto::new("other", "500001", None, 1, 1)],
            &[PostRecord::new("500001")],
        )
        .unwrap();
    let (_, _, attempts) = runner
        .prepare_watch_sync_commit(&mut settings, WatchBatch::new(&[]), None)
        .unwrap();
    assert!(attempts.is_empty());
    assert_eq!(settings.albums, []);
    assert_eq!(db.discovery.count_pending_photos(Some("100")).unwrap(), 1);
}

fn make_test_runner(dir: &Path) -> Arc<JobRunner> {
    make_test_runner_with_notify(dir, Arc::new(|| {}))
}

fn make_test_runner_with_notify(dir: &Path, notify: Arc<dyn Fn() + Send + Sync>) -> Arc<JobRunner> {
    let cfg_path = dir.join("config.toml");
    let db_path = dir.join("state.sqlite3");
    let config = Arc::new(ConfigService::new(
        dir.to_path_buf(),
        cfg_path,
        db_path.clone(),
    ));
    let auth = Arc::new(AuthProbe::new(dir.to_path_buf()));
    JobRunner::new(
        dir.to_path_buf(),
        db_path,
        config,
        auth,
        notify,
        Arc::new(|| {}),
    )
}

fn start_held_fixture(
    runner: &Arc<JobRunner>,
    slot: ReservedJobSlot,
    job_kind: JobKind,
    report_phase: JobPhase,
    complete: impl FnOnce() -> Result<JobCompletion, DesktopJobError> + Send + 'static,
) -> Sender<()> {
    let (entered_tx, entered_rx) = mpsc::channel();
    let (finish_tx, finish_rx) = mpsc::channel();
    runner
        .spawn_job(
            SpawnJobMeta {
                thread_name: "w2g-test-activity",
                err_kind: "fixture",
                job_id: slot.id,
                job_kind,
                started_at: slot.started_at,
                spawn_guard: slot.spawn_guard,
            },
            None,
            move |_| {
                let phase = {
                    let mut progress = w2g_core::lock_mutex(&slot.progress);
                    std::mem::replace(&mut progress.phase, report_phase)
                };
                entered_tx
                    .send(phase)
                    .map_err(|e| DesktopJobError::Message(e.to_string()))?;
                finish_rx
                    .recv_timeout(Duration::from_secs(3))
                    .map_err(|e| DesktopJobError::Message(e.to_string()))?;
                complete()
            },
        )
        .unwrap();
    assert_eq!(
        entered_rx.recv_timeout(Duration::from_secs(3)).unwrap(),
        JobPhase::Starting
    );
    finish_tx
}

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
        let slot = runner
            .reserve_slot(JobSlotTarget::Maint { lane, kind }, false)
            .unwrap();
        let queued = runner.snapshot_for_app_state();
        let progress = &queued.active_jobs.last().unwrap().progress;
        assert_eq!(progress.phase, JobPhase::Queued);
        assert_eq!(progress.message, "");
        assert_eq!(
            queued.maintenance_job.unwrap().progress.phase,
            JobPhase::Starting
        );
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

    let active = runner.snapshot_for_app_state().active_jobs;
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
fn scheduled_archive_keeps_its_kind_counts_and_localized_summary() {
    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let db = SyncDatabase::open(&runner.db_path).unwrap();
    let slot = runner
        .reserve_slot(
            JobSlotTarget::Maint {
                lane: MaintLane::GphotosSearch,
                kind: JobKind::SearchAndTrash,
            },
            false,
        )
        .unwrap();
    let release = start_held_fixture(
        &runner,
        slot,
        JobKind::SearchAndTrash,
        JobPhase::ArchiveToTrash,
        || {
            Ok(JobCompletion::with_text(
                JobText::new(
                    "Trashed {} of {} uploaded Archive item(s) ({} total remote)",
                    ["2".into(), "2".into(), "5".into()],
                ),
                JobOutcomeKind::Completed,
                JobOutcomeCounts {
                    processed: Some(2),
                    matched: Some(2),
                    ..Default::default()
                },
            ))
        },
    );
    release.send(()).unwrap();
    runner.drain_worker_blocking();
    let rows = db.job_runs.recent(10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "archive_to_trash");
    assert_eq!(rows[0].processed, Some(2));
    assert_eq!(rows[0].skipped, None);
    let text: JobText = serde_json::from_str(&rows[0].summary).unwrap();
    assert_eq!(
        text.english(),
        "Trashed 2 of 2 uploaded Archive item(s) (5 total remote)"
    );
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
fn busy_library_defers_upgrade_until_the_next_locked_sync() {
    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    w2g_db::demo::create_v20(&runner.db_path).unwrap();
    let lock = runner.config.acquire_run_lock().unwrap();
    assert!(matches!(
        crate::app_ops::upgrade_state_for_startup(&runner.db_path, dir.path()),
        Err(crate::app_ops::StartupUpgradeError::Lock(_))
    ));
    assert!(!runner.has_due_repairs());
    runner
        .start_job(crate::types::JobStartReq::CheckDb)
        .unwrap();
    runner.drain_worker_blocking();
    assert_eq!(w2g_db::read_user_version(&runner.db_path), Some(20));
    drop(lock);

    let request = SyncStartReq {
        album: Some("Alpine light".into()),
        dry_run: true,
        wall_pages: Some(1),
        uids: None,
    };
    // Force a source mismatch after loading albums so no worker starts.
    let err = runner.start_sync_checked(&request, Some(&[])).unwrap_err();
    assert!(err.message.contains("saved sources changed"), "{err:?}");
    assert_eq!(
        w2g_db::read_user_version(&runner.db_path),
        Some(w2g_core::constants::SCHEMA_VERSION)
    );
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
fn search_results_distinguish_stopped_scan_from_zero_matches_and_other_blockers() {
    use w2g_sync::maint::search_trash::{
        SearchArchiveSummary, SearchScanStatus, SearchTrashSummary,
    };

    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let failures = runner.subscribe_job_failures();
    for (status, expected) in [
        (SearchScanStatus::Stopped, JobOutcomeKind::Cancelled),
        (SearchScanStatus::Unavailable, JobOutcomeKind::MissingSource),
        (SearchScanStatus::Deferred, JobOutcomeKind::RateLimited),
        (SearchScanStatus::Partial, JobOutcomeKind::RateLimited),
        (SearchScanStatus::Stalled, JobOutcomeKind::ScanIncomplete),
        (SearchScanStatus::Complete, JobOutcomeKind::NoMatches),
    ] {
        let trash = SearchTrashSummary {
            sources_checked: 1,
            status,
            ..Default::default()
        };
        let archive = SearchArchiveSummary {
            sources_checked: 1,
            status,
            ..Default::default()
        };
        for (kind, result) in [
            (
                JobKind::SearchAndTrash,
                JobRunner::search_trash_job_result(&trash, false),
            ),
            (
                JobKind::SearchAndArchive,
                JobRunner::search_archive_job_result(&archive, false),
            ),
        ] {
            runner.finish_job_slot(1, kind, "fixture".into(), result);
            let outcome = runner.snapshot_for_app_state().last_outcome.unwrap();
            let counts = outcome.details.unwrap().counts;
            assert_eq!(outcome.outcome_kind(), expected);
            assert_eq!(outcome.ok, status.is_complete());
            assert_eq!(outcome.interrupted, expected == JobOutcomeKind::Cancelled);
            assert_eq!(counts.processed, status.is_complete().then_some(0));
            assert_eq!(failures.try_recv().is_ok(), outcome.is_failure());
        }
    }
    let no_scope = JobRunner::search_trash_job_result(&SearchTrashSummary::default(), true);
    runner.finish_job_slot(2, JobKind::SearchAndTrash, "fixture".into(), no_scope);
    assert_eq!(
        runner
            .snapshot_for_app_state()
            .last_outcome
            .unwrap()
            .outcome_kind(),
        JobOutcomeKind::NoEligibleSource
    );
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

fn finish_restore_fixture(
    runner: &Arc<JobRunner>,
    report: w2g_sync::maint::search_trash::RestoreReport,
    keyword: &'static str,
    dry_run: bool,
) -> LastJobOutcomeDto {
    // Exercise the real accepted slot, worker completion, and History write.
    // Only the completed provider report is synthetic.
    let slot = runner
        .reserve_slot(
            JobSlotTarget::Maint {
                lane: MaintLane::RestoreTrash,
                kind: JobKind::RestoreTrash,
            },
            dry_run,
        )
        .unwrap();
    let job_id = slot.id;
    let release = start_held_fixture(
        runner,
        slot,
        JobKind::RestoreTrash,
        JobPhase::RestoreTrash,
        move || {
            Ok(JobRunner::restore_trash_job_result(
                report, keyword, dry_run,
            ))
        },
    );
    release
        .send(())
        .expect("release the synthetic restore worker");
    runner.drain_worker_blocking();
    let last = runner.snapshot_for_app_state().last_outcome.unwrap();
    assert_eq!(last.id, job_id);
    last
}

#[test]
fn bulk_restore_receipt_distinguishes_remote_acceptance_local_rows_and_unlisted_keys() {
    use w2g_sync::maint::search_trash::RestoreReport;

    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    SyncDatabase::open(&runner.db_path)
        .expect("create the disposable history database")
        .close();
    let keyword = "fixture {}";
    for (id, report, dry_run, kind, wire, english) in [
        (
            1,
            RestoreReport {
                candidate_keys: 2,
                not_listed_keys: Some(1),
                accepted_batches: 1,
                accepted_keys: 1,
                updated_rows: 2,
            },
            false,
            JobOutcomeKind::Completed,
            "Restored 2 photo(s) for 'fixture {}'",
            "Restore for 'fixture {}': 2 unique candidates; 1 not listed in the completed Trash scan (not proof of permanent deletion). Google Photos accepted 1 batch(es) for 1 unique keys; 2 local rows updated. Individual photos were not confirmed.",
        ),
        (
            2,
            RestoreReport {
                candidate_keys: 1,
                not_listed_keys: Some(1),
                ..RestoreReport::default()
            },
            false,
            JobOutcomeKind::Completed,
            "Restored 0 photo(s) for 'fixture {}'",
            "Restore for 'fixture {}': none of 1 unique candidates were listed in the completed Trash scan. No restore requests were sent; permanent deletion was not established.",
        ),
        (
            3,
            RestoreReport {
                candidate_keys: 2,
                ..RestoreReport::default()
            },
            true,
            JobOutcomeKind::Completed,
            "[dry-run] Would restore 2 photo(s) for 'fixture {}'",
            "Local Restore candidates for 'fixture {}': 2 unique keys. Google Photos Trash was not checked and no restore requests were sent.",
        ),
        (
            4,
            RestoreReport::default(),
            false,
            JobOutcomeKind::NoMatches,
            "Restored 0 photo(s) for 'fixture {}'",
            "Local Restore candidates for 'fixture {}': 0 unique keys. Google Photos Trash was not checked and no restore requests were sent.",
        ),
    ] {
        let last = finish_restore_fixture(&runner, report, keyword, dry_run);
        assert_eq!(last.outcome_kind(), kind);
        assert_eq!(last.summary, wire);
        assert!(last.ok && !last.is_failure());
        let counts = last.details.unwrap().counts;
        assert_eq!(
            counts.processed,
            (!dry_run).then_some(report.updated_rows as u64)
        );
        assert_eq!(
            counts.matched,
            dry_run.then_some(report.candidate_keys as u64)
        );
        let text = last.local_summary.as_deref().unwrap();
        assert_eq!(text.english(), english);
        // Activity uses the local producer copy. History must persist
        // that actual tagged message rather than the legacy IPC English.
        let db = w2g_db::ReadOnlyDb::open(&runner.db_path).unwrap();
        let rows = db.get_recent_job_runs(10).unwrap();
        assert_eq!(rows.len(), id);
        let stored = &rows[0];
        assert_eq!(stored.kind, JobKind::RestoreTrash.as_str());
        assert_eq!(stored.outcome, kind.as_str());
        assert_eq!(stored.dry_run, dry_run);
        assert_eq!(
            stored.phase.as_deref(),
            Some(JobPhase::RestoreTrash.as_str())
        );
        assert_eq!(stored.processed, counts.processed.map(|n| n as i64));
        assert_eq!(stored.matched, counts.matched.map(|n| n as i64));
        let decoded: JobText = serde_json::from_str(&stored.summary).unwrap();
        assert_eq!(&decoded, text);
        assert_eq!(decoded.english(), english);
        let json = serde_json::to_value(&last).unwrap();
        assert_eq!(json["summary"], wire);
        assert!(json.get("local_summary").is_none());
    }
}

#[test]
fn scheduled_cleanup_pre_scan_stop_is_not_a_failure_but_partial_restore_is() {
    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let failures = runner.subscribe_job_failures();
    let kind = JobKind::SearchAndTrash;
    let result = Err(MaintError::ScheduledCleanupStoppedBeforeScan.into());
    runner.finish_job_slot(1, kind, "fixture".into(), result);
    let outcome = runner.snapshot_for_app_state().last_outcome.unwrap();
    assert!(!outcome.ok && outcome.interrupted && !outcome.is_failure());
    assert_eq!(
        outcome.summary,
        MaintError::ScheduledCleanupStoppedBeforeScan.to_string()
    );
    assert!(outcome.error.is_none());
    assert!(matches!(
        failures.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    let watch = LiveWatchStatusDto::default();
    assert_eq!(runner.tray_snapshot(&watch).visual, TrayVisualState::Idle);

    // A partial restore still needs attention: preserve its failure alert and progress detail.
    runner.finish_job_slot(
        2,
        JobKind::RestoreTrash,
        "fixture".into(),
        Err(MaintError::RestoreApplyInterrupted { persisted: 2 }.into()),
    );
    assert_eq!(failures.try_recv().unwrap().id, 2);
    let partial = runner.snapshot_for_app_state().last_outcome.unwrap();
    assert!(partial.is_failure() && !partial.interrupted);
    assert_eq!(partial.outcome_kind(), JobOutcomeKind::ApplyIncomplete);
    assert_eq!(partial.details.unwrap().counts.processed, Some(2));
    assert!(
        partial
            .error
            .as_deref()
            .unwrap()
            .contains("2 database row(s) already restored")
    );
    assert_eq!(runner.tray_snapshot(&watch).visual, TrayVisualState::Error);
}

#[test]
fn archive_scan_cancel_and_partial_apply_have_distinct_activity_outcomes() {
    use std::num::NonZeroUsize;
    use w2g_core::config_profiles::ScheduledCleanup;
    use w2g_sync::maint::search_trash::{
        ArchiveTrashSummary, AutoTrashSummary, SearchScanStatus, SearchTrashSummary,
    };

    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let failures = runner.subscribe_job_failures();
    let mut summary = AutoTrashSummary::default();
    let manual = |sum: &AutoTrashSummary| JobRunner::archive_trash_job_result(&sum.archive, false);
    let scheduled = |sum: &AutoTrashSummary| {
        JobRunner::auto_trash_job_result(sum, ScheduledCleanup::ArchiveToTrash)
    };
    let snapshot = |result| {
        runner.finish_job_slot(1, JobKind::ArchiveToTrash, "fixture".into(), result);
        runner.snapshot_for_app_state().last_outcome.unwrap()
    };

    for result in [manual(&summary), scheduled(&summary)] {
        let completed = snapshot(result);
        assert!(completed.ok && !completed.interrupted && completed.error.is_none());
    }
    summary.archive.scan_stopped = true;
    for result in [manual(&summary), scheduled(&summary)] {
        let stopped = snapshot(result);
        assert!(!stopped.ok && stopped.interrupted && !stopped.is_failure());
        assert!(stopped.error.is_none());
        assert_eq!(stopped.summary, ArchiveTrashSummary::SCAN_STOPPED_MESSAGE);
    }
    assert!(matches!(
        failures.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));

    summary.search.status = SearchScanStatus::Stopped;
    let cancelled = snapshot(JobRunner::auto_trash_job_result(
        &summary,
        ScheduledCleanup::Both,
    ));
    assert_eq!(cancelled.outcome_kind(), JobOutcomeKind::Cancelled);
    assert!(cancelled.error.is_none() && failures.try_recv().is_err());

    summary.search = SearchTrashSummary {
        matched: 2,
        trashed: 2,
        ..SearchTrashSummary::default()
    };
    let both = snapshot(JobRunner::auto_trash_job_result(
        &summary,
        ScheduledCleanup::Both,
    ));
    assert!(both.is_failure() && !both.interrupted);
    assert_eq!(both.outcome_kind(), JobOutcomeKind::ApplyIncomplete);
    assert!(
        both.summary
            .contains("Search: Trashed 2 of 2 matched item(s)")
    );
    assert!(
        both.summary
            .contains(ArchiveTrashSummary::SCAN_STOPPED_MESSAGE)
    );

    summary.archive = ArchiveTrashSummary {
        matched_uploaded: 51,
        trashed: 50,
        not_completed: Some(NonZeroUsize::MIN),
        ..ArchiveTrashSummary::default()
    };
    for result in [manual(&summary), scheduled(&summary)] {
        let partial = snapshot(result);
        assert!(partial.is_failure() && !partial.interrupted);
        assert!(
            partial
                .summary
                .contains("50 of 51 trashed, 0 failed, 1 not completed")
        );
        assert!(
            !partial
                .summary
                .contains(ArchiveTrashSummary::SCAN_STOPPED_MESSAGE)
        );
    }
}

#[test]
fn interrupted_search_apply_is_not_a_successful_studio_job() {
    use std::num::NonZeroUsize;
    use w2g_sync::maint::search_trash::{SearchArchiveSummary, SearchTrashSummary};

    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    for remaining in [Some(NonZeroUsize::MIN), None] {
        let applied = 51 - remaining.map_or(0, NonZeroUsize::get);
        let trash = SearchTrashSummary {
            matched: 51,
            trashed: applied,
            not_completed: remaining,
            ..Default::default()
        };
        let archive = SearchArchiveSummary {
            matched: 51,
            archived: applied,
            not_completed: remaining,
            ..Default::default()
        };
        for (kind, action, result) in [
            (
                JobKind::SearchAndTrash,
                "trashed",
                JobRunner::search_trash_job_result(&trash, false),
            ),
            (
                JobKind::SearchAndArchive,
                "archived",
                JobRunner::search_archive_job_result(&archive, false),
            ),
        ] {
            runner.finish_job_slot(1, kind, "fixture".into(), result);
            let outcome = runner.snapshot_for_app_state().last_outcome.unwrap();
            assert_eq!(outcome.kind, kind);
            assert_eq!(outcome.ok, remaining.is_none());
            let counts = outcome.details.unwrap().counts;
            assert_eq!(counts.matched, Some(51));
            assert_eq!(counts.processed, Some(applied as u64));
            assert_eq!(counts.remaining, remaining.map(|count| count.get() as u64));
            if remaining.is_some() {
                assert_eq!(outcome.outcome_kind(), JobOutcomeKind::ApplyIncomplete);
                let message =
                    format!("Search apply stopped: 50 {action}, 0 failed, 1 not completed.");
                assert_eq!(outcome.summary, message);
                assert_eq!(outcome.error.as_deref(), Some(message.as_str()));
            } else {
                assert!(outcome.error.is_none());
            }
        }
    }
}

#[test]
fn scheduled_gphotos_mutations_hold_both_locks_until_worker_exits() {
    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let mut maint = ProcessLock::for_resource(
        resolve_gphotos_maint_lock_path(dir.path()),
        GPHOTOS_MAINT_RESOURCE,
    );
    let db = ProcessLock::new(runner.config.lock_path_default());
    let sync = runner.config.acquire_run_lock().unwrap();
    for error in [
        runner.start_auto_trash().unwrap_err(),
        runner.start_repair_job().unwrap_err(),
    ] {
        assert_eq!(error.kind, BackendErrorKind::Conflict);
    }
    assert!(!maint.probe());
    drop(sync);

    maint.acquire().unwrap();
    for error in [
        runner.start_auto_trash().unwrap_err(),
        runner.start_repair_job().unwrap_err(),
    ] {
        assert_eq!(error.kind, BackendErrorKind::Conflict);
    }
    assert!(!db.probe());
    let maint_path = resolve_gphotos_maint_lock_path(dir.path());
    drop(maint);
    let maint = ProcessLock::for_resource(maint_path, GPHOTOS_MAINT_RESOURCE);

    for kind in [JobKind::SearchAndTrash, JobKind::AlbumRepair] {
        let (started_tx, started_rx) = mpsc::channel();
        let (finish_tx, finish_rx) = mpsc::channel();
        runner
            .start_guarded_gphotos_job(kind, move |_, _, _| {
                started_tx
                    .send(())
                    .map_err(|e| DesktopJobError::Message(e.to_string()))?;
                finish_rx
                    .recv_timeout(Duration::from_secs(3))
                    .map_err(|e| DesktopJobError::Message(e.to_string()))?;
                Ok("offline guarded job finished".to_owned().into())
            })
            .unwrap();
        started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(db.probe());
        assert!(maint.probe());
        assert!(runner.config.acquire_run_lock().is_err());
        finish_tx.send(()).unwrap();
        let workers = std::mem::take(&mut *w2g_core::lock_mutex(&runner.maint_workers));
        for worker in workers {
            worker.join().unwrap();
        }
        assert!(!db.probe());
        assert!(!maint.probe());
    }
}

#[test]
fn changed_sources_block_a_reviewed_sync_before_a_worker_starts() {
    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let db = SyncDatabase::open(&runner.db_path).unwrap();
    db.albums
        .create_album_entry(&AlbumEntry::new("Fixture", vec!["100".to_owned()]))
        .unwrap();
    let request = SyncStartReq {
        album: Some("Fixture".to_owned()),
        dry_run: true,
        wall_pages: Some(1),
        uids: None,
    };
    let error = runner
        .start_sync_checked(&request, Some(&["101".to_owned()]))
        .unwrap_err();
    assert_eq!(error.kind, BackendErrorKind::Conflict);
    assert!(error.message.contains("saved sources changed"));
    assert!(!runner.is_sync_active());
    assert!(runner.config.acquire_run_lock().is_ok());
}

#[test]
fn concurrent_manual_and_scheduled_sync_accept_only_one_and_record_its_real_failure() {
    use w2g_sync::run_plan::PlanOrigin;

    // Both orderings use the same entry points as Studio and the actual schedule loop.
    for schedule_first in [false, true] {
        let dir = TempDir::new().unwrap();
        let (reserved, waiting) = mpsc::channel();
        let (resume, released) = mpsc::channel();
        let gate = Mutex::new(Some((reserved, released)));
        let runner = make_test_runner_with_notify(
            dir.path(),
            Arc::new(move || {
                let pause = w2g_core::lock_mutex(&gate).take();
                if let Some((reserved, released)) = pause {
                    // reserve_slot notifies after releasing its mutex and while the real
                    // OS lock is held. Hold the first start there until its peer returns.
                    reserved.send(()).unwrap();
                    released.recv_timeout(Duration::from_secs(10)).unwrap();
                }
            }),
        );
        let db = SyncDatabase::open(&runner.db_path).unwrap();
        db.albums
            .upsert_album_entry(None, AlbumEntry::new("Fixture", vec!["100".to_owned()]))
            .unwrap();
        let seed = sample_watch_post("100", "500099", "queued");
        db.discovery
            .add_pending(&seed.uid, &[seed.post_id], &seed.photos, &[seed.record])
            .unwrap();
        let model = dir.path().join(w2g_core::paths::YUNET_DEFAULT_REL_PATH);
        std::fs::create_dir_all(model.parent().unwrap()).unwrap();
        // Bad magic: the admitted worker fails locally before provider setup.
        std::fs::write(model, vec![0; 1_000_000]).unwrap();
        let failures = runner.subscribe_job_failures();
        let submit = |scheduled| {
            let req = SyncStartReq::default();
            if scheduled {
                runner.start_sync_from(&req, None, PlanOrigin::Schedule)
            } else {
                runner.start_sync(&req)
            }
        };
        thread::scope(|threads| {
            let admitted = threads.spawn(|| submit(schedule_first));
            waiting.recv_timeout(Duration::from_secs(10)).unwrap();
            let rejected = submit(!schedule_first);
            let active = runner.snapshot_for_app_state().active_jobs;
            resume.send(()).unwrap();
            assert!(admitted.join().unwrap().unwrap().ok);
            assert_eq!(rejected.unwrap_err().kind, BackendErrorKind::Conflict);
            assert_eq!(active.len(), 1);
            assert_eq!(active[0].kind, JobKind::Sync);
        });
        let event = failures.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(event.kind, JobKind::Sync);
        assert_eq!(
            event.reason,
            "Could not initialize face screening; check the YuNet model."
        );
        runner.drain_worker_blocking();
        let outcome = runner.snapshot_for_app_state().last_outcome.unwrap();
        assert_eq!(outcome.id, event.id);
        assert!(!outcome.ok);
        assert!(
            outcome
                .error
                .unwrap()
                .contains("YuNet model verification failed")
        );
        assert!(failures.try_recv().is_err());
        assert!(runner.config.acquire_run_lock().is_ok());
        let history = db.job_runs.recent(10).unwrap();
        assert_eq!(history.len(), 1);
        assert!(!history[0].ok);
        assert_eq!(history[0].outcome, JobOutcomeKind::Failed.as_str());
        assert_eq!(db.runs.get_recent_runs(10).unwrap(), []);
        assert_eq!(db.discovery.count_pending_photos(Some("100")).unwrap(), 1);
    }
}

#[test]
fn run_lock_blocks_studio_album_edits_and_precedes_all_sync_snapshots() {
    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let mut held = ProcessLock::new(dir.path().join(".weibo2gphotos.lock"));
    held.acquire().unwrap();

    // With no configured albums, loading settings first would return BadRequest.
    let edit = AlbumUpsertReq {
        original_name: None,
        name: "Album".to_owned(),
        han: None,
        uids: vec!["100".to_owned()],
        overrides: w2g_core::config_profiles::AlbumOverrides::default(),
    };
    for err in [
        runner
            .config
            .save_album(edit.clone(), AlbumSave::Create)
            .unwrap_err(),
        runner
            .config
            .save_album(edit, AlbumSave::Upsert)
            .unwrap_err(),
        runner.config.delete_album("Album").unwrap_err(),
        runner.start_sync(&SyncStartReq::default()).unwrap_err(),
        runner
            .start_watch_sync(WatchBatch::new(&[]), None)
            .err()
            .unwrap(),
    ] {
        assert_eq!(err.kind, BackendErrorKind::Conflict, "{err}");
        assert!(err.message.contains(".weibo2gphotos.lock"), "{err}");
    }
    assert!(!runner.is_sync_active());
    assert!(!runner.db_path.exists());
    assert!(acquire_config_lock(&dir.path().join("config.toml")).is_ok());
}

#[test]
fn watch_commit_uses_current_album_after_a_rename_during_polling() {
    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let album = AlbumUpsertReq {
        original_name: None,
        name: "Before".to_owned(),
        han: None,
        uids: vec!["100".to_owned()],
        overrides: w2g_core::config_profiles::AlbumOverrides::default(),
    };
    runner
        .config
        .save_album(album.clone(), AlbumSave::Upsert)
        .unwrap();
    // Simulate polling/hydration before the rename: the cheap configured
    // UID set and the hydrated post are captured under the old name.
    let polled_uids: HashSet<String> = album.uids.iter().cloned().collect();
    let mut post = sample_watch_post("100", "500100", "pid1");
    assert!(polled_uids.contains(&post.uid));
    post.photos.clear(); // Commit without spawning a network worker.
    runner
        .config
        .save_album(
            AlbumUpsertReq {
                original_name: Some(album.name),
                name: "After".to_owned(),
                ..album
            },
            AlbumSave::Upsert,
        )
        .unwrap();

    let _config = acquire_config_lock(&dir.path().join("config.toml")).unwrap();
    let WatchSyncStart::NoNewPhotos(commit) = runner
        .start_watch_sync(WatchBatch::new(&[post]), None)
        .unwrap()
    else {
        panic!("empty post should not start a drain");
    };
    assert_eq!(commit.posts_committed, 1);
    assert_eq!(commit.fresh_posts, []);
    let db = SyncDatabase::open(&runner.db_path).unwrap();
    assert!(db.discovery.is_post_known("100", "500100").unwrap());
    assert_eq!(db.albums.album_num_for_name("Before").unwrap(), None);
    assert_eq!(db.albums.uid_to_album_map().unwrap()["100"], "After");
    assert!(!ProcessLock::new(runner.config.lock_path_default()).probe());
}

#[test]
fn drain_worker_blocking_waits_for_in_flight_spawn_reservation() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let slot = runner
        .reserve_slot(
            JobSlotTarget::Maint {
                lane: MaintLane::CheckDb,
                kind: JobKind::CheckDb,
            },
            false,
        )
        .unwrap();

    let worker_ran = Arc::new(AtomicBool::new(false));
    let worker_ran_bg = Arc::clone(&worker_ran);
    let (drain_done_tx, drain_done_rx) = mpsc::channel();
    let drain_runner = Arc::clone(&runner);
    let drainer = thread::spawn(move || {
        drain_runner.begin_shutdown();
        drain_runner.drain_worker_blocking();
        let _ = drain_done_tx.send(());
    });

    // Wait briefly to verify drain_worker_blocking does not return while spawning_jobs > 0.
    assert!(
        drain_done_rx
            .recv_timeout(Duration::from_millis(80))
            .is_err()
    );

    runner
        .spawn_job(
            SpawnJobMeta {
                thread_name: "w2g-test-spawn-race",
                err_kind: "test",
                job_id: slot.id,
                job_kind: JobKind::CheckDb,
                started_at: slot.started_at,
                spawn_guard: slot.spawn_guard,
            },
            None,
            move |_| {
                thread::sleep(Duration::from_millis(40));
                worker_ran_bg.store(true, Ordering::SeqCst);
                Ok("ok".to_owned().into())
            },
        )
        .unwrap();

    assert!(drain_done_rx.recv_timeout(Duration::from_secs(3)).is_ok());
    drainer.join().unwrap();
    assert!(worker_ran.load(Ordering::SeqCst));
}

#[test]
fn drain_worker_blocking_joins_multiple_sequential_sync_handles() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let (hold_tx, hold_rx) = mpsc::channel::<()>();
    let finished_count = Arc::new(AtomicUsize::new(0));

    let slot1 = runner
        .reserve_slot(
            JobSlotTarget::Sync {
                batch_progress: BatchProgress::default(),
                activity: RunActivity::default(),
            },
            false,
        )
        .unwrap();
    let fc1 = Arc::clone(&finished_count);
    runner
        .spawn_job(
            SpawnJobMeta {
                thread_name: "w2g-test-sync-1",
                err_kind: "sync",
                job_id: slot1.id,
                job_kind: JobKind::Sync,
                started_at: slot1.started_at,
                spawn_guard: slot1.spawn_guard,
            },
            None,
            move |_| {
                let _ = hold_rx.recv();
                fc1.fetch_add(1, Ordering::SeqCst);
                Ok("ok1".to_owned().into())
            },
        )
        .unwrap();

    // Simulate slot1 finishing its JobState slot while its thread is still running, then
    // spawning a second sync worker before the first handle is reaped.
    runner.finish_job_slot(
        slot1.id,
        JobKind::Sync,
        "t1".to_owned(),
        Ok("ok1".to_owned().into()),
    );

    let slot2 = runner
        .reserve_slot(
            JobSlotTarget::Sync {
                batch_progress: BatchProgress::default(),
                activity: RunActivity::default(),
            },
            false,
        )
        .unwrap();
    let fc2 = Arc::clone(&finished_count);
    runner
        .spawn_job(
            SpawnJobMeta {
                thread_name: "w2g-test-sync-2",
                err_kind: "sync",
                job_id: slot2.id,
                job_kind: JobKind::Sync,
                started_at: slot2.started_at,
                spawn_guard: slot2.spawn_guard,
            },
            None,
            move |_| {
                thread::sleep(Duration::from_millis(30));
                fc2.fetch_add(1, Ordering::SeqCst);
                Ok("ok2".to_owned().into())
            },
        )
        .unwrap();

    let _ = hold_tx.send(());
    runner.begin_shutdown();
    runner.drain_worker_blocking();
    assert_eq!(finished_count.load(Ordering::SeqCst), 2);
}
