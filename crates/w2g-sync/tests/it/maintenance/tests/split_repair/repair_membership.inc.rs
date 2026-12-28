#[test]
fn album_repair_copies_late_attach_from_old_primary_to_final_shard() {
    use w2g_db::ReadOnlyDb;

    let dir = TempDir::new().unwrap();
    let (db_path, backend) = seed_split_album_fixture(dir.path());
    *backend.late_inject.lock().unwrap() = Some(LateInject {
        collection_id: "old-primary".to_owned(),
        photo_id: "web-pid-mk-late-2019".to_owned(),
        dedup_key: "dk-late-2019".to_owned(),
        db_path: db_path.clone(),
        album_name: "Album Mẫu".to_owned(),
        uid: "u1".to_owned(),
        pid: "p_late".to_owned(),
        post_id: "post_late".to_owned(),
        year: 2019,
        media_key: "mk-late-2019".to_owned(),
    });
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);
    let db = SyncDatabase::open(&db_path).unwrap();
    let plan = repair_album_now(
        &RepairRunCtx {
            gp_client: &gp,
            db: &db,
            owner: "test-owner",
            stop_event: None,
            threshold: 4,
            force_rebalance: true,
            force_rebuild: false,
        },
        "Album Mẫu",
        "test",
    )
    .unwrap()
    .unwrap();
    assert_eq!(plan.new_shards.len(), 2);

    let ro = ReadOnlyDb::open(&db_path).unwrap();
    let shards = ro.get_album_shards("Album Mẫu").unwrap();
    let shard_2018 = shards
        .iter()
        .find(|s| s.start_year == 2018)
        .expect("2018 shard exists");
    let collections = backend.collections.lock().unwrap().clone();
    let shard_items = &collections[&shard_2018.album_id];
    assert!(
        shard_items.contains(&mock_collection_entry(&shard_2018.album_id, "mk-late-2019")),
        "late item not copied to final shard: {shard_items:?}"
    );
    let primary_items = &collections["old-primary"];
    assert!(
        primary_items
            .iter()
            .all(|(photo_id, _)| photo_id != "web-pid-mk-late-2019"),
        "late item still in primary: {primary_items:?}"
    );
}

fn seed_album_with_missing_dedup(dir: &Path, media_key: &str) -> Arc<SyncDatabase> {
    let (_, db) = temp_settings_and_db(dir, vec![("Album".into(), vec!["u1".into()])]);
    db.albums.set_album_id("Album", "primary").unwrap();
    let mut photos = [
        ("old", "2021-06-01T00:00:00Z"),
        ("b", "2021-12-31T16:15:00Z"),
        ("a", "2021-12-31T16:30:00Z"),
    ]
    .map(|(pid, time)| {
        let mut photo = make_uploaded_dedup_photo(pid, "post", &format!("dk-{pid}"));
        photo.taken_ts = Some(
            w2g_core::datetime::parse_offset_datetime(time)
                .unwrap()
                .timestamp() as f64,
        );
        photo
    });
    photos[2].media_key = Some(media_key.to_owned());
    photos[2].dedup_key = None;
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post"],
            &photos,
            Some("Album"),
            &[PostRecord::new("post")],
        )
        .unwrap();
    db
}

#[test]
fn repair_shards_rechecks_unchanged_destinations_and_verifies_detachments() {
    let dir = TempDir::new().unwrap();
    let (path, mut backend) = seed_split_album_fixture(dir.path());
    let db = SyncDatabase::open_existing(&path).unwrap();
    let album = "Album Mẫu";
    db.albums
        .upsert_album_shard(album, 2018, 2018, "archive", true)
        .unwrap();
    let seed = |backend: &SplitMockBackend| {
        backend.collections.lock().unwrap().insert(
            "archive".into(),
            vec![mock_collection_entry("archive", "mk-2018")],
        );
    };
    let apply = |backend: &Arc<SplitMockBackend>| {
        repair_shard_membership(&reuse_test_client(backend), &path, album, true, None)
    };
    seed(&backend);
    Arc::get_mut(&mut backend).unwrap().clear_after_listing = Some("archive");
    assert!(
        apply(&backend)
            .unwrap_err()
            .to_string()
            .contains("Unconfirmed")
    );
    assert!(backend.removed_items.lock().unwrap().is_empty());

    seed(&backend);
    let mock = Arc::get_mut(&mut backend).unwrap();
    mock.clear_after_listing = None;
    mock.ignore_removals = true;
    assert!(
        apply(&backend)
            .unwrap_err()
            .to_string()
            .contains("Unconfirmed")
    );
    assert_eq!(*backend.removed_items.lock().unwrap(), ["web-pid-mk-2018"]);
    assert_eq!(
        db.repair_jobs.physical_state("old-primary").unwrap(),
        (Some(6), true)
    );

    let mock = Arc::get_mut(&mut backend).unwrap();
    mock.ignore_removals = false;
    // Another client also empties the source after planning.
    mock.clear_after_listing = Some("old-primary");
    assert_eq!(apply(&backend).unwrap().removals, 1);
    assert_eq!(
        db.repair_jobs.physical_state("old-primary").unwrap(),
        (Some(0), false)
    );
    assert!(backend.add_media_calls.lock().unwrap().is_empty());
}

#[test]
fn repair_shards_verifies_the_destination_before_removing_a_duplicate_or_moving_a_photo() {
    let dir = TempDir::new().unwrap();
    let (path, backend) = seed_split_album_fixture(dir.path());
    let db = SyncDatabase::open_existing(&path).unwrap();
    db.albums
        .upsert_album_shard("Album Mẫu", 2018, 2018, "older", true)
        .unwrap();
    db.albums
        .upsert_album_shard("Album Mẫu", 2022, 2022, "newer", true)
        .unwrap();
    // 2018 is in both shards. 2022 is in the older shard only.
    let mut remote = backend.collections.lock().unwrap();
    remote
        .get_mut("old-primary")
        .unwrap()
        .retain(|(_, dk)| dk != "dk-2018" && dk != "dk-2022");
    remote.insert(
        "older".into(),
        vec![
            mock_collection_entry("older", "mk-2018"),
            mock_collection_entry("older", "mk-2022"),
        ],
    );
    remote.insert(
        "newer".into(),
        vec![
            mock_collection_entry("newer", "mk-2018"),
            mock_collection_entry("newer", "manual"),
        ],
    );
    drop(remote);
    let mut backend = Arc::into_inner(backend).unwrap();
    backend.page_size = 1;
    // Simulate a successful add RPC that did not actually add the photo.
    backend.page_override = Some(("newer", "2", json!([null, [], null])));
    let backend = Arc::new(backend);
    let gp = reuse_test_client(&backend);
    let run = |apply| repair_shard_membership(&gp, &path, "Album Mẫu", apply, None);
    let preview = run(false).unwrap();
    assert_eq!(
        (
            preview.additions,
            preview.removals,
            preview.duplicates,
            preview.untracked
        ),
        (1, 2, 1, 1)
    );
    assert!(backend.add_media_calls.lock().unwrap().is_empty());
    let error = run(true).unwrap_err().to_string();
    assert!(error.contains("Unconfirmed shard membership. No removals sent."));
    assert!(error.contains("Earlier changes may have applied"));
    assert!(error.contains("fresh read-only preview"));
    assert!(error.contains("without --apply"));
    assert!(backend.removed_items.lock().unwrap().is_empty());
    assert!(db.repair_jobs.physical_state("newer").unwrap().1);
    drop(gp);
    let mut backend = Arc::into_inner(backend).unwrap();
    backend.page_override = None;
    let stop = Arc::new(StopEvent::new());
    backend.stop_after_removal = Some(Arc::clone(&stop));
    let backend = Arc::new(backend);
    let gp = reuse_test_client(&backend);
    let err = repair_shard_membership(&gp, &path, "Album Mẫu", true, Some(&stop)).unwrap_err();
    assert!(err.to_string().contains("fresh read-only preview"));
    assert_eq!(
        *backend.removed_items.lock().unwrap(),
        ["older-pid-mk-2022"]
    );
    assert!(db.repair_jobs.physical_state("older").unwrap().1);
    assert!(db.repair_jobs.physical_state("newer").unwrap().1);

    let done = repair_shard_membership(&gp, &path, "Album Mẫu", true, None).unwrap();
    assert_eq!((done.additions, done.removals), (0, 1));
    assert_eq!(
        db.repair_jobs.physical_state("older").unwrap(),
        (Some(1), false)
    );
    assert_eq!(backend.add_media_calls.lock().unwrap().len(), 1);
    assert_eq!(
        *backend.removed_items.lock().unwrap(),
        ["older-pid-mk-2022", "newer-pid-mk-2018"]
    );
    assert!(backend.removed.lock().unwrap().is_empty());
    assert!(backend.created.lock().unwrap().is_empty());
    assert_eq!(
        db.repair_jobs.physical_state("newer").unwrap(),
        (Some(2), false)
    );
    let after = repair_shard_membership(&gp, &path, "Album Mẫu", false, None).unwrap();
    assert_eq!(
        (
            after.additions,
            after.removals,
            after.duplicates,
            after.untracked
        ),
        (0, 0, 0, 1)
    );
}

#[test]
fn album_repair_routes_a_shared_photo_only_to_its_newest_year() {
    let dir = TempDir::new().unwrap();
    let (path, backend) = seed_split_album_fixture(dir.path());
    let db = SyncDatabase::open_existing(path).unwrap();
    let mut older = make_uploaded_dedup_photo("repost", "post", "dk-2022");
    older.media_key = Some("mk-2022".into());
    older.taken_at = Some("2017-04-03T00:00:00Z".into());
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post"],
            &[older],
            Some("Album Mẫu"),
            &[PostRecord::new("post")],
        )
        .unwrap();
    let gp = reuse_test_client(&backend);
    let ctx = RepairRunCtx {
        threshold: 4,
        ..reuse_ctx(&gp, &db)
    };
    let preview = plan_album_split_ro(&db.read_view(), "Album Mẫu", 4, false)
        .unwrap()
        .unwrap();
    assert_eq!(
        (preview.total_uploaded, preview.previous_primary_uploaded),
        (6, 6)
    );
    assert_eq!(preview.new_shards[0].start_year, 2018);
    assert_eq!(preview.new_shards.iter().map(|s| s.count).sum::<usize>(), 3);
    repair_album_now(&ctx, "Album Mẫu", "test")
        .unwrap()
        .unwrap();
    assert_eq!(
        enqueue_drifted_album_repairs(&db, 4, None).unwrap(),
        Vec::<String>::new()
    );
    assert!(
        repair_album_now(&ctx, "Album Mẫu", "test")
            .unwrap()
            .is_none()
    );
    let shards = db.albums.get_album_shards("Album Mẫu").unwrap();
    let collections = backend.collections.lock().unwrap();
    let owners: Vec<_> = shards
        .iter()
        .filter(|s| {
            collections[&s.album_id]
                .iter()
                .any(|(_, dk)| dk == "dk-2022")
        })
        .map(|s| s.end_year)
        .collect();
    assert_eq!(owners, [2022]);
    assert!(
        !collections["old-primary"]
            .iter()
            .any(|(_, dk)| dk == "dk-2022")
    );
}

#[test]
fn album_repair_stops_when_a_new_repost_changes_the_destination() {
    let dir = TempDir::new().unwrap();
    let (path, backend) = seed_split_album_fixture(dir.path());
    *backend.late_inject.lock().unwrap() = Some(LateInject {
        collection_id: "old-primary".into(),
        photo_id: "web-pid-mk-2018".into(),
        dedup_key: "dk-2018".into(),
        db_path: path.clone(),
        album_name: "Album Mẫu".into(),
        uid: "u1".into(),
        pid: "repost".into(),
        post_id: "later".into(),
        year: 2025,
        media_key: "mk-2018".into(),
    });
    let db = SyncDatabase::open_existing(&path).unwrap();
    let gp = reuse_test_client(&backend);
    let ctx = RepairRunCtx {
        threshold: 4,
        ..reuse_ctx(&gp, &db)
    };
    let err = repair_album_now(&ctx, "Album Mẫu", "test").unwrap_err();
    assert!(err.to_string().contains("changed years"), "{err}");
    assert_eq!(db.albums.get_album_shards("Album Mẫu").unwrap(), Vec::new());
    assert!(backend.removed_items.lock().unwrap().is_empty());
}

#[test]
fn album_repair_can_split_with_a_confirmed_repost_waiting_for_space() {
    let dir = TempDir::new().unwrap();
    let (path, backend) = seed_split_album_fixture(dir.path());
    let db = SyncDatabase::open_existing(path).unwrap();
    let mut photo = PhotoRecord::new("repost", "later", PhotoStatus::Pending);
    photo.media_key = Some("mk-2018".into());
    photo.dedup_key = Some("dk-2018".into());
    photo.taken_at = Some("2025-02-01T00:00:00Z".into());
    db.photos
        .checkpoint_uploads(&[w2g_db::UploadCheckpoint {
            album_name: "Album Mẫu",
            uid: "u1",
            photo,
        }])
        .unwrap();
    let gp = reuse_test_client(&backend);
    let ctx = RepairRunCtx {
        threshold: 4,
        ..reuse_ctx(&gp, &db)
    };
    let plan = repair_album_now(&ctx, "Album Mẫu", "test")
        .unwrap()
        .unwrap();
    assert_eq!(plan.total_uploaded, 6);
    assert!(
        backend.collections.lock().unwrap()["old-primary"]
            .iter()
            .any(|(_, dk)| dk == "dk-2018")
    );
    assert!(db.photos.pending_upload("u1", "repost").unwrap().is_some());
}

#[test]
fn album_repair_detects_a_late_year_change_by_media_key_alone() {
    // The second case links the media-only row to another, newer media key.
    for (year, dk) in [(2025, "dk-a"), (2020, "dk-newer")] {
        let dir = TempDir::new().unwrap();
        let db = seed_album_with_missing_dedup(dir.path(), "mk-a");
        let mut newer = make_uploaded_dedup_photo("newer", "post", "dk-newer");
        newer.taken_at = Some("2024-02-01T00:00:00Z".into());
        db.photos
            .record_batch_sync(
                "u1",
                1,
                &["post"],
                &[newer],
                Some("Album"),
                &[PostRecord::new("post")],
            )
            .unwrap();
        let backend = Arc::new(SplitMockBackend::new());
        backend.collections.lock().unwrap().insert(
            "primary".into(),
            vec![
                mock_collection_entry("primary", "mk-old"),
                mock_collection_entry("primary", "mk-b"),
            ],
        );
        *backend.late_inject.lock().unwrap() = Some(LateInject {
            collection_id: "primary".into(),
            photo_id: "primary-pid-mk-a".into(),
            dedup_key: dk.into(),
            db_path: db.db_path.clone(),
            album_name: "Album".into(),
            uid: "u1".into(),
            pid: "repost".into(),
            post_id: "later".into(),
            year,
            media_key: "mk-a".into(),
        });
        let gp = reuse_test_client(&backend);
        let ctx = RepairRunCtx {
            threshold: 2,
            ..reuse_ctx(&gp, &db)
        };
        let err = repair_album_now(&ctx, "Album", "test").unwrap_err();
        assert!(err.to_string().contains("changed years"), "{err}");
        assert!(backend.removed_items.lock().unwrap().is_empty());
    }
}

#[test]
fn album_repair_retains_shared_primary_media_when_newest_row_lacks_dedup() {
    let dir = TempDir::new().unwrap();
    let db = seed_album_with_missing_dedup(dir.path(), "mk-b");
    let backend = Arc::new(SplitMockBackend::new());
    let shared = mock_collection_entry("primary", "mk-b");
    backend.collections.lock().unwrap().insert(
        "primary".into(),
        vec![mock_collection_entry("primary", "mk-old"), shared.clone()],
    );
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);
    let ctx = RepairRunCtx {
        gp_client: &gp,
        db: &db,
        owner: "test",
        stop_event: None,
        threshold: 2, // Three posts share two distinct library photos.
        force_rebalance: false,
        force_rebuild: false,
    };
    repair_album_now(&ctx, "Album", "test").unwrap().unwrap();
    assert_eq!(
        backend.collections.lock().unwrap()["primary"].as_slice(),
        std::slice::from_ref(&shared)
    );
    assert_eq!(
        db.repair_jobs.physical_state("primary").unwrap(),
        (Some(1), false)
    );
    let rebuild = RepairRunCtx {
        force_rebalance: true,
        force_rebuild: true,
        ..ctx
    };
    repair_album_now(&rebuild, "Album", "test")
        .unwrap()
        .unwrap();
    assert!(backend.add_media_calls.lock().unwrap().is_empty());
    assert_eq!(backend.collections.lock().unwrap()["primary"], [shared]);
    assert_eq!(
        db.repair_jobs.physical_state("primary").unwrap(),
        (Some(1), false)
    );
}

#[test]
fn album_repair_rejects_incomplete_primary_recount_before_swap() {
    for (bad_page, expected) in [
        (Value::Null, "Incomplete album listing"),
        (json!([null, [], "1"]), "Repeated album page token"),
        (json!([null, [], 42]), "Incomplete album listing"),
        (
            json!([null, [["id", [], "100", null]], null]),
            "Incomplete album listing",
        ),
    ] {
        let dir = TempDir::new().unwrap();
        let db = seed_album_with_missing_dedup(dir.path(), "mk-a");
        db.albums
            .upsert_album_shard("Album", 2021, 2021, "archive", false)
            .unwrap();
        // Only the recount after adding mk-a needs a second page of the primary.
        let backend = Arc::new(SplitMockBackend {
            page_size: 1,
            page_override: Some(("primary", "1", bad_page)),
            ..SplitMockBackend::new()
        });
        backend.collections.lock().unwrap().extend([
            (
                "archive".into(),
                vec![
                    mock_collection_entry("archive", "mk-old"),
                    mock_collection_entry("archive", "mk-a"),
                ],
            ),
            (
                "primary".into(),
                vec![mock_collection_entry("primary", "mk-b")],
            ),
        ]);
        let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
        let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);
        let ctx = RepairRunCtx {
            gp_client: &gp,
            db: &db,
            owner: "test",
            stop_event: None,
            threshold: 3,
            force_rebalance: true,
            force_rebuild: true,
        };
        let err = repair_album_now(&ctx, "Album", "test").unwrap_err();
        assert!(err.to_string().contains(expected), "{err}");
        assert_eq!(
            *backend.add_media_calls.lock().unwrap(),
            [("primary".into(), 1)]
        );
        assert_eq!(
            db.albums.get_album_shards("Album").unwrap()[0].album_id,
            "archive"
        );
        assert!(db.repair_jobs.physical_state("primary").unwrap().1);
        assert!(backend.removed.lock().unwrap().is_empty());
    }
}

#[test]
fn album_repair_preserves_membership_across_weibo_year_boundaries() {
    let dir = TempDir::new().unwrap();
    let (_, db) = temp_settings_and_db(dir.path(), vec![("Album".into(), vec!["u1".into()])]);
    db.albums.set_album_id("Album", "primary").unwrap();
    let photos = [
        ("a", "2021-12-31T16:30:00Z"),
        ("b", "2022-06-01T12:00:00Z"),
        ("c", "2022-12-31T16:30:00Z"),
        ("d", "2023-06-01T12:00:00Z"),
        ("e", "2023-06-02T12:00:00Z"),
    ]
    .map(|(pid, taken)| {
        let mut photo = make_uploaded_dedup_photo(pid, "post", &format!("dk-{pid}"));
        photo.taken_at = Some(taken.to_owned());
        photo
    });
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post"],
            &photos,
            Some("Album"),
            &[PostRecord::new("post")],
        )
        .unwrap();
    // Under UTC+7 the 2022 shard held b and c. In Weibo time it needs a and b.
    for year in [2021, 2022] {
        db.albums
            .upsert_album_shard("Album", year, year, &year.to_string(), false)
            .unwrap();
    }
    let backend = Arc::new(SplitMockBackend {
        page_size: 1,
        ..SplitMockBackend::new()
    });
    backend.collections.lock().unwrap().extend([
        (
            "2021".to_owned(),
            vec![mock_collection_entry("2021", "mk-a")],
        ),
        (
            "2022".to_owned(),
            vec![
                mock_collection_entry("2022", "mk-b"),
                mock_collection_entry("2022", "mk-c"),
            ],
        ),
        (
            "primary".to_owned(),
            vec![
                mock_collection_entry("primary", "mk-d"),
                mock_collection_entry("primary", "mk-e"),
            ],
        ),
    ]);
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);
    let mut ctx = RepairRunCtx {
        gp_client: &gp,
        db: &db,
        owner: "test",
        stop_event: None,
        threshold: 3,
        force_rebalance: true,
        force_rebuild: false,
    };
    let plan = repair_album_now(&ctx, "Album", "test").unwrap().unwrap();

    let mut collections = backend.collections.lock().unwrap();
    let primary = &collections["primary"];
    assert_eq!(
        primary,
        &[
            mock_collection_entry("primary", "mk-d"),
            mock_collection_entry("primary", "mk-e"),
            mock_collection_entry("primary", "mk-c")
        ]
    );
    let shard_id = plan.new_shards[0].album_id.as_ref().unwrap();
    let shard = &collections[shard_id];
    assert_eq!(shard.len(), 2);
    assert!(shard.contains(&mock_collection_entry(shard_id, "mk-a")));
    assert!(shard.contains(&mock_collection_entry(shard_id, "mk-b")));
    assert_eq!(
        db.repair_jobs.physical_state("primary").unwrap(),
        (Some(3), false)
    );
    // A duplicate across pages makes the listing unreliable. Abort before replacing any album.
    collections
        .get_mut("primary")
        .unwrap()
        .push(mock_collection_entry("primary", "mk-d"));
    drop(collections);
    ctx.force_rebuild = true;
    let err = repair_album_now(&ctx, "Album", "test").unwrap_err();
    assert!(err.to_string().contains("duplicate photo key"), "{err}");
    assert_eq!(backend.created.lock().unwrap().len(), 1);
    assert_eq!(
        &db.albums.get_album_shards("Album").unwrap()[0].album_id,
        shard_id
    );
}
