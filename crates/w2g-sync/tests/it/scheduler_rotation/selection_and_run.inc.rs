#[test]
fn next_album_pending_chunk_coalesces_multi_uid_posts_within_budget() {
    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(
        dir.path(),
        vec![("Alb".to_owned(), vec!["1".to_owned(), "2".to_owned()])],
    );
    settings.photos_per_batch = 3;
    let album_num = db
        .albums
        .ensure_runtime_album_for_uids("Alb", &["1".to_owned(), "2".to_owned()])
        .unwrap();

    let mut p_a = PendingPhoto::new("a1", "pa", None, 1, 2);
    p_a.taken_ts = Some(300.0);
    let mut p_a2 = PendingPhoto::new("a2", "pa", None, 2, 2);
    p_a2.taken_ts = Some(300.0);
    let mut post_a = PostRecord::new("pa");
    post_a.posted_ts = Some(300.0);
    db.discovery
        .add_pending("1", &["pa".to_owned()], &[p_a, p_a2], &[post_a])
        .unwrap();

    let mut p_b = PendingPhoto::new("b1", "pb", None, 1, 1);
    p_b.taken_ts = Some(250.0);
    let mut post_b = PostRecord::new("pb");
    post_b.posted_ts = Some(250.0);
    db.discovery
        .add_pending("2", &["pb".to_owned()], &[p_b], &[post_b])
        .unwrap();

    let mut p_c = PendingPhoto::new("c1", "pc", None, 1, 1);
    p_c.taken_ts = Some(100.0);
    let mut post_c = PostRecord::new("pc");
    post_c.posted_ts = Some(100.0);
    db.discovery
        .add_pending("1", &["pc".to_owned()], &[p_c], &[post_c])
        .unwrap();

    let mut state = AlbumRunState {
        album_num,
        album_name: "Alb".to_owned(),
        uids: vec!["1".to_owned(), "2".to_owned()],
        filters: AlbumFilters::from_settings(&settings),
        in_flight_batches: 0,
        in_flight_posts: HashSet::new(),
        attempted_posts: HashSet::new(),
        uploaded_count_cached: 0,
        batch_num: 0,
        stats: SyncStats::default(),
        per_uid_stats: HashMap::new(),
        active: true,
        hash_index: None,
    };

    let (posts1, cands1) = next_album_pending_chunk(&db, &mut state).unwrap();
    assert_eq!(
        posts1,
        vec![
            ("1".to_owned(), "pa".to_owned()),
            ("2".to_owned(), "pb".to_owned()),
        ]
    );
    assert_eq!(cands1.len(), 3);
    assert_eq!(cands1[0].uid, "1");
    assert_eq!(cands1[0].uid_rank, 0);
    assert_eq!(cands1[2].uid, "2");
    assert_eq!(cands1[2].uid_rank, 1);
    // Missing metadata stays pending instead of becoming a fabricated empty caption.
    assert!(cands1.iter().all(|c| c.caption.is_none()));

    let (posts2, cands2) = next_album_pending_chunk(&db, &mut state).unwrap();
    assert_eq!(posts2, vec![("1".to_owned(), "pc".to_owned())]);
    assert_eq!(cands2.len(), 1);
    assert!(next_album_pending_chunk(&db, &mut state).is_none());
}

#[test]
fn select_next_album_ranks_bootstrap_window_warm_lru_and_recency() {
    let dir = TempDir::new().unwrap();
    let albums_cfg = vec![
        ("Boot".to_owned(), vec!["u_boot".to_owned()]),
        ("Warm".to_owned(), vec!["u_warm".to_owned()]),
        ("ColdNewer".to_owned(), vec!["u_cold".to_owned()]),
        ("InFlight".to_owned(), vec!["u_flight".to_owned()]),
    ];
    let (settings, db) = temp_settings_and_db(dir.path(), albums_cfg.clone());
    let mut album_nums = HashMap::new();
    for (name, uids) in &albums_cfg {
        album_nums.insert(
            name.clone(),
            db.albums.ensure_runtime_album_for_uids(name, uids).unwrap(),
        );
    }

    // Seed uploaded photo for Warm, ColdNewer, InFlight so only Boot has uploaded_count == 0.
    for (uid, alb) in [
        ("u_warm", "Warm"),
        ("u_cold", "ColdNewer"),
        ("u_flight", "InFlight"),
    ] {
        let rec = crate::support::make_uploaded_record(
            &format!("up_{uid}"),
            &format!("up_post_{uid}"),
            &format!("mk_{uid}"),
            &format!("dk_{uid}"),
            None,
            None,
        );
        db.photos
            .record_batch_sync(
                uid,
                1,
                &[format!("up_post_{uid}")],
                &[rec],
                Some(alb),
                &[PostRecord::new(format!("up_post_{uid}"))],
            )
            .unwrap();
    }

    // Window 100 spans [100 * 14d, 101 * 14d). Both Warm and ColdNewer are in window 100.
    let win100_base = 100.0 * 14.0 * 86_400.0;
    for (uid, pid, post_id, ts) in [
        ("u_boot", "pb", "post_boot", 1000.0),
        ("u_warm", "pw", "post_warm", win100_base + 100.0),
        ("u_cold", "pc", "post_cold", win100_base + 5_000.0),
        ("u_flight", "pf", "post_flight", win100_base + 99_999.0),
    ] {
        let mut ph = PendingPhoto::new(pid, post_id, None, 1, 1);
        ph.taken_ts = Some(ts);
        let mut pr = PostRecord::new(post_id);
        pr.posted_ts = Some(ts);
        db.discovery
            .add_pending(uid, &[post_id.to_owned()], &[ph], &[pr])
            .unwrap();
    }

    let (filters, profile) = build_run_filters(&settings);
    let (mut states, tracks) =
        build_initial_album_and_discovery_states(&db, &albums_cfg, &album_nums, &filters, &profile);

    let backend = Arc::new(MockMobileBackend::default());
    let gp_client = MockMobileBackend::client(backend);
    let shutdown = Arc::new(GracefulShutdown::new());
    let abort = Arc::new(RunAbort::new(Arc::clone(&shutdown)));
    let post_batch = Arc::new(PostBatchWorker::start(
        Arc::clone(&gp_client),
        Arc::clone(&db),
        None,
    ));
    let ctx = SyncRunContext::new(SyncRunContextInit {
        db: Arc::clone(&db),
        weibo: Arc::new(MockWeibo::default()),
        gp_client,
        media: Arc::new(MockMedia::default()),
        face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
        default_filters: filters.clone(),
        profile_filters: profile,
        abort,
        post_batch: Arc::clone(&post_batch),
        batch_progress: BatchProgress::new(),
        activity: RunActivity::new(),
        max_wall_pages: None,
        scoped_run: false,
        feed_discovery: FeedDiscoveryConfig::default(),
        force_upload: false,
        trash_displaced_duplicates: false,
        dry_run: false,
        pipeline_depth: 1,
        run_id: None,
        started_at: Instant::now(),
        initial_albums: Vec::new(),
        initial_discovery: tracks,
    });

    // Mark InFlight as busy and warm up "Warm" in the 32-slot LRU.
    let in_flight_pos = states
        .iter()
        .position(|s| s.album_name == "InFlight")
        .unwrap();
    states[in_flight_pos].in_flight_batches = 1;
    assert!(ctx.album_index_for("Warm", &filters).is_some());

    // 1. Bootstrap boost wins even with oldest posted_ts (1000.0).
    let boot_pos = states.iter().position(|s| s.album_name == "Boot").unwrap();
    assert_eq!(select_next_album(&db, &states, &ctx), Some(boot_pos));

    // Simulate Boot uploading its first photo -> warm LRU beats cold inside same 14d window!
    states[boot_pos].uploaded_count_cached = 1;
    let warm_pos = states.iter().position(|s| s.album_name == "Warm").unwrap();
    assert_eq!(select_next_album(&db, &states, &ctx), Some(warm_pos));

    post_batch.close(Duration::from_secs(5));
}

#[test]
fn completion_check_and_scheduler_constants_hold() {
    assert!(
        CompletionCheck {
            discovery_completed: true,
            discovery_phase: UidDiscoveryPhase::Completed,
            pending: 0,
            in_flight_posts: 0,
            discovery_failures: 0,
            failed_total: 0,
            max_wall_pages: None,
            is_stopping: false,
        }
        .is_complete()
    );
    assert!(
        !CompletionCheck {
            discovery_completed: true,
            discovery_phase: UidDiscoveryPhase::Completed,
            pending: 0,
            in_flight_posts: 1,
            discovery_failures: 0,
            failed_total: 0,
            max_wall_pages: None,
            is_stopping: false,
        }
        .is_complete()
    );
    assert!(
        !CompletionCheck {
            discovery_completed: true,
            discovery_phase: UidDiscoveryPhase::Completed,
            pending: 0,
            in_flight_posts: 0,
            discovery_failures: 0,
            failed_total: 0,
            max_wall_pages: Some(5),
            is_stopping: false,
        }
        .is_complete()
    );
    assert!(
        !CompletionCheck {
            discovery_completed: true,
            discovery_phase: UidDiscoveryPhase::Completed,
            pending: 1,
            in_flight_posts: 0,
            discovery_failures: 0,
            failed_total: 0,
            max_wall_pages: None,
            is_stopping: false,
        }
        .is_complete()
    );
    assert_eq!(BACKFILL_SLICE_PAGES, 8);
}

#[test]
fn should_force_upload_tracks_check_remote_duplicates() {
    let dir = TempDir::new().unwrap();
    let (mut settings, _db) = temp_settings_and_db(dir.path(), vec![]);
    assert!(!settings.safety.check_remote_duplicates);
    assert!(should_force_upload(&settings));

    settings.safety.check_remote_duplicates = true;
    assert!(!should_force_upload(&settings));
}

#[test]
fn end_to_end_offline_scheduler_sync_uploads_and_completes_run() {
    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(
        dir.path(),
        vec![("Album One".to_owned(), vec!["1001".to_owned()])],
    );
    settings.pipeline_depth = 2;

    let weibo = Arc::new(MockWeibo::default());
    weibo.wall_pages.lock().unwrap().insert(
        "1001".to_owned(),
        vec![(
            None,
            vec![ImageWallItem {
                post_id: "p100".to_owned(),
                pid_hint: None,
            }],
            None,
        )],
    );
    weibo.posts.lock().unwrap().insert(
        "p100".to_owned(),
        Ok(Post {
            id: "p100".to_owned(),
            created_at: Some(parse_offset_datetime("2026-04-01T10:00:00+08:00").unwrap()),
            pic_urls: vec!["https://wx1.sinaimg.cn/large/pic100.jpg".to_owned()],
            ..Post::default()
        }),
    );

    let media = Arc::new(MockMedia::default());
    let jpg = make_patterned_jpeg(200, 200, 77);
    media.previews.lock().unwrap().insert(
        "https://wx1.sinaimg.cn/mw1024/pic100.jpg".to_owned(),
        jpg.clone(),
    );
    media.originals.lock().unwrap().insert(
        "https://wx1.sinaimg.cn/large/pic100.jpg".to_owned(),
        Ok(Some(jpg)),
    );

    let backend = Arc::new(MockMobileBackend::default());
    let gp_client = MockMobileBackend::client(Arc::clone(&backend));
    let face_filter = Arc::new(MockFaceAnalyzer::default());
    let shutdown = Arc::new(GracefulShutdown::new());

    crate::support::bind_test_destinations(&settings, &db);
    let stats = run_sync_with_deps(
        &settings,
        SyncDeps {
            db: Arc::clone(&db),
            weibo,
            gp_client,
            media,
            face_filter: Some(face_filter),
            shutdown,
            report_interval_secs: None,
            batch_progress: None,
            activity: None,
        },
        None,
        false,
    )
    .unwrap();

    assert_eq!(stats.uploaded, 1);
    assert!(backend.created_albums.lock().unwrap().is_empty());
    assert_eq!(backend.added_to_album.lock().unwrap().len(), 1);
    assert_eq!(db.get_stats().unwrap().uploaded_photos, 1);
    assert!(
        db.discovery
            .get_user_state("1001")
            .unwrap()
            .full_sync_completed
    );
}

#[test]
fn dry_run_sync_does_not_upload_or_mutate_db() {
    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(
        dir.path(),
        vec![("Alb".to_owned(), vec!["1001".to_owned()])],
    );
    settings.dry_run = true;
    settings.gp_auth_data.clear();

    let weibo = Arc::new(MockWeibo::default());
    weibo.wall_pages.lock().unwrap().insert(
        "1001".to_owned(),
        vec![(
            None,
            vec![ImageWallItem {
                post_id: "p_dry".to_owned(),
                pid_hint: None,
            }],
            None,
        )],
    );
    weibo.posts.lock().unwrap().insert(
        "p_dry".to_owned(),
        Ok(Post {
            id: "p_dry".to_owned(),
            created_at: Some(parse_offset_datetime("2026-04-01T10:00:00+08:00").unwrap()),
            pic_urls: vec!["https://wx1.sinaimg.cn/large/dry_pic.jpg".to_owned()],
            ..Post::default()
        }),
    );

    let media = Arc::new(MockMedia::default());
    let jpg = make_patterned_jpeg(200, 200, 42);
    media.previews.lock().unwrap().insert(
        "https://wx1.sinaimg.cn/mw1024/dry_pic.jpg".to_owned(),
        jpg.clone(),
    );
    media.originals.lock().unwrap().insert(
        "https://wx1.sinaimg.cn/large/dry_pic.jpg".to_owned(),
        Ok(Some(jpg)),
    );

    let backend = Arc::new(MockMobileBackend::default());
    let gp_client = MockMobileBackend::client(Arc::clone(&backend));
    let face_filter = Arc::new(MockFaceAnalyzer::default());
    let shutdown = Arc::new(GracefulShutdown::new());

    crate::support::bind_test_destinations(&settings, &db);
    let stats = run_sync_with_deps(
        &settings,
        SyncDeps {
            db: Arc::clone(&db),
            weibo,
            gp_client,
            media,
            face_filter: Some(face_filter),
            shutdown,
            report_interval_secs: None,
            batch_progress: None,
            activity: None,
        },
        None,
        false,
    )
    .unwrap();

    assert_eq!(stats.uploaded, 1);
    assert_eq!(
        *backend.created_albums.lock().unwrap(),
        Vec::<(String, String)>::new()
    );
    assert_eq!(
        *backend.committed_items.lock().unwrap(),
        Vec::<(String, Option<String>)>::new()
    );
    assert_eq!(db.get_stats().unwrap().uploaded_photos, 0);
    assert!(
        !db.discovery
            .get_user_state("1001")
            .unwrap()
            .full_sync_completed
    );
    let run_count = db.get_stats().unwrap().sync_runs_count;
    assert_eq!(run_count, 0);
}

#[test]
fn visitor_restricted_wall_fails_only_target_uid_without_fatal_abort() {
    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(
        dir.path(),
        vec![
            ("RestrictedAlb".to_owned(), vec!["1001".to_owned()]),
            ("PublicAlb".to_owned(), vec!["1002".to_owned()]),
        ],
    );
    settings.discovery.wall_page_delay = 0.0;

    let weibo = Arc::new(MockWeibo::default());
    weibo.wall_errors.lock().unwrap().insert(
        "1001".to_owned(),
        WeiboError::visitor_restricted("Wall requires personal login"),
    );
    weibo.wall_pages.lock().unwrap().insert(
        "1002".to_owned(),
        vec![(
            None,
            vec![ImageWallItem {
                post_id: "p_pub".to_owned(),
                pid_hint: None,
            }],
            None,
        )],
    );
    weibo.posts.lock().unwrap().insert(
        "p_pub".to_owned(),
        Ok(Post {
            id: "p_pub".to_owned(),
            created_at: Some(parse_offset_datetime("2026-04-02T10:00:00+08:00").unwrap()),
            pic_urls: vec!["https://wx1.sinaimg.cn/large/pub_pic.jpg".to_owned()],
            ..Post::default()
        }),
    );

    let media = Arc::new(MockMedia::default());
    let jpg = make_patterned_jpeg(200, 200, 44);
    media.previews.lock().unwrap().insert(
        "https://wx1.sinaimg.cn/mw1024/pub_pic.jpg".to_owned(),
        jpg.clone(),
    );
    media.originals.lock().unwrap().insert(
        "https://wx1.sinaimg.cn/large/pub_pic.jpg".to_owned(),
        Ok(Some(jpg)),
    );

    let backend = Arc::new(MockMobileBackend::default());
    let gp_client = MockMobileBackend::client(Arc::clone(&backend));
    let weibo_ops: Arc<dyn WeiboClientOps> = Arc::<MockWeibo>::clone(&weibo);
    crate::support::bind_test_destinations(&settings, &db);
    let stats = run_sync_with_deps(
        &settings,
        SyncDeps {
            db: Arc::clone(&db),
            weibo: weibo_ops,
            gp_client,
            media,
            face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
            shutdown: Arc::new(GracefulShutdown::new()),
            report_interval_secs: None,
            batch_progress: None,
            activity: None,
        },
        None,
        false,
    )
    .unwrap();

    assert_eq!(stats.uploaded, 1);
    // Permanent VisitorRestricted wall error does not spin 3 retry attempts, withholds
    // full_sync_completed on 1001, and lets 1002 complete cleanly.
    assert_eq!(weibo.wall_calls.load(Ordering::SeqCst), 2);
    assert!(
        !db.discovery
            .get_user_state("1001")
            .unwrap()
            .full_sync_completed
    );
    assert!(
        db.discovery
            .get_user_state("1002")
            .unwrap()
            .full_sync_completed
    );
}

#[test]
fn album_index_lru_bounds_at_32_and_never_evicts_in_flight() {
    let dir = TempDir::new().unwrap();
    let albums_cfg: Vec<(String, Vec<String>)> = (0..35)
        .map(|i| (format!("Alb{i:02}"), vec![format!("u{i:02}")]))
        .collect();
    let (settings, db) = temp_settings_and_db(dir.path(), albums_cfg.clone());
    let mut album_nums = HashMap::new();
    for (name, uids) in &albums_cfg {
        album_nums.insert(
            name.clone(),
            db.albums.ensure_runtime_album_for_uids(name, uids).unwrap(),
        );
    }
    let (filters, profile) = build_run_filters(&settings);
    let (mut states, tracks) =
        build_initial_album_and_discovery_states(&db, &albums_cfg, &album_nums, &filters, &profile);
    // Protect Alb00 from eviction by marking it in-flight.
    states[0].in_flight_batches = 1;

    let backend = Arc::new(MockMobileBackend::default());
    let gp_client = MockMobileBackend::client(backend);
    let shutdown = Arc::new(GracefulShutdown::new());
    let abort = Arc::new(RunAbort::new(Arc::clone(&shutdown)));
    let post_batch = Arc::new(PostBatchWorker::start(
        Arc::clone(&gp_client),
        Arc::clone(&db),
        None,
    ));
    let ctx = SyncRunContext::new(SyncRunContextInit {
        db: Arc::clone(&db),
        weibo: Arc::new(MockWeibo::default()),
        gp_client,
        media: Arc::new(MockMedia::default()),
        face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
        default_filters: filters.clone(),
        profile_filters: profile,
        abort,
        post_batch: Arc::clone(&post_batch),
        batch_progress: BatchProgress::new(),
        activity: RunActivity::new(),
        max_wall_pages: None,
        scoped_run: false,
        feed_discovery: FeedDiscoveryConfig::default(),
        force_upload: false,
        trash_displaced_duplicates: false,
        dry_run: false,
        pipeline_depth: 1,
        run_id: None,
        started_at: Instant::now(),
        initial_albums: states,
        initial_discovery: tracks,
    });

    for i in 0..35 {
        assert!(
            ctx.album_index_for(&format!("Alb{i:02}"), &filters)
                .is_some()
        );
    }
    assert_eq!(ctx.cached_album_index_count(), ALBUM_INDEX_LRU_CAP);
    assert!(ctx.is_album_index_cached("Alb00"));
    assert!(!ctx.is_album_index_cached("Alb01"));
    assert!(!ctx.is_album_index_cached("Alb02"));
    assert!(!ctx.is_album_index_cached("Alb03"));
    assert!(ctx.is_album_index_cached("Alb34"));

    post_batch.close(Duration::from_secs(5));
}
