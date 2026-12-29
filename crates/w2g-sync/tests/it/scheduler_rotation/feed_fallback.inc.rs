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
    let seeded = seed_completed_uids(dir.path(), &uids, now - 48 * 3_600, (now - 86_400) as f64);
    let db = Arc::clone(&seeded.db);
    // Make the last five older so roster order alone cannot pass the oldest-first check.
    for (idx, u) in uids[25..].iter().enumerate() {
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
    assert_eq!(called_pass0[..5], ["u26", "u27", "u28", "u29", "u30"]);
    assert_eq!(called_pass0[5], "u01");
    assert_eq!(called_pass0[24], "u20");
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
