#[test]
fn set_covers_skips_applied_pick_without_rpc_and_force_reapplies() {
    let dir = TempDir::new().unwrap();
    let db_path = seed_cover_pick(dir.path(), "Alb", "aid-1", "u1", "pid1", "p1", Some("dk1"));
    let snapshot = find_cover_pick(&db_path, "pid1");
    let db = SyncDatabase::open(&db_path).unwrap();
    assert!(
        db.albums
            .mark_cover_applied(&snapshot, "aid-1", "mk1")
            .unwrap()
    );
    drop(db);

    let backend = Arc::new(MockFeMaintenanceBackend::default());
    let gp = mock_gp_client(&backend);

    let dry = set_covers_with_client(&db_path, &[], true, Some(&gp), "", false).unwrap();
    assert_eq!(dry.planned.len(), 1);
    assert_eq!(dry.skipped.len(), 1);
    assert!(!dry.has_failures());

    let skipped_run = set_covers_with_client(&db_path, &[], false, Some(&gp), "", false).unwrap();
    assert_eq!(skipped_run.planned.len(), 1);
    assert_eq!(skipped_run.applied.len(), 0);
    assert_eq!(skipped_run.skipped.len(), 1);
    assert_eq!(backend.collection_pages.load(Ordering::SeqCst), 0);
    assert!(backend.set_covers.lock().unwrap().is_empty());

    let progress_log: Arc<Mutex<Vec<(usize, usize, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&progress_log);
    let progress: &(dyn Fn(usize, usize, &str) + Send + Sync) =
        &move |done: usize, total: usize, album: &str| {
            sink.lock().unwrap().push((done, total, album.to_owned()));
        };
    let forced = set_covers_with_client_and_progress(
        &db_path,
        &[],
        false,
        Some(&gp),
        "",
        false,
        None,
        true,
        Some(progress),
    )
    .unwrap();
    assert_eq!(forced.applied.len(), 1);
    assert_eq!(forced.skipped.len(), 0);
    assert!(backend.collection_pages.load(Ordering::SeqCst) >= 2);
    assert_eq!(
        *backend.set_covers.lock().unwrap(),
        vec![("aid-1".to_owned(), "mk1".to_owned(), "dk1".to_owned())]
    );
    assert_eq!(
        *progress_log.lock().unwrap(),
        vec![(1, 1, "Alb".to_owned())]
    );
}

#[test]
fn set_covers_applied_pick_with_last_error_is_reapplied() {
    let dir = TempDir::new().unwrap();
    let db_path = seed_cover_pick(dir.path(), "Alb", "aid-1", "u1", "pid1", "p1", Some("dk1"));
    let snapshot = find_cover_pick(&db_path, "pid1");
    let db = SyncDatabase::open(&db_path).unwrap();
    assert!(
        db.albums
            .mark_cover_applied(&snapshot, "aid-1", "mk1")
            .unwrap()
    );
    drop(db);
    let applied_snapshot = find_cover_pick(&db_path, "pid1");
    let db = SyncDatabase::open(&db_path).unwrap();
    assert!(
        db.albums
            .mark_cover_failed(&applied_snapshot, "boom")
            .unwrap()
    );
    drop(db);

    let backend = Arc::new(MockFeMaintenanceBackend::default());
    let gp = mock_gp_client(&backend);
    let run = set_covers_with_client(&db_path, &[], false, Some(&gp), "", false).unwrap();
    assert_eq!(run.applied.len(), 1);
    assert_eq!(run.skipped.len(), 0);
    assert_eq!(backend.set_covers.lock().unwrap().len(), 1);
}

#[test]
fn set_covers_missing_or_blank_dedup_key_never_scans() {
    let dir = TempDir::new().unwrap();
    let db_path = seed_cover_pick(dir.path(), "AlbA", "aid-a", "u1", "pid-a", "p-a", None);
    let _ = seed_cover_pick(
        dir.path(),
        "AlbB",
        "aid-b",
        "u2",
        "pid-b",
        "p-b",
        Some("   "),
    );

    let backend = Arc::new(MockFeMaintenanceBackend::default());
    let gp = mock_gp_client(&backend);
    let run = set_covers_with_client(&db_path, &[], false, Some(&gp), "", false).unwrap();
    assert_eq!(run.planned.len(), 0);
    assert_eq!(run.applied.len(), 0);
    assert_eq!(run.unresolved.len(), 2);
    assert!(
        run.unresolved
            .iter()
            .all(|msg| msg.contains("no dedup_key"))
    );
    assert!(run.has_failures());
    assert_eq!(backend.collection_pages.load(Ordering::SeqCst), 0);
    assert!(backend.set_covers.lock().unwrap().is_empty());
}

#[test]
fn set_covers_parallel_auth_abort_flushes_completed_stamps() {
    let dir = TempDir::new().unwrap();
    let db_path = seed_cover_pick(
        dir.path(),
        "AlbOk1",
        "aid-ok1",
        "u1",
        "pid-ok1",
        "p-ok1",
        Some("dk1"),
    );
    let _ = seed_cover_pick(
        dir.path(),
        "AlbOk2",
        "aid-ok2",
        "u2",
        "pid-ok2",
        "p-ok2",
        Some("dk1"),
    );
    let _ = seed_cover_pick(
        dir.path(),
        "AlbAuth",
        "aid-auth",
        "u3",
        "pid-auth",
        "p-auth",
        Some("dk1"),
    );

    let backend = Arc::new(MockFeMaintenanceBackend {
        auth_fail_cover_album: Mutex::new(Some("aid-auth".to_owned())),
        gated_collection_album: Mutex::new(Some("aid-auth".to_owned())),
        ..MockFeMaintenanceBackend::default()
    });
    let gp = mock_gp_client(&backend);
    let res = set_covers_with_client(&db_path, &[], false, Some(&gp), "", false);
    let err = res.unwrap_err();
    assert!(err.is_google_auth_expired());
    assert!(matches!(
        err,
        w2g_sync::maint::MaintError::ApplyIncomplete { applied: 2, .. }
    ));

    let db = w2g_db::ReadOnlyDb::open(&db_path).unwrap();
    let covers = db.query_album_covers(None).unwrap();
    let by_pid = |pid: &str| {
        covers
            .iter()
            .find(|row| row.pid == pid)
            .expect("seeded pick")
            .clone()
    };
    assert_eq!(by_pid("pid-ok1").applied_cover_id.as_deref(), Some("mk1"));
    assert_eq!(by_pid("pid-ok2").applied_cover_id.as_deref(), Some("mk1"));
    assert!(by_pid("pid-auth").applied_cover_id.is_none());
    assert!(by_pid("pid-auth").last_error.is_none());
}

#[test]
fn set_covers_progress_counts_every_pending_cover_once() {
    let dir = TempDir::new().unwrap();
    let db_path = seed_cover_pick(
        dir.path(),
        "AlbP1",
        "aid-p1",
        "u1",
        "pid-p1",
        "p-p1",
        Some("dk1"),
    );
    let _ = seed_cover_pick(
        dir.path(),
        "AlbP2",
        "aid-p2",
        "u2",
        "pid-p2",
        "p-p2",
        Some("dk1"),
    );
    let _ = seed_cover_pick(
        dir.path(),
        "AlbP3",
        "aid-p3",
        "u3",
        "pid-p3",
        "p-p3",
        Some("dk1"),
    );

    let backend = Arc::new(MockFeMaintenanceBackend::default());
    let gp = mock_gp_client(&backend);
    let progress_log: Arc<Mutex<Vec<(usize, usize)>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&progress_log);
    let progress: &(dyn Fn(usize, usize, &str) + Send + Sync) =
        &move |done: usize, total: usize, _album: &str| {
            sink.lock().unwrap().push((done, total));
        };
    let run = set_covers_with_client_and_progress(
        &db_path,
        &[],
        false,
        Some(&gp),
        "",
        false,
        None,
        false,
        Some(progress),
    )
    .unwrap();
    assert_eq!(run.applied.len(), 3);
    let mut dones: Vec<usize> = progress_log
        .lock()
        .unwrap()
        .iter()
        .map(|(done, _total)| *done)
        .collect();
    dones.sort_unstable();
    assert_eq!(dones, vec![1, 2, 3]);
    assert!(
        progress_log
            .lock()
            .unwrap()
            .iter()
            .all(|(_done, total)| *total == 3)
    );
}

#[test]
fn set_covers_pre_set_stop_interrupts_without_rpc() {
    let dir = TempDir::new().unwrap();
    let db_path = seed_cover_pick(dir.path(), "Alb", "aid-1", "u1", "pid1", "p1", Some("dk1"));

    let backend = Arc::new(MockFeMaintenanceBackend::default());
    let gp = mock_gp_client(&backend);
    let stop = StopEvent::new();
    stop.set();
    let res = set_covers_with_client_and_progress(
        &db_path,
        &[],
        false,
        Some(&gp),
        "",
        false,
        Some(&stop),
        false,
        None,
    );
    assert!(matches!(
        res,
        Err(w2g_sync::maint::MaintError::StoppedBeforeApply(
            "Cover update"
        ))
    ));
    assert_eq!(backend.collection_pages.load(Ordering::SeqCst), 0);
    assert!(find_cover_pick(&db_path, "pid1").applied_cover_id.is_none());
}
