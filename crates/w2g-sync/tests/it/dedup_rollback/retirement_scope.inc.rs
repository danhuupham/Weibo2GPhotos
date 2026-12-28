#[test]
fn commit_batch_retires_displaced_photo_before_waking_same_uid_waiters() {
    let dir = TempDir::new().unwrap();
    let (_settings, db) =
        temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);

    let img = make_patterned_jpeg(240, 240, 21);
    let phash = compute_phash_from_bytes(&img).unwrap();
    let phash_hex = format!("{phash:016x}");

    let old_rec = make_uploaded_record(
        "pid_old",
        "post_old",
        "MK_OLD",
        "DK_OLD",
        Some(phash),
        Some(1000),
    );
    db.photos
        .record_batch_sync(
            "100",
            1,
            &["post_old".to_owned()],
            &[old_rec],
            Some("Alb"),
            &[PostRecord::new("post_old")],
        )
        .unwrap();

    let index = AlbumHashIndex::with_defaults("Alb");
    index.register("pid_old", phash, Some("100"));

    let replaceable = HashSet::from([(Some("100".to_owned()), "pid_old".to_owned())]);
    let res_win = index.claim("pid_win", phash, Some("100"), Some(&replaceable));
    assert!(!res_win.duplicate);

    let index_wait = index.clone();
    let db_wait = Arc::clone(&db);
    let waiter = std::thread::spawn(move || {
        let settled =
            index_wait.wait_until_settled(&[phash], None, Duration::from_secs(5), |_| false);
        assert!(settled);
        let old_hash = index_wait.get_hash("pid_old", Some("100"));
        let win_hash = index_wait.get_hash("pid_win", Some("100"));
        let old_status = db_wait
            .query_photo_detail("100", "pid_old")
            .unwrap()
            .unwrap()
            .item
            .status;
        (old_hash, win_hash, old_status)
    });

    std::thread::sleep(Duration::from_millis(20));

    let backend = Arc::new(MockMobileBackend::default());
    let gp = MockMobileBackend::client(backend);
    let mut c_win = make_matched_result(
        "post_win",
        "pid_win",
        "u100-ppost_win-i01.jpg",
        img,
        None,
        90.0,
    );
    c_win.phash = Some(phash_hex);
    c_win.displaced = vec![DisplacedPhoto {
        uid: "100".to_owned(),
        pid: "pid_old".to_owned(),
        dedup_key: "DK_OLD".to_owned(),
        media_key: "MK_OLD".to_owned(),
    }];

    let mut stats = SyncStats::default();
    let mut reservations = vec![res_win];
    let committer = make_committer(&gp, &db, Some(&index), None);
    let (uploaded, _) = commit_batch(
        &committer,
        &CommitBatchInput {
            uid: "100",
            album_name: "Alb",
            batch_num: 2,
            seen_posts: &["post_win".to_owned()],
            results: &[c_win],
            post_records: &[PostRecord::new("post_win")],
            threads: 1,
            force_upload: true,
            staged: None,
            favorite_min_score: None,
        },
        &mut stats,
        &mut reservations,
    )
    .unwrap();
    assert_eq!(uploaded, 1);

    let (old_hash, win_hash, old_status) = waiter.join().unwrap();
    assert_eq!(old_hash, None);
    assert_eq!(win_hash, Some(phash));
    assert_eq!(old_status, "duplicate");
}

#[test]
fn displaced_trash_failure_persists_pending_note_and_retries_on_startup() {
    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(
        dir.path(),
        vec![("Alb".to_owned(), vec!["100".to_owned(), "200".to_owned()])],
    );
    settings.safety.trash_displaced_duplicates = true;

    let old_rec =
        make_uploaded_record("old_p", "old_post", "MK_OLD", "dk_old", Some(42), Some(500));
    db.photos
        .record_batch_sync(
            "200",
            1,
            &["old_post".to_owned()],
            &[old_rec],
            Some("Alb"),
            &[PostRecord::new("old_post")],
        )
        .unwrap();

    let backend = Arc::new(MockMobileBackend::default());
    *backend.trash_error.lock().unwrap() = Some("HTTP 500".to_owned());
    let gp = MockMobileBackend::client(Arc::clone(&backend));
    let post_batch = PostBatchWorker::start(Arc::clone(&gp), Arc::clone(&db), None);

    let img = make_patterned_jpeg(240, 240, 11);
    let mut c_win = make_matched_result(
        "new_post",
        "new_p",
        "u100-pnew_post-i01.jpg",
        img,
        None,
        80.0,
    );
    c_win.displaced = vec![DisplacedPhoto {
        uid: "200".to_owned(),
        pid: "old_p".to_owned(),
        dedup_key: "dk_old".to_owned(),
        media_key: "MK_OLD".to_owned(),
    }];

    let mut stats = SyncStats::default();
    let committer = make_committer(&gp, &db, None, Some(&post_batch));
    let (uploaded, _) = commit_batch(
        &committer,
        &CommitBatchInput {
            uid: "100",
            album_name: "Alb",
            batch_num: 1,
            seen_posts: &["new_post".to_owned()],
            results: &[c_win],
            post_records: &[PostRecord::new("new_post")],
            threads: 1,
            force_upload: true,
            staged: None,
            favorite_min_score: None,
        },
        &mut stats,
        &mut [],
    )
    .unwrap();
    assert_eq!(uploaded, 1);

    post_batch.close(Duration::from_secs(5));
    assert_eq!(*backend.trashed_keys.lock().unwrap(), Vec::<String>::new());

    let old_detail = db.query_photo_detail("200", "old_p").unwrap().unwrap().item;
    assert_eq!(old_detail.status, "duplicate");
    assert!(
        old_detail
            .last_error
            .as_deref()
            .is_some_and(|n| n.starts_with(DISPLACED_TRASH_PENDING_PREFIX))
    );
    assert_eq!(
        db.photos.pending_displaced_trash_targets().unwrap(),
        vec![("200".to_owned(), "old_p".to_owned(), "dk_old".to_owned())]
    );

    *backend.trash_error.lock().unwrap() = None;
    let backlog = sync_missing_metadata(&settings, &db, &gp, None, 10, true)
        .unwrap()
        .expect("displaced trash backlog should be queued");
    assert_eq!(backlog.displaced_trash.len(), 1);
    assert_eq!(backlog.displaced_trash[0].dedup_key, "dk_old");

    let retry_worker = PostBatchWorker::start_with_options(
        Arc::clone(&gp),
        Arc::clone(&db),
        None,
        None,
        1,
        Some(backlog),
    );
    retry_worker.close(Duration::from_secs(5));
    assert!(retry_worker.auth_error().is_none());
    assert_eq!(backend.trashed_keys.lock().unwrap().as_slice(), &["dk_old"]);

    let settled_detail = db.query_photo_detail("200", "old_p").unwrap().unwrap().item;
    assert_eq!(settled_detail.status, "duplicate");
    assert_eq!(
        settled_detail.last_error.as_deref(),
        Some("Replaced by higher-quality duplicate in Alb")
    );
    assert_eq!(
        db.photos.pending_displaced_trash_targets().unwrap(),
        Vec::<(String, String, String)>::new()
    );
}

#[test]
fn displaced_photo_keeps_a_pending_record_without_remote_trash_consent() {
    let dir = TempDir::new().unwrap();
    let (settings, db) = temp_settings_and_db(dir.path(), vec![]);
    db.photos
        .record_batch_sync(
            "100",
            1,
            &["post"],
            &[make_uploaded_record(
                "old", "post", "mk_old", "dk_old", None, None,
            )],
            Some("Alb"),
            &[PostRecord::new("post")],
        )
        .unwrap();
    let backend = Arc::new(MockMobileBackend::default());
    let gp = MockMobileBackend::client(Arc::clone(&backend));
    let worker = PostBatchWorker::start(Arc::clone(&gp), Arc::clone(&db), None);
    retire_displaced_items(
        &gp,
        &db,
        &[DisplacedPhoto {
            uid: "100".to_owned(),
            pid: "old".to_owned(),
            dedup_key: "dk_old".to_owned(),
            media_key: "mk_old".to_owned(),
        }],
        "Alb",
        None,
        Some(&worker),
        None,
        false,
    )
    .unwrap();
    worker.close(Duration::from_secs(5));
    assert_eq!(*backend.trashed_keys.lock().unwrap(), Vec::<String>::new());
    assert_eq!(
        db.query_photo_detail("100", "old")
            .unwrap()
            .unwrap()
            .item
            .status,
        "duplicate"
    );
    assert!(
        sync_missing_metadata(&settings, &db, &gp, None, 10, true)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        db.photos.pending_displaced_trash_targets().unwrap().len(),
        1
    );
}

#[test]
fn scoped_sync_leaves_outside_and_shared_startup_work_for_full_sync() {
    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(
        dir.path(),
        vec![("Selected album".to_owned(), vec!["100".to_owned()])],
    );
    settings.scoped = true;
    settings.safety.trash_displaced_duplicates = true;
    settings.favorites.min_score = 65.0;
    let insert = |uid, album, pid, key| {
        let mut post = PostRecord::new(pid);
        post.content = Some("Synthetic caption".to_owned());
        db.photos
            .record_batch_sync(
                uid,
                1,
                &[pid],
                &[make_uploaded_record(pid, pid, key, key, None, None)],
                Some(album),
                &[post],
            )
            .unwrap();
    };
    insert("100", "Selected album", "selected_old", "dk_selected_old");
    insert(
        "100",
        "Selected album",
        "selected_caption",
        "dk_selected_cap",
    );
    insert(
        "101",
        "Selected album",
        "same_album_other_uid",
        "dk_sibling",
    );
    insert("200", "Other album", "other_old", "dk_other_old");
    insert("200", "Other album", "other_caption", "dk_other_cap");
    insert("100", "Selected album", "selected_shared", "dk_shared");
    insert("200", "Other album", "other_shared", "dk_shared");
    let pending = format!("{DISPLACED_TRASH_PENDING_PREFIX}Replaced by higher-quality duplicate");
    assert_eq!(
        db.photos
            .mark_replaced_batch(
                &[
                    ("100", "selected_old"),
                    ("200", "other_old"),
                    ("100", "selected_shared"),
                    ("200", "other_shared"),
                ],
                &pending,
            )
            .unwrap(),
        4
    );

    let backend = Arc::new(MockMobileBackend::default());
    let run = |settings: &w2g_core::config::Settings| {
        crate::support::bind_test_destinations(settings, &db);
        let stats = run_sync_with_deps(
            settings,
            SyncDeps {
                db: Arc::clone(&db),
                weibo: Arc::new(MockWeibo::default()),
                gp_client: MockMobileBackend::client(Arc::clone(&backend)),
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
        assert_eq!(stats.uploaded, 0);
    };

    run(&settings);
    assert_eq!(
        backend.trashed_keys.lock().unwrap().as_slice(),
        &["dk_selected_old"]
    );
    assert_eq!(
        db.photos.pending_displaced_trash_targets().unwrap().len(),
        3
    );
    assert_eq!(
        backend.captioned_items.lock().unwrap().as_slice(),
        &[("dk_selected_cap".to_owned(), "Synthetic caption".to_owned())]
    );
    assert_eq!(
        backend.favorited_keys.lock().unwrap().as_slice(),
        &[("dk_selected_cap".to_owned(), true)]
    );

    settings.scoped = false;
    settings.albums = vec![
        (
            "Selected album".to_owned(),
            vec!["100".to_owned(), "101".to_owned()],
        ),
        ("Other album".to_owned(), vec!["200".to_owned()]),
    ];
    run(&settings);
    let trashed = backend.trashed_keys.lock().unwrap();
    let keys: HashSet<&str> = trashed.iter().map(String::as_str).collect();
    assert_eq!(
        keys,
        HashSet::from(["dk_selected_old", "dk_other_old", "dk_shared"])
    );
    assert_eq!(
        db.photos.pending_displaced_trash_targets().unwrap(),
        Vec::<(String, String, String)>::new()
    );
    let captioned = backend.captioned_items.lock().unwrap();
    let keys: HashSet<&str> = captioned.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(
        keys,
        HashSet::from(["dk_selected_cap", "dk_sibling", "dk_other_cap"])
    );
}

#[test]
fn startup_scope_requires_actual_album_ownership_and_checks_media_aliases() {
    let dir = TempDir::new().unwrap();
    let (_, db) = temp_settings_and_db(dir.path(), vec![]);
    for (uid, album, pid, media, key) in [
        (
            "100",
            "Selected album",
            "plain",
            "mk_plain",
            Some("dk_plain"),
        ),
        (
            "100",
            "Selected album",
            "shared",
            "mk_shared",
            Some("dk_shared"),
        ),
        ("200", "Other album", "alias", "mk_shared", None),
    ] {
        let mut photo = make_uploaded_record(pid, pid, media, "", None, None);
        photo.dedup_key = key.map(str::to_owned);
        db.photos
            .record_batch_sync(
                uid,
                1,
                &[pid],
                &[photo],
                Some(album),
                &[PostRecord::new(pid)],
            )
            .unwrap();
    }
    let keys = HashSet::from(["dk_plain", "dk_shared", "unknown"]);
    assert_eq!(
        db.photos
            .dedup_keys_owned_by_scope(&keys, &HashMap::from([("100", "Selected album")]))
            .unwrap(),
        HashSet::from(["dk_plain".to_owned()])
    );
    assert_eq!(
        db.photos
            .dedup_keys_owned_by_scope(&keys, &HashMap::from([("100", "Wrong album")]))
            .unwrap(),
        HashSet::new()
    );
}
