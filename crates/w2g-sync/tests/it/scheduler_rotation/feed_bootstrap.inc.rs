#[derive(Default)]
struct MockFeedWeibo {
    inner: MockWeibo,
    supports_feed: bool,
    groups: Mutex<Vec<FeedGroup>>,
    feed_pages: Mutex<HashMap<Option<String>, FeedTimelinePage>>,
    followed_uids: Mutex<HashSet<String>>,
    wall_uids_called: Mutex<Vec<String>>,
    feed_calls: AtomicUsize,
    profile_calls: AtomicUsize,
}

impl MockFeedWeibo {
    fn new(supports_feed: bool, followed: impl IntoIterator<Item = String>) -> Self {
        Self {
            inner: MockWeibo::default(),
            supports_feed,
            groups: Mutex::new(vec![FeedGroup {
                gid: "110001000000001".to_owned(),
                list_id: "110001000000001".to_owned(),
                title: "最新微博".to_owned(),
                uid: Some("1000000001".to_owned()),
            }]),
            feed_pages: Mutex::new(HashMap::new()),
            followed_uids: Mutex::new(followed.into_iter().collect()),
            wall_uids_called: Mutex::new(Vec::new()),
            feed_calls: AtomicUsize::new(0),
            profile_calls: AtomicUsize::new(0),
        }
    }
}

impl WeiboClientOps for MockFeedWeibo {
    fn get_image_wall(
        &self,
        uid: &str,
        since_id: Option<&str>,
    ) -> Result<ImageWallPage, WeiboError> {
        self.wall_uids_called.lock().unwrap().push(uid.to_owned());
        self.inner.get_image_wall(uid, since_id)
    }

    fn get_post_detail(&self, post_id: &str) -> Result<Post, WeiboError> {
        self.inner.get_post_detail(post_id)
    }

    fn get_user_by_uid(&self, uid: &str) -> Result<User, WeiboError> {
        self.profile_calls.fetch_add(1, Ordering::SeqCst);
        self.inner.get_user_by_uid(uid)
    }

    fn supports_feed_discovery(&self) -> bool {
        self.supports_feed
    }

    fn get_feed_groups(&self) -> Result<Vec<FeedGroup>, WeiboError> {
        Ok(self.groups.lock().unwrap().clone())
    }

    fn get_group_timeline(
        &self,
        _list_id: &str,
        max_id: Option<&str>,
        _count: usize,
    ) -> Result<FeedTimelinePage, WeiboError> {
        self.feed_calls.fetch_add(1, Ordering::SeqCst);
        Ok(self
            .feed_pages
            .lock()
            .unwrap()
            .get(&max_id.map(str::to_owned))
            .cloned()
            .unwrap_or_default())
    }

    fn fetch_followed_uids(
        &self,
        _wanted: &HashSet<String>,
        _stop_event: Option<&StopEvent>,
    ) -> Result<HashSet<String>, WeiboError> {
        Ok(self.followed_uids.lock().unwrap().clone())
    }
}

struct SeededFeedEnv {
    db: Arc<w2g_db::core::SyncDatabase>,
    filters: AlbumFilters,
    profile: AlbumProfileFilters,
    albums: Vec<AlbumRunState>,
    tracks: Vec<w2g_sync::scheduler::state::UidDiscoveryTrack>,
}

fn seed_completed_uids(
    dir: &Path,
    uids: &[String],
    checked_ts: i64,
    latest_post_ts: f64,
) -> SeededFeedEnv {
    let albums_cfg: Vec<(String, Vec<String>)> = uids
        .iter()
        .map(|u| (format!("Alb_{u}"), vec![u.clone()]))
        .collect();
    let (mut settings, db) = temp_settings_and_db(dir, albums_cfg.clone());
    settings.discovery.wall_page_delay = 0.0;
    let mut album_nums = HashMap::new();
    for (name, u) in &albums_cfg {
        album_nums.insert(
            name.clone(),
            db.albums.ensure_runtime_album_for_uids(name, u).unwrap(),
        );
    }
    for u in uids {
        let pid = format!("known_{u}");
        let mut post = PostRecord::new(&pid);
        post.posted_ts = Some(latest_post_ts);
        db.discovery
            .record_discovery_page(u, &[pid], &[], None, true, &[post])
            .unwrap();
        db.discovery
            .record_uid_wall_checked(u, checked_ts, false)
            .unwrap();
    }
    let (filters, profile) = build_run_filters(&settings);
    let (albums, mut tracks) =
        build_initial_album_and_discovery_states(&db, &albums_cfg, &album_nums, &filters, &profile);
    // The mock worker needs a resolved name, not a separate database commit per UID.
    for track in &mut tracks {
        track.screen_name.clone_from(&track.uid);
    }
    SeededFeedEnv {
        db,
        filters,
        profile,
        albums,
        tracks,
    }
}

fn build_feed_ctx(
    seeded: SeededFeedEnv,
    weibo: Arc<MockFeedWeibo>,
    max_wall_pages: Option<u64>,
    scoped_run: bool,
    feed_discovery: FeedDiscoveryConfig,
) -> (Arc<SyncRunContext>, Arc<PostBatchWorker>) {
    let backend = Arc::new(MockMobileBackend::default());
    let gp_client = MockMobileBackend::client(backend);
    let shutdown = Arc::new(GracefulShutdown::new());
    let abort = Arc::new(RunAbort::new(Arc::clone(&shutdown)));
    let post_batch = Arc::new(PostBatchWorker::start(
        Arc::clone(&gp_client),
        Arc::clone(&seeded.db),
        None,
    ));
    let ctx = Arc::new(SyncRunContext::new(SyncRunContextInit {
        db: seeded.db,
        weibo,
        gp_client,
        media: Arc::new(MockMedia::default()),
        face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
        default_filters: seeded.filters,
        profile_filters: seeded.profile,
        abort,
        post_batch: Arc::clone(&post_batch),
        batch_progress: BatchProgress::new(),
        activity: RunActivity::new(),
        max_wall_pages,
        scoped_run,
        feed_discovery,
        force_upload: false,
        trash_displaced_duplicates: false,
        dry_run: false,
        pipeline_depth: 1,
        run_id: None,
        started_at: Instant::now(),
        initial_albums: seeded.albums,
        initial_discovery: seeded.tracks,
    }));
    (ctx, post_batch)
}

#[test]
fn scheduler_idle_wait_expires_without_work_and_notification_advances_generation() {
    let dir = TempDir::new().unwrap();
    let seeded = seed_completed_uids(
        dir.path(),
        &["u01".to_owned()],
        1_800_000_000,
        1_799_999_900.0,
    );
    let (ctx, post_batch) = build_feed_ctx(
        seeded,
        Arc::new(MockFeedWeibo::default()),
        None,
        false,
        FeedDiscoveryConfig::default(),
    );

    let seen = ctx.work_generation();
    let timeout = Duration::from_millis(50);
    let started = Instant::now();
    ctx.wait_for_work_timeout(seen, timeout);
    let elapsed = started.elapsed();
    let after_wait = ctx.work_generation();
    ctx.notify_work_ready();
    let after_notification = ctx.work_generation();
    post_batch.close(Duration::from_secs(5));

    // No discovery or upload worker is running. Assert the deadline's
    // lower bound, not an upper bound that depends on scheduler speed.
    assert_eq!(after_wait, seen);
    assert!(elapsed >= timeout, "idle wait returned before its timeout");
    assert_ne!(after_notification, seen);
}

#[test]
fn partial_destination_roster_keeps_group_watermark_until_binding_is_repaired() {
    let dir = TempDir::new().unwrap();
    let now = jiff::Timestamp::now().as_second();
    let healthy: Vec<String> = (1..=10).map(|i| format!("u{i:02}")).collect();
    let omitted = "u11";
    let (mut settings, db) = temp_settings_and_db(
        dir.path(),
        vec![
            ("Healthy".to_owned(), healthy.clone()),
            ("Unbound".to_owned(), vec![omitted.to_owned()]),
        ],
    );
    settings.discovery.wall_page_delay = 0.0;
    settings.discovery.feed_discovery = true;
    for (album, uids) in &settings.albums {
        db.albums
            .ensure_runtime_album_for_uids(album, uids)
            .unwrap();
        for uid in uids {
            db.discovery
                .record_discovery_page(uid, std::slice::from_ref(uid), &[], None, true, &[])
                .unwrap();
            db.discovery
                .record_uid_wall_checked(uid, now - 60, false)
                .unwrap();
        }
    }
    db.albums.set_album_id("Healthy", "healthy_id").unwrap();

    let group = 110_001_000_000_001;
    db.discovery
        .set_feed_watermark(group, 500, now - 60)
        .unwrap();
    let before = db.discovery.get_feed_watermark().unwrap();
    let weibo = Arc::new(MockFeedWeibo::new(
        true,
        healthy.iter().cloned().chain([omitted.to_owned()]),
    ));
    let feed_post = |id: i64, ts: i64| FeedPostSummary {
        post_id: id.to_string(),
        numeric_id: Some(id),
        uid: omitted.to_owned(),
        created_ts: Some(ts),
        is_original: true,
        has_photos: true,
        is_pinned_or_promoted: false,
    };
    weibo.feed_pages.lock().unwrap().insert(
        None,
        FeedTimelinePage {
            items: vec![feed_post(501, now), feed_post(500, now - 60)],
            next_max_id: None,
        },
    );

    let run = || {
        run_sync_with_deps(
            &settings,
            SyncDeps {
                db: Arc::clone(&db),
                weibo: Arc::<MockFeedWeibo>::clone(&weibo),
                gp_client: MockMobileBackend::client(Arc::new(MockMobileBackend::default())),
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
    };
    let err = run().unwrap_err();
    assert!(err.to_string().contains("Unbound"), "{err}");
    assert_eq!(weibo.feed_calls.load(Ordering::SeqCst), 0);
    assert_eq!(db.discovery.get_feed_watermark().unwrap(), before);
    let mut walls = std::mem::take(&mut *weibo.wall_uids_called.lock().unwrap());
    walls.sort();
    assert_eq!(walls, healthy);

    db.albums.set_album_id("Unbound", "repaired_id").unwrap();
    run().unwrap();
    assert_eq!(weibo.feed_calls.load(Ordering::SeqCst), 1);
    assert_eq!(*weibo.wall_uids_called.lock().unwrap(), [omitted]);
    assert_eq!(
        db.discovery.get_feed_watermark().unwrap(),
        Some(FeedWatermark {
            group_id: group,
            post_id: 501,
            posted_ts: now,
        })
    );
}

#[test]
fn fast_feed_initial_seed_runs_full_walls_and_persists_watermark() {
    let dir = TempDir::new().unwrap();
    let now = jiff::Timestamp::now().as_second();
    let uids: Vec<String> = (1..=10).map(|i| format!("u{i:02}")).collect();
    let seeded = seed_completed_uids(dir.path(), &uids, now - 60, (now - 3600) as f64);
    let db = Arc::clone(&seeded.db);

    let weibo = Arc::new(MockFeedWeibo::new(true, uids));
    weibo.feed_pages.lock().unwrap().insert(
        None,
        FeedTimelinePage {
            items: vec![FeedPostSummary {
                post_id: "5000100".to_owned(),
                numeric_id: Some(5_000_100),
                uid: "u01".to_owned(),
                created_ts: Some(now - 30),
                is_original: true,
                has_photos: true,
                is_pinned_or_promoted: false,
            }],
            next_max_id: Some("5000090".to_owned()),
        },
    );
    weibo.inner.wall_pages.lock().unwrap().insert(
        "u01".to_owned(),
        vec![(
            None,
            vec![ImageWallItem {
                post_id: "5000100".to_owned(),
                pid_hint: None,
            }],
            None,
        )],
    );
    weibo.inner.posts.lock().unwrap().insert(
        "5000100".to_owned(),
        Ok(Post {
            id: "5000100".to_owned(),
            ..Post::default()
        }),
    );

    let (ctx, post_batch) = build_feed_ctx(
        seeded,
        Arc::clone(&weibo),
        None,
        false,
        FeedDiscoveryConfig::default(),
    );
    run_discovery_worker(&ctx, 0.0);
    post_batch.close(Duration::from_secs(5));

    assert_eq!(weibo.feed_calls.load(Ordering::SeqCst), 1);
    assert_eq!(weibo.wall_uids_called.lock().unwrap().len(), 10);
    assert_eq!(
        db.discovery.get_feed_watermark().unwrap(),
        Some(FeedWatermark {
            group_id: 110_001_000_000_001,
            post_id: 5_000_100,
            posted_ts: now - 30,
        })
    );
}

#[test]
fn fast_feed_checks_saved_cursors_dirty_and_unfollowed_without_touching_clean_timestamps() {
    let dir = TempDir::new().unwrap();
    let now = jiff::Timestamp::now().as_second();
    let clean_ts = now - 300;
    let uids: Vec<String> = (1..=11).map(|i| format!("u{i:02}")).collect();
    let seeded = seed_completed_uids(dir.path(), &uids, clean_ts, (now - 3600) as f64);
    let db = Arc::clone(&seeded.db);

    db.discovery
        .record_discovery_page("u02", &["known_u02"], &[], Some("resume"), true, &[])
        .unwrap();
    assert!(!should_skip_fresh_uid(&db, "u02", true, None, now));
    db.discovery
        .set_feed_watermark(110_001_000_000_001, 5_000_000, now - 1000)
        .unwrap();

    // Only u11 is unfollowed.
    let weibo = Arc::new(MockFeedWeibo::new(true, uids[..10].iter().cloned()));
    weibo.feed_pages.lock().unwrap().insert(
        None,
        FeedTimelinePage {
            items: vec![
                FeedPostSummary {
                    post_id: "5000200".to_owned(),
                    numeric_id: Some(5_000_200),
                    uid: "u03".to_owned(),
                    created_ts: Some(now - 20),
                    is_original: true,
                    has_photos: true,
                    is_pinned_or_promoted: false,
                },
                FeedPostSummary {
                    post_id: "5000000".to_owned(),
                    numeric_id: Some(5_000_000),
                    uid: "u04".to_owned(),
                    created_ts: Some(now - 1000),
                    is_original: true,
                    has_photos: false,
                    is_pinned_or_promoted: false,
                },
                FeedPostSummary {
                    post_id: "4999999".to_owned(),
                    numeric_id: Some(4_999_999),
                    uid: "u05".to_owned(),
                    created_ts: Some(now - 1100),
                    is_original: true,
                    has_photos: false,
                    is_pinned_or_promoted: false,
                },
            ],
            next_max_id: Some("4999990".to_owned()),
        },
    );
    weibo.inner.wall_pages.lock().unwrap().insert(
        "u03".to_owned(),
        vec![(
            None,
            vec![ImageWallItem {
                post_id: "5000200".to_owned(),
                pid_hint: None,
            }],
            None,
        )],
    );
    weibo.inner.posts.lock().unwrap().insert(
        "5000200".to_owned(),
        Ok(Post {
            id: "5000200".to_owned(),
            ..Post::default()
        }),
    );

    let (ctx, post_batch) = build_feed_ctx(
        seeded,
        Arc::clone(&weibo),
        None,
        false,
        FeedDiscoveryConfig::default(),
    );
    run_discovery_worker(&ctx, 0.0);
    post_batch.close(Duration::from_secs(5));

    let wall_called = weibo.wall_uids_called.lock().unwrap().clone();
    assert_eq!(wall_called, ["u02", "u03", "u11"]);
    // Clean followed UID (u01) skipped by feed must keep original last_checked_ts.
    assert_eq!(
        db.discovery.get_user_state("u01").unwrap().last_checked_ts,
        Some(clean_ts)
    );
    assert_eq!(
        db.discovery.get_feed_watermark().unwrap(),
        Some(FeedWatermark {
            group_id: 110_001_000_000_001,
            post_id: 5_000_200,
            posted_ts: now - 20,
        })
    );
}

#[test]
fn completed_wall_refreshes_old_names_only_from_matching_weibo_accounts() {
    let now = jiff::Timestamp::now().as_second();
    let stale = now - 8 * 86_400;
    let cases = [
        ("Old name", "100", "Renamed", stale, "Renamed", 1),
        ("Old name", "200", "Wrong account", stale, "Old name", 1),
        ("Old name", "100", "", stale, "Old name", 1),
        ("Old name", "100", "Later", now, "Old name", 0),
        ("", "100", "", stale, "", 1),
    ];
    for (cached, returned_uid, name, last_wall_check, expected, calls) in cases {
        let dir = TempDir::new().unwrap();
        let mut seeded = seed_completed_uids(dir.path(), &["100".into()], last_wall_check, 0.0);
        let db = Arc::clone(&seeded.db);
        db.discovery.set_user_screen_name("100", cached).unwrap();
        seeded.tracks[0].screen_name = cached.to_owned();
        let weibo = Arc::new(MockFeedWeibo::default());
        weibo.inner.users.lock().unwrap().insert(
            "100".into(),
            Ok(User {
                id: returned_uid.into(),
                screen_name: name.into(),
                ..User::default()
            }),
        );
        let (ctx, batches) = build_feed_ctx(
            seeded,
            Arc::clone(&weibo),
            None,
            true,
            FeedDiscoveryConfig::default(),
        );
        run_discovery_worker(&ctx, 0.0);
        batches.close(Duration::from_secs(5));
        assert_eq!(
            db.discovery.get_user_state("100").unwrap().screen_name,
            expected
        );
        assert_eq!(weibo.profile_calls.load(Ordering::SeqCst), calls);
    }
}
