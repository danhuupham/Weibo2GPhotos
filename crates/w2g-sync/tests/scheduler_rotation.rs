//! Offline tests for album-scoped batching, smart album selection, 32-slot LRU, sliced backfill, and adaptive TTL.

#[cfg(test)]
mod support;

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use tempfile::TempDir;
    use w2g_core::datetime::{ArchiveTimestamp, parse_offset_datetime};
    use w2g_core::logging::{
        LogFieldValue, LoggerInitOptions, setup_logging, shutdown_logging, with_log_context,
    };
    use w2g_core::shutdown::GracefulShutdown;
    use w2g_core::shutdown::StopEvent;
    use w2g_db::FeedWatermark;
    use w2g_db::records::{PendingPhoto, PostRecord};
    use w2g_sync::discovery::feed::{FEED_RECONCILE_BUDGET_PER_PASS, FeedDiscoveryConfig};
    use w2g_sync::models::{AlbumFilters, AlbumProfileFilters, SyncStats};
    use w2g_sync::ports::WeiboClientOps;
    use w2g_sync::post_batch::PostBatchWorker;
    use w2g_sync::progress::counters::{BatchProgress, RunActivity};
    use w2g_sync::scheduler::abort::RunAbort;
    use w2g_sync::scheduler::queue::next_album_pending_chunk;
    use w2g_sync::scheduler::rotation::{
        BACKFILL_SLICE_PAGES, CompletionCheck, adaptive_wall_ttl_secs, run_discovery_worker,
        select_next_album, should_skip_fresh_uid,
    };
    use w2g_sync::scheduler::run::build_initial_album_and_discovery_states;
    use w2g_sync::scheduler::state::{
        ALBUM_INDEX_LRU_CAP, AlbumRunState, SyncRunContext, SyncRunContextInit, UidDiscoveryPhase,
    };
    use w2g_sync::sync_run::{
        SyncDeps, build_run_filters, run_sync_with_deps, should_force_upload,
    };
    use w2g_weibo::models::{
        FeedGroup, FeedPostSummary, FeedTimelinePage, ImageWallItem, ImageWallPage, Post, User,
        WeiboError,
    };

    use crate::support::{
        MockFaceAnalyzer, MockMedia, MockMobileBackend, MockWeibo, make_matched_result,
        make_patterned_jpeg, temp_settings_and_db,
    };

    fn capture_group_log<T>(dir: &Path, run: impl FnOnce() -> T) -> (T, String) {
        let log_dir = dir.join("logs");
        let log_file = setup_logging(&LoggerInitOptions {
            log_dir: Some(&log_dir),
            ..Default::default()
        })
        .unwrap();
        let out = with_log_context(
            &[(
                "regression",
                LogFieldValue::Str("group_attach_pending".to_owned()),
            )],
            run,
        );
        shutdown_logging();
        (out, std::fs::read_to_string(&log_file).unwrap())
    }

    fn assert_grouped_attach_pending_warnings(ctx: &SyncRunContext, log_contents: &str) {
        let lines: Vec<&str> = log_contents
            .lines()
            .filter(|line| {
                line.contains("event=album_attach_pending")
                    && line.contains("regression=group_attach_pending")
            })
            .collect();
        assert_eq!(lines.len(), 4);
        for i in 0..4 {
            let uid = format!("u{i}");
            let mut expected = Vec::new();
            for j in 0..3 {
                let pid = format!("pid_{i}_{j}");
                let detail = ctx
                    .db
                    .query_photo_detail(&uid, &pid)
                    .unwrap()
                    .unwrap_or_else(|| panic!("{pid} must be persisted"));
                assert_eq!(detail.item.status, "pending", "{pid}");
                assert_eq!(
                    detail.item.last_error.as_deref(),
                    Some("attach-pending"),
                    "{pid}"
                );
                let media_key = detail.media_key.unwrap();
                assert!(
                    !media_key.is_empty(),
                    "{pid} must carry its committed media key"
                );
                expected.push(media_key);
            }
            expected.sort();
            let album_tok = format!("album=Alb{i}");
            let keys_tok = format!("media_keys={}", expected.join(","));
            let line = lines
                .iter()
                .find(|line| line.split_whitespace().any(|tok| tok == album_tok))
                .expect("album warning");
            assert!(line.split_whitespace().any(|tok| tok == keys_tok), "Alb{i}");
            assert!(
                line.split_whitespace().any(|tok| tok == "committed=3"),
                "Alb{i}"
            );
        }
    }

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
        let (mut states, tracks) = build_initial_album_and_discovery_states(
            &db,
            &albums_cfg,
            &album_nums,
            &filters,
            &profile,
        );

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
        let (mut states, tracks) = build_initial_album_and_discovery_states(
            &db,
            &albums_cfg,
            &album_nums,
            &filters,
            &profile,
        );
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

    #[derive(Default)]
    struct MockFeedWeibo {
        inner: MockWeibo,
        supports_feed: bool,
        groups: Mutex<Vec<FeedGroup>>,
        feed_pages: Mutex<HashMap<Option<String>, FeedTimelinePage>>,
        followed_uids: Mutex<HashSet<String>>,
        wall_uids_called: Mutex<Vec<String>>,
        feed_calls: AtomicUsize,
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
            db.discovery.set_user_screen_name(u, u).unwrap();
        }
        let (filters, profile) = build_run_filters(&settings);
        let (albums, tracks) = build_initial_album_and_discovery_states(
            &db,
            &albums_cfg,
            &album_nums,
            &filters,
            &profile,
        );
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
    fn fast_feed_dirty_failure_or_stop_prevents_watermark_advancement() {
        let dir = TempDir::new().unwrap();
        let now = jiff::Timestamp::now().as_second();
        let uids: Vec<String> = (1..=10).map(|i| format!("u{i:02}")).collect();
        let seeded = seed_completed_uids(dir.path(), &uids, now - 100, (now - 3600) as f64);
        let db = Arc::clone(&seeded.db);

        let old_wm = (110_001_000_000_001_i64, 5_000_000_i64, now - 1000);
        db.discovery
            .set_feed_watermark(old_wm.0, old_wm.1, old_wm.2)
            .unwrap();

        let weibo = Arc::new(MockFeedWeibo::new(true, uids));
        weibo.feed_pages.lock().unwrap().insert(
            None,
            FeedTimelinePage {
                items: vec![
                    FeedPostSummary {
                        post_id: "5000300".to_owned(),
                        numeric_id: Some(5_000_300),
                        uid: "u02".to_owned(),
                        created_ts: Some(now - 10),
                        is_original: true,
                        has_photos: true,
                        is_pinned_or_promoted: false,
                    },
                    FeedPostSummary {
                        post_id: "4999900".to_owned(),
                        numeric_id: Some(4_999_900),
                        uid: "u03".to_owned(),
                        created_ts: Some(now - 2000),
                        is_original: true,
                        has_photos: false,
                        is_pinned_or_promoted: false,
                    },
                ],
                next_max_id: None,
            },
        );
        // Dirty UID u02 fails wall fetch permanently.
        weibo
            .inner
            .wall_errors
            .lock()
            .unwrap()
            .insert("u02".to_owned(), WeiboError::visitor_restricted("gated"));

        let (ctx, post_batch) = build_feed_ctx(
            seeded,
            Arc::clone(&weibo),
            None,
            false,
            FeedDiscoveryConfig::default(),
        );
        run_discovery_worker(&ctx, 0.0);
        post_batch.close(Duration::from_secs(5));

        assert_eq!(
            db.discovery.get_feed_watermark().unwrap(),
            Some(FeedWatermark {
                group_id: old_wm.0,
                post_id: old_wm.1,
                posted_ts: old_wm.2,
            })
        );
    }

    #[test]
    fn fast_feed_depth_cap_falls_back_to_full_walls() {
        let dir = TempDir::new().unwrap();
        let now = jiff::Timestamp::now().as_second();
        let uids: Vec<String> = (1..=10).map(|i| format!("u{i:02}")).collect();
        let seeded = seed_completed_uids(dir.path(), &uids, now - 100, (now - 3600) as f64);
        let db = Arc::clone(&seeded.db);
        db.discovery
            .set_feed_watermark(110_001_000_000_001, 4_000_000, now - 7200)
            .unwrap();

        let weibo = Arc::new(MockFeedWeibo::new(true, uids));
        // Page 1 never reaches watermark 4_000_000, and max_feed_pages = 1 stops early.
        weibo.feed_pages.lock().unwrap().insert(
            None,
            FeedTimelinePage {
                items: vec![FeedPostSummary {
                    post_id: "5000500".to_owned(),
                    numeric_id: Some(5_000_500),
                    uid: "u01".to_owned(),
                    created_ts: Some(now - 30),
                    is_original: true,
                    has_photos: false,
                    is_pinned_or_promoted: false,
                }],
                next_max_id: Some("5000400".to_owned()),
            },
        );

        let feed_cfg = FeedDiscoveryConfig {
            max_feed_pages: 1,
            ..FeedDiscoveryConfig::default()
        };
        let (ctx, post_batch) = build_feed_ctx(seeded, Arc::clone(&weibo), None, false, feed_cfg);
        run_discovery_worker(&ctx, 0.0);
        post_batch.close(Duration::from_secs(5));

        assert_eq!(weibo.feed_calls.load(Ordering::SeqCst), 1);
        assert_eq!(weibo.wall_uids_called.lock().unwrap().len(), 10);
        assert_eq!(
            db.discovery
                .get_feed_watermark()
                .unwrap()
                .map(|w| w.post_id),
            Some(5_000_500)
        );
    }

    #[test]
    fn fast_feed_reconcile_trickle_respects_budget() {
        let dir = TempDir::new().unwrap();
        let now = jiff::Timestamp::now().as_second();
        let uids: Vec<String> = (1..=30).map(|i| format!("u{i:02}")).collect();
        let seeded =
            seed_completed_uids(dir.path(), &uids, now - 48 * 3_600, (now - 86_400) as f64);
        let db = Arc::clone(&seeded.db);
        // Make u01..=u05 slightly older than the rest to check deterministic oldest-first selection.
        for (idx, u) in uids.iter().enumerate() {
            db.discovery
                .record_uid_wall_checked(u, now - 100 * 3_600 + (idx as i64 * 10), false)
                .unwrap();
        }
        db.discovery
            .set_feed_watermark(110_001_000_000_001, 5_000_000, now - 1000)
            .unwrap();

        let weibo = Arc::new(MockFeedWeibo::new(true, uids));
        weibo.feed_pages.lock().unwrap().insert(
            None,
            FeedTimelinePage {
                items: vec![
                    FeedPostSummary {
                        post_id: "5000000".to_owned(),
                        numeric_id: Some(5_000_000),
                        uid: "u01".to_owned(),
                        created_ts: Some(now - 1000),
                        is_original: true,
                        has_photos: false,
                        is_pinned_or_promoted: false,
                    },
                    FeedPostSummary {
                        post_id: "4999999".to_owned(),
                        numeric_id: Some(4_999_999),
                        uid: "u02".to_owned(),
                        created_ts: Some(now - 1001),
                        is_original: true,
                        has_photos: false,
                        is_pinned_or_promoted: false,
                    },
                ],
                next_max_id: None,
            },
        );

        let (ctx, post_batch) = build_feed_ctx(
            seeded,
            Arc::clone(&weibo),
            None,
            false,
            FeedDiscoveryConfig::default(),
        );
        run_discovery_worker(&ctx, 0.0);

        let called_pass0 = weibo.wall_uids_called.lock().unwrap().clone();
        assert_eq!(called_pass0.len(), FEED_RECONCILE_BUDGET_PER_PASS);
        assert_eq!(called_pass0[0], "u01");
        assert_eq!(called_pass0[24], "u25");
        post_batch.close(Duration::from_secs(5));
    }

    #[test]
    fn fast_feed_bypasses_when_scoped_disabled_visitor_or_wall_capped() {
        let dir = TempDir::new().unwrap();
        let now = jiff::Timestamp::now().as_second();
        let uids: Vec<String> = (1..=10).map(|i| format!("u{i:02}")).collect();

        for (case_name, supports_feed, scoped_run, max_wall_pages, enabled) in [
            ("scoped", true, true, None, true),
            ("disabled", true, false, None, false),
            ("visitor", false, false, None, true),
            ("wall_capped", true, false, Some(1), true),
        ] {
            let sub = dir.path().join(case_name);
            std::fs::create_dir_all(&sub).unwrap();
            let seeded = seed_completed_uids(&sub, &uids, now - 100, (now - 3600) as f64);
            let weibo = Arc::new(MockFeedWeibo::new(supports_feed, uids.clone()));
            let feed_cfg = FeedDiscoveryConfig {
                enabled,
                ..FeedDiscoveryConfig::default()
            };
            let (ctx, post_batch) = build_feed_ctx(
                seeded,
                Arc::clone(&weibo),
                max_wall_pages,
                scoped_run,
                feed_cfg,
            );
            run_discovery_worker(&ctx, 0.0);
            post_batch.close(Duration::from_secs(5));

            assert_eq!(
                weibo.feed_calls.load(Ordering::SeqCst),
                0,
                "case {case_name} must bypass feed"
            );
            assert_eq!(
                weibo.wall_uids_called.lock().unwrap().len(),
                10,
                "case {case_name} must crawl all 10 walls"
            );
        }
    }

    #[test]
    fn fast_feed_pinned_old_post_neither_corrupts_watermark_nor_triggers_closure() {
        let dir = TempDir::new().unwrap();
        let now = jiff::Timestamp::now().as_second();
        let uids: Vec<String> = (1..=10).map(|i| format!("u{i:02}")).collect();
        let seeded = seed_completed_uids(dir.path(), &uids, now - 100, (now - 3600) as f64);
        let db = Arc::clone(&seeded.db);
        db.discovery
            .set_feed_watermark(110_001_000_000_001, 5_000_000, now - 1000)
            .unwrap();

        let weibo = Arc::new(MockFeedWeibo::new(true, uids));
        // Page 1 starts with an ancient pinned post, followed by a real newer post,
        // and continues to page 2 without reaching watermark on page 1.
        weibo.feed_pages.lock().unwrap().insert(
            None,
            FeedTimelinePage {
                items: vec![
                    FeedPostSummary {
                        post_id: "3000000".to_owned(),
                        numeric_id: Some(3_000_000),
                        uid: "u01".to_owned(),
                        created_ts: Some(now - 999_999),
                        is_original: true,
                        has_photos: false,
                        is_pinned_or_promoted: true,
                    },
                    FeedPostSummary {
                        post_id: "5000400".to_owned(),
                        numeric_id: Some(5_000_400),
                        uid: "u02".to_owned(),
                        created_ts: Some(now - 10),
                        is_original: true,
                        has_photos: false,
                        is_pinned_or_promoted: false,
                    },
                ],
                next_max_id: Some("5000100".to_owned()),
            },
        );
        // Page 2 has the actual watermark posts.
        weibo.feed_pages.lock().unwrap().insert(
            Some("5000100".to_owned()),
            FeedTimelinePage {
                items: vec![
                    FeedPostSummary {
                        post_id: "5000000".to_owned(),
                        numeric_id: Some(5_000_000),
                        uid: "u03".to_owned(),
                        created_ts: Some(now - 1000),
                        is_original: true,
                        has_photos: false,
                        is_pinned_or_promoted: false,
                    },
                    FeedPostSummary {
                        post_id: "4999999".to_owned(),
                        numeric_id: Some(4_999_999),
                        uid: "u04".to_owned(),
                        created_ts: Some(now - 1001),
                        is_original: true,
                        has_photos: false,
                        is_pinned_or_promoted: false,
                    },
                ],
                next_max_id: None,
            },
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

        // Must have fetched page 2 (pinned post on page 1 did NOT falsely trigger closure)
        assert_eq!(weibo.feed_calls.load(Ordering::SeqCst), 2);
        assert_eq!(weibo.wall_uids_called.lock().unwrap().len(), 0);
        // Watermark must be 5_000_400 (from non-pinned post), NOT 3_000_000.
        assert_eq!(
            db.discovery.get_feed_watermark().unwrap(),
            Some(FeedWatermark {
                group_id: 110_001_000_000_001,
                post_id: 5_000_400,
                posted_ts: now - 10,
            })
        );
    }

    #[test]
    fn fast_feed_single_unflagged_old_post_neither_closes_early_nor_poisons_watermark() {
        let dir = TempDir::new().unwrap();
        let now = jiff::Timestamp::now().as_second();
        let uids: Vec<String> = (1..=10).map(|i| format!("u{i:02}")).collect();
        let seeded = seed_completed_uids(dir.path(), &uids, now - 100, (now - 3600) as f64);
        let db = Arc::clone(&seeded.db);
        db.discovery
            .set_feed_watermark(110_001_000_000_001, 5_000_000, now - 1000)
            .unwrap();

        let weibo = Arc::new(MockFeedWeibo::new(true, uids));
        // Page 1 has a single unflagged old card at index 0 followed by newer posts on page 1 + page 2.
        weibo.feed_pages.lock().unwrap().insert(
            None,
            FeedTimelinePage {
                items: vec![
                    FeedPostSummary {
                        post_id: "3000000".to_owned(),
                        numeric_id: Some(3_000_000),
                        uid: "u01".to_owned(),
                        created_ts: Some(now - 90_000),
                        is_original: true,
                        has_photos: false,
                        is_pinned_or_promoted: false,
                    },
                    FeedPostSummary {
                        post_id: "5000400".to_owned(),
                        numeric_id: Some(5_000_400),
                        uid: "u02".to_owned(),
                        created_ts: Some(now - 10),
                        is_original: true,
                        has_photos: false,
                        is_pinned_or_promoted: false,
                    },
                ],
                next_max_id: Some("5000100".to_owned()),
            },
        );
        weibo.feed_pages.lock().unwrap().insert(
            Some("5000100".to_owned()),
            FeedTimelinePage {
                items: vec![FeedPostSummary {
                    post_id: "5000000".to_owned(),
                    numeric_id: Some(5_000_000),
                    uid: "u03".to_owned(),
                    created_ts: Some(now - 1000),
                    is_original: true,
                    has_photos: true,
                    is_pinned_or_promoted: false,
                }],
                next_max_id: None,
            },
        );
        weibo.inner.wall_pages.lock().unwrap().insert(
            "u03".to_owned(),
            vec![(
                None,
                vec![ImageWallItem {
                    post_id: "5000000".to_owned(),
                    pid_hint: None,
                }],
                None,
            )],
        );
        weibo.inner.posts.lock().unwrap().insert(
            "5000000".to_owned(),
            Ok(Post {
                id: "5000000".to_owned(),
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

        assert_eq!(weibo.feed_calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            weibo.wall_uids_called.lock().unwrap().clone(),
            vec!["u03".to_owned()]
        );
        assert_eq!(
            db.discovery.get_feed_watermark().unwrap(),
            Some(FeedWatermark {
                group_id: 110_001_000_000_001,
                post_id: 5_000_400,
                posted_ts: now - 10,
            })
        );
    }

    #[test]
    fn fast_feed_fallback_watermark_tolerates_isolated_non_dirty_failures() {
        let dir = TempDir::new().unwrap();
        let now = jiff::Timestamp::now().as_second();
        let uids: Vec<String> = (1..=10).map(|i| format!("u{i:02}")).collect();

        // 1/10 (10%) non-dirty UID failing on initial seed still commits watermark.
        let sub_ok = dir.path().join("one_bad");
        std::fs::create_dir_all(&sub_ok).unwrap();
        let seeded_ok = seed_completed_uids(&sub_ok, &uids, now - 60, (now - 3600) as f64);
        let db_ok = Arc::clone(&seeded_ok.db);
        let weibo_ok = Arc::new(MockFeedWeibo::new(true, uids.clone()));
        weibo_ok.feed_pages.lock().unwrap().insert(
            None,
            FeedTimelinePage {
                items: vec![FeedPostSummary {
                    post_id: "5000100".to_owned(),
                    numeric_id: Some(5_000_100),
                    uid: "u01".to_owned(),
                    created_ts: Some(now - 20),
                    is_original: true,
                    has_photos: false,
                    is_pinned_or_promoted: false,
                }],
                next_max_id: None,
            },
        );
        weibo_ok
            .inner
            .wall_errors
            .lock()
            .unwrap()
            .insert("u10".to_owned(), WeiboError::visitor_restricted("gated"));

        let (ctx_ok, pb_ok) = build_feed_ctx(
            seeded_ok,
            weibo_ok,
            None,
            false,
            FeedDiscoveryConfig::default(),
        );
        run_discovery_worker(&ctx_ok, 0.0);
        pb_ok.close(Duration::from_secs(5));
        assert_eq!(
            db_ok.discovery.get_feed_watermark().unwrap(),
            Some(FeedWatermark {
                group_id: 110_001_000_000_001,
                post_id: 5_000_100,
                posted_ts: now - 20,
            })
        );

        // 2/10 (20% > 10%) non-dirty failures block initial watermark commit.
        let sub_too_many = dir.path().join("two_bad");
        std::fs::create_dir_all(&sub_too_many).unwrap();
        let seeded_bad = seed_completed_uids(&sub_too_many, &uids, now - 60, (now - 3600) as f64);
        let db_bad = Arc::clone(&seeded_bad.db);
        let weibo_bad = Arc::new(MockFeedWeibo::new(true, uids));
        weibo_bad.feed_pages.lock().unwrap().insert(
            None,
            FeedTimelinePage {
                items: vec![FeedPostSummary {
                    post_id: "5000100".to_owned(),
                    numeric_id: Some(5_000_100),
                    uid: "u01".to_owned(),
                    created_ts: Some(now - 20),
                    is_original: true,
                    has_photos: false,
                    is_pinned_or_promoted: false,
                }],
                next_max_id: None,
            },
        );
        weibo_bad.inner.wall_errors.lock().unwrap().extend([
            ("u09".to_owned(), WeiboError::visitor_restricted("gated")),
            ("u10".to_owned(), WeiboError::visitor_restricted("gated")),
        ]);

        let (ctx_bad, pb_bad) = build_feed_ctx(
            seeded_bad,
            weibo_bad,
            None,
            false,
            FeedDiscoveryConfig::default(),
        );
        run_discovery_worker(&ctx_bad, 0.0);
        pb_bad.close(Duration::from_secs(5));
        assert_eq!(db_bad.discovery.get_feed_watermark().unwrap(), None);
    }

    #[derive(Default)]
    struct CoalescingRpcMock {
        inner: Arc<MockMobileBackend>,
        check_before_attach: Mutex<Option<(Arc<w2g_db::SyncDatabase>, usize)>>,
        trash_during_commit: Mutex<Option<Arc<w2g_db::SyncDatabase>>>,
        commit_uploads_sizes: Mutex<Vec<usize>>,
        created_with_keys: Mutex<Vec<(String, Vec<String>)>>,
        listed_albums: Mutex<Vec<w2g_gphotos::rpc::protocol::AlbumItem>>,
        auth_expire_on_commit: bool,
        auth_expire_on_attach_album: Option<String>,
        wait_for_attach_album_before_fail: Option<String>,
        attached_albums: Mutex<HashSet<String>>,
        attach_cv: std::sync::Condvar,
        auth_expire_on_create: std::sync::atomic::AtomicBool,
    }

    impl CoalescingRpcMock {
        fn new(auth_expire_on_commit: bool) -> Arc<Self> {
            Arc::new(Self {
                auth_expire_on_commit,
                ..Self::default()
            })
        }

        fn new_with_attach_auth_fail(album_id: &str) -> Arc<Self> {
            Arc::new(Self {
                auth_expire_on_attach_album: Some(album_id.to_owned()),
                ..Self::default()
            })
        }

        fn new_with_attach_auth_fail_after(fail_album_id: &str, wait_album_id: &str) -> Arc<Self> {
            Arc::new(Self {
                auth_expire_on_attach_album: Some(fail_album_id.to_owned()),
                wait_for_attach_album_before_fail: Some(wait_album_id.to_owned()),
                ..Self::default()
            })
        }

        fn trash_unconfirmed_upload(&self) {
            let db = self.trash_during_commit.lock().unwrap().take();
            if let Some(db) = db {
                let row = db.query_photo_detail("u0", "pid_0_0").unwrap().unwrap();
                assert_eq!(row.media_key, None);
                trash_sibling(&db, row.dedup_key.unwrap());
            }
        }

        fn assert_checkpoints_before_attach(&self) {
            let check = self.check_before_attach.lock().unwrap().take();
            let Some((db, albums)) = check else { return };
            for i in 0..albums {
                for j in 0..3 {
                    let row = db
                        .query_photo_detail(&format!("u{i}"), &format!("pid_{i}_{j}"))
                        .unwrap()
                        .unwrap();
                    assert_eq!(row.item.status, "pending");
                    assert!(row.media_key.is_some() && row.dedup_key.is_some());
                }
            }
        }
    }

    impl w2g_gphotos::rpc::client::RpcBackend for CoalescingRpcMock {
        fn find_remote_media_by_hash(
            &self,
            sha1_hash: &[u8],
        ) -> Result<Option<String>, w2g_gphotos::error::RpcError> {
            self.inner.find_remote_media_by_hash(sha1_hash)
        }

        fn upload_file(
            &self,
            data: &[u8],
            sha_hash_b64: &str,
            file_size: usize,
        ) -> Result<w2g_gphotos::rpc::protocol::ScottyTicket, w2g_gphotos::error::RpcError>
        {
            self.inner.upload_file(data, sha_hash_b64, file_size)
        }

        fn commit_upload(
            &self,
            item: &w2g_gphotos::rpc::protocol::CommitItem,
            quality: w2g_gphotos::rpc::protocol::UploadQuality,
        ) -> Result<String, w2g_gphotos::error::RpcError> {
            self.inner.commit_upload(item, quality)
        }

        fn commit_uploads(
            &self,
            items: &[w2g_gphotos::rpc::protocol::CommitItem],
            quality: w2g_gphotos::rpc::protocol::UploadQuality,
        ) -> Result<Vec<Option<String>>, w2g_gphotos::error::RpcError> {
            self.commit_uploads_sizes.lock().unwrap().push(items.len());
            if self.auth_expire_on_commit {
                return Err(w2g_gphotos::error::RpcError::GoogleAuthExpired {
                    message: "expired".to_owned(),
                    status_code: Some(401),
                });
            }
            let keys = self.inner.commit_uploads(items, quality)?;
            self.trash_unconfirmed_upload();
            Ok(keys)
        }

        fn create_album(
            &self,
            album_name: &str,
            media_keys: &[String],
        ) -> Result<String, w2g_gphotos::error::RpcError> {
            self.created_with_keys
                .lock()
                .unwrap()
                .push((album_name.to_owned(), media_keys.to_vec()));
            if self.auth_expire_on_create.load(Ordering::SeqCst) {
                return Err(w2g_gphotos::error::RpcError::GoogleAuthExpired {
                    message: "expired during album create".to_owned(),
                    status_code: Some(401),
                });
            }
            self.inner.create_album(album_name, media_keys)
        }

        fn add_media_to_album(
            &self,
            album_media_key: &str,
            media_keys: &[String],
        ) -> Result<(), w2g_gphotos::error::RpcError> {
            // Observe the crash boundary inside the first RPC, before any error handler can run.
            self.assert_checkpoints_before_attach();
            if self
                .auth_expire_on_attach_album
                .as_deref()
                .is_some_and(|target| target == album_media_key)
            {
                if let Some(wait_target) = self.wait_for_attach_album_before_fail.as_deref() {
                    let guard = self.attached_albums.lock().unwrap();
                    let _ =
                        self.attach_cv
                            .wait_timeout_while(guard, Duration::from_secs(2), |seen| {
                                !seen.contains(wait_target)
                            });
                }
                return Err(w2g_gphotos::error::RpcError::GoogleAuthExpired {
                    message: "expired during attach".to_owned(),
                    status_code: Some(401),
                });
            }
            let res = self.inner.add_media_to_album(album_media_key, media_keys);
            if res.is_ok() {
                self.attached_albums
                    .lock()
                    .unwrap()
                    .insert(album_media_key.to_owned());
                self.attach_cv.notify_all();
            }
            res
        }

        fn get_library_state(
            &self,
            sync_token: &str,
        ) -> Result<w2g_gphotos::rpc::protocol::LibraryPage, w2g_gphotos::error::RpcError> {
            let mut page = self.inner.get_library_state(sync_token)?;
            page.albums.clone_from(&self.listed_albums.lock().unwrap());
            Ok(page)
        }

        fn get_library_page_init(
            &self,
            resume_token: &str,
        ) -> Result<w2g_gphotos::rpc::protocol::LibraryPage, w2g_gphotos::error::RpcError> {
            self.inner.get_library_page_init(resume_token)
        }

        fn set_item_caption(
            &self,
            dedup_key: &str,
            caption: &str,
        ) -> Result<(), w2g_gphotos::error::RpcError> {
            self.inner.set_item_caption(dedup_key, caption)
        }

        fn set_favorite(
            &self,
            dedup_key: &str,
            is_favorite: bool,
        ) -> Result<(), w2g_gphotos::error::RpcError> {
            self.inner.set_favorite(dedup_key, is_favorite)
        }

        fn set_favorites(
            &self,
            dedup_keys: &[String],
            is_favorite: bool,
        ) -> Result<(), w2g_gphotos::error::RpcError> {
            self.inner.set_favorites(dedup_keys, is_favorite)
        }

        fn move_remote_media_to_trash(
            &self,
            dedup_keys: &[String],
        ) -> Result<(), w2g_gphotos::error::RpcError> {
            self.inner.move_remote_media_to_trash(dedup_keys)
        }

        fn get_collection_page(
            &self,
            album_id: &str,
            page_token: &str,
        ) -> Result<serde_json::Value, w2g_gphotos::error::RpcError> {
            self.inner.get_collection_page(album_id, page_token)
        }

        fn remove_items_from_album(
            &self,
            ids: &[String],
        ) -> Result<(), w2g_gphotos::error::RpcError> {
            self.inner.remove_items_from_album(ids)
        }
    }

    fn build_four_album_batches(
        db: &w2g_db::SyncDatabase,
        initial_albums: &mut [AlbumRunState],
    ) -> (Vec<w2g_sync::scheduler::state::PreparedBatch>, usize) {
        use w2g_sync::scheduler::state::PreparedBatch;

        let mut batches = Vec::new();
        let mut total_weight = 0usize;
        for (alb_idx, st) in initial_albums.iter_mut().enumerate() {
            let uid = format!("u{alb_idx}");
            let post_id = format!("post_{alb_idx}");
            let mut pending = Vec::new();
            let mut results = Vec::new();
            for j in 0..3 {
                let pid = format!("pid_{alb_idx}_{j}");
                let mut ph = PendingPhoto::new(&pid, &post_id, None, j, 3);
                ph.taken_ts = Some(1_796_200_000.0 + f64::from(j));
                pending.push(ph);

                let img = make_patterned_jpeg(120, 120, (alb_idx * 20 + j as usize) as u8);
                let fname = format!("{uid}-p{post_id}-i{j:02}.jpg");
                let mut mr = make_matched_result(&post_id, &pid, &fname, img, None, 60.0);
                mr.cand = mr.cand.with_uid(&uid, 0);
                results.push(mr);
            }
            db.discovery
                .add_pending(
                    &uid,
                    std::slice::from_ref(&post_id),
                    &pending,
                    &[PostRecord::new(&post_id)],
                )
                .unwrap();

            st.in_flight_batches = 1;
            st.in_flight_posts.insert((uid.clone(), post_id.clone()));
            st.attempted_posts.insert((uid.clone(), post_id.clone()));
            st.batch_num = 1;
            total_weight += 3;

            batches.push(PreparedBatch {
                album_idx: alb_idx,
                album_num: st.album_num,
                album_name: st.album_name.clone(),
                uids: vec![uid.clone()],
                batch_num: 1,
                posts: vec![(uid, post_id)],
                results,
                reservations: Vec::new(),
                stats_delta: SyncStats {
                    matched: 3,
                    ..SyncStats::default()
                },
                staged: None,
                hash_index: None,
                candidates_len: 3,
                permit_weight: 3,
            });
        }
        (batches, total_weight)
    }

    fn setup_four_album_group(
        dir: &Path,
        auth_expire_on_commit: bool,
    ) -> (
        Arc<SyncRunContext>,
        Arc<PostBatchWorker>,
        Arc<CoalescingRpcMock>,
        w2g_sync::scheduler::state::PreparedGroup,
    ) {
        use w2g_sync::scheduler::state::PreparedGroup;

        let albums_cfg: Vec<(String, Vec<String>)> = (0..4)
            .map(|i| (format!("Alb{i}"), vec![format!("u{i}")]))
            .collect();
        let (mut settings, db) = temp_settings_and_db(dir, albums_cfg.clone());
        settings.pipeline_depth = 3;
        settings.photos_per_batch = 55;

        let mut album_nums = HashMap::new();
        for (name, uids) in &albums_cfg {
            let num = db.albums.ensure_runtime_album_for_uids(name, uids).unwrap();
            album_nums.insert(name.clone(), num);
        }

        let backend = CoalescingRpcMock::new(auth_expire_on_commit);
        let gp_client = Arc::new(
            w2g_gphotos::rpc::client::GPhotosClient::with_backend(
                "auth=mock",
                Arc::<CoalescingRpcMock>::clone(&backend),
            )
            .with_retry_sleeps(false),
        );
        let shutdown = Arc::new(GracefulShutdown::new());
        let abort = Arc::new(RunAbort::new(shutdown));
        let post_batch = Arc::new(PostBatchWorker::start(
            Arc::clone(&gp_client),
            Arc::clone(&db),
            None,
        ));
        let default_filters = AlbumFilters::from_settings(&settings);
        let (mut initial_albums, initial_discovery) = build_initial_album_and_discovery_states(
            &db,
            &albums_cfg,
            &album_nums,
            &default_filters,
            &AlbumProfileFilters::default(),
        );

        let (batches, _total_weight) = build_four_album_batches(&db, &mut initial_albums);

        let ctx = Arc::new(SyncRunContext::new(SyncRunContextInit {
            db,
            weibo: Arc::new(MockWeibo::default()),
            gp_client,
            media: Arc::new(MockMedia::default()),
            face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
            default_filters,
            profile_filters: AlbumProfileFilters::default(),
            abort,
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
        (
            ctx,
            post_batch,
            backend,
            PreparedGroup {
                batches,
                staged: None,
                single_prep: None,
            },
        )
    }

    #[test]
    fn commit_prepared_group_commits_multiple_albums_in_one_rpc_and_attaches_each() {
        use w2g_sync::scheduler::commit_group::commit_prepared_group;

        let dir = TempDir::new().unwrap();
        let (ctx, post_batch, backend, group) = setup_four_album_group(dir.path(), false);
        ctx.db.albums.set_album_id("Alb0", "existing_0").unwrap();
        ctx.db.albums.set_album_id("Alb1", "existing_1").unwrap();

        commit_prepared_group(&ctx, group).unwrap();

        // All 12 items across 4 albums share one commit_uploads RPC.
        assert_eq!(
            backend.commit_uploads_sizes.lock().unwrap().as_slice(),
            &[12]
        );
        let created = backend.created_with_keys.lock().unwrap().clone();
        assert_eq!(created.len(), 2);
        for (_, keys) in &created {
            assert_eq!(keys.len(), 3);
        }
        let added = backend.inner.added_to_album.lock().unwrap().clone();
        assert_eq!(added.len(), 2);
        for (_, keys) in &added {
            assert_eq!(keys.len(), 3);
        }

        assert_eq!(ctx.snapshot_stats().uploaded, 12);
        assert_eq!(ctx.db.discovery.count_pending_photos(None).unwrap(), 0);
        ctx.with_album_states(|albums| {
            for alb in albums {
                assert_eq!(alb.in_flight_batches, 0);
                assert!(alb.in_flight_posts.is_empty());
                assert_eq!(alb.stats.uploaded, 3);
            }
        });
        post_batch.close(Duration::from_secs(2));
    }

    #[test]
    fn grouped_reposts_use_only_their_own_album_history() {
        use crate::support::make_uploaded_dedup_photo;
        use w2g_gphotos::uploader::UploadItem;
        use w2g_sync::scheduler::commit_group::commit_prepared_group;

        let dir = TempDir::new().unwrap();
        let (ctx, worker, backend, mut group) = setup_four_album_group(dir.path(), false);
        group.batches.truncate(2);
        let key = UploadItem::new("same", b"same".to_vec(), None, None, None).dedup_key();
        *backend.inner.fixed_media_key.lock().unwrap() = Some(key.clone());
        for (i, batch) in group.batches.iter_mut().enumerate() {
            let album = &batch.album_name;
            let primary = format!("main-{i}");
            let shard = format!("old-{i}");
            ctx.db.albums.set_album_id(album, &primary).unwrap();
            ctx.db
                .albums
                .upsert_album_shard(album, 2019, 2019, &shard, true)
                .unwrap();
            let mut members = backend.inner.album_members.lock().unwrap();
            members.insert(primary, HashSet::new());
            members.insert(shard, HashSet::new());
            batch.results.truncate(1);
            let result = &mut batch.results[0];
            result.data = Some(Arc::from(b"same".as_slice()));
            result.cand.created_at = parse_offset_datetime("2019-06-01T00:00:00Z");
        }
        // The first album already has the item under a different media key in a newer post.
        let mut photo = make_uploaded_dedup_photo("original", "previous", &key);
        photo.taken_at = Some("2025-06-01T00:00:00Z".into());
        ctx.db
            .photos
            .record_batch_sync(
                "u0",
                1,
                &["previous"],
                &[photo],
                Some("Alb0"),
                &[PostRecord::new("previous")],
            )
            .unwrap();
        backend
            .inner
            .album_members
            .lock()
            .unwrap()
            .get_mut("main-0")
            .unwrap()
            .insert(key.clone());
        commit_prepared_group(&ctx, group).unwrap();
        worker.close(Duration::from_secs(2));
        assert_eq!(*backend.commit_uploads_sizes.lock().unwrap(), [2]);
        assert_eq!(
            *backend.inner.added_to_album.lock().unwrap(),
            [("old-1".to_owned(), vec![key.clone()])]
        );
        let members = backend.inner.album_members.lock().unwrap();
        assert!(members["main-0"].contains(&key));
        assert!(members["old-0"].is_empty());
        assert!(members["old-1"].contains(&key));
        assert_eq!(ctx.snapshot_stats().uploaded, 2);
    }

    #[test]
    fn grouped_attach_failures_only_count_the_failed_albums_once() {
        use w2g_sync::scheduler::commit_group::commit_prepared_group;

        // One existing album attaches during settlement, two can preattach in parallel.
        for existing in [1, 2] {
            let dir = TempDir::new().unwrap();
            let (ctx, post_batch, backend, group) = setup_four_album_group(dir.path(), false);
            for i in 0..existing {
                ctx.db
                    .albums
                    .set_album_id(&format!("Alb{i}"), &format!("existing_{i}"))
                    .unwrap();
            }
            backend
                .inner
                .fail_album_attach
                .store(true, Ordering::SeqCst);
            let err = commit_prepared_group(&ctx, group).unwrap_err();
            assert!(!err.is_google_auth_expired());
            for i in 0..4 {
                for j in 0..3 {
                    let detail = ctx
                        .db
                        .query_photo_detail(&format!("u{i}"), &format!("pid_{i}_{j}"))
                        .unwrap()
                        .unwrap();
                    assert_eq!(detail.item.attempts, i64::from(i < existing));
                    assert_eq!(
                        detail.item.status,
                        if i < existing { "pending" } else { "uploaded" }
                    );
                }
            }
            post_batch.close(Duration::from_secs(2));
        }
    }

    fn trash_sibling(db: &w2g_db::SyncDatabase, key: String) {
        let mut trashed = w2g_db::PhotoRecord::new(
            "other_pid",
            "other_post",
            w2g_core::models::PhotoStatus::Trashed,
        );
        trashed.dedup_key = Some(key);
        trashed.media_key = Some("trashed-key".to_owned());
        db.photos
            .record_batch_sync("other", 1, &["other_post"], &[trashed], Some("Other"), &[])
            .unwrap();
    }

    #[test]
    fn grouped_commit_excludes_content_trashed_since_screening() {
        use w2g_gphotos::dedup::sha1_bytes_to_dedup_key;
        use w2g_gphotos::uploader::stage_batch_upload;
        use w2g_sync::commit::batch::collect_upload_items;
        use w2g_sync::scheduler::commit_group::commit_prepared_group;

        for (albums, in_flight) in [(1, false), (4, false), (1, true), (4, true)] {
            let dir = TempDir::new().unwrap();
            let (ctx, worker, backend, mut group) = setup_four_album_group(dir.path(), false);
            group.batches.truncate(albums);
            let items: Vec<_> = group
                .batches
                .iter()
                .flat_map(|batch| collect_upload_items(&batch.results))
                .collect();
            let staged = stage_batch_upload(&ctx.gp_client, &items, 1, true, None).unwrap();
            if in_flight {
                *backend.trash_during_commit.lock().unwrap() = Some(Arc::clone(&ctx.db));
            } else {
                trash_sibling(
                    &ctx.db,
                    sha1_bytes_to_dedup_key(&staged.staged.staged_commits[0].sha1_hash),
                );
            }
            group.staged = Some(staged);
            ctx.db.albums.set_album_id("Alb0", "existing_0").unwrap();

            commit_prepared_group(&ctx, group).unwrap();
            let committed = backend.inner.committed_items.lock().unwrap();
            assert_eq!(committed.len(), items.len() - usize::from(!in_flight));
            assert_eq!(
                committed.iter().any(|(name, _)| *name == items[0].filename),
                in_flight
            );
            let row = ctx.db.query_photo_detail("u0", "pid_0_0").unwrap().unwrap();
            assert_eq!(row.item.status, "trashed");
            let attached = backend.inner.added_to_album.lock().unwrap();
            let keys = &attached
                .iter()
                .find(|(id, _)| id == "existing_0")
                .unwrap()
                .1;
            assert_eq!(keys.len(), 2);
            assert!(row.media_key.is_none_or(|key| !keys.contains(&key)));
            let stats = ctx.snapshot_stats();
            assert_eq!(stats.uploaded, (items.len() - 1) as u64);
            assert_eq!(stats.failed, 0);
            worker.close(Duration::from_secs(2));
        }
    }

    #[test]
    fn ambiguous_upload_selection_fails_before_any_commit() {
        use w2g_gphotos::uploader::stage_batch_upload;
        use w2g_sync::commit::batch::collect_upload_items;
        use w2g_sync::scheduler::commit_group::commit_prepared_group;

        for conflict in ["filename", "identity", "ticket"] {
            let dir = TempDir::new().unwrap();
            let (ctx, worker, backend, mut group) = setup_four_album_group(dir.path(), false);
            match conflict {
                "filename" => {
                    group.batches[1].results[0].filename =
                        group.batches[0].results[0].filename.clone();
                }
                "identity" => {
                    group.batches[0].results[1].cand.pid =
                        group.batches[0].results[0].cand.pid.clone();
                }
                _ => {
                    group.batches.truncate(1);
                    let items = collect_upload_items(&group.batches[0].results);
                    let mut staged =
                        stage_batch_upload(&ctx.gp_client, &items, 1, true, None).unwrap();
                    staged.staged.staged_commits[0].sha1_hash[0] ^= 1;
                    group.staged = Some(staged);
                }
            }
            let err = commit_prepared_group(&ctx, group).unwrap_err();
            assert!(
                matches!(err, w2g_sync::error::SyncError::InvalidInput(_)),
                "{err}"
            );
            assert!(backend.inner.committed_items.lock().unwrap().is_empty());
            assert!(
                ctx.db
                    .photos
                    .pending_upload("u0", "pid_0_0")
                    .unwrap()
                    .is_none()
            );
            worker.close(Duration::from_secs(2));
        }
    }

    #[test]
    fn single_and_group_checkpoint_all_keys_before_first_attach() {
        use w2g_sync::scheduler::commit_group::commit_prepared_group;

        for albums in [1, 4] {
            let dir = TempDir::new().unwrap();
            let (ctx, worker, backend, mut group) = setup_four_album_group(dir.path(), false);
            group.batches.truncate(albums);
            for i in 0..albums {
                ctx.db
                    .albums
                    .set_album_id(&format!("Alb{i}"), &format!("existing_{i}"))
                    .unwrap();
            }
            *backend.check_before_attach.lock().unwrap() = Some((Arc::clone(&ctx.db), albums));
            commit_prepared_group(&ctx, group).unwrap();
            assert!(backend.check_before_attach.lock().unwrap().is_none());
            worker.close(Duration::from_secs(2));
        }
    }

    #[test]
    fn lost_commit_reply_reconciles_before_retry_after_restart() {
        use w2g_sync::scheduler::commit_group::commit_prepared_group;

        for album_count in [1, 4] {
            let dir = TempDir::new().unwrap();
            let (ctx, worker, backend, mut group) = setup_four_album_group(dir.path(), false);
            group.batches.truncate(album_count);
            backend
                .inner
                .lose_commit_reply_from_call
                .store(1, Ordering::SeqCst);
            let err = commit_prepared_group(&ctx, group).unwrap_err();
            assert!(err.is_google_auth_expired());
            assert_eq!(
                backend.inner.committed_items.lock().unwrap().len(),
                3 * album_count
            );
            worker.close(Duration::from_secs(2));
            drop(worker);
            drop(ctx);

            for lookup_fails in [true, false] {
                let (ctx, worker, retry, mut group) = setup_four_album_group(dir.path(), false);
                group.batches.truncate(album_count);
                retry
                    .inner
                    .fail_hash_lookup
                    .store(lookup_fails, Ordering::SeqCst);
                retry
                    .inner
                    .existing_by_hash
                    .lock()
                    .unwrap()
                    .clone_from(&backend.inner.existing_by_hash.lock().unwrap());
                let result = commit_prepared_group(&ctx, group);
                assert!(retry.inner.committed_items.lock().unwrap().is_empty());
                let row = ctx.db.query_photo_detail("u0", "pid_0_0").unwrap().unwrap();
                if lookup_fails {
                    assert!(
                        result
                            .unwrap_err()
                            .to_string()
                            .contains("hash lookup unavailable")
                    );
                    assert_eq!(row.item.status, "pending");
                    assert!(row.dedup_key.is_some() && row.media_key.is_none());
                } else {
                    result.unwrap();
                    assert_eq!(ctx.snapshot_stats().uploaded as usize, 3 * album_count);
                    assert_eq!(row.item.status, "uploaded");
                    assert!(
                        backend
                            .inner
                            .existing_by_hash
                            .lock()
                            .unwrap()
                            .values()
                            .any(|key| Some(key) == row.media_key.as_ref())
                    );
                }
                worker.close(Duration::from_secs(2));
            }
        }
    }

    #[test]
    fn ambiguous_album_leaves_photo_retries_available_and_reuses_committed_keys() {
        use w2g_gphotos::rpc::protocol::AlbumItem;
        use w2g_sync::scheduler::commit_group::commit_prepared_group;

        let destination = |id: &str| AlbumItem {
            album_id: id.to_owned(),
            title: "Alb0".to_owned(),
            cover_photo_id: None,
        };
        let dir = TempDir::new().unwrap();
        let mut confirmed_key = None;
        // A fresh client each time models another sync run or Watch poll.
        for poll in 0..4 {
            let (ctx, worker, backend, mut group) = setup_four_album_group(dir.path(), false);
            backend
                .listed_albums
                .lock()
                .unwrap()
                .extend([destination("intended_id"), destination("other_id")]);
            if poll > 0 {
                group.batches.truncate(1);
            }

            let err = commit_prepared_group(&ctx, group).unwrap_err();
            assert!(err.to_string().contains("exact title"));
            let row = ctx.db.query_photo_detail("u0", "pid_0_0").unwrap().unwrap();
            assert_eq!(row.item.status, "pending");
            assert_eq!(row.item.attempts, 0);
            assert!(row.dedup_key.is_some());
            if poll == 0 {
                assert_eq!(
                    backend.commit_uploads_sizes.lock().unwrap().as_slice(),
                    &[12]
                );
                confirmed_key = row.media_key;
                assert!(confirmed_key.is_some());
                let good = ctx.db.query_photo_detail("u1", "pid_1_0").unwrap().unwrap();
                assert_eq!(good.item.status, "uploaded");
            } else {
                assert_eq!(row.media_key, confirmed_key);
                assert!(backend.commit_uploads_sizes.lock().unwrap().is_empty());
            }
            assert!(
                backend
                    .created_with_keys
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|(title, _)| title != "Alb0")
            );
            assert!(backend.inner.added_to_album.lock().unwrap().is_empty());
            worker.close(Duration::from_secs(2));
        }

        let (ctx, worker, backend, mut group) = setup_four_album_group(dir.path(), false);
        group.batches.truncate(1);
        backend
            .listed_albums
            .lock()
            .unwrap()
            .push(destination("intended_id"));
        commit_prepared_group(&ctx, group).unwrap();
        let row = ctx.db.query_photo_detail("u0", "pid_0_0").unwrap().unwrap();
        assert_eq!(row.item.status, "uploaded");
        assert_eq!(row.item.attempts, 0);
        assert_eq!(row.media_key, confirmed_key);
        let calls = backend.inner.added_to_album.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "intended_id");
        assert!(calls[0].1.contains(&confirmed_key.unwrap()));
        drop(calls);
        assert!(backend.commit_uploads_sizes.lock().unwrap().is_empty());
        assert!(backend.created_with_keys.lock().unwrap().is_empty());
        worker.close(Duration::from_secs(2));
    }

    #[test]
    fn commit_prepared_group_attach_pending_album_settles_without_reupload() {
        use w2g_core::models::PhotoStatus;
        use w2g_db::records::PhotoRecord;

        use w2g_sync::scheduler::commit_group::commit_prepared_group;

        let dir = TempDir::new().unwrap();
        let (ctx, post_batch, backend, group) = setup_four_album_group(dir.path(), false);

        // Alb0's three photos were committed to the library by an earlier run whose
        // album attach failed; their keys are tagged attach-pending in the DB.
        let mut seeded = Vec::new();
        for j in 0..3 {
            let mut rec = PhotoRecord::new(format!("pid_0_{j}"), "post_0", PhotoStatus::Pending);
            rec.filename = Some(format!("u0-ppost_0-i{j:02}.jpg"));
            rec.media_key = Some(format!("mk-rec-0_{j}"));
            rec.dedup_key = Some(format!("dk-rec-0_{j}"));
            rec.last_error = Some("attach-pending".to_owned());
            seeded.push(rec);
        }
        ctx.db
            .photos
            .record_batch_sync(
                "u0",
                1,
                &["post_0".to_owned()],
                &seeded,
                Some("Alb0"),
                &[PostRecord::new("post_0")],
            )
            .unwrap();

        commit_prepared_group(&ctx, group).unwrap();

        // No shared 12-item grouped commit: Alb0 attaches its recovered keys directly and
        // only Alb1..Alb3 upload, one 3-item commit each.
        assert_eq!(
            backend.commit_uploads_sizes.lock().unwrap().as_slice(),
            &[3, 3, 3]
        );
        assert_eq!(backend.inner.committed_items.lock().unwrap().len(), 9);
        let created = backend.created_with_keys.lock().unwrap().clone();
        let alb0_keys = created
            .iter()
            .find(|(name, _)| name == "Alb0")
            .map(|(_, keys)| keys.clone())
            .expect("Alb0 album must be created from recovered keys");
        assert_eq!(
            alb0_keys,
            vec![
                "mk-rec-0_0".to_owned(),
                "mk-rec-0_1".to_owned(),
                "mk-rec-0_2".to_owned()
            ]
        );

        let done = ctx.db.query_photo_detail("u0", "pid_0_0").unwrap().unwrap();
        assert_eq!(done.item.status, "uploaded");
        assert_eq!(done.media_key.as_deref(), Some("mk-rec-0_0"));
        assert!(done.item.last_error.is_none());
        assert_eq!(ctx.snapshot_stats().uploaded, 12);
        assert_eq!(ctx.db.discovery.count_pending_photos(None).unwrap(), 0);
        ctx.with_album_states(|albums| {
            for alb in albums {
                assert_eq!(alb.in_flight_batches, 0);
                assert!(alb.in_flight_posts.is_empty());
            }
        });
        post_batch.close(Duration::from_secs(2));
    }

    #[test]
    fn commit_prepared_group_preuploaded_persists_keys_and_enqueues_repair_before_attach() {
        use w2g_core::models::PhotoStatus;
        use w2g_db::records::PhotoRecord;

        use w2g_sync::scheduler::commit_group::commit_prepared_group;

        let dir = TempDir::new().unwrap();
        let (mut ctx, post_batch, backend, mut group) = setup_four_album_group(dir.path(), false);
        Arc::get_mut(&mut ctx).unwrap().split_threshold = 20;
        backend.auth_expire_on_create.store(true, Ordering::SeqCst);

        // Alb1 already has a 2024-2028 shard plus uploaded items in covered years; one new
        // 2023 item makes its layout drift, so the Preuploaded arm must enqueue a repair
        // job (never execute inline) before attaching.
        ctx.db
            .albums
            .upsert_album_shard("Alb1", 2024, 2028, "shard-2024-2028", false)
            .unwrap();
        // Seed 10 items in 2020 plus 10 in 2026 so the rebalance plan at split_threshold = 20
        // packs a real shard to create without inserting 18,000 rows in the test DB.
        let mut seeded = Vec::with_capacity(20);
        for (year, base_ts) in [(2020_i64, 1_577_836_800.0), (2026, 1_767_225_600.0)] {
            for i in 0..10 {
                let pid = format!("seed-{year}-{i}");
                let mut rec = PhotoRecord::new(&pid, "seed_post", PhotoStatus::Uploaded);
                rec.filename = Some(format!("u1-pseed_post-{pid}.jpg"));
                rec.media_key = Some(format!("mk-{pid}"));
                rec.dedup_key = Some(format!("dk-{pid}"));
                rec.taken_ts = Some(base_ts + f64::from(i));
                seeded.push(rec);
            }
        }
        ctx.db
            .photos
            .record_batch_sync(
                "u1",
                1,
                &["seed_post".to_owned()],
                &seeded,
                Some("Alb1"),
                &[PostRecord::new("seed_post")],
            )
            .unwrap();

        // Settle Alb1 first so its split failure is the one that surfaces.
        let alb1 = group.batches.remove(1);
        group.batches.insert(0, alb1);
        group.batches[0].results[0].cand.created_at =
            ArchiveTimestamp::from_unix_seconds(1_672_531_200);

        let (err, log_contents) =
            capture_group_log(dir.path(), || commit_prepared_group(&ctx, group));
        let err = err.unwrap_err();
        assert!(
            err.is_google_auth_expired(),
            "expected auth error, got {err}"
        );

        // The drift enqueued a durable repair job instead of executing inline.
        let job = ctx
            .db
            .repair_jobs
            .get_by_album_name("Alb1")
            .unwrap()
            .expect("drift must enqueue a repair job");
        assert_eq!(job.state, "pending");
        assert_eq!(job.reason, "layout_drift");
        // No shard album was created inline; the only create attempt is the attach path.
        let created = backend.created_with_keys.lock().unwrap().clone();
        assert!(
            created.iter().all(|(name, _)| name == "Alb1"),
            "inline split must not create shard albums; attempts: {created:?}"
        );

        // One shared Stage 2 commit fed every album's grouped settle; each album
        // warns once with only its own persisted keys, never the group-wide 12.
        let sizes = backend.commit_uploads_sizes.lock().unwrap().clone();
        assert_eq!(sizes.as_slice(), &[12]);
        assert_grouped_attach_pending_warnings(&ctx, &log_contents);
        ctx.with_album_states(|albums| {
            for alb in albums {
                assert_eq!(alb.in_flight_batches, 0);
                assert!(alb.in_flight_posts.is_empty());
            }
        });
        post_batch.close(Duration::from_secs(2));
    }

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
        let backend =
            CoalescingRpcMock::new_with_attach_auth_fail_after("existing_0", "existing_1");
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

    struct ParallelAttachMock {
        inner: Arc<CoalescingRpcMock>,
        state: Mutex<(usize, usize)>,
        cv: std::sync::Condvar,
    }

    impl w2g_gphotos::rpc::client::RpcBackend for ParallelAttachMock {
        fn find_remote_media_by_hash(
            &self,
            sha1_hash: &[u8],
        ) -> Result<Option<String>, w2g_gphotos::error::RpcError> {
            self.inner.find_remote_media_by_hash(sha1_hash)
        }

        fn upload_file(
            &self,
            data: &[u8],
            sha_hash_b64: &str,
            file_size: usize,
        ) -> Result<w2g_gphotos::rpc::protocol::ScottyTicket, w2g_gphotos::error::RpcError>
        {
            self.inner.upload_file(data, sha_hash_b64, file_size)
        }

        fn commit_upload(
            &self,
            item: &w2g_gphotos::rpc::protocol::CommitItem,
            quality: w2g_gphotos::rpc::protocol::UploadQuality,
        ) -> Result<String, w2g_gphotos::error::RpcError> {
            self.inner.commit_upload(item, quality)
        }

        fn commit_uploads(
            &self,
            items: &[w2g_gphotos::rpc::protocol::CommitItem],
            quality: w2g_gphotos::rpc::protocol::UploadQuality,
        ) -> Result<Vec<Option<String>>, w2g_gphotos::error::RpcError> {
            self.inner.commit_uploads(items, quality)
        }

        fn create_album(
            &self,
            album_name: &str,
            media_keys: &[String],
        ) -> Result<String, w2g_gphotos::error::RpcError> {
            self.inner.create_album(album_name, media_keys)
        }

        fn add_media_to_album(
            &self,
            album_media_key: &str,
            media_keys: &[String],
        ) -> Result<(), w2g_gphotos::error::RpcError> {
            let mut guard = self.state.lock().unwrap();
            guard.0 += 1;
            guard.1 = guard.1.max(guard.0);
            self.cv.notify_all();
            let (mut guard, _) = self
                .cv
                .wait_timeout_while(guard, Duration::from_secs(2), |s| s.1 < 2)
                .unwrap();
            guard.0 -= 1;
            drop(guard);
            self.inner.add_media_to_album(album_media_key, media_keys)
        }

        fn get_library_state(
            &self,
            sync_token: &str,
        ) -> Result<w2g_gphotos::rpc::protocol::LibraryPage, w2g_gphotos::error::RpcError> {
            self.inner.get_library_state(sync_token)
        }

        fn get_library_page_init(
            &self,
            resume_token: &str,
        ) -> Result<w2g_gphotos::rpc::protocol::LibraryPage, w2g_gphotos::error::RpcError> {
            self.inner.get_library_page_init(resume_token)
        }

        fn set_item_caption(
            &self,
            dedup_key: &str,
            caption: &str,
        ) -> Result<(), w2g_gphotos::error::RpcError> {
            self.inner.set_item_caption(dedup_key, caption)
        }

        fn set_favorite(
            &self,
            dedup_key: &str,
            is_favorite: bool,
        ) -> Result<(), w2g_gphotos::error::RpcError> {
            self.inner.set_favorite(dedup_key, is_favorite)
        }

        fn set_favorites(
            &self,
            dedup_keys: &[String],
            is_favorite: bool,
        ) -> Result<(), w2g_gphotos::error::RpcError> {
            self.inner.set_favorites(dedup_keys, is_favorite)
        }

        fn move_remote_media_to_trash(
            &self,
            dedup_keys: &[String],
        ) -> Result<(), w2g_gphotos::error::RpcError> {
            self.inner.move_remote_media_to_trash(dedup_keys)
        }
    }

    #[test]
    fn commit_prepared_group_attaches_existing_albums_concurrently() {
        use std::sync::Condvar;
        use w2g_sync::scheduler::commit_group::commit_prepared_group;

        let dir = TempDir::new().unwrap();
        let (ctx_orig, post_batch, inner_backend, group) =
            setup_four_album_group(dir.path(), false);
        for i in 0..4 {
            ctx_orig
                .db
                .albums
                .set_album_id(&format!("Alb{i}"), &format!("existing_{i}"))
                .unwrap();
        }
        let parallel_backend = Arc::new(ParallelAttachMock {
            inner: Arc::clone(&inner_backend),
            state: Mutex::new((0, 0)),
            cv: Condvar::new(),
        });
        let gp_client = Arc::new(
            w2g_gphotos::rpc::client::GPhotosClient::with_backend(
                "auth=mock",
                Arc::<ParallelAttachMock>::clone(&parallel_backend),
            )
            .with_retry_sleeps(false),
        );
        let albums_cfg: Vec<(String, Vec<String>)> = (0..4)
            .map(|i| (format!("Alb{i}"), vec![format!("u{i}")]))
            .collect();
        let album_nums: HashMap<String, u32> = albums_cfg
            .iter()
            .map(|(n, _)| {
                (
                    n.clone(),
                    ctx_orig.db.albums.album_num_for_name(n).unwrap().unwrap(),
                )
            })
            .collect();
        let (mut initial_albums, initial_discovery) = build_initial_album_and_discovery_states(
            &ctx_orig.db,
            &albums_cfg,
            &album_nums,
            &ctx_orig.default_filters,
            &AlbumProfileFilters::default(),
        );
        for (i, b) in group.batches.iter().enumerate() {
            initial_albums[i].in_flight_batches = 1;
            for p in &b.posts {
                initial_albums[i].in_flight_posts.insert(p.clone());
            }
        }
        let ctx = Arc::new(SyncRunContext::new(SyncRunContextInit {
            db: Arc::clone(&ctx_orig.db),
            weibo: Arc::new(MockWeibo::default()),
            gp_client,
            media: Arc::new(MockMedia::default()),
            face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
            default_filters: ctx_orig.default_filters.clone(),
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

        commit_prepared_group(&ctx, group).unwrap();

        let max_concurrent = parallel_backend.state.lock().unwrap().1;
        assert!(
            max_concurrent >= 2,
            "expected concurrent album attaches >= 2, got {max_concurrent}"
        );
        assert_eq!(
            inner_backend
                .commit_uploads_sizes
                .lock()
                .unwrap()
                .as_slice(),
            &[12]
        );
        assert!(inner_backend.created_with_keys.lock().unwrap().is_empty());
        assert_eq!(inner_backend.inner.added_to_album.lock().unwrap().len(), 4);
        assert_eq!(ctx.snapshot_stats().uploaded, 12);
        assert_eq!(ctx.db.discovery.count_pending_photos(None).unwrap(), 0);
        ctx.with_album_states(|albums| {
            for alb in albums {
                assert_eq!(alb.in_flight_batches, 0);
                assert!(alb.in_flight_posts.is_empty());
            }
        });
        post_batch.close(Duration::from_secs(2));
    }
}
