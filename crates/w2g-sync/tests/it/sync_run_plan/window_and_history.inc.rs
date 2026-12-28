#[test]
fn invalid_persisted_year_ranges_block_inspection_and_engine_writes() {
    for bad_end in [2019, 2023] {
        let (dir, db) = fixture();
        let media = Arc::new(MockMedia::default());
        let backend = Arc::new(MockRpcBackend::default());
        seed(&db, &media, "101", "first", 37);
        db.albums
            .upsert_album_shard(SHARED, 2020, 2022, "early", false)
            .unwrap();
        db.albums
            .upsert_album_shard(SHARED, 2023, 2024, "later", false)
            .unwrap();
        assert!(
            db.albums
                .upsert_album_shard(SHARED, 2020, bad_end, "early", false)
                .is_err()
        );
        // Model an inconsistent persisted legacy catalogue, not a production write path.
        let conn = rusqlite::Connection::open(&db.db_path).unwrap();
        assert_eq!(
            conn.execute(
                "UPDATE album_shards SET end_year=?1 WHERE album_id='early'",
                [bad_end]
            )
            .unwrap(),
            1
        );
        drop(conn);
        let args = select(Some(SHARED), Some("101"));
        let plan = inspect(dir.path(), &args);
        assert_eq!(plan.albums[0].destination.status, BindingStatus::Ambiguous);
        for op in [
            PlanOperation::Upload,
            PlanOperation::Attach,
            PlanOperation::ReconcileShardMembership,
        ] {
            assert_action(
                &plan.albums[0],
                op,
                true,
                PlanDecision::Blocked,
                PlanReason::ConflictingBinding,
            );
        }
        assert!(execute(dir.path(), &args, &db, &media, &backend).is_err());
        assert!(backend.checked_album_ids.lock().unwrap().is_empty());
        assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 0);
        assert!(backend.committed_items.lock().unwrap().is_empty());
        assert!(backend.added_to_album.lock().unwrap().is_empty());
        assert!(backend.removed_items.lock().unwrap().is_empty());
        let pending = db.query_photo_detail("101", "first").unwrap().unwrap();
        assert_eq!(pending.item.status, "pending");
        assert_eq!(pending.item.attempts, 0);
        assert_eq!(
            db.albums.get_album_shards(SHARED).unwrap()[0].end_year,
            bad_end
        );
    }
}

#[test]
fn typed_watch_rejects_inconsistent_attempt_window_and_skip_flags_before_execution() {
    let (dir, db) = fixture();
    let media = Arc::new(MockMedia::default());
    let backend = Arc::new(MockRpcBackend::default());
    for (uid, pid, color) in [("101", "event", 9), ("202", "sibling", 27)] {
        seed(&db, &media, uid, pid, color);
    }
    let args = select(Some(SHARED), None);
    let window = PendingAttemptsByUid::from([(
        "101".to_owned(),
        PendingAttempts {
            max_attempts: 2,
            fresh_posts: HashSet::from(["event".to_owned()]),
        },
    )]);
    for targeted in [false, true] {
        for (skip_discovery, skip_startup_metadata) in
            [(false, false), (true, false), (false, true), (true, true)]
        {
            if skip_discovery == targeted && skip_startup_metadata == targeted {
                continue;
            }
            let options = SyncRunOptions {
                origin: PlanOrigin::Watch,
                trigger_name: Some("watch"),
                pending_attempts_by_uid: targeted.then(|| window.clone()),
                skip_discovery,
                skip_startup_metadata,
                ..Default::default()
            };
            let plan = inspect_sync_plan_with_options(&args, dir.path(), &options);
            assert!(matches!(plan, Err(SyncError::InvalidInput(_))), "{plan:?}");
            let result = execute_with_options(dir.path(), &args, &db, &media, &backend, options);
            assert!(
                matches!(result, Err(SyncError::InvalidInput(_))),
                "{result:?}"
            );
        }
    }
    assert_eq!(db.runs.get_recent_runs(10).unwrap(), []);
    for (uid, pid) in [("101", "event"), ("202", "sibling")] {
        let pending = db.query_photo_detail(uid, pid).unwrap().unwrap();
        assert_eq!(pending.item.status, "pending");
        assert_eq!(pending.item.attempts, 0);
        assert!(pending.media_key.is_none());
    }
    assert!(backend.checked_album_ids.lock().unwrap().is_empty());
    assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 0);
    assert!(backend.committed_items.lock().unwrap().is_empty());
    assert!(backend.added_to_album.lock().unwrap().is_empty());
    assert!(backend.removed_items.lock().unwrap().is_empty());
}

#[test]
fn inspecting_a_dry_run_is_not_executing_it_or_predicting_new_rows() {
    use w2g_weibo::models::{ImageWallItem, Post};

    let (dir, db) = fixture();
    let mut args = select(Some(SHARED), Some("101"));
    args.dry_run = true;
    let weibo = Arc::new(MockWeibo::default());
    let media = Arc::new(MockMedia::default());
    let backend = Arc::new(MockRpcBackend::default());
    let url = "https://wx1.sinaimg.cn/large/discovery.jpg";
    weibo.wall_pages.lock().unwrap().insert(
        "101".into(),
        vec![(
            None,
            vec![ImageWallItem {
                post_id: "post_discovery".into(),
                pid_hint: Some("discovery".into()),
            }],
            None,
        )],
    );
    weibo.posts.lock().unwrap().insert(
        "post_discovery".into(),
        Ok(Post {
            id: "post_discovery".into(),
            user_id: "101".into(),
            pic_urls: vec![url.to_owned()],
            ..Default::default()
        }),
    );
    media
        .originals
        .lock()
        .unwrap()
        .insert(url.to_owned(), Ok(Some(make_patterned_jpeg(160, 160, 31))));
    let before = inspect(dir.path(), &args);
    assert!(before.dry_run);
    assert_eq!(before.albums[0].pending_rows, Some(0));
    assert_action(
        &before.albums[0],
        PlanOperation::Discover,
        true,
        PlanDecision::Allowed,
        PlanReason::SelectedSources,
    );
    assert_action(
        &before.albums[0],
        PlanOperation::Upload,
        false,
        PlanDecision::Blocked,
        PlanReason::DryRun,
    );
    assert!(db.query_photo_detail("101", "discovery").unwrap().is_none());

    execute_with_weibo(
        dir.path(),
        &args,
        &db,
        &media,
        &backend,
        SyncRunOptions::default(),
        Arc::clone(&weibo),
    )
    .unwrap();
    assert!(weibo.wall_calls.load(Ordering::SeqCst) > 0);
    assert!(weibo.detail_calls.load(Ordering::SeqCst) > 0);
    let discovered = db.query_photo_detail("101", "discovery").unwrap().unwrap();
    assert_eq!(discovered.item.status, "pending");
    assert!(discovered.media_key.is_none());
    assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 0);
    assert!(backend.added_to_album.lock().unwrap().is_empty());
    assert!(backend.checked_album_ids.lock().unwrap().is_empty());
    assert_eq!(inspect(dir.path(), &args).albums[0].pending_rows, Some(1));
}

#[test]
fn empty_watch_window_rejects_real_worker_without_touching_unrelated_backlog() {
    let (dir, db) = fixture();
    let media = Arc::new(MockMedia::default());
    let backend = Arc::new(MockRpcBackend::default());
    seed(&db, &media, "202", "sibling", 45);
    let args = select(None, None);
    for window in [None, Some(PendingAttemptsByUid::new())] {
        let options = SyncRunOptions {
            trigger_name: Some("watch"),
            origin: PlanOrigin::Watch,
            skip_discovery: true,
            skip_startup_metadata: true,
            pending_attempts_by_uid: window,
            ..Default::default()
        };
        let error = execute_with_options(dir.path(), &args, &db, &media, &backend, options)
            .expect_err("a missing or empty Watch event must not become an all-account run");
        assert!(matches!(error, SyncError::InvalidInput(_)), "{error}");
    }
    assert_eq!(db.runs.get_recent_runs(10).unwrap(), []);
    let row = db.query_photo_detail("202", "sibling").unwrap().unwrap();
    assert_eq!(row.item.status, "pending");
    assert_eq!(row.item.attempts, 0);
    assert!(backend.checked_album_ids.lock().unwrap().is_empty());
    assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 0);
    assert!(backend.trashed_keys.lock().unwrap().is_empty());
    assert!(backend.captioned_items.lock().unwrap().is_empty());
    assert!(backend.added_to_album.lock().unwrap().is_empty());

    // A feed-gap catch-up is a genuine full run, not a standalone event drain.
    let catch_up = inspect_sync_plan_with_options(
        &args,
        dir.path(),
        &SyncRunOptions {
            origin: PlanOrigin::Watch,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        catch_up
            .albums
            .iter()
            .find(|a| a.local_name == SHARED)
            .unwrap()
            .uids,
        ["101", "202"]
    );
    assert!(catch_up.watch_windows.is_none());

    // An ordinary scheduled run does own this row. Zero work above must
    // not be explained by an ineffective fixture.
    let scheduled = inspect_sync_plan(&args, dir.path(), PlanOrigin::Schedule).unwrap();
    assert_eq!(
        scheduled
            .albums
            .iter()
            .find(|a| a.local_name == SHARED)
            .unwrap()
            .pending_rows,
        Some(1)
    );
    let stats = execute_with_options(
        dir.path(),
        &args,
        &db,
        &media,
        &backend,
        SyncRunOptions {
            origin: PlanOrigin::Schedule,
            trigger_name: Some("schedule"),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(stats.uploaded, 1);
    assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        db.query_photo_detail("202", "sibling")
            .unwrap()
            .unwrap()
            .item
            .status,
        "uploaded"
    );
}

#[test]
fn full_configured_roster_is_not_authority_for_historical_album_owners() {
    let (dir, db) = fixture();
    fs::write(
        dir.path().join("config.toml"),
        POLICY.replace("preserve", "curate"),
    )
    .unwrap();
    // Keep one active-only, one retired-only, and one cross-owner key in
    // the very same still-accessible destination. Binding checks alone
    // cannot distinguish these cases.
    for (uid, pid, key) in [
        ("101", "active", "active-only"),
        ("202", "retired", "retired-only"),
        ("101", "alias-active", "cross-owner"),
        ("202", "alias-retired", "cross-owner"),
    ] {
        let mut post = PostRecord::new(pid);
        post.content = Some(format!("Synthetic caption for {pid}"));
        let record = crate::support::make_uploaded_record(pid, pid, key, key, None, None);
        db.photos
            .record_batch_sync(uid, 1, &[pid.to_owned()], &[record], Some(SHARED), &[post])
            .unwrap();
    }
    db.albums
        .upsert_album_preserving_metadata(None, SHARED, None, vec!["101".into()])
        .unwrap();
    assert_eq!(
        db.albums.album_name_for_uid("202").unwrap().as_deref(),
        Some(SHARED)
    );
    let args = select(None, None);
    let plan = inspect(dir.path(), &args);
    assert_eq!(
        plan.albums
            .iter()
            .find(|a| a.local_name == SHARED)
            .unwrap()
            .uids,
        ["101"]
    );
    assert!(
        plan.albums
            .iter()
            .all(|a| !a.uids.iter().any(|uid| uid == "202"))
    );
    // Discovery legitimately refreshes the selected account profile. PhotoDetail
    // joins that screen name onto every photo; isolate the photo/alias state.
    db.discovery
        .set_user_screen_name("101", "User-101")
        .unwrap();
    let detail =
        |uid, pid| serde_json::to_vec(&db.query_photo_detail(uid, pid).unwrap().unwrap()).unwrap();
    let untouched = [
        ("202", "retired"),
        ("101", "alias-active"),
        ("202", "alias-retired"),
    ];
    let before = untouched.map(|(uid, pid)| detail(uid, pid));
    let backend = Arc::new(MockRpcBackend::default());
    execute(
        dir.path(),
        &args,
        &db,
        &Arc::new(MockMedia::default()),
        &backend,
    )
    .unwrap();
    let sent = backend.captioned_items.lock().unwrap().clone();
    assert_eq!(
        sent.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>(),
        ["active-only"]
    );
    assert!(sent[0].1.contains("Synthetic caption for active"));
    assert_eq!(
        db.query_photo_detail("101", "active")
            .unwrap()
            .unwrap()
            .item
            .caption_status,
        "applied"
    );
    assert_eq!(untouched.map(|(uid, pid)| detail(uid, pid)), before);
    assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 0);
    assert!(backend.added_to_album.lock().unwrap().is_empty());
    assert!(backend.trashed_keys.lock().unwrap().is_empty());
}
