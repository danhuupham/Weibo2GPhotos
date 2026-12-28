struct OrderedWeibo {
    inner: MockWeibo,
    wall_order: Mutex<Vec<(String, Option<String>)>>,
}

impl WeiboClientOps for OrderedWeibo {
    fn get_image_wall(
        &self,
        uid: &str,
        since_id: Option<&str>,
    ) -> Result<ImageWallPage, WeiboError> {
        self.wall_order
            .lock()
            .unwrap()
            .push((uid.to_owned(), since_id.map(str::to_owned)));
        self.inner.get_image_wall(uid, since_id)
    }

    fn get_post_detail(&self, post_id: &str) -> Result<Post, WeiboError> {
        self.inner.get_post_detail(post_id)
    }

    fn get_user_by_uid(&self, uid: &str) -> Result<User, WeiboError> {
        self.inner.get_user_by_uid(uid)
    }
}

#[test]
fn sliced_backfill_rotates_8_pages_per_turn_before_tier1() {
    let dir = TempDir::new().unwrap();
    let albums_cfg = vec![
        ("A_Big".to_owned(), vec!["u_big".to_owned()]),
        ("B_Small".to_owned(), vec!["u_small".to_owned()]),
        ("C_Done".to_owned(), vec!["u_done".to_owned()]),
    ];
    let (mut settings, db) = temp_settings_and_db(dir.path(), albums_cfg);
    settings.discovery.wall_page_delay = 0.0;

    // Mark u_done as discovery_completed = true.
    db.discovery
        .record_discovery_page(
            "u_done",
            &["done_p0".to_owned()],
            &[],
            None,
            true,
            &[PostRecord::new("done_p0")],
        )
        .unwrap();

    let weibo = Arc::new(OrderedWeibo {
        inner: MockWeibo::default(),
        wall_order: Mutex::new(Vec::new()),
    });
    let mut big_pages = Vec::new();
    for p in 0..10 {
        let cur = (p > 0).then(|| format!("big_{p}"));
        let next = (p < 9).then(|| format!("big_{}", p + 1));
        let post_id = format!("big_post_{p}");
        big_pages.push((
            cur,
            vec![ImageWallItem {
                post_id: post_id.clone(),
                pid_hint: None,
            }],
            next,
        ));
        weibo.inner.posts.lock().unwrap().insert(
            post_id.clone(),
            Ok(Post {
                id: post_id,
                ..Post::default()
            }),
        );
    }
    weibo
        .inner
        .wall_pages
        .lock()
        .unwrap()
        .insert("u_big".to_owned(), big_pages);
    weibo.inner.wall_pages.lock().unwrap().insert(
        "u_small".to_owned(),
        vec![(
            None,
            vec![ImageWallItem {
                post_id: "small_p".to_owned(),
                pid_hint: None,
            }],
            None,
        )],
    );
    weibo.inner.posts.lock().unwrap().insert(
        "small_p".to_owned(),
        Ok(Post {
            id: "small_p".to_owned(),
            ..Post::default()
        }),
    );
    weibo.inner.wall_pages.lock().unwrap().insert(
        "u_done".to_owned(),
        vec![(
            None,
            vec![ImageWallItem {
                post_id: "done_p0".to_owned(),
                pid_hint: None,
            }],
            None,
        )],
    );

    let backend = Arc::new(MockMobileBackend::default());
    let gp_client = MockMobileBackend::client(backend);
    let weibo_ops: Arc<dyn WeiboClientOps> = Arc::<OrderedWeibo>::clone(&weibo);
    crate::support::bind_test_destinations(&settings, &db);
    run_sync_with_deps(
        &settings,
        SyncDeps {
            db: Arc::clone(&db),
            weibo: weibo_ops,
            gp_client,
            media: Arc::new(MockMedia::default()),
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

    let order = weibo.wall_order.lock().unwrap();
    // New UIDs backfill first: u_big runs an 8-page slice, then u_small, then u_big's last 2 pages.
    assert!(order[0..=7].iter().all(|(u, _)| u == "u_big"));
    assert_eq!(order[8].0, "u_small");
    assert!(order[9..=10].iter().all(|(u, _)| u == "u_big"));
    // Tier 1 completed UID ("u_done") runs after the backfill.
    assert_eq!(order[11].0, "u_done");
    assert_eq!(order.len(), 12);
}

#[test]
fn adaptive_ttl_skips_fresh_completed_uid_only_when_live_paced() {
    let now = 1_750_000_000_i64;
    assert_eq!(
        adaptive_wall_ttl_secs(Some((now - 2 * 86_400) as f64), 0, now),
        1_800
    );
    assert_eq!(
        adaptive_wall_ttl_secs(Some((now - 20 * 86_400) as f64), 0, now),
        7_200
    );
    assert_eq!(
        adaptive_wall_ttl_secs(Some((now - 90 * 86_400) as f64), 1, now),
        21_600
    );
    assert_eq!(
        adaptive_wall_ttl_secs(Some((now - 90 * 86_400) as f64), 3, now),
        43_200
    );

    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(
        dir.path(),
        vec![("Alb".to_owned(), vec!["1001".to_owned()])],
    );
    settings.discovery.wall_page_delay = 3.0;
    let mut post = PostRecord::new("p_recent");
    post.posted_ts = Some((jiff::Timestamp::now().as_second() - 3600) as f64);
    db.discovery
        .record_discovery_page("1001", &["p_recent".to_owned()], &[], None, true, &[post])
        .unwrap();
    let live_now = jiff::Timestamp::now().as_second();
    db.discovery
        .record_uid_wall_checked("1001", live_now - 60, false)
        .unwrap();

    assert!(should_skip_fresh_uid(&db, "1001", true, None, live_now));
    assert!(!should_skip_fresh_uid(&db, "1001", false, None, live_now));
    assert!(!should_skip_fresh_uid(&db, "1001", true, Some(1), live_now));

    let weibo = Arc::new(MockWeibo::default());
    let backend = Arc::new(MockMobileBackend::default());
    let gp_client = MockMobileBackend::client(backend);
    let (filters, profile) = build_run_filters(&settings);
    let album_nums = HashMap::from([(
        "Alb".to_owned(),
        db.albums
            .ensure_runtime_album_for_uids("Alb", &["1001".to_owned()])
            .unwrap(),
    )]);
    let (albums, tracks) = build_initial_album_and_discovery_states(
        &db,
        &settings.albums,
        &album_nums,
        &filters,
        &profile,
    );
    let shutdown = Arc::new(GracefulShutdown::new());
    let abort = Arc::new(RunAbort::new(Arc::clone(&shutdown)));
    let post_batch = Arc::new(PostBatchWorker::start(
        Arc::clone(&gp_client),
        Arc::clone(&db),
        None,
    ));
    let ctx = SyncRunContext::new(SyncRunContextInit {
        db: Arc::clone(&db),
        weibo: Arc::<MockWeibo>::clone(&weibo),
        gp_client,
        media: Arc::new(MockMedia::default()),
        face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
        default_filters: filters,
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
        initial_albums: albums,
        initial_discovery: tracks,
    });

    run_discovery_worker(&ctx, 3.0);
    assert_eq!(weibo.wall_calls.load(Ordering::SeqCst), 0);
    post_batch.close(Duration::from_secs(5));
}
