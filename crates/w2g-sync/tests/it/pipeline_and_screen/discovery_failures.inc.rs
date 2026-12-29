#[test]
fn discovery_resumes_cursor_handles_failures_and_aborts_on_login_required() {
    let dir = TempDir::new().unwrap();
    let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);
    let weibo = MockWeibo::default();

    weibo.wall_pages.lock().unwrap().insert(
        "100".to_owned(),
        vec![
            (
                None,
                vec![wall_item("p_new"), wall_item("p_perm")],
                Some("cur_2".to_owned()),
            ),
            (
                Some("cur_2".to_owned()),
                vec![wall_item("p_trans"), wall_item("p_old")],
                None,
            ),
        ],
    );
    weibo.posts.lock().unwrap().insert(
        "p_new".to_owned(),
        Ok(Post {
            id: "p_new".to_owned(),
            created_at: Some(dt("2026-02-01T10:00:00+08:00")),
            pic_urls: vec!["https://wx1.sinaimg.cn/large/n1.jpg".to_owned()],
            ..Post::default()
        }),
    );
    weibo
        .posts
        .lock()
        .unwrap()
        .insert("p_perm".to_owned(), Err(WeiboError::parse("deleted post")));
    weibo.posts.lock().unwrap().insert(
        "p_trans".to_owned(),
        Err(WeiboError::network_with("502 bad gateway", None, Some(502))),
    );
    weibo.posts.lock().unwrap().insert(
        "p_old".to_owned(),
        Ok(Post {
            id: "p_old".to_owned(),
            created_at: Some(dt("2026-01-15T10:00:00+08:00")),
            pic_urls: vec!["https://wx1.sinaimg.cn/large/o1.jpg".to_owned()],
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
    let st1 = discover_uid(&env, "100", "User100", &mut stats, None, Some(1)).unwrap();
    assert_eq!(st1.next_cursor.as_deref(), Some("cur_2"));
    assert!(!st1.is_exhausted());
    assert_eq!(db.discovery.count_pending_photos(Some("100")).unwrap(), 1);
    assert_eq!(
        db.discovery.get_discovery_failure_ids("100").unwrap(),
        Vec::<String>::new()
    );

    let st2 = discover_uid(&env, "100", "User100", &mut stats, None, None).unwrap();
    assert!(st2.is_exhausted());
    assert_eq!(db.discovery.count_pending_photos(Some("100")).unwrap(), 2);
    assert_eq!(
        db.discovery.get_discovery_failure_ids("100").unwrap(),
        vec!["p_trans".to_owned()]
    );

    weibo.posts.lock().unwrap().insert(
        "p_trans".to_owned(),
        Ok(Post {
            id: "p_trans".to_owned(),
            created_at: Some(dt("2026-01-20T10:00:00+08:00")),
            pic_urls: vec!["https://wx1.sinaimg.cn/large/t1.jpg".to_owned()],
            ..Post::default()
        }),
    );
    let mut disc_state = open_discovery_state(&db, "100", "User100").unwrap();
    retry_discovery_failures(&env, &mut disc_state).unwrap();
    assert_eq!(
        db.discovery.get_discovery_failure_ids("100").unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(db.discovery.count_pending_photos(Some("100")).unwrap(), 3);

    db.discovery
        .record_discovery_page("999", &["known"], &[], None, true, &[])
        .unwrap();
    db.discovery
        .record_discovery_failures("999", &[("prior", "committed page")])
        .unwrap();
    weibo.wall_pages.lock().unwrap().insert(
        "999".to_owned(),
        vec![(None, vec![wall_item("restricted"), wall_item("x1")], None)],
    );
    weibo.posts.lock().unwrap().insert(
        "restricted".to_owned(),
        Err(WeiboError::visitor_restricted("unavailable")),
    );
    weibo.posts.lock().unwrap().insert(
        "x1".to_owned(),
        Err(WeiboError::login_required("expired cookies")),
    );
    let mut login_state = open_discovery_state(&db, "999", "U999").unwrap();
    let stop = StopEvent::new();
    let stop_env = DiscoveryEnv {
        db: &db,
        weibo: &weibo,
        stop_event: Some(&stop),
        on_page_committed: None,
        sleep_enabled: false,
    };
    let err = discover_pages(&stop_env, &mut login_state, &mut stats, None, None).unwrap_err();
    assert!(matches!(err, SyncError::LoginRequired(_)));
    assert_eq!(
        db.discovery.get_discovery_failure_ids("999").unwrap(),
        ["prior"]
    );
}

#[test]
fn discovery_retry_clears_only_permanent_failures() {
    let dir = TempDir::new().unwrap();
    let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);
    db.discovery
        .record_discovery_page("100", &["known"], &[], None, true, &[])
        .unwrap();
    db.discovery
        .record_discovery_failures(
            "100",
            &[
                ("temporary", "earlier failure"),
                ("deleted", "earlier failure"),
                ("restricted", "earlier failure"),
            ],
        )
        .unwrap();

    let weibo = MockWeibo::default();
    weibo.posts.lock().unwrap().extend([
        (
            "temporary".to_owned(),
            Err(WeiboError::network_with(
                "temporary gateway error",
                None,
                Some(502),
            )),
        ),
        ("deleted".to_owned(), Err(WeiboError::parse("deleted post"))),
        (
            "restricted".to_owned(),
            Err(WeiboError::visitor_restricted("login required for post")),
        ),
    ]);
    let env = DiscoveryEnv {
        db: &db,
        weibo: &weibo,
        stop_event: None,
        on_page_committed: None,
        sleep_enabled: false,
    };

    let mut state = open_discovery_state(&db, "100", "U100").unwrap();
    retry_discovery_failures(&env, &mut state).unwrap();
    let mut remaining = db.discovery.get_discovery_failure_ids("100").unwrap();
    remaining.sort_unstable();
    assert_eq!(remaining, ["restricted", "temporary"]);
    assert_eq!(db.discovery.count_pending_photos(Some("100")).unwrap(), 0);

    weibo.posts.lock().unwrap().insert(
        "temporary".to_owned(),
        Ok(Post {
            id: "temporary".to_owned(),
            user_id: "100".to_owned(),
            is_original: true,
            pic_urls: vec!["https://example.test/photos/recovered.jpg".to_owned()],
            ..Post::default()
        }),
    );
    let mut state = open_discovery_state(&db, "100", "U100").unwrap();
    retry_discovery_failures(&env, &mut state).unwrap();
    assert_eq!(
        db.discovery.get_discovery_failure_ids("100").unwrap(),
        ["restricted"]
    );
    assert_eq!(db.discovery.count_pending_photos(Some("100")).unwrap(), 1);
}

#[test]
fn discovery_defers_visitor_restricted_posts_to_failures_and_recovers_after_login() {
    let dir = TempDir::new().unwrap();
    let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);
    let weibo = MockWeibo::default();

    let wall_item = |post_id: &str| ImageWallItem {
        post_id: post_id.to_owned(),
        pid_hint: None,
    };
    weibo.wall_pages.lock().unwrap().insert(
        "777".to_owned(),
        vec![(
            None,
            vec![wall_item("v_restricted"), wall_item("v_public")],
            None,
        )],
    );
    weibo.posts.lock().unwrap().insert(
        "v_restricted".to_owned(),
        Err(WeiboError::visitor_restricted("VIP post requires login")),
    );
    weibo.posts.lock().unwrap().insert(
        "v_public".to_owned(),
        Ok(Post {
            id: "v_public".to_owned(),
            created_at: Some(dt("2026-03-01T10:00:00+08:00")),
            pic_urls: vec!["https://wx1.sinaimg.cn/large/vp1.jpg".to_owned()],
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
    let outcome = discover_uid(&env, "777", "U777", &mut stats, None, None).unwrap();
    assert!(outcome.is_exhausted());
    assert_eq!(db.discovery.count_pending_photos(Some("777")).unwrap(), 1);
    assert_eq!(
        db.discovery.get_discovery_failure_ids("777").unwrap(),
        vec!["v_restricted".to_owned()]
    );
    assert!(!outcome.seen_post_ids.contains("v_restricted"));

    // Once WEIBO_COOKIE is configured, retry_discovery_failures recovers v_restricted without wiping the account.
    weibo.wall_pages.lock().unwrap().insert(
        "777".to_owned(),
        vec![(None, vec![wall_item("v_public")], None)],
    );
    weibo.posts.lock().unwrap().insert(
        "v_restricted".to_owned(),
        Ok(Post {
            id: "v_restricted".to_owned(),
            created_at: Some(dt("2026-03-02T10:00:00+08:00")),
            pic_urls: vec!["https://wx1.sinaimg.cn/large/v_vip.jpg".to_owned()],
            ..Post::default()
        }),
    );
    let outcome2 = discover_uid(&env, "777", "U777", &mut stats, None, None).unwrap();
    assert!(outcome2.is_exhausted());
    assert_eq!(db.discovery.count_pending_photos(Some("777")).unwrap(), 2);
    assert_eq!(
        db.discovery.get_discovery_failure_ids("777").unwrap(),
        Vec::<String>::new()
    );
}

#[test]
fn discovery_does_not_file_another_authors_photo_under_the_selected_uid() {
    let dir = TempDir::new().unwrap();
    let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);
    let weibo = MockWeibo::default();
    let detail = |uid: &str, pid: &str| Post {
        id: "post".into(),
        user_id: uid.into(),
        pic_urls: vec![format!("https://example.test/photos/{pid}.jpg")],
        is_original: true,
        ..Post::default()
    };
    weibo
        .wall_pages
        .lock()
        .unwrap()
        .insert("100".into(), vec![(None, vec![wall_item("post")], None)]);
    weibo
        .posts
        .lock()
        .unwrap()
        .insert("post".into(), Ok(detail("200", "foreign")));
    let env = DiscoveryEnv {
        db: &db,
        weibo: &weibo,
        stop_event: None,
        on_page_committed: None,
        sleep_enabled: false,
    };
    let _ = discover_uid(&env, "100", "A", &mut SyncStats::default(), None, None).unwrap();
    assert!(
        !db.discovery.is_pid_known("100", "foreign").unwrap(),
        "wall assigned foreign photo to selected UID"
    );
    assert_eq!(
        db.discovery.get_discovery_failure_ids("100").unwrap(),
        ["post"]
    );
    let mut state = open_discovery_state(&db, "100", "A").unwrap();
    retry_discovery_failures(&env, &mut state).unwrap();
    assert_eq!(
        db.discovery.get_discovery_failure_ids("100").unwrap(),
        ["post"]
    );
    assert!(
        !db.discovery.is_pid_known("100", "foreign").unwrap(),
        "retry assigned foreign photo to selected UID"
    );
    assert!(
        !db.discovery.is_pid_known("200", "foreign").unwrap(),
        "out-of-scope owner was indexed"
    );
    weibo
        .posts
        .lock()
        .unwrap()
        .insert("post".into(), Ok(detail("100", "correct")));
    retry_discovery_failures(&env, &mut state).unwrap();
    assert!(
        db.discovery
            .get_discovery_failure_ids("100")
            .unwrap()
            .is_empty()
    );
    assert!(db.discovery.is_pid_known("100", "correct").unwrap());
    assert_eq!(db.discovery.count_pending_photos(Some("100")).unwrap(), 1);
}

#[test]
fn wall_detail_identity_is_checked_during_page_hydration() {
    check_wall_detail_identity(false);
}

#[test]
fn wall_detail_identity_is_checked_during_failed_post_retry() {
    check_wall_detail_identity(true);
}

fn check_wall_detail_identity(retry: bool) {
    let dir = TempDir::new().unwrap();
    let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);
    let weibo = MockWeibo::default();
    let detail = |id: &str, bid: &str, pid: &str| Post {
        id: id.into(),
        bid: bid.into(),
        user_id: "100".into(),
        pic_urls: vec![format!("https://example.test/photos/{pid}.jpg")],
        is_original: true,
        ..Post::default()
    };
    weibo.posts.lock().unwrap().extend([
        ("501".into(), Ok(detail("502", "86", "wrong"))),
        ("8a".into(), Ok(detail("506", "8a", "viaalias"))),
    ]);
    let env = DiscoveryEnv {
        db: &db,
        weibo: &weibo,
        stop_event: None,
        on_page_committed: None,
        sleep_enabled: false,
    };
    if retry {
        db.discovery
            .record_discovery_failures(
                "100",
                &[("501", "earlier failure"), ("8a", "earlier failure")],
            )
            .unwrap();
        let mut state = open_discovery_state(&db, "100", "A").unwrap();
        retry_discovery_failures(&env, &mut state).unwrap();
    } else {
        weibo.wall_pages.lock().unwrap().insert(
            "100".into(),
            vec![(None, vec![wall_item("501"), wall_item("8a")], None)],
        );
        discover_uid(&env, "100", "A", &mut SyncStats::default(), None, None).unwrap();
    }
    assert_eq!(
        db.discovery.get_discovery_failure_ids("100").unwrap(),
        ["501"]
    );
    assert!(!db.discovery.is_post_known("100", "502").unwrap());
    assert!(!db.discovery.is_pid_known("100", "wrong").unwrap());
    assert!(db.discovery.is_post_known("100", "506").unwrap());
    assert!(db.discovery.is_pid_known("100", "viaalias").unwrap());
    assert_eq!(db.discovery.count_pending_photos(Some("100")).unwrap(), 1);

    // A later matching canonical ID can be recovered even without a bid.
    weibo
        .posts
        .lock()
        .unwrap()
        .insert("501".into(), Ok(detail("501", "", "recovered")));
    let mut state = open_discovery_state(&db, "100", "A").unwrap();
    retry_discovery_failures(&env, &mut state).unwrap();
    assert!(
        db.discovery
            .get_discovery_failure_ids("100")
            .unwrap()
            .is_empty()
    );
    assert!(db.discovery.is_pid_known("100", "recovered").unwrap());
    assert_eq!(db.discovery.count_pending_photos(Some("100")).unwrap(), 2);
}
