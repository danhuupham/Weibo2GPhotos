#[test]
fn already_trashed_dedup_key_settles_attach_pending_as_trashed_without_rpc() {
    for changed_bytes in [false, true] {
        settle_trashed_pending(changed_bytes);
    }
}

fn settle_trashed_pending(changed_bytes: bool) {
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::PhotoRecord;
    use w2g_gphotos::dedup::{calculate_sha1_hash, sha1_bytes_to_dedup_key};

    let dir = TempDir::new().unwrap();
    let (_settings, db) = temp_settings_and_db(
        dir.path(),
        vec![
            ("Roh Yu-na".to_owned(), vec!["100".to_owned()]),
            ("Yu Ha-ram".to_owned(), vec!["200".to_owned()]),
        ],
    );

    let img = make_patterned_jpeg(160, 160, 41);
    let (sha1, _) = calculate_sha1_hash(&img);
    let dedup_key = sha1_bytes_to_dedup_key(&sha1);

    let mut trashed_rec = PhotoRecord::new("pid_roh", "post_roh", PhotoStatus::Trashed);
    trashed_rec.media_key = Some("mk-dead".to_owned());
    trashed_rec.dedup_key = Some(dedup_key.clone());
    trashed_rec.last_error = Some("search:group".to_owned());
    db.photos
        .record_batch_sync(
            "100",
            1,
            &["post_roh".to_owned()],
            &[trashed_rec],
            Some("Roh Yu-na"),
            &[PostRecord::new("post_roh")],
        )
        .unwrap();

    let mut pending_rec = PhotoRecord::new("pid_yu", "post_yu", PhotoStatus::Pending);
    pending_rec.filename = Some("u200-ppost_yu-i01.jpg".to_owned());
    pending_rec.media_key = Some("mk-dead".to_owned());
    pending_rec.dedup_key = Some(dedup_key.clone());
    pending_rec.last_error = Some("attach-pending".to_owned());
    db.photos
        .record_batch_sync(
            "200",
            1,
            &["post_yu".to_owned()],
            &[pending_rec],
            Some("Yu Ha-ram"),
            &[PostRecord::new("post_yu")],
        )
        .unwrap();
    db.albums.set_album_id("Yu Ha-ram", "alb-yu").unwrap();

    let backend = Arc::new(MockMobileBackend::default());
    backend.fail_album_attach_404.store(true, Ordering::SeqCst);
    let gp = MockMobileBackend::client(Arc::clone(&backend));

    let current = if changed_bytes {
        make_patterned_jpeg(160, 160, 42)
    } else {
        img
    };
    let sha1 = calculate_sha1_hash(&current).0;
    let mut cand = make_matched_result(
        "post_yu",
        "pid_yu",
        "u200-ppost_yu-i01.jpg",
        current,
        None,
        57.0,
    );
    cand.sha1 = Some(sha1);

    let committer = make_committer(&gp, &db, None, None);
    let mut stats = SyncStats::default();
    let (uploaded, _) = commit_batch(
        &committer,
        &CommitBatchInput {
            uid: "200",
            album_name: "Yu Ha-ram",
            batch_num: 1,
            seen_posts: &["post_yu".to_owned()],
            results: &[cand],
            post_records: &[PostRecord::new("post_yu")],
            threads: 1,
            force_upload: false,
            staged: None,
            favorite_min_score: None,
        },
        &mut stats,
        &mut [],
    )
    .unwrap();

    assert_eq!(uploaded, 0);
    assert_eq!(stats.failed, 0);
    assert!(backend.added_to_album.lock().unwrap().is_empty());
    assert!(backend.committed_items.lock().unwrap().is_empty());

    let detail = db.query_photo_detail("200", "pid_yu").unwrap().unwrap();
    assert_eq!(detail.item.status, "trashed");
    assert_eq!(detail.item.last_error.as_deref(), Some("search:group"));
    assert_eq!(detail.dedup_key.as_deref(), Some(dedup_key.as_str()));
    assert_eq!(detail.post_status.as_deref(), Some("done"));
}

#[test]
fn single_attach_pending_404_recovers_via_force_reupload() {
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::PhotoRecord;
    use w2g_gphotos::dedup::{calculate_sha1_hash, sha1_bytes_to_dedup_key};

    let dir = TempDir::new().unwrap();
    let (_settings, db) =
        temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);

    let img = make_patterned_jpeg(160, 160, 42);
    let (sha1, _) = calculate_sha1_hash(&img);
    let dedup_key = sha1_bytes_to_dedup_key(&sha1);

    let mut rec = PhotoRecord::new("pid_1", "post_1", PhotoStatus::Pending);
    rec.filename = Some("u100-ppost_1-i01.jpg".to_owned());
    rec.media_key = Some("mk-dead".to_owned());
    rec.dedup_key = Some(dedup_key);
    rec.last_error = Some("attach-pending".to_owned());
    db.photos
        .record_batch_sync(
            "100",
            1,
            &["post_1".to_owned()],
            &[rec],
            Some("Alb"),
            &[PostRecord::new("post_1")],
        )
        .unwrap();
    db.albums.set_album_id("Alb", "alb-1").unwrap();

    let backend = Arc::new(MockMobileBackend::default());
    backend
        .fail_attach_404_keys
        .lock()
        .unwrap()
        .insert("mk-dead".to_owned());
    let gp = MockMobileBackend::client(Arc::clone(&backend));

    let mut cand = make_matched_result("post_1", "pid_1", "u100-ppost_1-i01.jpg", img, None, 60.0);
    cand.sha1 = Some(sha1);

    let committer = make_committer(&gp, &db, None, None);
    let mut stats = SyncStats::default();
    let (uploaded, _) = commit_batch(
        &committer,
        &CommitBatchInput {
            uid: "100",
            album_name: "Alb",
            batch_num: 1,
            seen_posts: &["post_1".to_owned()],
            results: &[cand],
            post_records: &[PostRecord::new("post_1")],
            threads: 1,
            force_upload: false,
            staged: None,
            favorite_min_score: None,
        },
        &mut stats,
        &mut [],
    )
    .unwrap();

    assert_eq!(uploaded, 1);
    assert_eq!(stats.failed, 0);
    let detail = db.query_photo_detail("100", "pid_1").unwrap().unwrap();
    assert_eq!(detail.item.status, "uploaded");
    assert_eq!(detail.item.last_error, None);
    assert_ne!(detail.media_key.as_deref(), Some("mk-dead"));
    assert_eq!(detail.item.attempts, 0);
    assert_eq!(detail.post_status.as_deref(), Some("done"));
}

#[test]
fn multi_attach_pending_404_isolates_dead_key_without_reuploading_survivors() {
    for with_fresh in [false, true] {
        isolate_dead_key(with_fresh);
    }
}

fn isolate_dead_key(with_fresh: bool) {
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::PhotoRecord;
    use w2g_gphotos::dedup::{calculate_sha1_hash, sha1_bytes_to_dedup_key};

    let dir = TempDir::new().unwrap();
    let (_settings, db) =
        temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);
    db.albums.set_album_id("Alb", "alb-1").unwrap();

    let mut records = Vec::new();
    let mut posts = Vec::new();
    let mut cands = Vec::new();
    for (i, (pid, mk)) in [
        ("pid_1", "mk-live-1"),
        ("pid_2", "mk-dead"),
        ("pid_3", "mk-live-3"),
    ]
    .iter()
    .enumerate()
    {
        let post_id = format!("post_{}", i + 1);
        let filename = format!("u100-p{post_id}-i01.jpg");
        let img = make_patterned_jpeg(160, 160, (61 + i) as u8);
        let (sha1, _) = calculate_sha1_hash(&img);
        let mut rec = PhotoRecord::new(*pid, &post_id, PhotoStatus::Pending);
        rec.filename = Some(filename.clone());
        rec.media_key = Some((*mk).to_owned());
        rec.dedup_key = Some(sha1_bytes_to_dedup_key(&sha1));
        rec.last_error = Some("attach-pending".to_owned());
        records.push(rec);
        posts.push(PostRecord::new(&post_id));
        let mut cand = make_matched_result(&post_id, pid, &filename, img, None, 60.0);
        cand.sha1 = Some(sha1);
        cands.push(cand);
    }
    let backend = Arc::new(MockMobileBackend::default());
    if with_fresh {
        for id in ["fresh", "rejected"] {
            posts.push(PostRecord::new(id));
            cands.push(make_matched_result(
                id,
                id,
                id,
                make_patterned_jpeg(160, 160, id.len() as u8),
                None,
                60.0,
            ));
        }
        backend
            .reject_filenames
            .lock()
            .unwrap()
            .insert("rejected".to_owned());
    }
    let post_ids: Vec<String> = posts.iter().map(|p| p.post_id.clone()).collect();
    db.photos
        .record_batch_sync("100", 1, &post_ids, &records, Some("Alb"), &posts)
        .unwrap();
    backend
        .fail_attach_404_keys
        .lock()
        .unwrap()
        .insert("mk-dead".to_owned());
    let gp = MockMobileBackend::client(Arc::clone(&backend));

    let committer = make_committer(&gp, &db, None, None);
    let mut stats = SyncStats::default();
    let (uploaded, _) = commit_batch(
        &committer,
        &CommitBatchInput {
            uid: "100",
            album_name: "Alb",
            batch_num: 1,
            seen_posts: &post_ids,
            results: &cands,
            post_records: &posts,
            threads: 1,
            force_upload: false,
            staged: None,
            favorite_min_score: None,
        },
        &mut stats,
        &mut [],
    )
    .unwrap();

    assert_eq!(uploaded, 3 + usize::from(with_fresh));
    assert_eq!(stats.failed, u64::from(with_fresh));
    let committed_rows = backend.committed_items.lock().unwrap().clone();
    let filenames: Vec<_> = committed_rows
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    if with_fresh {
        assert_eq!(filenames, ["fresh", "u100-ppost_2-i01.jpg"]);
        assert!(matches!(
            db.photos.pending_upload("100", "rejected").unwrap(),
            Some(w2g_db::PendingUpload::Reconcile { .. })
        ));
    } else {
        assert_eq!(filenames, ["u100-ppost_2-i01.jpg"]);
    }
    let added = backend.added_to_album.lock().unwrap().clone();
    assert_eq!(added.len(), uploaded, "added: {added:?}");
    assert!(added.iter().all(|(_, keys)| keys.len() == 1));
    assert!(
        added
            .iter()
            .flat_map(|(_, keys)| keys)
            .all(|k| k != "mk-dead")
    );

    let detail1 = db.query_photo_detail("100", "pid_1").unwrap().unwrap();
    assert_eq!(detail1.item.status, "uploaded");
    assert_eq!(detail1.media_key.as_deref(), Some("mk-live-1"));
    let detail2 = db.query_photo_detail("100", "pid_2").unwrap().unwrap();
    assert_eq!(detail2.item.status, "uploaded");
    assert_eq!(detail2.item.last_error, None);
    assert_ne!(detail2.media_key.as_deref(), Some("mk-dead"));
    let detail3 = db.query_photo_detail("100", "pid_3").unwrap().unwrap();
    assert_eq!(detail3.item.status, "uploaded");
    assert_eq!(detail3.media_key.as_deref(), Some("mk-live-3"));
}

#[test]
fn single_attach_pending_404_clears_tag_when_reupload_still_404s() {
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::PhotoRecord;
    use w2g_gphotos::dedup::{calculate_sha1_hash, sha1_bytes_to_dedup_key};

    let dir = TempDir::new().unwrap();
    let (_settings, db) =
        temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);

    let img = make_patterned_jpeg(160, 160, 43);
    let (sha1, _) = calculate_sha1_hash(&img);
    let dedup_key = sha1_bytes_to_dedup_key(&sha1);

    let mut rec = PhotoRecord::new("pid_1", "post_1", PhotoStatus::Pending);
    rec.filename = Some("u100-ppost_1-i01.jpg".to_owned());
    rec.media_key = Some("mk-dead".to_owned());
    rec.dedup_key = Some(dedup_key);
    rec.last_error = Some("attach-pending".to_owned());
    db.photos
        .record_batch_sync(
            "100",
            1,
            &["post_1".to_owned()],
            &[rec],
            Some("Alb"),
            &[PostRecord::new("post_1")],
        )
        .unwrap();
    db.albums.set_album_id("Alb", "alb-1").unwrap();

    let backend = Arc::new(MockMobileBackend::default());
    backend.fail_album_attach_404.store(true, Ordering::SeqCst);
    let gp = MockMobileBackend::client(Arc::clone(&backend));

    let mut cand = make_matched_result("post_1", "pid_1", "u100-ppost_1-i01.jpg", img, None, 60.0);
    cand.sha1 = Some(sha1);

    let committer = make_committer(&gp, &db, None, None);
    let mut stats = SyncStats::default();
    let (uploaded, _) = commit_batch(
        &committer,
        &CommitBatchInput {
            uid: "100",
            album_name: "Alb",
            batch_num: 1,
            seen_posts: &["post_1".to_owned()],
            results: &[cand],
            post_records: &[PostRecord::new("post_1")],
            threads: 1,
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
    let detail = db.query_photo_detail("100", "pid_1").unwrap().unwrap();
    assert_eq!(detail.item.status, "pending");
    assert_eq!(detail.item.attempts, 1);
    assert_ne!(detail.item.last_error.as_deref(), Some("attach-pending"));
    assert_eq!(detail.media_key, None);
    assert_eq!(detail.dedup_key, None);
    assert!(
        detail
            .item
            .last_error
            .as_deref()
            .unwrap_or("")
            .contains("HTTP 404"),
        "expected HTTP 404 failure note, got: {:?}",
        detail.item.last_error
    );
}

#[test]
fn screen_candidate_short_circuits_already_trashed_dedup_key() {
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::PhotoRecord;
    use w2g_gphotos::dedup::{calculate_sha1_hash, sha1_bytes_to_dedup_key};
    use w2g_media::exif_mutate::pin_jpeg_exif_time;
    use w2g_sync::models::{Candidate, ScreenOutcome};
    use w2g_sync::screen::candidate::{ScreeningContext, process_candidate};

    let dir = TempDir::new().unwrap();
    let (_settings, db) = temp_settings_and_db(
        dir.path(),
        vec![
            ("Roh Yu-na".to_owned(), vec!["100".to_owned()]),
            ("Yu Ha-ram".to_owned(), vec!["200".to_owned()]),
        ],
    );

    let img = make_patterned_jpeg(320, 320, 44);
    let pinned = pin_jpeg_exif_time(&img);
    let (sha1, _) = calculate_sha1_hash(&pinned);
    let dedup_key = sha1_bytes_to_dedup_key(&sha1);

    let mut trashed_rec = PhotoRecord::new("pid_roh", "post_roh", PhotoStatus::Trashed);
    trashed_rec.dedup_key = Some(dedup_key);
    trashed_rec.last_error = Some("search:group".to_owned());
    db.photos
        .record_batch_sync(
            "100",
            1,
            &["post_roh".to_owned()],
            &[trashed_rec],
            Some("Roh Yu-na"),
            &[PostRecord::new("post_roh")],
        )
        .unwrap();

    let media = MockMedia::default();
    let large_url = "https://wx1.sinaimg.cn/large/pid_yu.jpg";
    let preview_url = "https://wx1.sinaimg.cn/mw1024/pid_yu.jpg";
    media
        .originals
        .lock()
        .unwrap()
        .insert(large_url.to_owned(), Ok(Some(img.clone())));
    media
        .previews
        .lock()
        .unwrap()
        .insert(preview_url.to_owned(), img);

    let face = MockFaceAnalyzer::default();
    let (ratio, gif) = crate::support::default_screen_filters();
    let album_uids = vec!["200".to_owned()];
    let ctx = ScreeningContext {
        uid: "200",
        uid_rank: 0,
        album_num: db.albums.album_num_for_name("Yu Ha-ram").unwrap(),
        album_name: "Yu Ha-ram",
        scoped_run: false,
        album_uids: &album_uids,
        db: &db,
        media: &media,
        face_filter: Some(&face),
        face_policy: w2g_media::face_filter::FacePolicy::default(),
        metadata_mode: w2g_core::config_profiles::MetadataMode::default(),
        aspect_ratio_filter: &ratio,
        gif_filter: &gif,
        hash_index: None,
        stop_event: None,
        cpu_limiter: None,
        defer_collision_arbitration: false,
    };

    let mut cand = Candidate::new("post_yu", "pid_yu", large_url).with_preview_url(preview_url);
    cand.uid = "200".to_owned();
    let out = process_candidate(cand, &ctx);

    assert_eq!(out.result.status, ScreenOutcome::Trashed);
    assert_eq!(out.result.error.as_deref(), Some("search:group"));
    assert!(out.result.data.is_none());
    assert_eq!(out.result.sha1.as_deref(), Some(sha1.as_slice()));
    assert!(out.reservation.is_none());
}
