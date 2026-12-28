#[test]
fn commit_prepared_group_releases_all_albums_on_auth_failure() {
    use w2g_sync::scheduler::commit_group::commit_prepared_group;

    let dir = TempDir::new().unwrap();
    let (ctx, post_batch, _backend, group) = setup_four_album_group(dir.path(), true);

    let err = commit_prepared_group(&ctx, group).unwrap_err();
    assert!(
        err.is_google_auth_expired(),
        "expected auth error, got {err}"
    );

    assert_eq!(ctx.db.discovery.count_pending_photos(None).unwrap(), 12);
    ctx.with_album_states(|albums| {
        for alb in albums {
            assert_eq!(alb.in_flight_batches, 0);
            assert!(alb.in_flight_posts.is_empty());
        }
    });
    post_batch.close(Duration::from_secs(2));
    drop(post_batch);
    drop(ctx);

    // The rejected commit created no remote items. A clean hash miss must allow retry.
    let (ctx, worker, backend, group) = setup_four_album_group(dir.path(), false);
    let row = ctx.db.query_photo_detail("u0", "pid_0_0").unwrap().unwrap();
    assert!(row.dedup_key.is_some() && row.media_key.is_none());
    commit_prepared_group(&ctx, group).unwrap();
    assert_eq!(backend.inner.committed_items.lock().unwrap().len(), 12);
    assert_eq!(ctx.db.discovery.count_pending_photos(None).unwrap(), 0);
    worker.close(Duration::from_secs(2));
}

#[test]
fn commit_prepared_group_non_upload_settles_remaining_batches_on_error() {
    use w2g_sync::scheduler::commit_group::{commit_prepared_group, discard_prepared_batches};

    let dir = TempDir::new().unwrap();
    let (ctx, post_batch, _backend, mut group) = setup_four_album_group(dir.path(), false);
    let discarded = group.batches.split_off(2);
    discard_prepared_batches(&ctx, discarded);

    for b in &mut group.batches {
        for r in &mut b.results {
            r.status = w2g_sync::models::ScreenOutcome::NoFace;
            r.data = None;
        }
        b.stats_delta = SyncStats {
            no_face: 3,
            ..SyncStats::default()
        };
    }
    // Register Alb0 as configured so claiming u0 under ConflictingName fails in DB.
    ctx.db
        .albums
        .upsert_album_entry(
            None,
            w2g_core::config_profiles::AlbumEntry {
                name: "Alb0".to_owned(),
                han: None,
                uids: vec!["u0".to_owned()],
                overrides: w2g_core::config_profiles::AlbumOverrides::default(),
            },
        )
        .unwrap();
    group.batches[0].album_name = "ConflictingName".to_owned();

    let err = commit_prepared_group(&ctx, group).unwrap_err();
    assert!(!err.is_google_auth_expired());

    // Batch 1 (u1) must still be settled cleanly with zero leaked locks or permits.
    assert_eq!(
        ctx.db.discovery.count_pending_photos(Some("u1")).unwrap(),
        0
    );
    assert_eq!(
        ctx.db.discovery.count_pending_photos(Some("u0")).unwrap(),
        3
    );
    ctx.with_album_states(|albums| {
        for alb in albums {
            assert_eq!(alb.in_flight_batches, 0);
            assert!(alb.in_flight_posts.is_empty());
        }
    });
    post_batch.close(Duration::from_secs(2));
}

#[test]
fn commit_prepared_group_discards_later_albums_on_mid_group_attach_auth_error() {
    use w2g_sync::scheduler::commit_group::commit_prepared_group;

    let dir = TempDir::new().unwrap();
    let (ctx_arc, post_batch, _orig_backend, group) = setup_four_album_group(dir.path(), false);
    let backend = CoalescingRpcMock::new_with_attach_auth_fail("existing_1");
    let gp_client = Arc::new(
        w2g_gphotos::rpc::client::GPhotosClient::with_backend(
            "auth=mock",
            Arc::<CoalescingRpcMock>::clone(&backend),
        )
        .with_retry_sleeps(false),
    );
    // Rebind ctx with the failing-attach client via SyncRunContext::new.
    let mut filters = ctx_arc.default_filters.clone();
    filters.pipeline_depth = 3;
    let albums_cfg: Vec<(String, Vec<String>)> = (0..4)
        .map(|i| (format!("Alb{i}"), vec![format!("u{i}")]))
        .collect();
    let album_nums: HashMap<String, u32> = albums_cfg
        .iter()
        .map(|(n, uids)| {
            (
                n.clone(),
                ctx_arc
                    .db
                    .albums
                    .ensure_runtime_album_for_uids(n, uids)
                    .unwrap(),
            )
        })
        .collect();
    ctx_arc
        .db
        .albums
        .set_album_id("Alb0", "existing_0")
        .unwrap();
    ctx_arc
        .db
        .albums
        .set_album_id("Alb1", "existing_1")
        .unwrap();
    let (mut initial_albums, initial_discovery) = build_initial_album_and_discovery_states(
        &ctx_arc.db,
        &albums_cfg,
        &album_nums,
        &filters,
        &AlbumProfileFilters::default(),
    );
    for (i, b) in group.batches.iter().enumerate() {
        initial_albums[i].in_flight_batches = 1;
        for p in &b.posts {
            initial_albums[i].in_flight_posts.insert(p.clone());
        }
    }
    let ctx = Arc::new(SyncRunContext::new(SyncRunContextInit {
        db: Arc::clone(&ctx_arc.db),
        weibo: Arc::new(MockWeibo::default()),
        gp_client,
        media: Arc::new(MockMedia::default()),
        face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
        default_filters: ctx_arc.default_filters.clone(),
        profile_filters: AlbumProfileFilters::default(),
        abort: Arc::new(RunAbort::new(Arc::new(GracefulShutdown::new()))),
        post_batch: Arc::clone(&post_batch),
        batch_progress: BatchProgress::default(),
        activity: RunActivity::default(),
        max_wall_pages: None,
        scoped_run: false,
        feed_discovery: FeedDiscoveryConfig::default(),
        force_upload: true,
        trash_displaced_duplicates: false,
        dry_run: false,
        pipeline_depth: 3,
        run_id: None,
        started_at: Instant::now(),
        initial_albums,
        initial_discovery,
    }));

    let err = commit_prepared_group(&ctx, group).unwrap_err();
    assert!(err.is_google_auth_expired());

    // Alb0 committed (3 photos), while Alb1..Alb3 keep their 9 pending photos.
    assert_eq!(
        ctx.db.discovery.count_pending_photos(Some("u0")).unwrap(),
        0
    );
    assert_eq!(ctx.db.discovery.count_pending_photos(None).unwrap(), 9);
    ctx.with_album_states(|albums| {
        for alb in albums {
            assert_eq!(alb.in_flight_batches, 0);
            assert!(alb.in_flight_posts.is_empty());
        }
    });
    post_batch.close(Duration::from_secs(2));
}

#[test]
fn commit_prepared_group_preserves_preattached_and_attach_pending_on_auth_expired() {
    use w2g_sync::scheduler::commit_group::commit_prepared_group;

    let dir = TempDir::new().unwrap();
    let (ctx_arc, post_batch, _orig_backend, group) = setup_four_album_group(dir.path(), false);
    let backend = CoalescingRpcMock::new_with_attach_auth_fail_after("existing_0", "existing_1");
    let gp_client = Arc::new(
        w2g_gphotos::rpc::client::GPhotosClient::with_backend(
            "auth=mock",
            Arc::<CoalescingRpcMock>::clone(&backend),
        )
        .with_retry_sleeps(false),
    );
    let mut filters = ctx_arc.default_filters.clone();
    filters.pipeline_depth = 3;
    let albums_cfg: Vec<(String, Vec<String>)> = (0..4)
        .map(|i| (format!("Alb{i}"), vec![format!("u{i}")]))
        .collect();
    let album_nums: HashMap<String, u32> = albums_cfg
        .iter()
        .map(|(n, uids)| {
            (
                n.clone(),
                ctx_arc
                    .db
                    .albums
                    .ensure_runtime_album_for_uids(n, uids)
                    .unwrap(),
            )
        })
        .collect();
    ctx_arc
        .db
        .albums
        .set_album_id("Alb0", "existing_0")
        .unwrap();
    ctx_arc
        .db
        .albums
        .set_album_id("Alb1", "existing_1")
        .unwrap();
    let (mut initial_albums, initial_discovery) = build_initial_album_and_discovery_states(
        &ctx_arc.db,
        &albums_cfg,
        &album_nums,
        &filters,
        &AlbumProfileFilters::default(),
    );
    for (i, b) in group.batches.iter().enumerate() {
        initial_albums[i].in_flight_batches = 1;
        for p in &b.posts {
            initial_albums[i].in_flight_posts.insert(p.clone());
        }
    }
    let ctx = Arc::new(SyncRunContext::new(SyncRunContextInit {
        db: Arc::clone(&ctx_arc.db),
        weibo: Arc::new(MockWeibo::default()),
        gp_client,
        media: Arc::new(MockMedia::default()),
        face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
        default_filters: ctx_arc.default_filters.clone(),
        profile_filters: AlbumProfileFilters::default(),
        abort: Arc::new(RunAbort::new(Arc::new(GracefulShutdown::new()))),
        post_batch: Arc::clone(&post_batch),
        batch_progress: BatchProgress::default(),
        activity: RunActivity::default(),
        max_wall_pages: None,
        scoped_run: false,
        feed_discovery: FeedDiscoveryConfig::default(),
        force_upload: true,
        trash_displaced_duplicates: false,
        dry_run: false,
        pipeline_depth: 3,
        run_id: None,
        started_at: Instant::now(),
        initial_albums,
        initial_discovery,
    }));

    let err = commit_prepared_group(&ctx, group).unwrap_err();
    assert!(err.is_google_auth_expired());

    // Alb1 already succeeded preattach before Alb0 failed auth: it must persist Uploaded.
    assert!(ctx.db.read_view().pending_retry_uids(3).unwrap().is_empty());
    for j in 0..3 {
        let detail1 = ctx
            .db
            .query_photo_detail("u1", &format!("pid_1_{j}"))
            .unwrap()
            .unwrap();
        assert_eq!(detail1.item.status, "uploaded");
        assert!(
            detail1.media_key.as_deref().is_some_and(|k| !k.is_empty()),
            "Alb1 must keep its media key"
        );

        // Alb2 and Alb3 were not preattached, so their committed library keys must be saved
        // as attach-pending before discarding the remaining batches.
        for (alb_idx, uid) in [(2, "u2"), (3, "u3")] {
            let detail = ctx
                .db
                .query_photo_detail(uid, &format!("pid_{alb_idx}_{j}"))
                .unwrap()
                .unwrap();
            assert_eq!(detail.item.status, "pending");
            assert_eq!(detail.item.last_error.as_deref(), Some("attach-pending"));
            assert!(
                detail.media_key.as_deref().is_some_and(|k| !k.is_empty()),
                "Alb{alb_idx} must retain committed media key"
            );
        }
    }
    ctx.with_album_states(|albums| {
        for alb in albums {
            assert_eq!(alb.in_flight_batches, 0);
            assert!(alb.in_flight_posts.is_empty());
        }
    });
    post_batch.close(Duration::from_secs(2));
}
