#[test]
fn album_repair_ignores_unknown_item_in_superseded_shard() {
    let dir = TempDir::new().unwrap();
    let (db_path, backend) = seed_split_album_fixture(dir.path());
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);
    let db = SyncDatabase::open(&db_path).unwrap();
    let run_ctx = |force_rebuild: bool| RepairRunCtx {
        gp_client: &gp,
        db: &db,
        owner: "test-owner",
        stop_event: None,
        threshold: 4,
        force_rebalance: true,
        force_rebuild,
    };
    repair_album_now(&run_ctx(false), "Album Mẫu", "test")
        .unwrap()
        .unwrap();
    let created = backend.created.lock().unwrap().clone();
    assert_eq!(created.len(), 2);
    let superseded_id = created[1].1.clone();
    backend
        .collections
        .lock()
        .unwrap()
        .get_mut(&superseded_id)
        .unwrap()
        .push(("web-pid-mk-unknown".to_owned(), "dk-unknown".to_owned()));

    let plan = repair_album_now(&run_ctx(true), "Album Mẫu", "test")
        .unwrap()
        .unwrap();
    assert_eq!(plan.new_shards.len(), 2);

    // Owner decision (2026-12-11): items present only remotely (absent
    // from state.sqlite3) are not preserved across a split; their album
    // membership is discarded with the superseded shell (the library
    // photo itself is unaffected). This pins the relist-skip semantics:
    // with an unchanged DB snapshot the relist does not run.
    let collections = backend.collections.lock().unwrap().clone();
    let primary_items = &collections["old-primary"];
    assert!(
        !primary_items
            .iter()
            .any(|(photo_id, _)| photo_id.contains("mk-unknown")),
        "unknown remote-only item must not be copied to primary: {primary_items:?}"
    );
    assert!(
        backend
            .removed
            .lock()
            .unwrap()
            .iter()
            .any(|ids| ids.contains(&superseded_id)),
        "superseded shard was not deleted"
    );
}

#[test]
fn album_repair_keeps_clean_verified_shard_without_recreating_it() {
    use w2g_core::datetime::display_year_start_unix_secs;
    use w2g_db::ReadOnlyDb;

    let dir = TempDir::new().unwrap();
    let (db_path, backend) = seed_split_album_fixture(dir.path());
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);
    let db = SyncDatabase::open(&db_path).unwrap();
    let run_ctx = || RepairRunCtx {
        gp_client: &gp,
        db: &db,
        owner: "test-owner",
        stop_event: None,
        threshold: 4,
        force_rebalance: true,
        force_rebuild: false,
    };
    repair_album_now(&run_ctx(), "Album Mẫu", "test")
        .unwrap()
        .unwrap();
    let created_first = backend.created.lock().unwrap().clone();
    assert_eq!(created_first.len(), 2);

    // A 2023 photo lands in the primary, changing the 2022 range but
    // leaving the 2018-2020 range (and its clean physical count) intact.
    let db2 = SyncDatabase::open(&db_path).unwrap();
    let mut rec = PhotoRecord::new("p_2023", "post_2023", PhotoStatus::Uploaded);
    rec.taken_ts = Some(display_year_start_unix_secs(2023).unwrap() as f64 + 100.0);
    rec.media_key = Some("mk-2023".to_owned());
    rec.dedup_key = Some("dk-2023".to_owned());
    let post_ids = vec!["post_2023".to_owned()];
    db2.photos
        .record_batch_sync(
            "u1",
            1,
            &post_ids,
            &[rec],
            Some("Album Mẫu"),
            &[PostRecord::new("post_2023")],
        )
        .unwrap();
    drop(db2);
    backend
        .collections
        .lock()
        .unwrap()
        .get_mut("old-primary")
        .unwrap()
        .push(("web-pid-mk-2023".to_owned(), "dk-2023".to_owned()));

    let plan = repair_album_now(&run_ctx(), "Album Mẫu", "test")
        .unwrap()
        .unwrap();
    assert_eq!(plan.new_shards.len(), 2);

    let created_after = backend.created.lock().unwrap().clone();
    assert_eq!(
        created_after.len(),
        3,
        "verified shard must not be recreated: {created_after:?}"
    );
    assert_eq!(created_after[2].0, "Album Mẫu 2022\u{2013}2023");
    let ro = ReadOnlyDb::open(&db_path).unwrap();
    let shards = ro.get_album_shards("Album Mẫu").unwrap();
    let shard_2018 = shards
        .iter()
        .find(|s| s.start_year == 2018)
        .expect("2018 shard exists");
    assert_eq!(shard_2018.album_id, created_first[0].1);
}

#[test]
fn year_shard_split_leaves_covers_to_the_remap_and_apply_pass() {
    use w2g_core::datetime::display_year_start_unix_secs;
    use w2g_db::{ReadOnlyDb, SyncDatabase};

    // 1. A split never probes or restores the remote primary cover.
    let dir_remote = TempDir::new().unwrap();
    let (_settings_r, db_r) = temp_settings_and_db(
        dir_remote.path(),
        vec![("AlbumRemote".to_owned(), vec!["u1".to_owned()])],
    );
    let db_path_r = db_r.db_path.clone();
    db_r.albums.set_album_id("AlbumRemote", "old-p").unwrap();
    let mut recs = Vec::new();
    let mut pids = Vec::new();
    let mut posts = Vec::new();
    for (idx, (pid, yr, mk)) in [
        ("r1", 2019, "mk-r1"),
        ("r2", 2020, "mk-r2"),
        ("r3", 2024, "mk-r3"),
        ("r4", 2025, "mk-r4"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut rec = PhotoRecord::new(pid, format!("rp_{idx}"), PhotoStatus::Uploaded);
        rec.taken_ts = Some(display_year_start_unix_secs(yr).unwrap() as f64 + 100.0);
        rec.media_key = Some(mk.to_owned());
        recs.push(rec);
        pids.push(format!("rp_{idx}"));
        posts.push(PostRecord::new(format!("rp_{idx}")));
    }
    db_r.photos
        .record_batch_sync("u1", 1, &pids, &recs, Some("AlbumRemote"), &posts)
        .unwrap();
    drop(db_r);

    let backend_r = Arc::new(SplitMockBackend::new());
    backend_r.collections.lock().unwrap().insert(
        "old-p".to_owned(),
        vec![("web-pid-mk-r4".to_owned(), "dk".to_owned())],
    );
    backend_r
        .covers
        .lock()
        .unwrap()
        .insert("old-p".to_owned(), "web-pid-mk-r4".to_owned());
    let dyn_r: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend_r);
    let gp_r = GPhotosClient::with_backend("auth=mock", dyn_r).with_retry_sleeps(false);

    let sum_r = split_albums_pass_with_client(
        &db_path_r,
        &[],
        3,
        false,
        false,
        false,
        Some(&gp_r),
        "",
        false,
        None,
    )
    .unwrap();
    assert_eq!(sum_r.split_count, 1);
    assert_eq!(*backend_r.set_covers.lock().unwrap(), Vec::new());

    // 2. A stored pick moves into an archive shard -> its applied state is cleared.
    let dir_arch = TempDir::new().unwrap();
    let (db_path_a, backend_a) = seed_split_album_fixture(dir_arch.path());
    let db_a = SyncDatabase::open(&db_path_a).unwrap();
    let arch_pick = db_a.albums.set_cover_pick("u1", "p_2018").unwrap().unwrap();
    assert!(
        db_a.albums
            .mark_cover_applied(&arch_pick, "old-primary", "cover-arch")
            .unwrap()
    );
    drop(db_a);
    let dyn_a: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend_a);
    let gp_a = GPhotosClient::with_backend("auth=mock", dyn_a).with_retry_sleeps(false);
    split_albums_pass_with_client(
        &db_path_a,
        &[],
        4,
        false,
        false,
        false,
        Some(&gp_a),
        "",
        false,
        None,
    )
    .unwrap();
    assert_eq!(*backend_a.set_covers.lock().unwrap(), Vec::new());
    assert!(
        ReadOnlyDb::open(&db_path_a)
            .unwrap()
            .query_album_covers(None)
            .unwrap()
            .iter()
            .all(|row| row.applied_cover_id.is_none())
    );
}

#[test]
fn album_repair_accepts_a_resolved_shard_at_capacity() {
    use w2g_core::datetime::display_year_start_unix_secs;
    use w2g_gphotos::rpc::client::ALBUM_ITEM_LIMIT;

    let dir = TempDir::new().unwrap();
    let album = "Capacity";
    let uid = "u-capacity";
    let (_settings, db) =
        temp_settings_and_db(dir.path(), vec![(album.to_owned(), vec![uid.to_owned()])]);
    // A single old year fills an entire shard; the newer year stays primary.
    // Both rows and resolved media keys are distinct, so the execution-time
    // payload reaches the exact cap instead of merely the planner's count.
    let old_ts = display_year_start_unix_secs(2023).unwrap() as f64 + 100.0;
    let new_ts = display_year_start_unix_secs(2025).unwrap() as f64 + 100.0;
    let mut records = Vec::with_capacity(ALBUM_ITEM_LIMIT + 1);
    for i in 0..ALBUM_ITEM_LIMIT {
        let mut rec = PhotoRecord::new(format!("p-{i}"), "old-post", PhotoStatus::Uploaded);
        rec.taken_ts = Some(old_ts);
        rec.media_key = Some(format!("mk-{i}"));
        rec.dedup_key = Some(format!("dk-{i}"));
        records.push(rec);
    }
    let mut newest = PhotoRecord::new("newest", "new-post", PhotoStatus::Uploaded);
    newest.taken_ts = Some(new_ts);
    newest.media_key = Some("mk-newest".to_owned());
    newest.dedup_key = Some("dk-newest".to_owned());
    records.push(newest);
    db.photos
        .record_batch_sync(
            uid,
            1,
            &["old-post", "new-post"],
            &records,
            Some(album),
            &[PostRecord::new("old-post"), PostRecord::new("new-post")],
        )
        .unwrap();

    // No saved primary binding: exercise reconstruction against an entirely
    // in-memory backend without a large historical collection to relist/remove.
    let backend = Arc::new(SplitMockBackend::new());
    let gp = GPhotosClient::with_backend("auth=mock", Arc::<SplitMockBackend>::clone(&backend))
        .with_retry_sleeps(false);
    let plan = repair_album_now(
        &RepairRunCtx {
            gp_client: &gp,
            db: &db,
            owner: "test-capacity",
            stop_event: None,
            threshold: ALBUM_ITEM_LIMIT,
            force_rebalance: false,
            force_rebuild: false,
        },
        album,
        "test",
    )
    .unwrap()
    .expect("a full year fits in one shard");
    assert_eq!(plan.new_shards.len(), 1);
    assert_eq!(plan.new_shards[0].count, ALBUM_ITEM_LIMIT);
    assert_eq!(plan.new_primary_uploaded, 1);
    let shard_id = plan.new_shards[0].album_id.as_deref().unwrap();
    let primary_id = plan.new_primary_album_id.as_deref().unwrap();
    let collections = backend.collections.lock().unwrap();
    assert_eq!(collections[shard_id].len(), ALBUM_ITEM_LIMIT);
    let keys: std::collections::HashSet<_> = collections[shard_id]
        .iter()
        .map(|(_, key)| key.as_str())
        .collect();
    assert_eq!(keys.len(), ALBUM_ITEM_LIMIT);
    assert!(keys.contains("dk-0"));
    assert!(keys.contains(format!("dk-{}", ALBUM_ITEM_LIMIT - 1).as_str()));
    assert_eq!(
        collections[primary_id],
        vec![mock_collection_entry(primary_id, "mk-newest")]
    );
    drop(collections);
    assert_eq!(
        db.albums.get_album_id(album).unwrap().as_deref(),
        Some(primary_id)
    );
    assert_eq!(
        db.albums.get_album_shards(album).unwrap()[0].album_id,
        shard_id
    );
    assert_eq!(
        db.repair_jobs.physical_state(shard_id).unwrap(),
        (Some(i64::try_from(ALBUM_ITEM_LIMIT).unwrap()), false)
    );
}

#[test]
fn album_split_retries_failing_add_media_chunk_without_creating_orphan_album() {
    use w2g_core::datetime::display_year_start_unix_secs;

    let dir = TempDir::new().unwrap();
    let (_settings, db) = temp_settings_and_db(
        dir.path(),
        vec![("BigAlb".to_owned(), vec!["u1".to_owned()])],
    );
    db.albums.set_album_id("BigAlb", "orig-primary").unwrap();

    let ts_2023 = display_year_start_unix_secs(2023).unwrap() as f64 + 100.0;
    let ts_2025 = display_year_start_unix_secs(2025).unwrap() as f64 + 100.0;
    let mut records = Vec::with_capacity(515);
    for i in 0..505 {
        let mut rec = PhotoRecord::new(format!("p23_{i}"), "post23", PhotoStatus::Uploaded);
        rec.taken_ts = Some(ts_2023 + f64::from(i));
        rec.media_key = Some(format!("mk-23-{i}"));
        rec.dedup_key = Some(format!("dk-23-{i}"));
        records.push(rec);
    }
    for i in 0..10 {
        let mut rec = PhotoRecord::new(format!("p25_{i}"), "post25", PhotoStatus::Uploaded);
        rec.taken_ts = Some(ts_2025 + f64::from(i));
        rec.media_key = Some(format!("mk-25-{i}"));
        rec.dedup_key = Some(format!("dk-25-{i}"));
        records.push(rec);
    }
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post23", "post25"],
            &records,
            Some("BigAlb"),
            &[PostRecord::new("post23"), PostRecord::new("post25")],
        )
        .unwrap();

    let backend = Arc::new(SplitMockBackend::new());
    backend
        .collections
        .lock()
        .unwrap()
        .insert("orig-primary".to_owned(), Vec::new());
    backend
        .add_media_results
        .lock()
        .unwrap()
        .push_back(Err(RpcError::HttpStatus {
            status: 503,
            url: String::new(),
            body: String::new(),
            retry_after: None,
        }));
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);

    let plan = repair_album_now(
        &RepairRunCtx {
            gp_client: &gp,
            db: &db,
            owner: "test-owner",
            stop_event: None,
            threshold: 510,
            force_rebalance: false,
            force_rebuild: false,
        },
        "BigAlb",
        "test",
    )
    .unwrap()
    .expect("split executed");
    assert_eq!(plan.new_shards.len(), 1);
    let shard_id = plan.new_shards[0].album_id.as_deref().unwrap();

    // Only 1 create_album call (the shard); the primary is reconciled in place
    // and never recreated, so no duplicate orphan shell can appear.
    let created = backend.created.lock().unwrap();
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].0, "BigAlb 2023");
    assert_eq!(created[0].2.len(), 500);

    // Chunk #2 (5 items) was retried on the same shard_id and succeeded.
    let add_calls = backend.add_media_calls.lock().unwrap();
    assert_eq!(
        *add_calls,
        vec![(shard_id.to_owned(), 5), (shard_id.to_owned(), 5)]
    );
    assert_eq!(backend.collections.lock().unwrap()[shard_id].len(), 505);
}

#[test]
fn album_split_cleans_up_incomplete_shell_when_add_media_chunk_exhausts_retries() {
    use w2g_core::datetime::display_year_start_unix_secs;

    let dir = TempDir::new().unwrap();
    let (_settings, db) = temp_settings_and_db(
        dir.path(),
        vec![("BigAlbFail".to_owned(), vec!["u1".to_owned()])],
    );
    db.albums
        .set_album_id("BigAlbFail", "orig-primary")
        .unwrap();

    let ts_2023 = display_year_start_unix_secs(2023).unwrap() as f64 + 100.0;
    let ts_2025 = display_year_start_unix_secs(2025).unwrap() as f64 + 100.0;
    let mut records = Vec::with_capacity(515);
    for i in 0..505 {
        let mut rec = PhotoRecord::new(format!("p23_{i}"), "post23", PhotoStatus::Uploaded);
        rec.taken_ts = Some(ts_2023 + f64::from(i));
        rec.media_key = Some(format!("mk-23-{i}"));
        rec.dedup_key = Some(format!("dk-23-{i}"));
        records.push(rec);
    }
    for i in 0..10 {
        let mut rec = PhotoRecord::new(format!("p25_{i}"), "post25", PhotoStatus::Uploaded);
        rec.taken_ts = Some(ts_2025 + f64::from(i));
        rec.media_key = Some(format!("mk-25-{i}"));
        rec.dedup_key = Some(format!("dk-25-{i}"));
        records.push(rec);
    }
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post23", "post25"],
            &records,
            Some("BigAlbFail"),
            &[PostRecord::new("post23"), PostRecord::new("post25")],
        )
        .unwrap();

    let backend = Arc::new(SplitMockBackend::new());
    backend
        .collections
        .lock()
        .unwrap()
        .insert("orig-primary".to_owned(), Vec::new());
    for _ in 0..3 {
        backend
            .add_media_results
            .lock()
            .unwrap()
            .push_back(Err(RpcError::HttpStatus {
                status: 404,
                url: String::new(),
                body: String::new(),
                retry_after: None,
            }));
    }
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);

    let err = repair_album_now(
        &RepairRunCtx {
            gp_client: &gp,
            db: &db,
            owner: "test-owner",
            stop_event: None,
            threshold: 510,
            force_rebalance: false,
            force_rebuild: false,
        },
        "BigAlbFail",
        "test",
    )
    .unwrap_err();
    assert!(err.to_string().contains("404"), "err={err}");

    // Shard shell was created once, failed 3 times on chunk #2, and was cleaned up immediately.
    let created = backend.created.lock().unwrap();
    assert_eq!(created.len(), 1);
    let orphan_id = created[0].1.clone();
    assert_eq!(backend.add_media_calls.lock().unwrap().len(), 3);
    assert_eq!(*backend.removed.lock().unwrap(), vec![vec![orphan_id]]);
}
