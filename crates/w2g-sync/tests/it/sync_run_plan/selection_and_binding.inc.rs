#[test]
fn explicitly_empty_sources_never_select_the_saved_roster() {
    let roster = vec![(SHARED.to_owned(), vec!["101".to_owned(), "202".to_owned()])];
    for (album, uids) in [(None, Some("")), (Some(""), None), (Some(SHARED), Some(""))] {
        assert!(resolve_albums(&roster, album, uids).is_err());
    }
    assert_eq!(resolve_albums(&roster, None, None).unwrap(), roster);
}

#[test]
fn inspection_reads_real_queue_without_writing_or_creating_an_app_home() {
    let absent = TempDir::new().unwrap();
    assert_eq!(inspect(absent.path(), &select(None, None)).albums, []);
    assert_eq!(fs::read_dir(absent.path()).unwrap().count(), 0);

    let (dir, db) = fixture();
    let media = MockMedia::default();
    for (uid, pid, color) in [
        ("101", "first", 7),
        ("202", "second", 21),
        ("303", "third", 55),
    ] {
        seed(&db, &media, uid, pid, color);
    }
    let shared_num = db.albums.album_num_for_name(SHARED).unwrap().unwrap();
    let path = db.db_path.clone();
    drop(db);
    let before = fs::read(&path).unwrap();
    let args = select(Some(SHARED), None);
    let before_cfg = fs::read(dir.path().join("config.toml")).unwrap();
    for origin in [PlanOrigin::Cli, PlanOrigin::Studio, PlanOrigin::Schedule] {
        let plan = inspect_sync_plan(&args, dir.path(), origin).unwrap();
        assert!(plan.scoped);
        assert!(!plan.dry_run);
        let [album] = plan.albums.as_slice() else {
            panic!("expected just the shared album")
        };
        assert_eq!(album.local_name, SHARED);
        assert_eq!(album.local_number, Some(shared_num));
        assert_eq!(album.uids, ["101", "202"]);
        assert_eq!(album.destination.status, BindingStatus::BoundNeedsLiveCheck);
        assert_eq!(album.destination.primary_id.as_deref(), Some(SHARED_ID));
        assert_eq!(album.pending_rows, Some(2));
    }
    for args in [
        select(None, Some("")),
        select(Some("unknown"), None),
        select(Some(" , "), None),
    ] {
        assert!(inspect_sync_plan(&args, dir.path(), PlanOrigin::Cli).is_err());
    }
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(
        fs::read(dir.path().join("config.toml")).unwrap(),
        before_cfg
    );
    assert!(!dir.path().join(".weibo2gphotos.lock").exists());
    assert_eq!(
        SyncDatabase::open(&path)
            .unwrap()
            .runs
            .get_recent_runs(2)
            .unwrap(),
        []
    );
}

#[test]
fn selected_uid_plan_matches_only_the_actual_upload_and_attachment() {
    let (dir, db) = fixture();
    let media = Arc::new(MockMedia::default());
    for (uid, pid, color) in [
        ("101", "first", 7),
        ("202", "second", 21),
        ("303", "third", 55),
    ] {
        seed(&db, &media, uid, pid, color);
    }
    let args = select(Some(SHARED), Some("101,101"));
    let plan = inspect(dir.path(), &args);
    let [album] = plan.albums.as_slice() else {
        panic!("expected only Shared")
    };
    assert_eq!(album.uids, ["101"]);
    assert_eq!(album.local_name, SHARED);
    assert_eq!(album.pending_rows, Some(1));
    assert_eq!(plan.exclusions, ["202", "303"]);
    for operation in [
        PlanOperation::Upload,
        PlanOperation::Attach,
        PlanOperation::DrainBacklog,
    ] {
        assert_action(
            album,
            operation,
            true,
            PlanDecision::Conditional,
            PlanReason::VerifyExactDestination,
        );
    }
    assert_action(
        album,
        PlanOperation::NewItemMetadata,
        false,
        PlanDecision::Blocked,
        PlanReason::PreserveMetadata,
    );
    assert_action(
        album,
        PlanOperation::RepairMetadata,
        false,
        PlanDecision::Blocked,
        PlanReason::PreserveMetadata,
    );
    assert_action(
        album,
        PlanOperation::TrashDisplaced,
        false,
        PlanDecision::Blocked,
        PlanReason::TrashNotAuthorized,
    );
    let destination = album.destination.primary_id.as_deref().unwrap();
    assert_eq!(destination, SHARED_ID);

    let backend = Arc::new(MockRpcBackend::default());
    let stats = execute(dir.path(), &args, &db, &media, &backend).unwrap();
    assert_eq!(stats.uploaded, 1);
    assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 1);
    let additions = backend.added_to_album.lock().unwrap();
    assert_eq!(additions.len(), 1);
    assert_eq!(additions[0].0, destination);
    let uploaded = db.query_photo_detail("101", "first").unwrap().unwrap();
    assert_eq!(uploaded.item.status, "uploaded");
    assert_eq!(additions[0].1, [uploaded.media_key.unwrap()]);
    for (uid, pid) in [("202", "second"), ("303", "third")] {
        let untouched = db.query_photo_detail(uid, pid).unwrap().unwrap();
        assert_eq!(untouched.item.status, "pending");
        assert_eq!(untouched.item.attempts, 0);
        assert!(untouched.media_key.is_none());
    }
    assert!(backend.captioned_items.lock().unwrap().is_empty());
    assert!(backend.favorited_keys.lock().unwrap().is_empty());
    assert!(backend.trashed_keys.lock().unwrap().is_empty());
    assert!(backend.created_albums.lock().unwrap().is_empty());
}

#[test]
fn shard_repost_attach_retains_excluded_owners_and_moves_only_when_all_are_selected() {
    use w2g_gphotos::uploader::UploadItem;

    for sibling_selected in [false, true] {
        for alias_only in [false, true] {
            let (dir, db) = fixture();
            let media = Arc::new(MockMedia::default());
            let backend = Arc::new(MockRpcBackend::default());
            for (year, id) in [(2019, "year-old"), (2021, "year-new")] {
                db.albums
                    .upsert_album_shard(SHARED, year, year, id, true)
                    .unwrap();
                backend
                    .album_members
                    .lock()
                    .unwrap()
                    .insert(id.into(), HashSet::new());
            }
            let image = make_patterned_jpeg(160, 160, 37);
            let key = UploadItem::new("same", image, None, None, None).dedup_key();
            let mut historical = PhotoRecord::new("historic", "historic", PhotoStatus::Uploaded);
            historical.media_key = Some(key.clone());
            historical.dedup_key = (!alias_only).then(|| key.clone());
            historical.taken_at = Some("2019-06-01T00:00:00Z".to_owned());
            db.photos
                .record_batch_sync(
                    "202",
                    1,
                    &["historic"],
                    &[historical],
                    Some(SHARED),
                    &[PostRecord::new("historic")],
                )
                .unwrap();
            backend
                .album_members
                .lock()
                .unwrap()
                .get_mut("year-old")
                .unwrap()
                .insert(key.clone());

            seed(&db, &media, "101", "repost", 37);
            let mut checkpoint = PhotoRecord::new("repost", "repost", PhotoStatus::Pending);
            checkpoint.media_key = Some(key.clone());
            checkpoint.dedup_key = Some(key.clone());
            checkpoint.taken_at = Some("2021-06-01T00:00:00Z".to_owned());
            checkpoint.last_error = Some("attach-pending".to_owned());
            db.photos
                .record_batch_sync(
                    "101",
                    1,
                    &["repost"],
                    &[checkpoint],
                    Some(SHARED),
                    &[PostRecord::new("repost")],
                )
                .unwrap();

            let args = select(
                Some(SHARED),
                Some(if sibling_selected { "101,202" } else { "101" }),
            );
            let options = SyncRunOptions {
                skip_discovery: true,
                skip_startup_metadata: true,
                ..Default::default()
            };
            let plan = inspect_sync_plan_with_options(&args, dir.path(), &options).unwrap();
            assert_eq!(plan.albums[0].pending_rows, Some(1));
            assert_action(
                &plan.albums[0],
                PlanOperation::ReconcileShardMembership,
                true,
                PlanDecision::Conditional,
                PlanReason::ExclusiveOwnership,
            );

            let stats =
                execute_with_options(dir.path(), &args, &db, &media, &backend, options).unwrap();
            assert_eq!(stats.uploaded, 1);
            assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 0);
            assert!(backend.committed_items.lock().unwrap().is_empty());
            assert_eq!(
                backend.added_to_album.lock().unwrap().as_slice(),
                &[("year-new".to_owned(), vec![key.clone()])]
            );
            let memberships = backend.album_members.lock().unwrap();
            assert!(memberships["year-new"].contains(&key));
            assert_eq!(
                memberships["year-old"].contains(&key),
                !sibling_selected,
                "selected peer={sibling_selected}, media-only alias={alias_only}"
            );
            let removed = backend.removed_items.lock().unwrap();
            assert_eq!(removed.len(), usize::from(sibling_selected));
            if sibling_selected {
                assert_eq!(removed.as_slice(), &[format!("year-old/{key}")]);
            }
            let settled = db.query_photo_detail("101", "repost").unwrap().unwrap();
            assert_eq!(settled.item.status, "uploaded");
            assert_eq!(settled.media_key.as_deref(), Some(key.as_str()));
            let peer = db.query_photo_detail("202", "historic").unwrap().unwrap();
            assert_eq!(peer.item.status, "uploaded");
            assert_eq!(peer.media_key.as_deref(), Some(key.as_str()));
            assert_eq!(
                peer.dedup_key.as_deref(),
                (!alias_only).then_some(key.as_str())
            );
            assert!(backend.trashed_keys.lock().unwrap().is_empty());
        }
    }
}

#[test]
fn inaccessible_destination_preserves_the_exact_checkpoint_for_rebinding() {
    let (dir, db) = fixture();
    let media = Arc::new(MockMedia::default());
    seed(&db, &media, "101", "checkpoint", 9);
    seed(&db, &media, "303", "peer", 65);
    let mut committed = PhotoRecord::new("checkpoint", "checkpoint", PhotoStatus::Pending);
    committed.media_key = Some("previously-committed-media".into());
    committed.dedup_key = Some("previously-committed-dedup".into());
    committed.last_error = Some("attach-pending".into());
    db.photos
        .record_batch_sync(
            "101",
            1,
            &["checkpoint"],
            &[committed],
            Some(SHARED),
            &[PostRecord::new("checkpoint")],
        )
        .unwrap();

    let args = select(None, None);
    let plan = inspect(dir.path(), &args);
    assert_eq!(plan.albums.len(), 2);
    assert!(
        plan.albums
            .iter()
            .all(|album| album.destination.status == BindingStatus::BoundNeedsLiveCheck)
    );
    let backend = Arc::new(MockRpcBackend::default());
    backend
        .inaccessible_album_ids
        .lock()
        .unwrap()
        .insert(SHARED_ID.to_owned());
    let error = execute(dir.path(), &args, &db, &media, &backend).unwrap_err();
    assert!(error.to_string().contains(SHARED), "{error}");
    let blocked = db.query_photo_detail("101", "checkpoint").unwrap().unwrap();
    assert_eq!(blocked.item.status, "pending");
    assert_eq!(
        blocked.media_key.as_deref(),
        Some("previously-committed-media")
    );
    assert_eq!(
        blocked.dedup_key.as_deref(),
        Some("previously-committed-dedup")
    );
    assert_eq!(blocked.item.attempts, 0);
    assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        db.query_photo_detail("303", "peer")
            .unwrap()
            .unwrap()
            .item
            .status,
        "uploaded"
    );
    assert!(
        backend
            .added_to_album
            .lock()
            .unwrap()
            .iter()
            .all(|(id, _)| id == PEER_ID)
    );

    // Simulate an explicit local rebind, not a name-based fallback. A later
    // inspection and execution must agree on the new ID; no second upload.
    db.albums.set_album_id(SHARED, "replacement-id").unwrap();
    let next = select(Some(SHARED), Some("101"));
    let retry_plan = inspect(dir.path(), &next);
    let candidate = &retry_plan.albums[0];
    assert_eq!(candidate.pending_rows, Some(1));
    assert_eq!(
        candidate.destination.primary_id.as_deref(),
        Some("replacement-id")
    );
    let retry = Arc::new(MockRpcBackend::default());
    let stats = execute(dir.path(), &next, &db, &media, &retry).unwrap();
    assert_eq!(stats.uploaded, 1);
    assert_eq!(retry.stage_upload_calls.load(Ordering::SeqCst), 0);
    assert!(retry.committed_items.lock().unwrap().is_empty());
    assert_eq!(
        retry.added_to_album.lock().unwrap().as_slice(),
        &[(
            "replacement-id".into(),
            vec!["previously-committed-media".into()]
        )]
    );
    assert_eq!(
        db.query_photo_detail("101", "checkpoint")
            .unwrap()
            .unwrap()
            .item
            .status,
        "uploaded"
    );
}

#[test]
fn missing_and_conflicting_saved_ids_do_not_authorize_any_staging() {
    let (dir, db) = fixture();
    let media = Arc::new(MockMedia::default());
    for (uid, pid, color) in [("101", "first", 9), ("303", "peer", 88)] {
        seed(&db, &media, uid, pid, color);
    }
    let args = select(Some(SHARED), None);
    for (id, expected) in [
        ("", BindingStatus::Missing),
        (PEER_ID, BindingStatus::Ambiguous),
    ] {
        db.albums.set_album_id(SHARED, id).unwrap();
        let plan = inspect(dir.path(), &args);
        let [album] = plan.albums.as_slice() else {
            panic!("expected selected scope")
        };
        assert_eq!(album.destination.status, expected);
        for operation in [PlanOperation::Upload, PlanOperation::Attach] {
            assert_action(
                album,
                operation,
                true,
                PlanDecision::Blocked,
                if id.is_empty() {
                    PlanReason::NoBinding
                } else {
                    PlanReason::ConflictingBinding
                },
            );
        }
        let backend = Arc::new(MockRpcBackend::default());
        assert!(execute(dir.path(), &args, &db, &media, &backend).is_err());
        assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 0);
        assert!(backend.created_albums.lock().unwrap().is_empty());
        assert!(backend.added_to_album.lock().unwrap().is_empty());
        assert_eq!(db.discovery.count_pending_photos(None).unwrap(), 2);
        assert_eq!(
            db.albums.get_album_id(SHARED).unwrap().as_deref(),
            (!id.is_empty()).then_some(id)
        );
    }
}
