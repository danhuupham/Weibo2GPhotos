#[test]
fn commit_batch_handles_identical_media_key_reupload_and_post_batch_trash() {
    let dir = TempDir::new().unwrap();
    let (_settings, db) =
        temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);

    let backend = Arc::new(MockMobileBackend::default());
    *backend.fixed_media_key.lock().unwrap() = Some("shared_mk".to_owned());
    let gp = MockMobileBackend::client(Arc::clone(&backend));

    let img = make_patterned_jpeg(240, 240, 9);
    let phash_u64 = compute_phash_from_bytes(&img).unwrap();
    let old_rec = make_uploaded_record(
        "old_p",
        "old_post",
        "shared_mk",
        "dk_old",
        Some(phash_u64),
        Some(500),
    );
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

    *backend.fixed_media_key.lock().unwrap() = None;
    let index = AlbumHashIndex::with_defaults("Alb");
    let res_phash = index.reserve("new_p", Some(phash_u64), Some("100"));
    let post_batch = PostBatchWorker::start(Arc::clone(&gp), Arc::clone(&db), None);

    let mut c_res = make_matched_result(
        "new_post",
        "new_p",
        "u100-pnew_post-i01.jpg",
        img,
        Some("Stage 2 native caption".to_owned()),
        90.0,
    );
    c_res.phash = Some(format!("{phash_u64:016x}"));
    c_res.displaced = vec![DisplacedPhoto {
        uid: "200".to_owned(),
        pid: "old_p".to_owned(),
        dedup_key: "dk_old".to_owned(),
        media_key: "shared_mk".to_owned(),
    }];

    let mut stats = SyncStats::default();
    let committer = make_committer(&gp, &db, Some(&index), Some(&post_batch));
    let mut reservations = [res_phash];
    let (uploaded, _) = commit_batch(
        &committer,
        &CommitBatchInput {
            uid: "100",
            album_name: "Alb",
            batch_num: 1,
            seen_posts: &["new_post".to_owned()],
            results: &[c_res],
            post_records: &[PostRecord::new("new_post")],
            threads: 2,
            force_upload: true,
            staged: None,
            favorite_min_score: Some(75.0),
        },
        &mut stats,
        &mut reservations,
    )
    .unwrap();
    assert_eq!(uploaded, 1);

    post_batch.close(Duration::from_secs(5));
    assert!(post_batch.auth_error().is_none());
    assert_eq!(backend.trashed_keys.lock().unwrap().as_slice(), &["dk_old"]);
    assert_eq!(
        backend.committed_items.lock().unwrap().as_slice(),
        &[(
            "u100-pnew_post-i01.jpg".to_owned(),
            Some("Stage 2 native caption".to_owned()),
        )]
    );
    assert_eq!(
        *backend.captioned_items.lock().unwrap(),
        Vec::<(String, String)>::new()
    );
    assert_eq!(backend.favorited_keys.lock().unwrap().len(), 1);
    let cap_status = db
        .query_photo_detail("100", "new_p")
        .unwrap()
        .unwrap()
        .item
        .caption_status;
    assert_eq!(cap_status, "applied");
}

#[test]
fn replacement_retires_only_photos_distinct_from_both_confirmed_keys() {
    use w2g_gphotos::dedup::{calculate_sha1_hash, sha1_bytes_to_dedup_key};
    use w2g_media::exif_mutate::mutate_image_for_fresh_upload;

    let dir = TempDir::new().unwrap();
    let (_, db) = temp_settings_and_db(
        dir.path(),
        vec![("Alb".into(), vec!["100".into(), "200".into()])],
    );
    db.albums.set_album_id("Alb", "destination").unwrap();
    let img = make_patterned_jpeg(160, 200, 4);
    let new_key = sha1_bytes_to_dedup_key(
        &calculate_sha1_hash(&mutate_image_for_fresh_upload(&img).unwrap()).0,
    );
    let mut winner = make_matched_result("post", "winner", "winner.jpg", img, None, 95.0);
    for (pid, media, key) in [
        ("media-alias", "shared-media", "old-key"),
        ("dedup-alias", "other-media", new_key.as_str()),
        ("distinct", "obsolete-media", "obsolete-key"),
    ] {
        let old = make_uploaded_record(pid, pid, media, key, None, None);
        db.photos
            .record_batch_sync(
                "200",
                1,
                &[pid],
                &[old],
                Some("Alb"),
                &[PostRecord::new(pid)],
            )
            .unwrap();
        winner.displaced.push(DisplacedPhoto {
            uid: "200".into(),
            pid: pid.into(),
            media_key: media.into(),
            dedup_key: key.into(),
        });
    }
    let backend = Arc::new(MockMobileBackend::default());
    *backend.fixed_media_key.lock().unwrap() = Some("shared-media".into());
    let gp = MockMobileBackend::client(Arc::clone(&backend));
    let committer = make_committer(&gp, &db, None, None);
    commit_batch(
        &committer,
        &CommitBatchInput {
            uid: "100",
            album_name: "Alb",
            batch_num: 1,
            seen_posts: &["post".into()],
            results: &[winner],
            post_records: &[PostRecord::new("post")],
            threads: 1,
            force_upload: true,
            staged: None,
            favorite_min_score: None,
        },
        &mut SyncStats::default(),
        &mut [],
    )
    .unwrap();

    assert_eq!(backend.committed_items.lock().unwrap().len(), 2);
    let saved = db.query_photo_detail("100", "winner").unwrap().unwrap();
    assert_eq!(saved.item.status, "uploaded");
    assert_eq!(saved.media_key.as_deref(), Some("shared-media"));
    assert_eq!(saved.dedup_key.as_deref(), Some(new_key.as_str()));
    for (pid, expected) in [
        ("media-alias", "uploaded"),
        ("dedup-alias", "uploaded"),
        ("distinct", "duplicate"),
    ] {
        assert_eq!(
            db.query_photo_detail("200", pid)
                .unwrap()
                .unwrap()
                .item
                .status,
            expected,
            "{pid}"
        );
    }
    assert_eq!(
        backend.trashed_keys.lock().unwrap().as_slice(),
        ["obsolete-key"]
    );
    assert_eq!(
        db.photos.pending_displaced_trash_targets().unwrap(),
        Vec::new()
    );
}

#[test]
fn replace_identical_items_rollback_keeps_winner_pending_on_reupload_failure() {
    let dir = TempDir::new().unwrap();
    let (_settings, db) = temp_settings_and_db(
        dir.path(),
        vec![("Alb".to_owned(), vec!["100".to_owned(), "200".to_owned()])],
    );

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

    let inner_backend = Arc::new(MockMobileBackend::default());
    *inner_backend.fixed_media_key.lock().unwrap() = Some("SHARED_MK".to_owned());
    inner_backend
        .fail_commit_from_call
        .store(2, Ordering::SeqCst);
    let gp = MockMobileBackend::client(Arc::clone(&inner_backend));

    let img = make_patterned_jpeg(160, 200, 1);
    let mut c_win = make_matched_result(
        "post_win",
        "win_p",
        "u100-ppost_win-i01.jpg",
        img,
        None,
        40.0,
    );
    c_win.displaced = vec![DisplacedPhoto {
        uid: "200".to_owned(),
        pid: "old_p".to_owned(),
        dedup_key: "DK_OLD".to_owned(),
        media_key: "SHARED_MK".to_owned(),
    }];

    let mut stats = SyncStats::default();
    let committer = make_committer(&gp, &db, None, None);
    let (uploaded, _) = commit_batch(
        &committer,
        &CommitBatchInput {
            uid: "100",
            album_name: "Alb",
            batch_num: 1,
            seen_posts: &["post_win".to_owned()],
            results: &[c_win],
            post_records: &[PostRecord::new("post_win")],
            threads: 2,
            force_upload: false,
            staged: None,
            favorite_min_score: None,
        },
        &mut stats,
        &mut [],
    )
    .unwrap();

    assert_eq!(uploaded, 0);
    assert_eq!(stats.failed, 1);

    let win_status = db
        .query_photo_detail("100", "win_p")
        .unwrap()
        .unwrap()
        .item
        .status;
    assert_eq!(win_status, "pending");

    let old_status = db
        .query_photo_detail("200", "old_p")
        .unwrap()
        .unwrap()
        .item
        .status;
    assert_eq!(old_status, "uploaded");
    assert_eq!(
        *inner_backend.trashed_keys.lock().unwrap(),
        Vec::<String>::new()
    );
}

#[test]
fn replace_identical_items_attach_failure_does_not_overcount_uploaded() {
    let dir = TempDir::new().unwrap();
    let (_settings, db) = temp_settings_and_db(
        dir.path(),
        vec![("Alb".to_owned(), vec!["100".to_owned(), "200".to_owned()])],
    );
    db.albums.set_album_id("Alb", "alb_existing").unwrap();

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
    // The winner's attach succeeds; the identical re-upload attach expires.
    backend
        .auth_expire_on_attach_from_call
        .store(2, Ordering::SeqCst);
    let gp = MockMobileBackend::client(Arc::clone(&backend));

    let img = make_patterned_jpeg(160, 200, 1);
    let mut c_win = make_matched_result(
        "post_win",
        "win_p",
        "u100-ppost_win-i01.jpg",
        img,
        None,
        40.0,
    );
    c_win.displaced = vec![DisplacedPhoto {
        uid: "200".to_owned(),
        pid: "old_p".to_owned(),
        dedup_key: "DK_OLD".to_owned(),
        media_key: "SHARED_MK".to_owned(),
    }];

    let mut stats = SyncStats::default();
    let committer = make_committer(&gp, &db, None, None);
    let result = commit_batch(
        &committer,
        &CommitBatchInput {
            uid: "100",
            album_name: "Alb",
            batch_num: 1,
            seen_posts: &["post_win".to_owned()],
            results: &[c_win],
            post_records: &[PostRecord::new("post_win")],
            threads: 1,
            force_upload: false,
            staged: None,
            favorite_min_score: None,
        },
        &mut stats,
        &mut [],
    );

    assert!(result.is_err(), "attach auth expiry must be surfaced");
    assert_eq!(
        stats.uploaded, 0,
        "attach-pending rollback must decrement the uploaded counter"
    );
    let win_status = db
        .query_photo_detail("100", "win_p")
        .unwrap()
        .unwrap()
        .item
        .status;
    assert_eq!(win_status, "pending");
}

#[test]
fn lost_reply_on_mutated_replacement_reconciles_without_third_commit() {
    use w2g_gphotos::dedup::{calculate_sha1_hash, sha1_bytes_to_dedup_key};
    use w2g_media::exif_mutate::mutate_image_for_fresh_upload;

    let dir = TempDir::new().unwrap();
    let (_settings, db) = temp_settings_and_db(
        dir.path(),
        vec![("Alb".to_owned(), vec!["100".to_owned(), "200".to_owned()])],
    );
    db.albums.set_album_id("Alb", "alb_existing").unwrap();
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
    // Winner commit returns the shared key; the mutated replacement commit
    // lands remotely under a fresh key but its reply is lost (auth error).
    backend.unfixed_from_commit_call.store(2, Ordering::SeqCst);
    backend
        .lose_commit_reply_from_call
        .store(2, Ordering::SeqCst);
    let gp = MockMobileBackend::client(Arc::clone(&backend));

    let img = make_patterned_jpeg(160, 200, 1);
    let mutated_dk = sha1_bytes_to_dedup_key(
        &calculate_sha1_hash(&mutate_image_for_fresh_upload(&img).unwrap()).0,
    );
    let mut c_win = make_matched_result(
        "post_win",
        "win_p",
        "u100-ppost_win-i01.jpg",
        img,
        None,
        40.0,
    );
    c_win.displaced = vec![DisplacedPhoto {
        uid: "200".to_owned(),
        pid: "old_p".to_owned(),
        dedup_key: "DK_OLD".to_owned(),
        media_key: "SHARED_MK".to_owned(),
    }];

    let committer = make_committer(&gp, &db, None, None);
    let input = CommitBatchInput {
        uid: "100",
        album_name: "Alb",
        batch_num: 1,
        seen_posts: &["post_win".to_owned()],
        results: &[c_win],
        post_records: &[PostRecord::new("post_win")],
        threads: 1,
        force_upload: false,
        staged: None,
        favorite_min_score: None,
    };

    // Run 1: lost reply on the mutated replacement commit.
    let mut stats = SyncStats::default();
    let result = commit_batch(&committer, &input, &mut stats, &mut []);
    assert!(
        matches!(&result, Err(err) if err.is_google_auth_expired()),
        "lost reply must surface as auth expiry, got {result:?}"
    );
    assert_eq!(stats.uploaded, 0);
    assert_eq!(backend.committed_items.lock().unwrap().len(), 2);
    let win = db.query_photo_detail("100", "win_p").unwrap().unwrap();
    assert_eq!(win.item.status, "pending");
    assert_eq!(win.media_key, None);
    assert_eq!(win.dedup_key.as_deref(), Some(mutated_dk.as_str()));
    assert_eq!(
        db.photos.pending_upload("100", "win_p").unwrap(),
        Some(w2g_db::PendingUpload::Reconcile {
            dedup_key: mutated_dk.clone()
        })
    );
    assert_eq!(
        db.query_photo_detail("200", "old_p")
            .unwrap()
            .unwrap()
            .item
            .status,
        "uploaded"
    );

    // Run 2: the reply is no longer lost; the stored mutated hash reconciles
    // to the already-committed fresh key instead of committing a third time.
    backend
        .lose_commit_reply_from_call
        .store(0, Ordering::SeqCst);
    let (uploaded, _) =
        commit_batch(&committer, &input, &mut SyncStats::default(), &mut []).unwrap();
    assert_eq!(uploaded, 1);
    assert_eq!(
        backend.committed_items.lock().unwrap().len(),
        2,
        "retry must reconcile the mutated hash, not commit a third time"
    );
    let win = db.query_photo_detail("100", "win_p").unwrap().unwrap();
    assert_eq!(win.item.status, "uploaded");
    assert!(win.media_key.is_some_and(|k| k != "SHARED_MK"));
    assert_eq!(win.dedup_key.as_deref(), Some(mutated_dk.as_str()));
    assert_eq!(
        db.query_photo_detail("200", "old_p")
            .unwrap()
            .unwrap()
            .item
            .status,
        "duplicate"
    );
    assert_eq!(backend.trashed_keys.lock().unwrap().as_slice(), &["DK_OLD"]);
}
