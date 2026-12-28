#[test]
fn album_split_aborts_when_an_item_cannot_be_resolved() {
    use w2g_db::SyncDatabase;

    let dir = TempDir::new().unwrap();
    let (db_path, backend) = seed_split_album_fixture(dir.path());
    // p_2020 has no stored media_key; make its dedup lookup miss remotely.
    backend
        .hash_to_mk
        .lock()
        .unwrap()
        .remove(&b"0123456789abcdef0120".to_vec());
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);
    let db = SyncDatabase::open(&db_path).unwrap();

    let err = repair_album_now(
        &RepairRunCtx {
            gp_client: &gp,
            db: &db,
            owner: "test-owner",
            stop_event: None,
            threshold: 4,
            force_rebalance: false,
            force_rebuild: false,
        },
        "Album Mẫu",
        "test",
    )
    .unwrap_err();
    assert!(err.to_string().contains("could not be resolved"), "{err}");
    // Nothing was switched or removed: the old primary album is intact.
    assert_eq!(
        db.albums.get_album_id("Album Mẫu").unwrap().as_deref(),
        Some("old-primary")
    );
    assert!(
        backend
            .collections
            .lock()
            .unwrap()
            .contains_key("old-primary")
    );
}

#[test]
fn year_shard_auto_rebalance_only_on_late_drift() {
    use w2g_core::datetime::display_year_start_unix_secs;
    use w2g_db::{ReadOnlyDb, SyncDatabase};

    let dir = TempDir::new().unwrap();
    let (db_path, backend) = seed_split_album_fixture(dir.path());
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);
    split_albums_pass_with_client(
        &db_path,
        &[],
        4,
        false,
        false,
        false,
        Some(&gp),
        "",
        false,
        None,
    )
    .unwrap();

    let db = SyncDatabase::open(&db_path).unwrap();
    assert_eq!(
        enqueue_drifted_album_repairs(&db, 4, None).unwrap().len(),
        0
    );

    let mut rec = PhotoRecord::new("p_2015", "post_2015", PhotoStatus::Uploaded);
    rec.taken_ts = Some(display_year_start_unix_secs(2015).unwrap() as f64 + 100.0);
    rec.media_key = Some("mk-2015".to_owned());
    rec.dedup_key = Some("dk-2015".to_owned());
    db.photos
        .record_batch_sync(
            "u1",
            2,
            &["post_2015".to_owned()],
            &[rec],
            Some("Album Mẫu"),
            &[PostRecord::new("post_2015".to_owned())],
        )
        .unwrap();

    assert_eq!(
        enqueue_drifted_album_repairs(&db, 4, None).unwrap(),
        vec!["Album Mẫu".to_owned()]
    );
    let summary = run_pending_repairs(&gp, &db, "test-owner", None, 4, 4).unwrap();
    assert_eq!(summary.plans.len(), 1);
    assert_eq!(
        summary.plans[0].new_shards[0].title,
        "Album Mẫu 2015\u{2013}2018"
    );
    assert_ne!(summary.plans[0].removed_album_ids.len(), 0);
    let ro = ReadOnlyDb::open(&db_path).unwrap();
    assert_eq!(ro.get_album_shards("Album Mẫu").unwrap().len(), 2);
}

#[test]
fn year_shard_pending_batch_year_is_included_in_rebalance_plan() {
    use w2g_db::SyncDatabase;

    let dir = TempDir::new().unwrap();
    let (db_path, backend) = seed_split_album_fixture(dir.path());
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);
    split_albums_pass_with_client(
        &db_path,
        &[],
        4,
        false,
        false,
        false,
        Some(&gp),
        "",
        false,
        None,
    )
    .unwrap();

    let db = SyncDatabase::open(&db_path).unwrap();
    // No committed 2015 item exists yet: a DB-only repair is a no-op.
    assert!(
        repair_album_now(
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
            "test"
        )
        .unwrap()
        .is_none()
    );
    // Once the 2015 item is committed, the repair replans from the DB snapshot
    // and produces a shard covering its year.
    let mut rec = PhotoRecord::new("p_2015", "post_2015", PhotoStatus::Uploaded);
    rec.taken_ts =
        Some(w2g_core::datetime::display_year_start_unix_secs(2015).unwrap() as f64 + 100.0);
    rec.media_key = Some("mk-2015".to_owned());
    rec.dedup_key = Some("dk-2015".to_owned());
    db.photos
        .record_batch_sync(
            "u1",
            2,
            &["post_2015".to_owned()],
            &[rec],
            Some("Album Mẫu"),
            &[PostRecord::new("post_2015".to_owned())],
        )
        .unwrap();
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
    assert_eq!(plan.new_shards[0].title, "Album Mẫu 2015\u{2013}2018");
}

#[test]
fn year_shard_live_split_rebalance_and_sort_order() {
    use w2g_db::ReadOnlyDb;

    let dir = TempDir::new().unwrap();
    let (db_path, backend) = seed_split_album_fixture(dir.path());
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);

    let ro = ReadOnlyDb::open(&db_path).unwrap();
    let inspected = inspect_album_shards(&ro, &[], None, true, 4).unwrap();
    assert_eq!(inspected.len(), 1);
    assert!(inspected[0].needs_split);
    assert_eq!(inspected[0].years.as_ref().unwrap().len(), 5);
    drop(ro);

    let split_sum = split_albums_pass_with_client(
        &db_path,
        &[],
        4,
        false,
        false,
        false,
        Some(&gp),
        "",
        false,
        None,
    )
    .unwrap();
    assert_eq!(split_sum.split_count, 1);
    assert_eq!(
        split_sum.plans[0].new_shards[0].title,
        "Album Mẫu 2018\u{2013}2020"
    );
    // Primary is reconciled in place: same album id, never recreated.
    assert_eq!(
        split_sum.plans[0].new_primary_album_id.as_deref(),
        Some("old-primary")
    );

    let created = backend.created.lock().unwrap().clone();
    assert_eq!(created.len(), 2);
    assert_eq!(created[0].0, "Album Mẫu 2018\u{2013}2020");
    assert_eq!(created[0].2.len(), 2);
    assert!(created[0].2.contains(&"mk-2020-rec".to_owned()));
    assert_eq!(created[1].0, "Album Mẫu 2022");
    assert_eq!(created[1].2, vec!["mk-2022".to_owned()]);
    assert!(
        created
            .iter()
            .flat_map(|(_, _, keys)| keys.iter())
            .all(|k| !k.starts_with("web-pid-"))
    );
    assert_eq!(backend.set_covers.lock().unwrap().as_slice(), &[]);
    // All three archived photos leave the primary without deleting its shell.
    assert!(backend.removed.lock().unwrap().is_empty());
    let removed_items = backend.removed_items.lock().unwrap().clone();
    assert!(removed_items.contains(&"web-pid-mk-2020-rec".to_owned()));
    assert!(
        removed_items.contains(&"web-pid-mk-2018".to_owned()),
        "{removed_items:?}"
    );
    assert!(
        removed_items.contains(&"web-pid-mk-2022".to_owned()),
        "{removed_items:?}"
    );

    let sort_sum = set_sort_order_with_client(
        &db_path,
        &["Album Mẫu".to_owned()],
        false,
        Some(&gp),
        "",
        false,
    )
    .unwrap();
    assert_eq!(sort_sum.targets.len(), 3);
    assert_eq!(sort_sum.updated.len(), 3);

    let rebal_sum = split_albums_pass_with_client(
        &db_path,
        &[],
        10,
        true,
        false,
        false,
        Some(&gp),
        "",
        false,
        None,
    )
    .unwrap();
    // A rebalance whose plan has no shards is a no-op now: existing shards are
    // never collapsed (the in-place reconcile keeps collections stable).
    assert_eq!(rebal_sum.split_count, 0);
    assert_eq!(rebal_sum.plans.len(), 0);
    let ro_after = ReadOnlyDb::open(&db_path).unwrap();
    assert_eq!(ro_after.get_album_shards("Album Mẫu").unwrap().len(), 2);
}

#[test]
fn split_preview_and_live_share_rebalance_policy() {
    use w2g_db::ReadOnlyDb;

    let dir = TempDir::new().unwrap();
    let (db_path, backend) = seed_split_album_fixture(dir.path());
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);
    let run_pass = |threshold: usize, rebalance: bool, rebuild: bool, dry_run: bool| {
        split_albums_pass_with_client(
            &db_path,
            &[],
            threshold,
            rebalance,
            rebuild,
            dry_run,
            Some(&gp),
            "",
            false,
            None,
        )
    };
    assert_eq!(run_pass(4, false, false, false).unwrap().split_count, 1);
    let mut shard_ids: Vec<String> = backend
        .created
        .lock()
        .unwrap()
        .iter()
        .map(|(_, id, _)| id.clone())
        .collect();
    assert_eq!(shard_ids.len(), 2);

    // Identical layout: ordinary rebalance no-ops; forced rebuild recreates both shards.
    let sum = run_pass(4, true, false, true).unwrap();
    assert_eq!(sum.planned_count, 0);
    let sum = run_pass(4, true, false, false).unwrap();
    assert_eq!((sum.planned_count, sum.split_count), (0, 0));
    let sum = run_pass(4, true, true, true).unwrap();
    assert_eq!(sum.planned_count, 1);
    assert_eq!(sum.plans[0].kept_shards.len(), 0);
    assert_eq!(sum.plans[0].removed_album_ids, shard_ids);
    let sum = run_pass(4, true, true, false).unwrap();
    assert_eq!(sum.split_count, 1);
    assert_eq!(sum.plans[0].kept_shards.len(), 0);
    assert_eq!(sum.plans[0].removed_album_ids, shard_ids);
    assert_eq!(
        sum.plans[0].new_primary_album_id.as_deref(),
        Some("old-primary")
    );
    shard_ids = backend.created.lock().unwrap()[2..]
        .iter()
        .map(|(_, id, _)| id.clone())
        .collect();

    // Empty layout at threshold 10: ordinary rebalance no-ops; forced rebuild merges back.
    let sum = run_pass(10, true, false, true).unwrap();
    assert_eq!(sum.planned_count, 0);
    let sum = run_pass(10, true, false, false).unwrap();
    assert_eq!((sum.planned_count, sum.split_count), (0, 0));
    let ro = ReadOnlyDb::open(&db_path).unwrap();
    assert_eq!(ro.get_album_shards("Album Mẫu").unwrap().len(), 2);
    drop(ro);
    let sum = run_pass(10, true, true, true).unwrap();
    assert_eq!(sum.planned_count, 1);
    assert_eq!(sum.plans[0].new_shards.len(), 0);
    assert_eq!(sum.plans[0].removed_album_ids, shard_ids);
    let sum = run_pass(10, true, true, false).unwrap();
    assert_eq!(sum.split_count, 1);
    assert_eq!(sum.plans[0].kept_shards.len(), 0);
    assert_eq!(sum.plans[0].removed_album_ids, shard_ids);
    assert_eq!(
        sum.plans[0].new_primary_album_id.as_deref(),
        Some("old-primary")
    );
    let ro = ReadOnlyDb::open(&db_path).unwrap();
    assert_eq!(ro.get_album_shards("Album Mẫu").unwrap().len(), 0);
    assert_eq!(
        ro.get_album_id("Album Mẫu").unwrap().as_deref(),
        Some("old-primary")
    );
}

#[test]
fn plain_split_preview_and_live_return_verified_kept_shards() {
    let dir = TempDir::new().unwrap();
    let (db_path, backend) = seed_split_album_fixture(dir.path());
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);
    let run_pass = |threshold: usize, rebalance: bool, rebuild: bool, dry_run: bool| {
        split_albums_pass_with_client(
            &db_path,
            &[],
            threshold,
            rebalance,
            rebuild,
            dry_run,
            Some(&gp),
            "",
            false,
            None,
        )
    };
    assert_eq!(run_pass(4, false, false, false).unwrap().split_count, 1);
    let shard_ids: Vec<String> = backend
        .created
        .lock()
        .unwrap()
        .iter()
        .map(|(_, id, _)| id.clone())
        .collect();
    assert_eq!(shard_ids.len(), 2);

    // At threshold 3 the primary (2024/2025) plans a plain split; previous shards are kept, not removals.
    let sum = run_pass(3, false, false, true).unwrap();
    assert_eq!(sum.planned_count, 1);
    assert_eq!(
        sum.plans[0]
            .kept_shards
            .iter()
            .map(|s| s.album_id.clone())
            .collect::<Vec<_>>(),
        shard_ids
    );
    assert_eq!(sum.plans[0].removed_album_ids.len(), 0);
    let sum = run_pass(3, false, false, false).unwrap();
    assert_eq!(sum.split_count, 1);
    assert_eq!(
        sum.plans[0]
            .kept_shards
            .iter()
            .map(|s| s.album_id.clone())
            .collect::<Vec<_>>(),
        shard_ids
    );
    assert_eq!(sum.plans[0].removed_album_ids.len(), 0);
    assert_eq!(backend.created.lock().unwrap().len(), 3);

    // Wrong-but-clean tracked count on the 2018 shard: the internal mismatch
    // replan must not collapse shards at threshold 10 (actual rebuild is off)...
    let db = SyncDatabase::open(&db_path).unwrap();
    db.repair_jobs
        .set_physical_count(&shard_ids[0], 999, false)
        .unwrap();
    let ctx = |threshold: usize| RepairRunCtx {
        gp_client: &gp,
        db: &db,
        owner: "test-owner",
        stop_event: None,
        threshold,
        force_rebalance: false,
        force_rebuild: false,
    };
    assert!(
        repair_album_now(&ctx(10), "Album Mẫu", "test")
            .unwrap()
            .is_none()
    );
    assert_eq!(db.albums.get_album_shards("Album Mẫu").unwrap().len(), 3);
    // ...and at threshold 3 it replaces only that shard (and removes its old
    // shell), keeping the verified 2022 and 2024 shards.
    let last_created_id = backend.created.lock().unwrap()[2].1.clone();
    let done = repair_album_now(&ctx(3), "Album Mẫu", "test")
        .unwrap()
        .unwrap();
    assert_eq!(
        done.kept_shards
            .iter()
            .map(|s| s.album_id.clone())
            .collect::<Vec<_>>(),
        vec![shard_ids[1].clone(), last_created_id.clone()]
    );
    assert_eq!(done.removed_album_ids, vec![shard_ids[0].clone()]);
    let created = backend.created.lock().unwrap().clone();
    assert_eq!(created.len(), 4);
    assert_eq!(created[3].0, "Album Mẫu 2018\u{2013}2020");
    assert_eq!(
        db.albums
            .get_album_shards("Album Mẫu")
            .unwrap()
            .iter()
            .map(|s| s.album_id.clone())
            .collect::<Vec<_>>(),
        vec![created[3].1.clone(), shard_ids[1].clone(), last_created_id]
    );
}
