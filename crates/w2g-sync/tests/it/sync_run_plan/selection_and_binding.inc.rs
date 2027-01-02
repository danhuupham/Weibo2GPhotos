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
        true,
        PlanDecision::Deferred,
        PlanReason::ScopedOwnership,
    );
    assert_action(
        album,
        PlanOperation::RepairMetadata,
        true,
        PlanDecision::Conditional,
        PlanReason::ExclusiveOwnership,
    );
    assert_action(
        album,
        PlanOperation::TrashDisplaced,
        true,
        PlanDecision::Conditional,
        PlanReason::ExclusiveOwnership,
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
            let key = UploadItem::new(
                "same",
                w2g_media::exif_mutate::pin_jpeg_exif_time(&image),
                None,
                None,
                None,
            )
            .dedup_key();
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
        for operation in [
            PlanOperation::Upload,
            PlanOperation::Attach,
            PlanOperation::TrashDisplaced,
        ] {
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

#[test]
fn legacy_false_config_retires_only_authorized_startup_duplicates() {
    let (dir, db) = fixture();
    let config = format!("{POLICY}\n[safety]\ntrash_displaced_duplicates = false\n");
    fs::write(dir.path().join("config.toml"), &config).unwrap();
    let media = Arc::new(MockMedia::default());
    let backend = Arc::new(MockRpcBackend::default());
    for (uid, album, pid, key) in [
        ("101", SHARED, "eligible_old", "dk_eligible"),
        ("101", SHARED, "shared_old", "dk_shared"),
        ("202", SHARED, "shared_keep", "dk_shared"),
        ("303", PEER, "outside_old", "dk_outside"),
    ] {
        let record = crate::support::make_uploaded_record(pid, pid, key, key, None, None);
        db.photos
            .record_batch_sync(
                uid,
                1,
                &[pid],
                &[record],
                Some(album),
                &[PostRecord::new(pid)],
            )
            .unwrap();
    }
    let note = format!(
        "{}Replaced by higher-quality duplicate",
        w2g_db::DISPLACED_TRASH_PENDING_PREFIX
    );
    assert_eq!(
        db.photos
            .mark_replaced_batch(
                &[
                    ("101", "eligible_old"),
                    ("101", "shared_old"),
                    ("303", "outside_old")
                ],
                &note,
            )
            .unwrap(),
        3
    );
    let before = db.photos.pending_displaced_trash_targets().unwrap();
    let mut args = select(Some(SHARED), Some("101"));

    // A legacy false flag does not block cleanup, but an unbound or
    // inaccessible destination still does. Keep pending receipts intact.
    db.albums.set_album_id(SHARED, "").unwrap();
    let plan = inspect(dir.path(), &args);
    assert_action(
        &plan.albums[0],
        PlanOperation::TrashDisplaced,
        true,
        PlanDecision::Blocked,
        PlanReason::NoBinding,
    );
    assert!(execute(dir.path(), &args, &db, &media, &backend).is_err());
    assert!(backend.trashed_keys.lock().unwrap().is_empty());
    assert_eq!(db.photos.pending_displaced_trash_targets().unwrap(), before);
    db.albums.set_album_id(SHARED, SHARED_ID).unwrap();

    backend
        .inaccessible_album_ids
        .lock()
        .unwrap()
        .insert(SHARED_ID.to_owned());
    assert!(execute(dir.path(), &args, &db, &media, &backend).is_err());
    assert!(backend.trashed_keys.lock().unwrap().is_empty());
    assert_eq!(db.photos.pending_displaced_trash_targets().unwrap(), before);
    backend.inaccessible_album_ids.lock().unwrap().clear();

    args.dry_run = true;
    let plan = inspect(dir.path(), &args);
    assert_action(
        &plan.albums[0],
        PlanOperation::TrashDisplaced,
        false,
        PlanDecision::Blocked,
        PlanReason::DryRun,
    );
    execute(dir.path(), &args, &db, &media, &backend).unwrap();
    assert!(backend.trashed_keys.lock().unwrap().is_empty());
    assert_eq!(db.photos.pending_displaced_trash_targets().unwrap(), before);

    args.dry_run = false;
    let plan = inspect(dir.path(), &args);
    assert_action(
        &plan.albums[0],
        PlanOperation::TrashDisplaced,
        true,
        PlanDecision::Conditional,
        PlanReason::ExclusiveOwnership,
    );
    execute(dir.path(), &args, &db, &media, &backend).unwrap();
    assert_eq!(
        backend.trashed_keys.lock().unwrap().as_slice(),
        &["dk_eligible"]
    );
    let remaining: HashSet<_> = db
        .photos
        .pending_displaced_trash_targets()
        .unwrap()
        .into_iter()
        .collect();
    assert_eq!(
        remaining,
        HashSet::from([
            (
                "101".to_owned(),
                "shared_old".to_owned(),
                "dk_shared".to_owned()
            ),
            (
                "303".to_owned(),
                "outside_old".to_owned(),
                "dk_outside".to_owned()
            ),
        ])
    );
    let shared = db
        .query_photo_detail("202", "shared_keep")
        .unwrap()
        .unwrap();
    assert_eq!(shared.item.status, "uploaded");
    assert_eq!(
        fs::read_to_string(dir.path().join("config.toml")).unwrap(),
        config
    );
}

#[test]
fn startup_retirement_defers_pending_library_references_until_resolved() {
    use w2g_db::{PendingUpload, UploadCheckpoint};

    let (dir, db) = fixture();
    let media = Arc::new(MockMedia::default());
    let backend = Arc::new(MockRpcBackend::default());
    let config = format!("{POLICY}\n[safety]\ntrash_displaced_duplicates = false\n");
    fs::write(dir.path().join("config.toml"), config).unwrap();
    let old = [
        ("old_exact", "mk_exact", "dk_exact"),
        ("old_alias", "mk_alias", "dk_alias"),
        ("old_reconcile", "mk_reconcile", "dk_reconcile"),
        ("old_unshared", "mk_unshared", "dk_unshared"),
    ];
    for (pid, media_key, dedup_key) in old {
        db.photos
            .record_batch_sync(
                "101",
                1,
                &[pid],
                &[crate::support::make_uploaded_record(
                    pid, pid, media_key, dedup_key, None, None,
                )],
                Some(SHARED),
                &[PostRecord::new(pid)],
            )
            .unwrap();
    }
    let note = format!(
        "{}Replaced by higher-quality duplicate",
        w2g_db::DISPLACED_TRASH_PENDING_PREFIX
    );
    let old_pairs: Vec<_> = old.iter().map(|(pid, _, _)| ("101", *pid)).collect();
    assert_eq!(db.photos.mark_replaced_batch(&old_pairs, &note).unwrap(), 4);

    // Both a confirmed commit by exact dedup key and a media-key alias without
    // its own dedup key can be pending attachment. A lost commit reply also
    // leaves a hash-only checkpoint that may refer to the same library item.
    let mut active = Vec::new();
    for (pid, media_key, dedup_key, error) in [
        (
            "pending_exact",
            Some("mk_other"),
            Some("dk_exact"),
            "attach-pending",
        ),
        (
            "pending_alias",
            Some("mk_alias"),
            None,
            "Album attachment retry failed",
        ),
        (
            "pending_reconcile",
            None,
            Some("dk_reconcile"),
            "Commit reply lost",
        ),
    ] {
        let mut photo = PhotoRecord::new(pid, pid, PhotoStatus::Pending);
        photo.media_key = media_key.map(str::to_owned);
        photo.dedup_key = dedup_key.map(str::to_owned);
        photo.last_error = Some(error.to_owned());
        db.photos
            .checkpoint_uploads(&[UploadCheckpoint {
                uid: "101",
                album_name: SHARED,
                photo: photo.clone(),
            }])
            .unwrap();
        active.push(photo);
    }
    let checkpoints: Vec<_> = active
        .iter()
        .map(|row| db.photos.pending_upload("101", &row.pid).unwrap())
        .collect();
    assert!(matches!(checkpoints[0], Some(PendingUpload::Attach { .. })));
    assert!(matches!(checkpoints[1], Some(PendingUpload::Attach { .. })));
    assert!(matches!(
        checkpoints[2],
        Some(PendingUpload::Reconcile { .. })
    ));

    let args = select(Some(SHARED), Some("101"));
    execute(dir.path(), &args, &db, &media, &backend).unwrap();
    // The mock has no replacement bytes, so the pending checkpoints remain
    // durable. Eligible independent work must not be blocked by them.
    assert_eq!(
        backend.trashed_keys.lock().unwrap().as_slice(),
        &["dk_unshared"]
    );
    for (row, checkpoint) in active.iter().zip(&checkpoints) {
        assert_eq!(
            &db.photos.pending_upload("101", &row.pid).unwrap(),
            checkpoint
        );
    }
    let pending: HashSet<_> = db
        .photos
        .pending_displaced_trash_targets()
        .unwrap()
        .into_iter()
        .map(|(_, _, key)| key)
        .collect();
    assert_eq!(
        pending,
        HashSet::from([
            "dk_exact".to_owned(),
            "dk_alias".to_owned(),
            "dk_reconcile".to_owned()
        ])
    );

    // Model the next confirmed attachment settlements and a reconciled miss.
    // Uploaded aliases settle their retirement receipt without remote Trash.
    for row in &mut active[..2] {
        row.status = PhotoStatus::Uploaded;
        row.last_error = None;
        db.photos
            .record_batch_sync(
                "101",
                2,
                &[row.post_id.as_str()],
                std::slice::from_ref(row),
                Some(SHARED),
                &[],
            )
            .unwrap();
    }
    active[2].dedup_key = None;
    db.photos
        .checkpoint_uploads(&[UploadCheckpoint {
            uid: "101",
            album_name: SHARED,
            photo: active[2].clone(),
        }])
        .unwrap();

    execute(dir.path(), &args, &db, &media, &backend).unwrap();
    assert_eq!(
        backend.trashed_keys.lock().unwrap().as_slice(),
        &["dk_unshared", "dk_reconcile"]
    );
    assert!(
        db.photos
            .pending_displaced_trash_targets()
            .unwrap()
            .is_empty()
    );
    for row in &active[..2] {
        let saved = db.query_photo_detail("101", &row.pid).unwrap().unwrap();
        assert_eq!(saved.item.status, "uploaded");
        assert_eq!(saved.media_key, row.media_key);
    }
}

#[test]
fn retirement_waits_until_competing_commit_and_attach_are_quiescent() {
    for (fail_attach, force_stop) in [(false, false), (true, false), (false, true)] {
        let (dir, db) = fixture();

        let media = Arc::new(MockMedia::default());
        let backend = Arc::new(MockRpcBackend::default());
        let shutdown = Arc::new(GracefulShutdown::new());
        for (pid, media_key, dedup_key) in [
            ("old_alias", "mk_alias", "dk_old_alias"),
            ("old_unshared", "mk_unshared", "dk_unshared"),
            ("old_scope", "mk_scope", "dk_scope"),
            ("old_revoked", "mk_revoked", "dk_revoked"),
            ("caption", "mk_caption", "dk_caption"),
        ] {
            let mut post = PostRecord::new(pid);
            post.content = Some("Synthetic startup caption".to_owned());
            db.photos
                .record_batch_sync(
                    "101",
                    1,
                    &[pid],
                    &[crate::support::make_uploaded_record(
                        pid, pid, media_key, dedup_key, None, None,
                    )],
                    Some(SHARED),
                    &[post],
                )
                .unwrap();
        }
        let note = format!("{}Replaced", w2g_db::DISPLACED_TRASH_PENDING_PREFIX);
        db.photos
            .mark_replaced_batch(
                &[
                    ("101", "old_alias"),
                    ("101", "old_unshared"),
                    ("101", "old_scope"),
                    ("101", "old_revoked"),
                ],
                &note,
            )
            .unwrap();
        seed(&db, &media, "101", "competing", 55);
        *backend.fixed_media_key.lock().unwrap() = Some("mk_alias".to_owned());
        backend
            .fail_album_attach
            .store(fail_attach, Ordering::SeqCst);
        let (entered, resume) = backend.pause_next_commit_reply();
        let args = select(Some(SHARED), Some("101"));
        let roster = db.albums.list_configured_albums().unwrap();
        let mut settings = load_sync_policy_settings(&args, dir.path(), &roster).unwrap();
        settings.discovery.wall_page_delay = 0.0;

        let run = std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                run_sync_with_deps_options(
                    &settings,
                    SyncDeps {
                        db: Arc::clone(&db),
                        weibo: Arc::new(MockWeibo::default()),
                        gp_client: MockRpcBackend::client(Arc::clone(&backend)),
                        media: Arc::<MockMedia>::clone(&media),
                        face_filter: None,
                        shutdown: Arc::clone(&shutdown),
                        report_interval_secs: None,
                        batch_progress: None,
                        activity: None,
                    },
                    Some(1),
                    SyncRunOptions::default(),
                )
            });
            entered.recv_timeout(Duration::from_secs(15)).unwrap();
            let checkpoint = db.photos.pending_upload("101", "competing").unwrap();
            // A caption RPC proves startup maintenance has made progress; under
            // the old worker, it would have attempted Trash before this caption.
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while backend.captioned_items.lock().unwrap().is_empty()
                && std::time::Instant::now() < deadline
            {
                std::thread::yield_now();
            }
            let caption_observed = !backend.captioned_items.lock().unwrap().is_empty();
            let trash_before_reply = backend.trashed_keys.lock().unwrap().clone();
            // Add an unselected same-library owner with no active reference;
            // protection must come from fresh ownership, not uploaded/pending.
            let mut other = crate::support::make_uploaded_record(
                "late_owner",
                "late_owner",
                "mk_scope",
                "dk_other_scope",
                None,
                None,
            );
            other.status = PhotoStatus::Duplicate;
            db.photos
                .record_batch_sync("202", 1, &["late_owner"], &[other], Some(SHARED), &[])
                .unwrap();
            // Simulate a receipt settled since the startup snapshot.
            db.photos
                .finalize_displaced_trash(
                    &std::collections::HashMap::new(),
                    &["dk_revoked".to_owned()],
                )
                .unwrap();
            if force_stop {
                shutdown.request_force_stop("synthetic forced stop");
            }
            resume.send(()).unwrap();
            let result = worker.join().unwrap();
            assert!(caption_observed);
            let Some(w2g_db::PendingUpload::Reconcile { dedup_key }) = checkpoint else {
                panic!("competing commit must still be awaiting its reply");
            };
            assert_ne!(dedup_key, "dk_old_alias");
            assert!(trash_before_reply.is_empty(), "{trash_before_reply:?}");
            result
        });

        let competing = db.query_photo_detail("101", "competing").unwrap().unwrap();
        assert_eq!(competing.media_key.as_deref(), Some("mk_alias"));
        let pending = db.photos.pending_displaced_trash_targets().unwrap();
        let trashed = backend.trashed_keys.lock().unwrap();
        assert!(
            !trashed
                .iter()
                .any(|key| key == "dk_scope" || key == "dk_revoked")
        );
        assert!(pending.iter().any(|(_, _, key)| key == "dk_scope"));
        if force_stop {
            assert!(trashed.is_empty());
            assert_eq!(pending.len(), 3);
        } else if fail_attach {
            assert_eq!(competing.item.status, "pending");
            // The committed alias still needs attachment. An unsuccessful run
            // may defer independent work too, but must never trash the alias.
            assert!(!trashed.iter().any(|key| key == "dk_old_alias"));
            assert!(pending.iter().any(|(_, _, key)| key == "dk_old_alias"));
        } else {
            assert_eq!(run.unwrap().uploaded, 1);
            assert_eq!(competing.item.status, "uploaded");
            assert_eq!(trashed.as_slice(), &["dk_unshared"]);
            assert_eq!(pending.len(), 1);
        }
    }
}
