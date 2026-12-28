#[test]
fn commit_batch_empty_caption_marks_caption_applied() {
    let dir = TempDir::new().unwrap();
    let (_settings, db) = temp_settings_and_db(
        dir.path(),
        vec![("Alb".to_owned(), vec!["100".to_owned(), "200".to_owned()])],
    );

    let backend = Arc::new(MockMobileBackend::default());
    let gp = MockMobileBackend::client(Arc::clone(&backend));
    let worker = PostBatchWorker::start(Arc::clone(&gp), Arc::clone(&db), None);

    let img = make_patterned_jpeg(160, 200, 1);
    let c_empty = make_matched_result(
        "post_empty",
        "empty_p",
        "u100-ppost_empty-i01.jpg",
        img,
        Some(String::new()),
        40.0,
    );

    let mut stats = SyncStats::default();
    let committer = make_committer(&gp, &db, None, Some(&worker));
    let (uploaded, _) = commit_batch(
        &committer,
        &CommitBatchInput {
            uid: "100",
            album_name: "Alb",
            batch_num: 1,
            seen_posts: &["post_empty".to_owned()],
            results: &[c_empty],
            post_records: &[PostRecord::new("post_empty")],
            threads: 2,
            force_upload: false,
            staged: None,
            favorite_min_score: None,
        },
        &mut stats,
        &mut [],
    )
    .unwrap();
    assert_eq!(uploaded, 1);
    worker.close(Duration::from_secs(5));
    assert_eq!(
        *backend.captioned_items.lock().unwrap(),
        Vec::<(String, String)>::new()
    );
    assert_eq!(
        db.query_photo_detail("100", "empty_p")
            .unwrap()
            .unwrap()
            .item
            .caption_status,
        "applied"
    );
}

#[test]
fn commit_batch_reupload_marks_caption_applied() {
    let dir = TempDir::new().unwrap();
    let (_settings, db) = temp_settings_and_db(
        dir.path(),
        vec![("Alb".to_owned(), vec!["100".to_owned(), "200".to_owned()])],
    );
    let displaced_rec =
        make_uploaded_record("old_p2", "old_post2", "SHARED_MK2", "DK_OLD2", None, None);
    db.photos
        .record_batch_sync(
            "200",
            1,
            &["old_post2".to_owned()],
            &[displaced_rec],
            Some("Alb"),
            &[PostRecord::new("old_post2")],
        )
        .unwrap();

    let id_backend = Arc::new(MockMobileBackend::default());
    *id_backend.fixed_media_key.lock().unwrap() = Some("SHARED_MK2".to_owned());
    let id_gp = MockMobileBackend::client(Arc::clone(&id_backend));
    let id_worker = PostBatchWorker::start(Arc::clone(&id_gp), Arc::clone(&db), None);

    let img = make_patterned_jpeg(160, 200, 1);
    let mut c_win = make_matched_result(
        "post_win2",
        "win2_p",
        "u100-ppost_win2-i01.jpg",
        img,
        Some("Replaced winner caption".to_owned()),
        40.0,
    );
    c_win.displaced = vec![DisplacedPhoto {
        uid: "200".to_owned(),
        pid: "old_p2".to_owned(),
        dedup_key: "DK_OLD2".to_owned(),
        media_key: "SHARED_MK2".to_owned(),
    }];

    let mut stats = SyncStats::default();
    let id_committer = make_committer(&id_gp, &db, None, Some(&id_worker));
    let (uploaded2, _) = commit_batch(
        &id_committer,
        &CommitBatchInput {
            uid: "100",
            album_name: "Alb",
            batch_num: 2,
            seen_posts: &["post_win2".to_owned()],
            results: &[c_win],
            post_records: &[PostRecord::new("post_win2")],
            threads: 2,
            force_upload: false,
            staged: None,
            favorite_min_score: None,
        },
        &mut stats,
        &mut [],
    )
    .unwrap();
    assert_eq!(uploaded2, 1);
    id_worker.close(Duration::from_secs(5));
    assert_eq!(
        *id_backend.captioned_items.lock().unwrap(),
        Vec::<(String, String)>::new()
    );
    assert_eq!(
        db.query_photo_detail("100", "win2_p")
            .unwrap()
            .unwrap()
            .item
            .caption_status,
        "applied"
    );
}

#[test]
fn commit_prepared_batch_persists_live_sync_run_progress_before_finish() {
    let dir = TempDir::new().unwrap();
    let (settings, db) =
        temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);
    let run_id = db.runs.start_sync_run(Some("sync")).unwrap();
    let initial = db.runs.get_recent_runs(1).unwrap();
    assert_eq!(
        (initial.len(), initial[0].run_id, initial[0].status),
        (1, run_id, None)
    );

    let backend = Arc::new(MockMobileBackend::default());
    let gp_client = MockMobileBackend::client(backend);
    let shutdown = Arc::new(GracefulShutdown::new());
    let abort = Arc::new(RunAbort::new(Arc::clone(&shutdown)));
    let post_batch = Arc::new(PostBatchWorker::start(
        Arc::clone(&gp_client),
        Arc::clone(&db),
        Some(shutdown.stop_event.clone()),
    ));
    let filters = AlbumFilters::from_settings(&settings);
    let album_num = db
        .albums
        .ensure_runtime_album_for_uids("Alb", &["100".to_owned()])
        .unwrap();
    let state = AlbumRunState {
        album_num,
        album_name: "Alb".to_owned(),
        uids: vec!["100".to_owned()],
        filters: filters.clone(),
        in_flight_batches: 1,
        in_flight_posts: HashSet::from([("100".to_owned(), "post_live".to_owned())]),
        attempted_posts: HashSet::from([("100".to_owned(), "post_live".to_owned())]),
        uploaded_count_cached: 0,
        batch_num: 1,
        stats: SyncStats::default(),
        per_uid_stats: HashMap::new(),
        active: true,
        hash_index: None,
    };
    let ctx = SyncRunContext::new(SyncRunContextInit {
        db: Arc::clone(&db),
        weibo: Arc::new(MockWeibo::default()),
        gp_client,
        media: Arc::new(MockMedia::default()),
        face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
        default_filters: filters,
        profile_filters: AlbumProfileFilters::default(),
        abort,
        post_batch: Arc::clone(&post_batch),
        batch_progress: BatchProgress::new(),
        activity: RunActivity::new(),
        max_wall_pages: None,
        scoped_run: false,
        feed_discovery: FeedDiscoveryConfig::default(),
        force_upload: true,
        trash_displaced_duplicates: false,
        dry_run: false,
        pipeline_depth: 1,
        run_id: Some(run_id),
        started_at: Instant::now(),
        initial_albums: vec![state],
        initial_discovery: Vec::new(),
    });
    let img = make_patterned_jpeg(160, 160, 42);
    let mut matched = make_matched_result(
        "post_live",
        "pid_live_1",
        "u100-ppost_live-i01.jpg",
        img,
        None,
        60.0,
    );
    matched.cand = matched.cand.with_uid("100", 0);
    let rejected = CandidateResult::new(
        Candidate::new(
            "post_live",
            "pid_live_2",
            "https://wx1.sinaimg.cn/large/pid_live_2.jpg",
        )
        .with_uid("100", 0),
        ScreenOutcome::NoFace,
    );
    let batch = PreparedBatch {
        album_idx: 0,
        album_num,
        album_name: "Alb".to_owned(),
        uids: vec!["100".to_owned()],
        batch_num: 1,
        posts: vec![("100".to_owned(), "post_live".to_owned())],
        results: vec![matched, rejected],
        reservations: Vec::new(),
        stats_delta: SyncStats {
            matched: 1,
            no_face: 1,
            bytes_downloaded: 1234,
            ..SyncStats::default()
        },
        staged: None,
        hash_index: None,
        candidates_len: 2,
        permit_weight: 0,
    };

    commit_prepared_batch(&ctx, batch).unwrap();

    let live_runs = db.runs.get_recent_runs(1).unwrap();
    assert_eq!(live_runs.len(), 1);
    assert_eq!(live_runs[0].run_id, run_id);
    assert_eq!(live_runs[0].status, None);
    assert_eq!(live_runs[0].batches_synced, 1);
    assert_eq!(live_runs[0].photos_uploaded, 1);
    assert_eq!(live_runs[0].photos_matched, 1);
    assert_eq!(live_runs[0].photos_rejected, 1);
    assert_eq!(live_runs[0].photos_failed, 0);
    assert!(live_runs[0].duration_sec.is_some());

    post_batch.close(Duration::from_secs(5));
}

fn assert_reordered_attach_metadata(
    err: &w2g_sync::error::SyncError,
    b1: &w2g_db::queries::PhotoDetail,
    b2: &w2g_db::queries::PhotoDetail,
    first_attach: &[String],
    captions: &[(String, String)],
    added: &[(String, Vec<String>)],
) {
    assert!(
        matches!(
            err,
            w2g_sync::error::SyncError::GPhotos(w2g_gphotos::error::GPhotosError::Rpc(
                RpcError::HttpStatus { status: 503, .. }
            ))
        ),
        "expected the injected attach 503, got {err:?}"
    );
    assert_eq!(first_attach.len(), 1);
    assert_eq!(
        first_attach.first().map(String::as_str),
        b2.media_key.as_deref()
    );
    assert_eq!(captions.len(), 1);
    assert_eq!(
        b1.item.caption_status, "applied",
        "batch 2 caption state: {}",
        b2.item.caption_status
    );
    assert_eq!(b1.item.status, "uploaded");
    assert_eq!(b2.item.status, "pending");
    assert_eq!(b2.item.last_error.as_deref(), Some("attach-pending"));
    assert_ne!(b2.item.caption_status, "applied");
    assert_eq!(
        captions.first().map(|entry| entry.0.as_str()),
        b1.dedup_key.as_deref()
    );
    assert!(
        captions
            .first()
            .is_some_and(|entry| entry.1.contains("Caption for batch 1"))
    );
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].0, "mock-destination-Alb");
    assert_eq!(added[0].1.len(), 1);
    assert_eq!(
        added[0].1.first().map(String::as_str),
        b1.media_key.as_deref()
    );
}

#[test]
fn non_auth_commit_error_records_failed_run_and_preserves_prior_batch_metadata() {
    let dir = TempDir::new().unwrap();
    let (mut settings, db) = temp_settings_and_db(
        dir.path(),
        vec![("Alb".to_owned(), vec!["1001".to_owned()])],
    );
    settings.photos_per_batch = 1;
    settings.pipeline_depth = 1;
    settings.safety.check_remote_duplicates = true;

    let weibo = Arc::new(MockWeibo::default());
    weibo.wall_pages.lock().unwrap().insert(
        "1001".to_owned(),
        vec![(
            None,
            vec![
                ImageWallItem {
                    post_id: "p_batch_1".to_owned(),
                    pid_hint: None,
                },
                ImageWallItem {
                    post_id: "p_batch_2".to_owned(),
                    pid_hint: None,
                },
            ],
            None,
        )],
    );
    weibo.posts.lock().unwrap().insert(
        "p_batch_1".to_owned(),
        Ok(Post {
            id: "p_batch_1".to_owned(),
            text: "Caption for batch 1".to_owned(),
            created_at: Some(parse_offset_datetime("2026-04-02T10:00:00+08:00").unwrap()),
            pic_urls: vec!["https://wx1.sinaimg.cn/large/b1_pic.jpg".to_owned()],
            ..Post::default()
        }),
    );
    weibo.posts.lock().unwrap().insert(
        "p_batch_2".to_owned(),
        Ok(Post {
            id: "p_batch_2".to_owned(),
            text: "Caption for batch 2".to_owned(),
            created_at: Some(parse_offset_datetime("2026-04-01T10:00:00+08:00").unwrap()),
            pic_urls: vec!["https://wx1.sinaimg.cn/large/b2_pic.jpg".to_owned()],
            ..Post::default()
        }),
    );

    let media = Arc::new(MockMedia::default());
    let jpg1 = make_patterned_jpeg(200, 200, 11);
    let jpg2 = make_patterned_jpeg(200, 200, 77);
    media.previews.lock().unwrap().insert(
        "https://wx1.sinaimg.cn/mw1024/b1_pic.jpg".to_owned(),
        jpg1.clone(),
    );
    media.originals.lock().unwrap().insert(
        "https://wx1.sinaimg.cn/large/b1_pic.jpg".to_owned(),
        Ok(Some(jpg1)),
    );
    media.previews.lock().unwrap().insert(
        "https://wx1.sinaimg.cn/mw1024/b2_pic.jpg".to_owned(),
        jpg2.clone(),
    );
    media.originals.lock().unwrap().insert(
        "https://wx1.sinaimg.cn/large/b2_pic.jpg".to_owned(),
        Ok(Some(jpg2)),
    );

    let inner_backend = Arc::new(MockMobileBackend::default());
    // Force batch 2's Phase A attach to arrive while batch 1's commit reply is held.
    inner_backend
        .fail_attach_with_reordered_commit("u1001-pp_batch_1-i01.jpg", "u1001-pp_batch_2-i01.jpg");
    let gp_client = MockMobileBackend::client(Arc::clone(&inner_backend));
    let shutdown = Arc::new(GracefulShutdown::new());

    crate::support::bind_test_destinations(&settings, &db);
    let err = run_sync_with_deps(
        &settings,
        SyncDeps {
            db: Arc::clone(&db),
            weibo,
            gp_client,
            media,
            face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
            shutdown: Arc::clone(&shutdown),
            report_interval_secs: None,
            batch_progress: None,
            activity: None,
        },
        None,
        false,
    )
    .unwrap_err();
    assert!(!err.is_google_auth_expired());
    assert!(!shutdown.is_stopping());

    let runs = db.runs.get_recent_runs(1).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, Some(w2g_core::models::RunStatus::Failed));
    let b1 = db.query_photo_detail("1001", "b1_pic").unwrap().unwrap();
    let b2 = db.query_photo_detail("1001", "b2_pic").unwrap().unwrap();
    let first_attach = inner_backend
        .first_attach_before_paused_commit()
        .expect("both Phase A workers reached the barrier");
    let captions = inner_backend.captioned_items.lock().unwrap();
    let added = inner_backend.added_to_album.lock().unwrap();
    assert_reordered_attach_metadata(&err, &b1, &b2, &first_attach, &captions, &added);
    assert!(
        !db.discovery
            .get_user_state("1001")
            .unwrap()
            .full_sync_completed
    );
}
