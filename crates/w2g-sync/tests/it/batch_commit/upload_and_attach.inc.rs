#[test]
fn mock_upload_preserves_fractional_and_leap_second_epoch_base() {
    let dir = TempDir::new().unwrap();
    let (_settings, db) =
        temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);
    let backend = Arc::new(MockMobileBackend::default());
    let gp = MockMobileBackend::client(Arc::clone(&backend));
    let results = [
        ("fraction", "1969-12-31T23:59:59.1234Z", 1),
        ("leap", "2016-12-31T23:59:60.123Z", 2),
    ]
    .map(|(pid, stamp, seed)| {
        let mut res = make_matched_result(
            "synth_post",
            pid,
            &format!("{pid}.jpg"),
            make_patterned_jpeg(160, 200, seed),
            None,
            90.0,
        );
        res.cand = res
            .cand
            .with_created_at(Some(parse_offset_datetime(stamp).unwrap()));
        res
    });
    let mut stats = SyncStats::default();
    let committer = make_committer(&gp, &db, None, None);
    let (uploaded, _) = commit_batch(
        &committer,
        &CommitBatchInput {
            uid: "100",
            album_name: "Alb",
            batch_num: 1,
            seen_posts: &["synth_post".to_owned()],
            results: &results,
            post_records: &[PostRecord::new("synth_post")],
            threads: 1,
            force_upload: true,
            staged: None,
            favorite_min_score: None,
        },
        &mut stats,
        &mut [],
    )
    .unwrap();
    assert_eq!(uploaded, 2);
    let mut observed = backend.committed_timestamps.lock().unwrap().clone();
    observed.sort();
    assert_eq!(
        observed,
        [
            ("fraction.jpg".to_owned(), Some(-1)),
            ("leap.jpg".to_owned(), Some(1_483_228_799)),
        ]
    );
}

#[test]
fn commit_batch_force_upload_false_defers_caption_and_reupload_keeps_caption() {
    let dir = TempDir::new().unwrap();
    let (_settings, db) =
        temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);

    let backend = Arc::new(MockMobileBackend::default());
    let gp = MockMobileBackend::client(Arc::clone(&backend));
    let worker = PostBatchWorker::start(Arc::clone(&gp), Arc::clone(&db), None);

    let img = make_patterned_jpeg(160, 200, 1);
    let c_res = make_matched_result(
        "post_dup",
        "dup_p",
        "u100-ppost_dup-i01.jpg",
        img.clone(),
        Some("Deferred remote-dedup caption".to_owned()),
        40.0,
    );

    let mut post_rec = PostRecord::new("post_dup");
    post_rec.content = Some("Deferred remote-dedup caption".to_owned());
    let mut stats = SyncStats::default();
    let committer = make_committer(&gp, &db, None, Some(&worker));
    let (uploaded, _) = commit_batch(
        &committer,
        &CommitBatchInput {
            uid: "100",
            album_name: "Alb",
            batch_num: 1,
            seen_posts: &["post_dup".to_owned()],
            results: &[c_res],
            post_records: &[post_rec],
            threads: 2,
            force_upload: false,
            staged: None,
            favorite_min_score: Some(75.0),
        },
        &mut stats,
        &mut [],
    )
    .unwrap();
    assert_eq!(uploaded, 1);
    worker.close(Duration::from_secs(5));
    assert!(worker.auth_error().is_none());
    assert_eq!(
        backend.committed_items.lock().unwrap().as_slice(),
        &[(
            "u100-ppost_dup-i01.jpg".to_owned(),
            Some("Deferred remote-dedup caption".to_owned()),
        )]
    );
    assert_eq!(backend.captioned_items.lock().unwrap().len(), 1);

    let mut displaced_post = PostRecord::new("old_post");
    displaced_post.bid = Some("OLD".to_owned());
    let displaced_rec =
        make_uploaded_record("old_p", "old_post", "SHARED_MK", "DK_OLD", None, None);
    db.photos
        .record_batch_sync(
            "200",
            1,
            &["old_post".to_owned()],
            &[displaced_rec],
            Some("Alb"),
            &[displaced_post],
        )
        .unwrap();

    let id_backend = Arc::new(MockMobileBackend::default());
    *id_backend.fixed_media_key.lock().unwrap() = Some("SHARED_MK".to_owned());
    let id_gp = MockMobileBackend::client(Arc::clone(&id_backend));

    let mut c_win = make_matched_result(
        "post_win",
        "win_p",
        "u100-ppost_win-i01.jpg",
        img,
        Some("Winner caption".to_owned()),
        92.0,
    );
    c_win.displaced = vec![DisplacedPhoto {
        uid: "200".to_owned(),
        pid: "old_p".to_owned(),
        dedup_key: "DK_OLD".to_owned(),
        media_key: "SHARED_MK".to_owned(),
    }];

    let id_committer = make_committer(&id_gp, &db, None, None);
    let (uploaded2, _) = commit_batch(
        &id_committer,
        &CommitBatchInput {
            uid: "100",
            album_name: "Alb",
            batch_num: 2,
            seen_posts: &["post_win".to_owned()],
            results: &[c_win],
            post_records: &[PostRecord::new("post_win")],
            threads: 2,
            force_upload: true,
            staged: None,
            favorite_min_score: None,
        },
        &mut stats,
        &mut [],
    )
    .unwrap();
    assert_eq!(uploaded2, 1);
    let committed_items = id_backend.committed_items.lock().unwrap();
    assert_eq!(committed_items.len(), 2);
    assert_eq!(
        committed_items[1],
        (
            "u100-ppost_win-i01.jpg".to_owned(),
            Some("Winner caption".to_owned()),
        )
    );
}

#[test]
fn attach_failure_persists_committed_keys_and_next_run_attaches_without_reupload() {
    let dir = TempDir::new().unwrap();
    let (_settings, db) =
        temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);
    // An existing album makes attach use add_media_to_album (the mock's failure point).
    db.albums.set_album_id("Alb", "alb-existing").unwrap();

    let backend = Arc::new(MockMobileBackend::default());
    backend.fail_album_attach.store(true, Ordering::SeqCst);
    let gp = MockMobileBackend::client(Arc::clone(&backend));
    let committer = make_committer(&gp, &db, None, None);
    let img = make_patterned_jpeg(160, 160, 5);
    let result = make_matched_result(
        "post_attach",
        "pid_attach",
        "u100-ppost_attach-i01.jpg",
        img,
        None,
        50.0,
    );

    let commit = |batch_num| {
        commit_batch(
            &committer,
            &CommitBatchInput {
                uid: "100",
                album_name: "Alb",
                batch_num,
                seen_posts: &["post_attach".to_owned()],
                results: std::slice::from_ref(&result),
                post_records: &[PostRecord::new("post_attach")],
                threads: 1,
                force_upload: true,
                staged: None,
                favorite_min_score: None,
            },
            &mut SyncStats::default(),
            &mut [],
        )
    };
    let retryable = || {
        db.read_view()
            .pending_retry_uids(3)
            .unwrap()
            .contains("100")
    };
    let err = commit(1).unwrap_err();
    assert!(!err.is_google_auth_expired());
    assert!(backend.attach_call_count.load(Ordering::SeqCst) > 1);
    assert_eq!(backend.committed_items.lock().unwrap().len(), 1);

    let pending = db.query_photo_detail("100", "pid_attach").unwrap().unwrap();
    assert_eq!(pending.item.status, "pending");
    assert_eq!(pending.item.attempts, 1);
    assert!(retryable());
    assert_eq!(pending.item.last_error.as_deref(), Some("attach-pending"));
    assert!(
        pending
            .media_key
            .as_deref()
            .is_some_and(|key| !key.is_empty())
    );

    // A transient CDN error on a later retry must not erase the remote commit.
    db.photos
        .record_photo_failure(&w2g_db::PhotoFailureParams {
            uid: "100",
            pid: "pid_attach",
            post_id: "post_attach",
            error: "network timeout",
            pic_idx: 1,
            total_pics: 1,
            ext: ".jpg",
            taken_at: None,
            taken_ts: None,
            live_video_url: None,
        })
        .unwrap();
    let failed = db.query_photo_detail("100", "pid_attach").unwrap().unwrap();
    assert_eq!(failed.item.last_error.as_deref(), Some("network timeout"));
    assert_eq!(failed.media_key, pending.media_key);

    // Retry by key even after a different diagnostic, once per run up to the watch cap.
    assert_eq!(failed.item.attempts, 2);
    for attempt in 3..=4 {
        assert!(!commit(attempt).unwrap_err().is_google_auth_expired());
        let retry = db.query_photo_detail("100", "pid_attach").unwrap().unwrap();
        assert_eq!(retry.item.attempts, attempt as i64);
        assert_eq!(retry.media_key, pending.media_key);
        assert_eq!(retry.dedup_key, pending.dedup_key);
        assert_eq!(retryable(), attempt <= 3);
    }

    // A regular sync can still complete the attach.
    backend.fail_album_attach.store(false, Ordering::SeqCst);
    let (uploaded, _) = commit(5).unwrap();
    assert_eq!(uploaded, 1);
    assert_eq!(
        backend.committed_items.lock().unwrap().len(),
        1,
        "a failed album attach must never cause a duplicate library commit"
    );
    let added = backend.added_to_album.lock().unwrap();
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].1.len(), 1);
    assert_eq!(Some(&added[0].1[0]), pending.media_key.as_ref());

    let done = db.query_photo_detail("100", "pid_attach").unwrap().unwrap();
    assert_eq!(done.item.status, "uploaded");
    assert!(done.item.last_error.is_none());
}

#[test]
fn identical_reupload_attach_auth_failure_persists_pending_keys() {
    use w2g_core::models::PhotoStatus;

    let dir = TempDir::new().unwrap();
    let (_settings, db) = temp_settings_and_db(
        dir.path(),
        vec![("Alb".to_owned(), vec!["100".to_owned(), "200".to_owned()])],
    );
    db.albums.set_album_id("Alb", "alb-existing").unwrap();
    let displaced_rec =
        make_uploaded_record("old_p", "old_post", "SHARED_MK", "DK_OLD", None, None);
    db.photos
        .record_batch_sync(
            "200",
            1,
            &["old_post".to_owned()],
            &[displaced_rec],
            Some("Alb"),
            &[PostRecord::new("old_post")],
        )
        .unwrap();

    let backend = Arc::new(MockMobileBackend::default());
    *backend.fixed_media_key.lock().unwrap() = Some("SHARED_MK".to_owned());
    // Initial attach is add_media call 1; the mutated re-upload attach (call 2) expires.
    backend
        .auth_expire_on_attach_from_call
        .store(2, Ordering::SeqCst);
    let gp = MockMobileBackend::client(Arc::clone(&backend));

    let img = make_patterned_jpeg(160, 200, 1);
    let mut winner = make_matched_result(
        "post_win",
        "win_p",
        "u100-ppost_win-i01.jpg",
        img,
        Some("Winner caption".to_owned()),
        92.0,
    );
    winner.displaced = vec![DisplacedPhoto {
        uid: "200".to_owned(),
        pid: "old_p".to_owned(),
        dedup_key: "DK_OLD".to_owned(),
        media_key: "SHARED_MK".to_owned(),
    }];

    let committer = make_committer(&gp, &db, None, None);
    let mut stats = SyncStats::default();
    let err = commit_batch(
        &committer,
        &CommitBatchInput {
            uid: "100",
            album_name: "Alb",
            batch_num: 1,
            seen_posts: &["post_win".to_owned()],
            results: &[winner],
            post_records: &[PostRecord::new("post_win")],
            threads: 1,
            force_upload: true,
            staged: None,
            favorite_min_score: None,
        },
        &mut stats,
        &mut [],
    )
    .unwrap_err();
    assert!(
        err.is_google_auth_expired(),
        "expected auth error, got {err}"
    );

    // The auth failure must not discard the winner record: it is persisted as pending
    // with the committed key so the next run attaches instead of re-uploading blindly.
    let pending = db
        .query_photo_detail("100", "win_p")
        .unwrap()
        .expect("winner record must be persisted despite the auth error");
    assert_eq!(pending.item.status, "pending");
    assert_eq!(pending.item.last_error.as_deref(), Some("attach-pending"));
    assert_eq!(pending.media_key.as_deref(), Some("SHARED_MK"));
    assert_eq!(pending.item.attempts, 0);
    assert_eq!(pending.item.status, PhotoStatus::Pending.as_str());
}

#[test]
fn ambiguous_staged_ticket_cannot_create_a_checkpoint_or_commit_a_photo() {
    use w2g_gphotos::rpc::client::StagedUpload;
    use w2g_gphotos::rpc::protocol::{CommitItem, ScottyTicket};
    use w2g_gphotos::uploader::StagedBatch;
    use w2g_sync::error::SyncError;

    let dir = TempDir::new().unwrap();
    let (_, db) = temp_settings_and_db(
        dir.path(),
        vec![("Album".to_owned(), vec!["100".to_owned()])],
    );
    let backend = Arc::new(MockMobileBackend::default());
    let gp = MockMobileBackend::client(Arc::clone(&backend));
    let committer = make_committer(&gp, &db, None, None);
    let mut photo = make_matched_result("post", "candidate", "candidate.jpg", vec![1], None, 80.0);
    let hash = vec![1; 20];
    photo.sha1 = Some(hash.clone());
    let ticket = CommitItem {
        ticket: ScottyTicket::default(),
        file_name: "candidate.jpg".to_owned(),
        sha1_hash: hash,
        upload_timestamp: None,
        caption: None,
    };
    for ambiguous in [
        StagedUpload {
            staged_commits: vec![ticket.clone(), ticket.clone()],
            ..Default::default()
        },
        StagedUpload {
            staged_commits: vec![ticket.clone()],
            uploaded_items: HashMap::from([(
                "candidate.jpg".to_owned(),
                "existing-key".to_owned(),
            )]),
            ..Default::default()
        },
        StagedUpload {
            staged_commits: vec![CommitItem {
                sha1_hash: vec![2; 20],
                ..ticket
            }],
            ..Default::default()
        },
    ] {
        let staged = StagedBatch {
            staged: ambiguous,
            started_at: Instant::now(),
        };
        let err = commit_batch(
            &committer,
            &CommitBatchInput {
                uid: "100",
                album_name: "Album",
                batch_num: 1,
                seen_posts: &["post".to_owned()],
                results: std::slice::from_ref(&photo),
                post_records: &[PostRecord::new("post")],
                threads: 1,
                force_upload: true,
                staged: Some(&staged),
                favorite_min_score: None,
            },
            &mut SyncStats::default(),
            &mut [],
        )
        .unwrap_err();
        assert!(
            matches!(err, SyncError::InvalidInput(ref message) if message.contains("candidate.jpg")),
            "{err}"
        );
        assert!(db.query_photo_detail("100", "candidate").unwrap().is_none());
        assert!(backend.committed_items.lock().unwrap().is_empty());
        assert!(backend.added_to_album.lock().unwrap().is_empty());
    }
}

#[test]
fn partial_attach_recovery_uses_only_the_fresh_staged_ticket() {
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::PhotoRecord;
    use w2g_gphotos::rpc::client::StagedUpload;
    use w2g_gphotos::rpc::protocol::{CommitItem, ScottyTicket};
    use w2g_gphotos::uploader::StagedBatch;

    let dir = TempDir::new().unwrap();
    let (_settings, db) =
        temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);

    // Only pid_a was library-committed by an earlier run whose attach failed.
    let mut rec_a = PhotoRecord::new("pid_a", "post_a", PhotoStatus::Pending);
    rec_a.filename = Some("u100-ppost_a-i01.jpg".to_owned());
    rec_a.media_key = Some("mk-a".to_owned());
    rec_a.dedup_key = Some("dk-a".to_owned());
    rec_a.last_error = Some("attach-pending".to_owned());
    db.photos
        .record_batch_sync(
            "100",
            1,
            &["post_a".to_owned()],
            &[rec_a],
            Some("Alb"),
            &[PostRecord::new("post_a")],
        )
        .unwrap();

    let backend = Arc::new(MockMobileBackend::default());
    backend.fail_hash_lookup.store(true, Ordering::SeqCst);
    backend
        .upload_results
        .lock()
        .unwrap()
        .push(Err(RpcError::Other(
            "a valid ticket must not be staged again".to_owned(),
        )));
    let gp = MockMobileBackend::client(Arc::clone(&backend));

    let mut ra = make_matched_result(
        "post_a",
        "pid_a",
        "u100-ppost_a-i01.jpg",
        make_patterned_jpeg(160, 160, 21),
        None,
        50.0,
    );
    ra.sha1 = Some(b"hash-a".to_vec());
    let mut rb = make_matched_result(
        "post_b",
        "pid_b",
        "u100-ppost_b-i01.jpg",
        make_patterned_jpeg(160, 160, 22),
        None,
        50.0,
    );
    rb.sha1 = Some(b"hash-b".to_vec());

    // Pre-staged tickets for both items would re-commit pid_a if they were used.
    let staged = StagedBatch {
        staged: StagedUpload {
            uploaded_items: HashMap::new(),
            staged_commits: vec![
                CommitItem {
                    ticket: ScottyTicket::default(),
                    file_name: "u100-ppost_a-i01.jpg".to_owned(),
                    sha1_hash: b"hash-a".to_vec(),
                    upload_timestamp: None,
                    caption: None,
                },
                CommitItem {
                    ticket: ScottyTicket::default(),
                    file_name: "u100-ppost_b-i01.jpg".to_owned(),
                    sha1_hash: b"hash-b".to_vec(),
                    upload_timestamp: None,
                    caption: None,
                },
            ],
            item_errors: HashMap::new(),
        },
        started_at: Instant::now(),
    };

    let committer = make_committer(&gp, &db, None, None);
    let mut stats = SyncStats::default();
    let (uploaded, _) = commit_batch(
        &committer,
        &CommitBatchInput {
            uid: "100",
            album_name: "Alb",
            batch_num: 2,
            seen_posts: &["post_a".to_owned(), "post_b".to_owned()],
            results: &[ra, rb],
            post_records: &[PostRecord::new("post_a"), PostRecord::new("post_b")],
            threads: 1,
            force_upload: true,
            staged: Some(&staged),
            favorite_min_score: None,
        },
        &mut stats,
        &mut [],
    )
    .unwrap();
    assert_eq!(uploaded, 2);

    assert_eq!(backend.upload_results.lock().unwrap().len(), 1);
    let mock_commits = backend.committed_items.lock().unwrap().clone();
    assert_eq!(mock_commits.len(), 1, "committed: {mock_commits:?}");
    assert_eq!(mock_commits[0].0, "u100-ppost_b-i01.jpg");

    let done_a = db.query_photo_detail("100", "pid_a").unwrap().unwrap();
    assert_eq!(done_a.item.status, "uploaded");
    assert_eq!(done_a.media_key.as_deref(), Some("mk-a"));
    assert!(done_a.item.last_error.is_none());
}
