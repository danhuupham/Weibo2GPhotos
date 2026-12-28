#[test]
fn set_sort_order_retries_the_replacement_after_a_binding_changes_during_rpc() {
    for is_shard in [false, true] {
        let dir = TempDir::new().unwrap();
        let (_, db) = temp_settings_and_db(dir.path(), vec![]);
        let album = "Sort fixture";
        if is_shard {
            db.albums.set_album_id(album, "primary").unwrap();
            db.albums.mark_sorted(album).unwrap();
        }
        let set_binding = move |db: &SyncDatabase, id: &str| {
            if is_shard {
                db.albums.upsert_album_shard(album, 2015, 2020, id, false)
            } else {
                db.albums.set_album_id(album, id)
            }
            .unwrap();
        };
        set_binding(&db, "original");

        let backend = Arc::new(MockFeMaintenanceBackend::default());
        let peer = Arc::clone(&db);
        *backend.after_reorder.lock().unwrap() =
            Some(Box::new(move || set_binding(&peer, "replacement")));
        let gp = mock_gp_client(&backend);
        let run = || set_sort_order_with_client(&db.db_path, &[], false, Some(&gp), "", false);
        let first = run().unwrap();
        let retry = run().unwrap();
        let settled = run().unwrap();

        assert_eq!(
            *backend.reordered.lock().unwrap(),
            [
                ("original".to_owned(), true),
                ("replacement".to_owned(), true)
            ],
            "the replacement must not inherit the previous binding's success"
        );
        assert!(first.has_failures());
        assert_eq!(first.updated, Vec::<String>::new());
        assert_eq!(first.failed.len(), 1);
        assert_eq!(retry.updated, first.failed);
        assert!(!retry.has_failures());
        assert_eq!(settled.targets, Vec::<(String, String)>::new());
        assert!(!settled.has_failures());
    }
}

#[test]
fn set_covers_resolves_shard_picks_to_shard_albums() {
    let dir = TempDir::new().unwrap();
    let (_, db) = temp_settings_and_db(dir.path(), vec![]);
    let db_path = db.db_path.clone();

    db.albums.set_album_id("Sharded", "gp-primary").unwrap();
    db.albums
        .upsert_album_shard("Sharded", 2015, 2020, "gp-shard-2015", false)
        .unwrap();

    let taken_ts = w2g_core::datetime::display_year_start_unix_secs(2018).unwrap() as f64 + 100.0;
    let mut rec = PhotoRecord::new("pid-shard", "p-shard", PhotoStatus::Uploaded);
    rec.taken_ts = Some(taken_ts);
    rec.media_key = Some("mk-shard".to_owned());
    rec.dedup_key = Some("dk-shard".to_owned());
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["p-shard".to_owned()],
            &[rec],
            Some("Sharded"),
            &[PostRecord::new("p-shard")],
        )
        .unwrap();
    let picked = db
        .albums
        .set_cover_pick("u1", "pid-shard")
        .unwrap()
        .expect("pick shard target");
    assert_eq!(picked.start_year, 2015);
    drop(db);

    let dry = set_covers_with_client(&db_path, &[], true, None, "", false).unwrap();
    assert_eq!(dry.planned.len(), 1);
    assert_eq!(dry.planned[0].album_name, "Sharded 2015–2020");
    assert_eq!(dry.planned[0].album_id, "gp-shard-2015");
    assert_eq!(dry.planned[0].logical_album, "Sharded");
    assert!(!dry.planned[0].primary);
    assert_eq!(dry.unresolved, Vec::<String>::new());

    let scoped =
        set_covers_with_client(&db_path, &["Sharded".to_owned()], true, None, "", false).unwrap();
    assert_eq!(scoped.planned.len(), 1);
    assert_eq!(scoped.planned[0].album_id, "gp-shard-2015");
}

#[test]
fn headless_maintenance_dry_runs_live_mocks_and_helpers() {
    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
    settings.app_home = dir.path().to_path_buf();
    let db_path = db.db_path.clone();

    db.albums.set_album_id("Alb", "aid-1").unwrap();
    let mut rec = PhotoRecord::new("pid1", "p1", PhotoStatus::Uploaded);
    rec.media_key = Some("mk1".to_owned());
    rec.dedup_key = Some("dk1".to_owned());
    rec.filename = Some("u1-pp1-i01.jpg".to_owned());
    rec.photo_score = 91.0;
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["p1".to_owned()],
            &[rec],
            Some("Alb"),
            &[PostRecord::new("p1")],
        )
        .unwrap();
    db.albums.set_cover_pick("u1", "pid1").unwrap();
    drop(db);

    let backend = Arc::new(MockFeMaintenanceBackend::default());
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend);

    let cover_dry = set_covers_with_client(&db_path, &[], true, Some(&gp), "", false).unwrap();
    assert_eq!(cover_dry.planned.len(), 1);
    assert_eq!(cover_dry.unresolved.len(), 0);
    assert!(!cover_dry.has_failures());

    let no_match =
        set_covers_with_client(&db_path, &["Other".to_owned()], true, Some(&gp), "", false)
            .unwrap();
    assert!(no_match.no_matching_albums);
    assert!(no_match.has_failures());

    let cover_live =
        set_covers_with_client(&db_path, &["Alb".to_owned()], false, Some(&gp), "", false).unwrap();
    assert_eq!(cover_live.applied.len(), 1);
    assert_eq!(
        *backend.set_covers.lock().unwrap(),
        vec![("aid-1".to_owned(), "mk1".to_owned(), "dk1".to_owned())]
    );

    let sort_dry = set_sort_order_with_client(
        &db_path,
        &["Alb,NoSuch".to_owned()],
        true,
        Some(&gp),
        "",
        false,
    )
    .unwrap();
    assert_eq!(
        sort_dry.targets,
        vec![("Alb".to_owned(), "aid-1".to_owned())]
    );
    assert_eq!(sort_dry.missing_album_ids, vec!["NoSuch".to_owned()]);
    assert!(sort_dry.has_failures());

    let sort_live =
        set_sort_order_with_client(&db_path, &["Alb".to_owned()], false, Some(&gp), "", false)
            .unwrap();
    assert_eq!(sort_live.updated, vec!["Alb".to_owned()]);
    assert_eq!(
        *backend.reordered.lock().unwrap(),
        vec![("aid-1".to_owned(), true)]
    );

    assert_eq!(format_trash_note("receipt"), "search:receipt");
    assert!(!has_search_targets(&settings));
    let empty_trash =
        search_and_trash_pass_with_sleep(&settings, &db_path, Some(&gp), true, None, false)
            .unwrap();
    assert_eq!(empty_trash.sources_checked, 0);

    settings.search_trash.keywords = [("poster".to_owned(), KeywordScope::All)].into();
    let trashed_sum =
        search_and_trash_pass_with_sleep(&settings, &db_path, Some(&gp), false, None, false)
            .unwrap();
    assert_eq!(trashed_sum.matched, 1);
    assert_eq!(trashed_sum.trashed, 1);
    assert_eq!(*backend.trashed.lock().unwrap(), vec!["dk1".to_owned()]);

    let restored = restore_trash_pass_with_sleep(
        &settings.gp_auth_data,
        &db_path,
        Some(&gp),
        "poster",
        false,
        None,
        false,
    )
    .unwrap();
    assert_eq!(restored, 1);
    assert_eq!(*backend.restored.lock().unwrap(), vec!["dk1".to_owned()]);
}

#[test]
fn set_covers_continues_on_non_auth_error_and_restore_commits_per_batch() {
    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
    settings.app_home = dir.path().to_path_buf();
    let db_path = db.db_path.clone();

    db.albums.set_album_id("AlbFail", "aid-fail").unwrap();
    db.albums.set_album_id("AlbOk", "aid-ok").unwrap();
    let mut r_fail = PhotoRecord::new("pid-fail", "p-fail", PhotoStatus::Uploaded);
    r_fail.media_key = Some("mk1".to_owned());
    r_fail.dedup_key = Some("dk1".to_owned());
    r_fail.photo_score = 80.0;
    let mut r_ok = PhotoRecord::new("pid-ok", "p-ok", PhotoStatus::Uploaded);
    r_ok.media_key = Some("mk1".to_owned());
    r_ok.dedup_key = Some("dk1".to_owned());
    r_ok.photo_score = 85.0;
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["p-fail".to_owned()],
            &[r_fail],
            Some("AlbFail"),
            &[PostRecord::new("p-fail")],
        )
        .unwrap();
    db.photos
        .record_batch_sync(
            "u2",
            1,
            &["p-ok".to_owned()],
            &[r_ok],
            Some("AlbOk"),
            &[PostRecord::new("p-ok")],
        )
        .unwrap();

    let mut trashed_map = HashMap::new();
    let mut bin_keys = Vec::new();
    let mut posts = Vec::new();
    let mut photos = Vec::new();
    let mut pids = Vec::new();
    for i in 0..52 {
        let pid = format!("t-pid-{i}");
        let post_id = format!("t-post-{i}");
        let dk = format!("t-dk-{i}");
        let mut pr = PhotoRecord::new(&pid, &post_id, PhotoStatus::Uploaded);
        pr.dedup_key = Some(dk.clone());
        trashed_map.insert(dk.clone(), "search:undo-kw".to_owned());
        bin_keys.push(dk);
        pids.push(post_id.clone());
        posts.push(PostRecord::new(&post_id));
        photos.push(pr);
    }
    db.photos
        .record_batch_sync("u2", 1, &pids, &photos, Some("AlbOk"), &posts)
        .unwrap();
    assert_eq!(
        db.photos.mark_trashed_by_dedup_keys(&trashed_map).unwrap(),
        52
    );
    db.albums.set_cover_pick("u1", "pid-fail").unwrap();
    db.albums.set_cover_pick("u2", "pid-ok").unwrap();
    drop(db);

    let backend = Arc::new(MockFeMaintenanceBackend {
        fail_cover_album: Mutex::new(Some("aid-fail".to_owned())),
        fail_restore_on_call: Mutex::new(Some(2)),
        bin_keys: Mutex::new(bin_keys),
        ..MockFeMaintenanceBackend::default()
    });
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend);

    let cover_res = set_covers_with_client(&db_path, &[], false, Some(&gp), "", false).unwrap();
    assert_eq!(cover_res.applied.len(), 1);
    assert_eq!(cover_res.applied[0].album_name, "AlbOk");
    assert_eq!(cover_res.failed, vec!["AlbFail".to_owned()]);

    let restore_err = restore_trash_pass_with_sleep(
        &settings.gp_auth_data,
        &db_path,
        Some(&gp),
        "undo-kw",
        false,
        None,
        false,
    );
    assert!(restore_err.is_err());

    let db_check = w2g_db::ReadOnlyDb::open(&db_path).unwrap();
    let remaining = db_check
        .trashed_dedup_keys_with_note("search:undo-kw")
        .unwrap();
    // Batch 1 (50 items) committed before batch 2 (2 items) failed remotely.
    assert_eq!(remaining.len(), 2);
    assert_eq!(backend.restored.lock().unwrap().len(), 50);
    drop(db_check);
    check_partial_restore_retry(&settings, &gp, &backend, remaining);
}

fn check_partial_restore_retry(
    settings: &Settings,
    gp: &GPhotosClient,
    backend: &MockFeMaintenanceBackend,
    mut remaining: Vec<String>,
) {
    let first_batch = backend.restored.lock().unwrap().clone();
    let mut pending = backend.bin_keys.lock().unwrap().clone();
    pending.retain(|key| !first_batch.contains(key));
    pending.sort_unstable();
    remaining.sort_unstable();
    assert_eq!(remaining, pending);

    // Keep the stale bin listing intact: only local state excludes the
    // successfully persisted first batch from this retry.
    let before_retry = backend.restore_calls.load(Ordering::SeqCst);
    *backend.fail_restore_on_call.lock().unwrap() = None;
    assert_eq!(
        restore_test_source(settings, gp, "undo-kw", false).unwrap(),
        2
    );
    assert_eq!(
        backend.restore_calls.load(Ordering::SeqCst),
        before_retry + 1
    );
    let mut expected = first_batch;
    expected.extend(remaining);
    assert_eq!(*backend.restored.lock().unwrap(), expected);

    let db_check = w2g_db::ReadOnlyDb::open(&settings.db_path).unwrap();
    assert_eq!(
        db_check
            .trashed_dedup_keys_with_note("search:undo-kw")
            .unwrap(),
        Vec::<String>::new()
    );
    for key in &expected {
        assert!(
            db_check.has_uploaded_dedup_key(key).unwrap(),
            "restored key {key} must remain locally uploaded"
        );
    }
}

#[test]
fn interrupted_restore_preserves_committed_rows_and_retries_only_unfinished_keys() {
    use w2g_sync::maint::search_trash::restore_trash_sources_pass_with_sleep;

    let dir = TempDir::new().unwrap();
    let (settings, db) = temp_settings_and_db(dir.path(), vec![]);
    let keys: Vec<_> = (0..51).map(|i| format!("restore-{i:02}")).collect();
    for key in &keys {
        record_budget_fixture(&db, key, key);
    }
    let notes = keys
        .iter()
        .map(|key| (key.clone(), "search:undo".to_owned()))
        .collect();
    assert_eq!(db.photos.mark_trashed_by_dedup_keys(&notes).unwrap(), 51);
    drop(db);

    let stop = Arc::new(StopEvent::new());
    let backend = Arc::new(MockFeMaintenanceBackend {
        bin_keys: Mutex::new(keys.clone()),
        stop_after_restore: Some(Arc::clone(&stop)),
        ..MockFeMaintenanceBackend::default()
    });
    let gp = mock_gp_client(&backend);
    let sources = ["search:undo".to_owned()];
    let run = || {
        restore_trash_sources_pass_with_sleep(
            &settings.gp_auth_data,
            &settings.db_path,
            Some(&gp),
            &sources,
            false,
            Some(&stop),
            false,
        )
    };
    let ro = w2g_db::ReadOnlyDb::open(&settings.db_path).unwrap();
    let pending = || ro.trashed_dedup_keys_with_note("search:undo").unwrap();

    *backend.bin_keys.lock().unwrap() = vec!["unrelated".to_owned()];
    assert_eq!(
        run().unwrap(),
        0,
        "completed bin scan with no matching keys"
    );
    *backend.bin_keys.lock().unwrap() = keys.clone();
    stop.set();
    let before_listing = run();
    stop.clear();
    *backend.stop_bin_listing.lock().unwrap() = Some(Arc::clone(&stop));
    let during_listing = run();
    assert_eq!(backend.restore_calls.load(Ordering::SeqCst), 0);
    assert_eq!(pending(), keys);

    stop.clear();
    *backend.stop_bin_listing.lock().unwrap() = None;
    let partial = run();
    assert_eq!(backend.restored.lock().unwrap().as_slice(), &keys[..50]);
    assert_eq!(pending().as_slice(), &keys[50..]);
    assert!(
        matches!(
            &partial,
            Err(w2g_sync::maint::MaintError::RestoreApplyInterrupted { persisted: 50 })
        ),
        "{partial:?}"
    );
    assert!(matches!(
        before_listing,
        Err(w2g_sync::maint::MaintError::RestoreStoppedBeforeApply)
    ));
    assert!(matches!(
        during_listing,
        Err(w2g_sync::maint::MaintError::RestoreStoppedBeforeApply)
    ));

    // The fake bin remains stale and Stop fires again on the final successful batch.
    stop.clear();
    assert_eq!(run().unwrap(), 1);
    assert!(stop.is_set());
    assert_eq!(backend.restore_calls.load(Ordering::SeqCst), 2);
    assert_eq!(*backend.restored.lock().unwrap(), keys);
    assert_eq!(pending(), Vec::<String>::new());
    for key in &keys {
        assert!(ro.has_uploaded_dedup_key(key).unwrap());
    }

    stop.clear();
    assert_eq!(run().unwrap(), 0);
    assert_eq!(backend.restore_calls.load(Ordering::SeqCst), 2);
}
