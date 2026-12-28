#[test]
fn discover_pages_invokes_on_page_committed_when_hitting_known_post() {
    let dir = TempDir::new().unwrap();
    let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);

    let known_ids: Vec<String> = (1..=WALL_KNOWN_STREAK_LIMIT)
        .map(|i| format!("p_known_{i}"))
        .collect();
    let known_posts: Vec<w2g_db::records::PostRecord> = known_ids
        .iter()
        .map(w2g_db::records::PostRecord::new)
        .collect();
    db.discovery
        .record_discovery_page("100", &known_ids, &[], None, true, &known_posts)
        .unwrap();

    let mut wall_items = vec![ImageWallItem {
        post_id: "p_fresh".to_owned(),
        pid_hint: None,
    }];
    wall_items.extend(known_ids.iter().map(|id| ImageWallItem {
        post_id: id.clone(),
        pid_hint: None,
    }));
    let weibo = MockWeibo::default();
    weibo.wall_pages.lock().unwrap().insert(
        "100".to_owned(),
        vec![(None, wall_items, Some("cur_next".to_owned()))],
    );
    weibo.posts.lock().unwrap().insert(
        "p_fresh".to_owned(),
        Ok(Post {
            id: "p_fresh".to_owned(),
            created_at: Some(dt("2026-04-01T10:00:00+08:00")),
            pic_urls: vec!["https://wx1.sinaimg.cn/large/fresh1.jpg".to_owned()],
            ..Post::default()
        }),
    );

    let committed: Mutex<Vec<(String, usize)>> = Mutex::new(Vec::new());
    let on_committed = |uid: &str, count: usize| {
        committed.lock().unwrap().push((uid.to_owned(), count));
    };
    let env = DiscoveryEnv {
        db: &db,
        weibo: &weibo,
        stop_event: None,
        on_page_committed: Some(&on_committed),
        sleep_enabled: false,
    };
    let mut stats = SyncStats::default();
    let disc_state = discover_uid(&env, "100", "User100", &mut stats, None, None).unwrap();
    assert!(disc_state.hit_known_post());
    assert!(disc_state.is_exhausted());
    assert_eq!(*committed.lock().unwrap(), vec![("100".to_owned(), 1usize)]);
}

fn wall_item(id: &str) -> ImageWallItem {
    ImageWallItem {
        post_id: id.to_owned(),
        pid_hint: None,
    }
}

fn wall_photo(id: &str) -> Post {
    Post {
        id: id.to_owned(),
        pic_urls: vec![format!("https://wx1.sinaimg.cn/large/{id}.jpg")],
        ..Post::default()
    }
}

#[test]
fn interrupted_then_capped_catch_up_resumes_without_scanning_old_history() {
    assert_interrupted_catch_up_replays_page(false);
}

#[test]
fn interrupted_catch_up_discards_detail_failures_before_retry_and_replay() {
    assert_interrupted_catch_up_replays_page(true);
}

fn assert_interrupted_catch_up_replays_page(detail_fails: bool) {
    let dir = TempDir::new().unwrap();
    let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);
    let known = ["old1", "old2", "old3"];
    db.discovery
        .record_discovery_page("100", &known, &[], None, true, &[])
        .unwrap();
    let stop = StopEvent::new();
    let weibo = MockWeibo {
        stop_after_details: Some((3, stop.clone())),
        ..MockWeibo::default()
    };
    weibo.wall_pages.lock().unwrap().insert(
        "100".to_owned(),
        vec![
            (
                None,
                vec![
                    wall_item("a"),
                    wall_item("b"),
                    wall_item("c"),
                    wall_item("old1"),
                ],
                Some("next".to_owned()),
            ),
            (
                Some("next".to_owned()),
                vec![
                    wall_item("new"),
                    wall_item("old1"),
                    wall_item("old2"),
                    wall_item("old3"),
                ],
                Some("history".to_owned()),
            ),
        ],
    );
    for id in ["a", "b", "c"] {
        let detail = if detail_fails {
            Err(WeiboError::visitor_restricted("unavailable"))
        } else {
            Ok(wall_photo(id))
        };
        weibo.posts.lock().unwrap().insert(id.to_owned(), detail);
    }
    let env = DiscoveryEnv {
        db: &db,
        weibo: &weibo,
        stop_event: Some(&stop),
        on_page_committed: None,
        sleep_enabled: false,
    };
    let before = db.discovery.get_user_state("100").unwrap();
    let interrupted = discover_uid(&env, "100", "", &mut SyncStats::default(), None, None).unwrap();
    assert!(interrupted.is_interrupted());
    assert_eq!(db.discovery.get_user_state("100").unwrap(), before);
    assert!(!db.discovery.is_post_known("100", "a").unwrap());
    assert_eq!(
        db.discovery.get_discovery_failure_ids("100").unwrap(),
        Vec::<String>::new()
    );
    stop.clear();
    for id in ["a", "b", "c", "new"] {
        weibo
            .posts
            .lock()
            .unwrap()
            .insert(id.to_owned(), Ok(wall_photo(id)));
    }

    let mut stats = SyncStats::default();
    let first = discover_uid(&env, "100", "", &mut stats, None, Some(1)).unwrap();
    assert!(!first.is_exhausted());
    let saved = db.discovery.get_user_state("100").unwrap();
    assert!(saved.discovery_completed);
    assert_eq!(saved.discovery_cursor.as_deref(), Some("next"));
    assert_eq!(saved.last_checked_ts, None);

    let resumed = discover_uid(&env, "100", "", &mut stats, None, None).unwrap();
    assert!(resumed.hit_known_post());
    assert_eq!(resumed.total_new_photos, 1);
    assert!(db.discovery.is_pid_known("100", "new").unwrap());
    assert_eq!(stats.wall_pages, 2);
    assert_eq!(
        db.discovery.get_user_state("100").unwrap().discovery_cursor,
        None
    );
}

#[test]
fn capped_backfill_after_old_reset_reaches_unseen_history_past_known_posts() {
    let dir = TempDir::new().unwrap();
    let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);
    let known = ["old1", "old2", "old3"];
    db.discovery.mark_full_sync_completed("100").unwrap();
    db.discovery
        .record_discovery_page("100", &known, &[], Some("next"), false, &[])
        .unwrap();
    // A full-sync marker is sufficient even if an older page cap cleared the discovery flag.
    assert!(
        open_discovery_state(&db, "100", "")
            .unwrap()
            .initial_discovery_completed
    );

    db.discovery
        .record_uid_wall_checked("100", 123, false)
        .unwrap();
    db.discovery.reset_account_discovery("100").unwrap();
    assert_eq!(
        db.discovery.get_user_state("100").unwrap().last_checked_ts,
        None
    );
    // Older resets retained the check time; a subsequent capped backfill can upload a batch.
    db.discovery
        .record_uid_wall_checked("100", 123, false)
        .unwrap();
    db.discovery
        .record_discovery_page("100", &known, &[], Some("next"), false, &[])
        .unwrap();
    db.photos
        .record_batch_sync("100", 1, &known, &[], None, &[])
        .unwrap();
    let saved = db.discovery.get_user_state("100").unwrap();
    assert!(!saved.discovery_completed && !saved.full_sync_completed);
    assert_eq!(saved.last_checked_ts, Some(123));
    assert!(saved.batches_synced > 0);

    let weibo = MockWeibo::default();
    weibo.wall_pages.lock().unwrap().insert(
        "100".to_owned(),
        vec![
            (
                Some("next".to_owned()),
                known.into_iter().map(wall_item).collect(),
                Some("older".to_owned()),
            ),
            (Some("older".to_owned()), vec![wall_item("unseen")], None),
        ],
    );
    weibo
        .posts
        .lock()
        .unwrap()
        .insert("unseen".to_owned(), Ok(wall_photo("unseen")));
    let env = DiscoveryEnv {
        db: &db,
        weibo: &weibo,
        stop_event: None,
        on_page_committed: None,
        sleep_enabled: false,
    };
    let state = discover_uid(&env, "100", "", &mut SyncStats::default(), None, None).unwrap();
    assert!(state.is_exhausted() && !state.hit_known_post());
    assert_eq!(state.total_pages_fetched, 2);
    assert!(db.discovery.is_pid_known("100", "unseen").unwrap());
    let saved = db.discovery.get_user_state("100").unwrap();
    assert!(saved.discovery_completed);
    assert_eq!(saved.discovery_cursor, None);
}

#[test]
fn single_known_post_mid_page_does_not_hide_newer_unseen_posts() {
    let dir = TempDir::new().unwrap();
    let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);
    db.discovery
        .record_discovery_page(
            "100",
            &["p_known".to_owned()],
            &[],
            None,
            true,
            &[w2g_db::records::PostRecord::new("p_known")],
        )
        .unwrap();

    let post = |id: &str| {
        Ok(Post {
            id: id.to_owned(),
            created_at: Some(dt("2026-04-01T10:00:00+08:00")),
            pic_urls: vec![format!("https://wx1.sinaimg.cn/large/{id}.jpg")],
            ..Post::default()
        })
    };
    let weibo = MockWeibo::default();
    weibo.wall_pages.lock().unwrap().insert(
        "100".to_owned(),
        vec![
            (
                None,
                vec![
                    ImageWallItem {
                        post_id: "p_known".to_owned(),
                        pid_hint: None,
                    },
                    ImageWallItem {
                        post_id: "p_fresh_1".to_owned(),
                        pid_hint: None,
                    },
                ],
                Some("cur_2".to_owned()),
            ),
            (
                Some("cur_2".to_owned()),
                vec![ImageWallItem {
                    post_id: "p_fresh_2".to_owned(),
                    pid_hint: None,
                }],
                None,
            ),
        ],
    );
    weibo
        .posts
        .lock()
        .unwrap()
        .insert("p_fresh_1".to_owned(), post("p_fresh_1"));
    weibo
        .posts
        .lock()
        .unwrap()
        .insert("p_fresh_2".to_owned(), post("p_fresh_2"));

    let env = DiscoveryEnv {
        db: &db,
        weibo: &weibo,
        stop_event: None,
        on_page_committed: None,
        sleep_enabled: false,
    };
    let mut stats = SyncStats::default();
    let out = discover_uid(&env, "100", "User100", &mut stats, None, None).unwrap();
    assert!(out.is_exhausted());
    assert!(!out.hit_known_post());
    assert_eq!(out.known_post_streak, 0);
    assert_eq!(db.discovery.count_pending_photos(Some("100")).unwrap(), 2);
    assert_eq!(
        weibo.wall_calls.load(std::sync::atomic::Ordering::SeqCst),
        2
    );
}

#[test]
fn same_album_pid_short_circuit_skips_network_fetch_for_sibling_uid() {
    let dir = TempDir::new().unwrap();
    let (_settings, db) = temp_settings_and_db(
        dir.path(),
        vec![(
            "Album A".to_owned(),
            vec!["100".to_owned(), "200".to_owned()],
        )],
    );
    let album_num = db
        .albums
        .ensure_runtime_album_for_uids("Album A", &["100".to_owned(), "200".to_owned()])
        .unwrap();

    let seeded = [
        ("pid_up", "p1", PhotoStatus::Uploaded),
        ("pid_gif", "p2", PhotoStatus::Gif),
        ("pid_nf", "p3", PhotoStatus::NoFace),
        ("pid_mf", "p4", PhotoStatus::MultiFace),
        ("pid_ir", "p5", PhotoStatus::InvalidRatio),
    ];
    let mut records = Vec::new();
    let mut post_ids = Vec::new();
    let mut posts = Vec::new();
    for (pid, post_id, status) in seeded {
        let mut rec = w2g_db::records::PhotoRecord::new(pid, post_id, status);
        rec.screen_version = Some(w2g_core::constants::SCREEN_VERSION);
        if status == PhotoStatus::Uploaded {
            rec.media_key = Some("mk_1".to_owned());
            rec.dedup_key = Some("dk_1".to_owned());
        }
        records.push(rec);
        post_ids.push(post_id.to_owned());
        posts.push(w2g_db::records::PostRecord::new(post_id));
    }
    db.photos
        .record_batch_sync("100", 1, &post_ids, &records, Some("Album A"), &posts)
        .unwrap();

    let media = MockMedia::default();
    let face = MockFaceAnalyzer::default();
    let (ratio, gif) = default_screen_filters();
    let mut ctx = screening_ctx(&db, &media, &face, &ratio, &gif, None);
    ctx.uid = "200";
    ctx.uid_rank = 1;
    ctx.album_num = Some(album_num);

    for (pid, expected) in [
        ("pid_up", ScreenOutcome::Duplicate),
        ("pid_gif", ScreenOutcome::Gif),
        ("pid_nf", ScreenOutcome::NoFace),
        ("pid_mf", ScreenOutcome::MultiFace),
        ("pid_ir", ScreenOutcome::InvalidRatio),
    ] {
        let cand = Candidate::new(
            "sib_post",
            pid,
            format!("https://wx1.sinaimg.cn/large/{pid}.jpg"),
        )
        .with_preview_url(format!("https://wx1.sinaimg.cn/mw1024/{pid}.jpg"))
        .with_uid("200", 1);
        let out = process_candidate(cand, &ctx);
        assert_eq!(out.result.status, expected);
        assert_eq!(out.bytes_downloaded, 0);
    }
    assert!(media.fetched_urls.lock().unwrap().is_empty());
}

#[test]
fn open_discovery_state_completed_uid_uses_o_log_n_db_checks_without_loading_hashsets() {
    let dir = TempDir::new().unwrap();
    let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);

    let known_ids: Vec<String> = (1..=WALL_KNOWN_STREAK_LIMIT)
        .map(|i| format!("p_known_{i}"))
        .collect();
    let known_pending: Vec<w2g_db::records::PendingPhoto> = known_ids
        .iter()
        .enumerate()
        .map(|(i, id)| {
            let pid = if i == 0 {
                "pid_known".to_owned()
            } else {
                format!("old_pid_{i}")
            };
            w2g_db::records::PendingPhoto::new(pid, id, None, 1, 1)
        })
        .collect();
    let known_posts: Vec<w2g_db::records::PostRecord> = known_ids
        .iter()
        .map(w2g_db::records::PostRecord::new)
        .collect();
    db.discovery
        .record_discovery_page("100", &known_ids, &known_pending, None, true, &known_posts)
        .unwrap();

    let opened = open_discovery_state(&db, "100", "U100").unwrap();
    assert!(opened.initial_discovery_completed);
    assert!(opened.seen_post_ids.is_empty());
    assert!(opened.seen_pids.is_empty());

    let weibo = MockWeibo::default();
    let mut wall_items = vec![ImageWallItem {
        post_id: "p_new".to_owned(),
        pid_hint: None,
    }];
    wall_items.extend(known_ids.iter().map(|id| ImageWallItem {
        post_id: id.clone(),
        pid_hint: None,
    }));
    weibo
        .wall_pages
        .lock()
        .unwrap()
        .insert("100".to_owned(), vec![(None, wall_items, None)]);
    weibo.posts.lock().unwrap().insert(
        "p_new".to_owned(),
        Ok(Post {
            id: "p_new".to_owned(),
            created_at: Some(dt("2026-04-02T10:00:00+08:00")),
            pic_urls: vec![
                "https://wx1.sinaimg.cn/large/pid_known.jpg".to_owned(),
                "https://wx1.sinaimg.cn/large/pid_brand_new.jpg".to_owned(),
            ],
            ..Post::default()
        }),
    );
    let env = DiscoveryEnv {
        db: &db,
        weibo: &weibo,
        stop_event: None,
        on_page_committed: None,
        sleep_enabled: false,
    };
    let mut stats = SyncStats::default();
    let out = discover_uid(&env, "100", "U100", &mut stats, None, None).unwrap();
    assert!(out.hit_known_post());
    assert!(out.seen_post_ids.is_empty());
    assert!(out.seen_pids.is_empty());
    assert_eq!(out.total_new_photos, 1);
    assert!(
        db.discovery
            .get_user_state("100")
            .unwrap()
            .last_checked_ts
            .is_some()
    );
}
