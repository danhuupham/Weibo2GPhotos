use super::super::slots::{JobSlotTarget, MaintLane, SpawnJobMeta};
use super::*;

#[test]
fn changing_portrait_device_invalidates_the_cached_detector() {
    use w2g_core::config_profiles::InferenceDevice;
    use w2g_sync::ports::{FaceAnalysis, FacePolicy};

    struct FixtureAnalyzer;
    impl FaceAnalyzer for FixtureAnalyzer {
        fn analyze_rgb(&self, _: &[u8], _: u32, _: u32, _: FacePolicy) -> FaceAnalysis {
            FaceAnalysis::default()
        }
    }

    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let mut settings = Settings {
        yunet_model_path: dir.path().join("offline-model.onnx"),
        ..Settings::default()
    };
    let detector: Arc<dyn FaceAnalyzer> = Arc::new(FixtureAnalyzer);
    *w2g_core::lock_mutex(&runner.cached_face_filter) = Some(CachedFaceFilter {
        model_path: settings.yunet_model_path.clone(),
        device: InferenceDevice::Auto,
        filter: Arc::clone(&detector),
    });
    let cached = runner
        .get_or_build_face_filter(&settings, |_, _| unreachable!("cache hit"))
        .unwrap()
        .unwrap();
    assert!(Arc::ptr_eq(&cached, &detector));
    settings.runtime.inference_device = InferenceDevice::Cpu;
    let result = runner.get_or_build_face_filter(&settings, |_, _| {
        Err(w2g_sync::sync_run::FaceFilterError::DownloadFailed(
            "fixture: rebuild".to_owned(),
        ))
    });
    assert!(result.is_err_and(|error| error.to_string().contains("fixture: rebuild")));
}

#[test]
fn a_successful_gpu_refresh_rebuilds_the_cached_fallback_for_later_jobs_only() {
    use w2g_core::config_profiles::InferenceDevice;
    use w2g_sync::ports::{FaceAnalysis, FacePolicy};

    // Distinguishable injected detector instances avoid depending on host GPU
    // topology or network access. A successful builder can still have fallen
    // back to CPU, which is precisely the cached state under test.
    struct FixtureAnalyzer(usize);
    impl FaceAnalyzer for FixtureAnalyzer {
        fn session_device(&self) -> Option<String> {
            Some(if self.0 == 1 { "CPU" } else { "Fixture GPU" }.into())
        }
        fn analyze_rgb(&self, _: &[u8], _: u32, _: u32, _: FacePolicy) -> FaceAnalysis {
            FaceAnalysis {
                face_count: self.0,
                ..FaceAnalysis::default()
            }
        }
    }

    for preference in [
        InferenceDevice::Auto,
        InferenceDevice::Gpu("fixture-slot-1".to_owned()),
        InferenceDevice::Cpu,
    ] {
        let dir = TempDir::new().unwrap();
        let runner = make_test_runner(dir.path());
        let mut settings = Settings::default();
        settings.runtime.inference_device = preference.clone();
        let fallback: Arc<dyn FaceAnalyzer> = Arc::new(FixtureAnalyzer(1));
        let detected: Arc<dyn FaceAnalyzer> = Arc::new(FixtureAnalyzer(2));
        let inventory = vec![("fixture-slot-1".to_owned(), "Fixture GPU".to_owned())];

        assert!(
            runner
                .discover_face_inference_adapters(false, || Ok(vec![]))
                .unwrap()
                .is_empty()
        );
        assert_eq!(runner.cached_inference_device(), None);
        let active = runner
            .face_filter_with_builder(&settings, || Ok(Arc::clone(&fallback)))
            .unwrap()
            .unwrap();
        let cached = || {
            runner
                .face_filter_with_builder(&settings, || panic!("unexpected rebuild"))
                .unwrap()
                .unwrap()
        };
        assert_eq!(runner.cached_inference_device().as_deref(), Some("CPU"));
        assert!(Arc::ptr_eq(&active, &cached()));

        // Initial discovery (e.g. entering Settings) is informational.
        assert_eq!(
            runner
                .discover_face_inference_adapters(false, || Ok(inventory.clone()))
                .unwrap(),
            inventory
        );
        assert!(Arc::ptr_eq(&active, &cached()));

        // Failed rescan must not disrupt the previous detector or change the choice.
        assert!(
            runner
                .discover_face_inference_adapters(true, || Err(
                    "fixture driver unavailable".to_owned()
                ))
                .is_err()
        );
        assert!(Arc::ptr_eq(&active, &cached()));

        // A successful explicit refresh now finds the GPU. The next job must
        // construct a new detector for Auto / GPU, not reuse the CPU fallback.
        assert_eq!(
            runner
                .discover_face_inference_adapters(true, || Ok(inventory.clone()))
                .unwrap(),
            inventory
        );
        if preference != InferenceDevice::Cpu {
            assert_eq!(runner.cached_inference_device(), None);
        }
        let later = runner
            .face_filter_with_builder(&settings, || Ok(Arc::clone(&detected)))
            .unwrap()
            .unwrap();
        if preference == InferenceDevice::Cpu {
            assert!(Arc::ptr_eq(&later, &fallback));
        } else {
            assert!(Arc::ptr_eq(&later, &detected));
            assert!(!Arc::ptr_eq(&active, &later));
        }
        assert_eq!(settings.runtime.inference_device, preference);
        assert!(Arc::ptr_eq(&later, &cached()));
        // The active job's original Arc still works after the cache is replaced.
        assert_eq!(
            active
                .analyze_rgb(&[], 0, 0, FacePolicy::default())
                .face_count,
            1
        );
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
