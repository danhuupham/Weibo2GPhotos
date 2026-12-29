#[test]
fn watch_poll_hydrates_commits_and_drains_without_wall_or_follow_calls() {
    use std::sync::atomic::Ordering;

    use w2g_db::FeedWatermark;
    use w2g_sync::discovery::feed::FeedDiscoveryConfig;
    use w2g_sync::discovery::watch::{
        WatchPollRequest, build_uid_to_album_map, commit_watch_posts, fetch_watch_posts_details,
        poll_watch_feed,
    };

    let dir = TempDir::new().unwrap();
    let albums = vec![("Album A".to_owned(), vec!["u_cfg".to_owned()])];
    let (settings, db) = temp_settings_and_db(dir.path(), albums);
    db.albums
        .ensure_runtime_album_for_uids("Album A", &[String::from("u_cfg")])
        .unwrap();
    // Set an existing partial discovery cursor to verify watch never overwrites it.
    db.discovery
        .record_discovery_page("u_cfg", &["known_post"], &[], Some("cur_keep"), false, &[])
        .unwrap();

    let weibo = build_watch_mock_weibo();
    let configured_uids = HashSet::from(["u_cfg".to_owned()]);
    let mut resolved_gid = None;
    let poll_out = poll_watch_feed(
        &WatchPollRequest {
            weibo: weibo.as_ref(),
            cfg: &FeedDiscoveryConfig::default(),
            configured_uids: &configured_uids,
            watermark: Some(FeedWatermark {
                group_id: 110_001_234_567_890,
                post_id: 500_000,
                posted_ts: 1_796_205_000,
            }),
            stop_event: None,
            sleep_enabled: false,
            wall_page_delay: 0.0,
        },
        &mut resolved_gid,
        |uid, post_id| db.discovery.is_post_known(uid, post_id),
    )
    .unwrap()
    .expect("poll outcome");

    assert!(poll_out.reached_watermark);
    assert_eq!(poll_out.new_posts.len(), 1);
    assert_eq!(poll_out.new_posts[0].post_id, "500010");
    assert_eq!(weibo.follow_calls.load(Ordering::SeqCst), 0);
    assert_eq!(weibo.wall_calls.load(Ordering::SeqCst), 0);

    // Transient detail error sets had_transient_failure = true.
    let transient_fetch = fetch_watch_posts_details(
        weibo.as_ref(),
        &[w2g_sync::discovery::watch::WatchPollPost {
            uid: "u_cfg".to_owned(),
            post_id: "missing_transient".to_owned(),
        }],
        None,
        false,
    )
    .unwrap();
    assert!(transient_fetch.had_transient_failure);
    assert!(transient_fetch.posts.is_empty());

    let fetch =
        fetch_watch_posts_details(weibo.as_ref(), &poll_out.new_posts, None, false).unwrap();
    assert!(!fetch.had_transient_failure);
    assert_eq!(fetch.posts.len(), 1);

    let uid_to_album = build_uid_to_album_map(&settings.albums);
    let commit = commit_watch_posts(
        &db,
        &fetch.posts,
        &uid_to_album,
        Some((110_001_234_567_890, 500_012, 1_796_206_300)),
    )
    .unwrap();
    assert_eq!(commit.posts_committed, 1);
    assert_eq!(commit.photos_inserted, 1);

    // Discovery cursor and completion flag stayed untouched!
    let user_state = db.discovery.get_user_state("u_cfg").unwrap();
    assert!(!user_state.discovery_completed);
    assert_eq!(user_state.discovery_cursor.as_deref(), Some("cur_keep"));
    assert_eq!(
        db.discovery.get_feed_watermark().unwrap(),
        Some(FeedWatermark {
            group_id: 110_001_234_567_890,
            post_id: 500_012,
            posted_ts: 1_796_206_300,
        })
    );

    run_watch_drain_check(
        &settings,
        &db,
        &weibo,
        "pic_watch_1",
        w2g_db::PendingAttemptsByUid::from([(
            "u_cfg".to_owned(),
            w2g_db::PendingAttempts {
                max_attempts: 3,
                fresh_posts: ["500010".to_owned()].into(),
            },
        )]),
    );
}

fn seed_live_bridge_fixture() -> (std::sync::Arc<MockWeibo>, std::sync::Arc<MockMedia>) {
    use crate::support::make_patterned_jpeg;
    use std::sync::Arc;

    let weibo = Arc::new(MockWeibo::default());
    weibo.wall_pages.lock().unwrap().insert(
        "u_live".to_owned(),
        vec![(
            None,
            vec![ImageWallItem {
                post_id: "p_seed".to_owned(),
                pid_hint: Some("pic_seed".to_owned()),
            }],
            None,
        )],
    );
    weibo.posts.lock().unwrap().insert(
        "p_seed".to_owned(),
        Ok(Post {
            id: "p_seed".to_owned(),
            user_id: "u_live".to_owned(),
            created_at: Some(dt("2026-12-01T10:00:00+08:00")),
            is_original: true,
            pic_urls: vec!["https://wx1.sinaimg.cn/large/pic_seed.jpg".to_owned()],
            ..Post::default()
        }),
    );

    let media = Arc::new(MockMedia::default());
    let jpg_a = make_patterned_jpeg(200, 200, 21);
    let jpg_b = make_patterned_jpeg(200, 200, 99);
    media.previews.lock().unwrap().insert(
        "https://wx1.sinaimg.cn/mw1024/pic_seed.jpg".to_owned(),
        jpg_a.clone(),
    );
    media.originals.lock().unwrap().insert(
        "https://wx1.sinaimg.cn/large/pic_seed.jpg".to_owned(),
        Ok(Some(jpg_a)),
    );
    media.previews.lock().unwrap().insert(
        "https://wx1.sinaimg.cn/mw1024/pic_inj.jpg".to_owned(),
        jpg_b.clone(),
    );
    media.originals.lock().unwrap().insert(
        "https://wx1.sinaimg.cn/large/pic_inj.jpg".to_owned(),
        Ok(Some(jpg_b)),
    );
    (weibo, media)
}

#[test]
fn active_sync_bridge_injects_while_open_and_rejects_after_close() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use w2g_core::shutdown::GracefulShutdown;
    use w2g_sync::discovery::candidates::post_record_from_post;
    use w2g_sync::discovery::watch::HydratedWatchPost;
    use w2g_sync::ports::WeiboClientOps;
    use w2g_sync::sync_run::{
        ActiveSyncBridge, SyncDeps, SyncRunOptions, run_sync_with_deps_options,
    };

    use crate::support::MockRpcBackend;

    let dir = TempDir::new().unwrap();
    let albums = vec![("Album B".to_owned(), vec!["u_live".to_owned()])];
    let (settings, db) = temp_settings_and_db(dir.path(), albums);
    db.albums
        .ensure_runtime_album_for_uids("Album B", &[String::from("u_live")])
        .unwrap();

    let (weibo, media) = seed_live_bridge_fixture();

    let injected = Arc::new(AtomicBool::new(false));
    let captured_bridge: Arc<Mutex<Option<ActiveSyncBridge>>> = Arc::new(Mutex::new(None));
    let inj_flag = Arc::clone(&injected);
    let cap_ref = Arc::clone(&captured_bridge);

    let post_inj = Post {
        id: "p_inj".to_owned(),
        user_id: "u_live".to_owned(),
        created_at: Some(dt("2026-12-02T18:15:00+08:00")),
        is_original: true,
        pic_urls: vec!["https://wx1.sinaimg.cn/large/pic_inj.jpg".to_owned()],
        ..Post::default()
    };
    let hydrated = HydratedWatchPost {
        uid: "u_live".to_owned(),
        post_id: "p_inj".to_owned(),
        record: post_record_from_post(&post_inj, PostStatus::Pending),
        photos: w2g_sync::discovery::pending_from_post(&post_inj),
    };
    let hydrated_clone = hydrated.clone();

    let on_bridge_ready: Arc<dyn Fn(ActiveSyncBridge) + Send + Sync> =
        Arc::new(move |bridge: ActiveSyncBridge| {
            *cap_ref.lock().unwrap() = Some(bridge.clone());
            // Unowned UID must be refused cleanly.
            let unowned = HydratedWatchPost {
                uid: "u_unknown".to_owned(),
                post_id: "p_unk".to_owned(),
                record: hydrated_clone.record.clone(),
                photos: Vec::new(),
            };
            assert!(
                bridge
                    .try_inject(WatchBatch::new(&[unowned]))
                    .unwrap()
                    .is_none()
            );
            let res = bridge
                .try_inject(WatchBatch::new(std::slice::from_ref(&hydrated_clone)))
                .unwrap()
                .expect("injected while open");
            assert_eq!(res.photos_inserted, 1);
            inj_flag.store(true, Ordering::SeqCst);
        });

    let backend = Arc::new(MockRpcBackend::default());
    let gp_client = MockRpcBackend::client(Arc::clone(&backend));
    let face_filter = Arc::new(MockFaceAnalyzer::default());
    let shutdown = Arc::new(GracefulShutdown::new());

    let weibo_ops: Arc<dyn WeiboClientOps> = weibo;
    crate::support::bind_test_destinations(&settings, &db);
    let stats = run_sync_with_deps_options(
        &settings,
        SyncDeps {
            db: Arc::clone(&db),
            weibo: weibo_ops,
            gp_client,
            media,
            face_filter: Some(face_filter),
            shutdown,
            report_interval_secs: None,
            batch_progress: None,
            activity: None,
        },
        None,
        true,
        SyncRunOptions {
            origin: w2g_sync::run_plan::PlanOrigin::Cli,
            trigger_name: None,
            skip_discovery: false,
            skip_startup_metadata: true,
            pending_attempts_by_uid: None,
            on_bridge_ready: Some(on_bridge_ready),
            face_filter_override: None,
        },
    )
    .unwrap();

    assert!(injected.load(Ordering::SeqCst));
    assert_eq!(stats.uploaded, 2);
    assert!(db.discovery.get_feed_watermark().unwrap().is_none());

    // Once the run finished, the bridge is closed and rejects further injections.
    let bridge = captured_bridge.lock().unwrap().clone().expect("bridge");
    assert!(
        bridge
            .try_inject(WatchBatch::new(&[hydrated]))
            .unwrap()
            .is_none()
    );
}

#[test]
fn active_sync_bridge_rejects_after_shutdown_stop_without_committing() {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use w2g_core::models::RunStatus;
    use w2g_core::shutdown::GracefulShutdown;
    use w2g_sync::discovery::candidates::post_record_from_post;
    use w2g_sync::discovery::watch::HydratedWatchPost;
    use w2g_sync::ports::WeiboClientOps;
    use w2g_sync::sync_run::{
        ActiveSyncBridge, SyncDeps, SyncRunOptions, run_sync_with_deps_outcome,
    };

    use crate::support::MockRpcBackend;

    let dir = TempDir::new().unwrap();
    let albums = vec![("Album B".to_owned(), vec!["u_live".to_owned()])];
    let (settings, db) = temp_settings_and_db(dir.path(), albums);
    db.albums
        .ensure_runtime_album_for_uids("Album B", &[String::from("u_live")])
        .unwrap();

    let (weibo, media) = seed_live_bridge_fixture();
    let shutdown = Arc::new(GracefulShutdown::new());
    let shutdown_cb = Arc::clone(&shutdown);
    let db_cb = Arc::clone(&db);

    let post_inj = Post {
        id: "p_stop_reject".to_owned(),
        user_id: "u_live".to_owned(),
        created_at: Some(dt("2026-12-02T18:20:00+08:00")),
        is_original: true,
        pic_urls: vec!["https://wx1.sinaimg.cn/large/pic_inj.jpg".to_owned()],
        ..Post::default()
    };
    let hydrated = HydratedWatchPost {
        uid: "u_live".to_owned(),
        post_id: "p_stop_reject".to_owned(),
        record: post_record_from_post(&post_inj, PostStatus::Pending),
        photos: w2g_sync::discovery::pending_from_post(&post_inj),
    };
    let on_bridge_ready: Arc<dyn Fn(ActiveSyncBridge) + Send + Sync> =
        Arc::new(move |bridge: ActiveSyncBridge| {
            shutdown_cb.request_stop("test stop");
            let res = bridge
                .try_inject(WatchBatch::new(std::slice::from_ref(&hydrated)))
                .unwrap();
            assert!(res.is_none());
            assert!(
                !db_cb
                    .discovery
                    .is_post_known("u_live", "p_stop_reject")
                    .unwrap()
            );
            assert!(db_cb.discovery.get_feed_watermark().unwrap().is_none());
        });

    let backend = Arc::new(MockRpcBackend::default());
    let gp_client = MockRpcBackend::client(Arc::clone(&backend));
    let face_filter = Arc::new(MockFaceAnalyzer::default());
    let weibo_ops: Arc<dyn WeiboClientOps> = weibo;
    crate::support::bind_test_destinations(&settings, &db);
    let outcome = run_sync_with_deps_outcome(
        &settings,
        SyncDeps {
            db,
            weibo: weibo_ops,
            gp_client,
            media,
            face_filter: Some(face_filter),
            shutdown,
            report_interval_secs: None,
            batch_progress: None,
            activity: None,
        },
        None,
        true,
        SyncRunOptions {
            origin: w2g_sync::run_plan::PlanOrigin::Cli,
            trigger_name: None,
            skip_discovery: false,
            skip_startup_metadata: true,
            pending_attempts_by_uid: None,
            on_bridge_ready: Some(on_bridge_ready),
            face_filter_override: None,
        },
    )
    .unwrap();
    assert_eq!(outcome.status, RunStatus::Interrupted);
    assert_eq!(outcome.stats.uploaded, 0);
    assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn watch_defers_mismatched_details_without_advancing_past_the_feed_event() {
    use w2g_sync::discovery::watch::{WatchPollPost, fetch_watch_posts_details};

    let weibo = MockWeibo::default();
    let event = WatchPollPost {
        uid: "100".into(),
        post_id: "501".into(),
    };
    for (id, owner, defer) in [
        ("502", "100", true),
        ("501", "200", true),
        ("501", "100", false),
    ] {
        weibo.posts.lock().unwrap().insert(
            "501".into(),
            Ok(Post {
                id: id.into(),
                user_id: owner.into(),
                is_original: true,
                pic_urls: vec![format!("https://example.test/photos/{id}.jpg")],
                ..Post::default()
            }),
        );
        let fetched =
            fetch_watch_posts_details(&weibo, std::slice::from_ref(&event), None, false).unwrap();
        assert_eq!(
            fetched.posts.is_empty(),
            defer,
            "returned post={id} uid={owner}"
        );
        assert_eq!(fetched.had_transient_failure, defer);
    }
}
