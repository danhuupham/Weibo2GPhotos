#[test]
fn post_batch_drains_startup_backlog_and_records_auth_expiration_on_trash() {
    let dir = TempDir::new().unwrap();
    let (_settings, db) =
        temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);

    db.albums
        .upsert_album_preserving_metadata(None, "Alb", None, vec!["100".to_owned()])
        .unwrap();
    db.albums.set_album_id("Alb", "alb_destination").unwrap();

    let mut fallback_post = PostRecord::new("fb_post");
    fallback_post.content = Some("Fallback caption body".to_owned());
    let mut fb_photo = PhotoRecord::new("fb_p", "fb_post", PhotoStatus::Uploaded);
    fb_photo.dedup_key = Some("DK_FB".to_owned());
    fb_photo.media_key = Some("MK_FB".to_owned());
    fb_photo.filename = Some("u100-pfb_post-i01.jpg".to_owned());
    db.photos
        .record_batch_sync(
            "100",
            2,
            &["fb_post".to_owned()],
            &[fb_photo],
            Some("Alb"),
            &[fallback_post],
        )
        .unwrap();

    let backlog = StartupMetadataBacklog {
        displaced_trash: Vec::new(),
        captions: vec![CaptionEntry {
            uid: "100".to_owned(),
            pid: "fb_p".to_owned(),
            dedup_key: "DK_FB".to_owned(),
            content: Some("Startup caption".to_owned()),
            posted_at: None,
            source: None,
            source_url: None,
        }],
        favorites: Vec::new(),
    };
    let bg_backend = Arc::new(MockMobileBackend::default());
    let bg_gp = MockMobileBackend::client(Arc::clone(&bg_backend));
    let bg_guard = bg_gp.begin_album_bindings().unwrap();
    let bg_worker = PostBatchWorker::start_with_options(
        Arc::clone(&bg_gp),
        Arc::clone(&db),
        None,
        None,
        2,
        Some(backlog),
    );
    bg_worker.submit_metadata(
        "100".to_owned(),
        "Alb".to_owned(),
        2,
        vec![MetadataEntry {
            pid: "fb_p".to_owned(),
            post_id: "fb_post".to_owned(),
            dedup_key: "DK_FB".to_owned(),
            photo_score: 50.0,
            caption_applied: false,
        }],
        None,
    );
    bg_worker.close(Duration::from_secs(5));
    drop(bg_guard);
    assert!(bg_worker.auth_error().is_none());
    assert_eq!(
        bg_backend.checked_album_ids.lock().unwrap().as_slice(),
        ["alb_destination"]
    );
    assert_eq!(bg_backend.captioned_items.lock().unwrap().len(), 2);

    let exp_backend = Arc::new(MockMobileBackend::default());
    exp_backend
        .auth_expire_on_trash
        .store(true, Ordering::SeqCst);
    let exp_gp = MockMobileBackend::client(exp_backend);
    let exp_worker = PostBatchWorker::start(exp_gp, Arc::clone(&db), None);
    exp_worker.submit_trash(
        vec![TrashTarget {
            uid: "1".to_owned(),
            pid: "p".to_owned(),
            dedup_key: "dk_auth".to_owned(),
        }],
        "test".to_owned(),
        "test".to_owned(),
    );
    exp_worker.close(Duration::from_secs(5));
    assert!(exp_worker.auth_error().is_some());
}

#[test]
fn startup_backlog_skips_an_unverified_destination() {
    let dir = TempDir::new().unwrap();
    let (_settings, db) =
        temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);
    db.albums
        .upsert_album_preserving_metadata(None, "Alb", None, vec!["100".to_owned()])
        .unwrap();
    db.albums
        .set_album_id("Alb", "blocked_destination")
        .unwrap();

    let mut post = PostRecord::new("blocked_post");
    post.content = Some("Blocked caption body".to_owned());
    let mut photo = PhotoRecord::new("blocked_p", "blocked_post", PhotoStatus::Uploaded);
    photo.dedup_key = Some("DK_BLOCKED".to_owned());
    photo.media_key = Some("MK_BLOCKED".to_owned());
    photo.filename = Some("u100-pblocked_post-i01.jpg".to_owned());
    db.photos
        .record_batch_sync(
            "100",
            1,
            &["blocked_post".to_owned()],
            &[photo],
            Some("Alb"),
            &[post],
        )
        .unwrap();

    let backlog = StartupMetadataBacklog {
        captions: vec![CaptionEntry {
            uid: "100".to_owned(),
            pid: "blocked_p".to_owned(),
            dedup_key: "DK_BLOCKED".to_owned(),
            content: Some("Blocked caption".to_owned()),
            posted_at: None,
            source: None,
            source_url: None,
        }],
        ..Default::default()
    };
    let backend = Arc::new(MockMobileBackend::default());
    backend
        .inaccessible_album_ids
        .lock()
        .unwrap()
        .insert("blocked_destination".to_owned());
    let gp = MockMobileBackend::client(Arc::clone(&backend));
    let guard = gp.begin_album_bindings().unwrap();
    let worker = PostBatchWorker::start_with_options(
        Arc::clone(&gp),
        Arc::clone(&db),
        None,
        None,
        2,
        Some(backlog),
    );
    worker.close(Duration::from_secs(5));
    drop(guard);

    assert!(
        backend.captioned_items.lock().unwrap().is_empty(),
        "an unverified destination must never receive metadata mutations"
    );
    assert_eq!(
        backend.checked_album_ids.lock().unwrap().as_slice(),
        ["blocked_destination"]
    );
    assert_eq!(db.metadata.count_photos_needing_caption().unwrap(), 1);
}

#[test]
fn startup_backlog_auth_expiry_aborts_without_captioning() {
    let dir = TempDir::new().unwrap();
    let (_settings, db) =
        temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);
    db.albums
        .upsert_album_preserving_metadata(None, "Alb", None, vec!["100".to_owned()])
        .unwrap();
    db.albums
        .set_album_id("Alb", "expired_destination")
        .unwrap();

    let mut post = PostRecord::new("expired_post");
    post.content = Some("Expired caption body".to_owned());
    let mut photo = PhotoRecord::new("expired_p", "expired_post", PhotoStatus::Uploaded);
    photo.dedup_key = Some("DK_EXPIRED".to_owned());
    photo.media_key = Some("MK_EXPIRED".to_owned());
    photo.filename = Some("u100-pexpired_post-i01.jpg".to_owned());
    db.photos
        .record_batch_sync(
            "100",
            1,
            &["expired_post".to_owned()],
            &[photo],
            Some("Alb"),
            &[post],
        )
        .unwrap();

    let backlog = StartupMetadataBacklog {
        captions: vec![CaptionEntry {
            uid: "100".to_owned(),
            pid: "expired_p".to_owned(),
            dedup_key: "DK_EXPIRED".to_owned(),
            content: Some("Expired caption".to_owned()),
            posted_at: None,
            source: None,
            source_url: None,
        }],
        ..Default::default()
    };
    let backend = Arc::new(MockMobileBackend::default());
    *backend.collection_error.lock().unwrap() = Some(RpcError::GoogleAuthExpired {
        message: "expired during startup verification".to_owned(),
        status_code: Some(401),
    });
    let gp = MockMobileBackend::client(Arc::clone(&backend));
    let guard = gp.begin_album_bindings().unwrap();
    let worker = PostBatchWorker::start_with_options(
        Arc::clone(&gp),
        Arc::clone(&db),
        None,
        None,
        2,
        Some(backlog),
    );
    worker.close(Duration::from_secs(5));
    drop(guard);

    assert!(worker.auth_error().is_some());
    assert!(backend.captioned_items.lock().unwrap().is_empty());
    assert_eq!(db.metadata.count_photos_needing_caption().unwrap(), 1);
}

#[test]
fn startup_backlog_gates_trash_and_favorites_by_destination() {
    let dir = TempDir::new().unwrap();
    let (settings, db) = temp_settings_and_db(
        dir.path(),
        vec![
            ("Blocked".to_owned(), vec!["100".to_owned()]),
            ("Healthy".to_owned(), vec!["200".to_owned()]),
            ("Idle".to_owned(), vec!["300".to_owned()]),
        ],
    );
    let backlog = seed_gated_backlog(&settings, &db);
    let backend = Arc::new(MockMobileBackend::default());
    backend
        .inaccessible_album_ids
        .lock()
        .unwrap()
        .insert("blocked_destination".to_owned());
    let gp = MockMobileBackend::client(Arc::clone(&backend));
    let guard = gp.begin_album_bindings().unwrap();
    let worker = PostBatchWorker::start_with_options(
        Arc::clone(&gp),
        Arc::clone(&db),
        None,
        None,
        2,
        Some(backlog),
    );
    worker.close(Duration::from_secs(5));
    drop(guard);

    assert_eq!(
        backend.trashed_keys.lock().unwrap().as_slice(),
        ["dk_healthy_trash"]
    );
    let favorites = backend.favorited_keys.lock().unwrap().clone();
    assert!(favorites.contains(&("dk_healthy_fav".to_owned(), true)));
    assert!(favorites.contains(&("dk_shared_idle".to_owned(), true)));
    assert!(
        !favorites
            .iter()
            .any(|(key, _)| key == "dk_blocked_fav" || key == "dk_shared")
    );
    assert!(
        backend
            .checked_album_ids
            .lock()
            .unwrap()
            .iter()
            .any(|id| id == "idle_destination")
    );
    let pending_targets = db.photos.pending_displaced_trash_targets().unwrap();
    assert_eq!(pending_targets.len(), 1);
    assert_eq!(pending_targets[0].0, "100");
    assert_eq!(
        db.query_photo_detail("100", "blocked_fav")
            .unwrap()
            .unwrap()
            .item
            .is_favorite,
        0
    );
    assert_eq!(
        db.query_photo_detail("200", "healthy_fav")
            .unwrap()
            .unwrap()
            .item
            .is_favorite,
        1
    );
    // A key shared with the blocked album stays untouched even in the healthy album.
    assert_eq!(
        db.query_photo_detail("200", "healthy_shared")
            .unwrap()
            .unwrap()
            .item
            .is_favorite,
        0
    );
}

#[test]
fn close_during_startup_verification_never_starts_a_late_mutation() {
    let dir = TempDir::new().unwrap();
    let (settings, db) = temp_settings_and_db(
        dir.path(),
        vec![
            ("Blocked".to_owned(), vec!["100".to_owned()]),
            ("Healthy".to_owned(), vec!["200".to_owned()]),
            ("Idle".to_owned(), vec!["300".to_owned()]),
        ],
    );
    let backlog = seed_gated_backlog(&settings, &db);
    let pending = db.photos.pending_displaced_trash_targets().unwrap();
    let backend = Arc::new(MockMobileBackend::default());
    let gp = MockMobileBackend::client(Arc::clone(&backend));
    let _guard = gp.begin_album_bindings().unwrap();
    let (entered, release) = backend.pause_next_collection();
    let worker = PostBatchWorker::start_with_options(
        Arc::clone(&gp),
        Arc::clone(&db),
        None,
        None,
        1,
        Some(backlog),
    );
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    // The first read is still blocked when close times out and detaches.
    worker.close(Duration::ZERO);
    release.send(()).unwrap();
    worker.close(Duration::from_secs(5));
    assert_eq!(backend.checked_album_ids.lock().unwrap().len(), 1);
    assert_eq!(*backend.trashed_keys.lock().unwrap(), Vec::<String>::new());
    assert_eq!(
        *backend.favorited_keys.lock().unwrap(),
        Vec::<(String, bool)>::new()
    );
    assert_eq!(
        db.photos.pending_displaced_trash_targets().unwrap(),
        pending
    );
}

fn seed_gated_backlog(
    settings: &w2g_core::config::Settings,
    db: &Arc<w2g_db::SyncDatabase>,
) -> StartupMetadataBacklog {
    for (album, uids) in &settings.albums {
        db.albums
            .upsert_album_preserving_metadata(None, album, None, uids.clone())
            .unwrap();
    }
    db.albums
        .set_album_id("Blocked", "blocked_destination")
        .unwrap();
    db.albums
        .set_album_id("Healthy", "healthy_destination")
        .unwrap();
    db.albums.set_album_id("Idle", "idle_destination").unwrap();

    for (uid, album, pid, dedup) in [
        ("100", "Blocked", "blocked_fav", "dk_blocked_fav"),
        ("200", "Healthy", "healthy_fav", "dk_healthy_fav"),
        ("100", "Blocked", "blocked_dup", "dk_blocked_trash"),
        ("200", "Healthy", "healthy_dup", "dk_healthy_trash"),
        ("100", "Blocked", "blocked_shared", "dk_shared"),
        ("200", "Healthy", "healthy_shared", "dk_shared"),
        ("200", "Healthy", "healthy_idle_shared", "dk_shared_idle"),
        ("300", "Idle", "idle_shared", "dk_shared_idle"),
    ] {
        let post = format!("post_{pid}");
        let record = make_uploaded_record(pid, &post, &format!("mk_{pid}"), dedup, None, None);
        db.photos
            .record_batch_sync(
                uid,
                1,
                std::slice::from_ref(&post),
                &[record],
                Some(album),
                &[PostRecord::new(&post)],
            )
            .unwrap();
    }
    let pending = format!(
        "{}Replaced by higher-quality duplicate",
        w2g_db::DISPLACED_TRASH_PENDING_PREFIX
    );
    assert_eq!(
        db.photos
            .mark_replaced_batch(&[("100", "blocked_dup"), ("200", "healthy_dup")], &pending)
            .unwrap(),
        2
    );

    let favorite = |uid: &str, pid: &str, album: &str, dedup: &str| FavoritePhotoRow {
        uid: uid.to_owned(),
        pid: pid.to_owned(),
        post_id: format!("post_{pid}"),
        dedup_key: dedup.to_owned(),
        media_key: Some(format!("mk_{pid}")),
        filename: None,
        album_name: Some(album.to_owned()),
        photo_score: 90.0,
    };
    StartupMetadataBacklog {
        displaced_trash: vec![
            TrashTarget {
                uid: "100".to_owned(),
                pid: "blocked_dup".to_owned(),
                dedup_key: "dk_blocked_trash".to_owned(),
            },
            TrashTarget {
                uid: "200".to_owned(),
                pid: "healthy_dup".to_owned(),
                dedup_key: "dk_healthy_trash".to_owned(),
            },
        ],
        favorites: vec![
            favorite("100", "blocked_fav", "Blocked", "dk_blocked_fav"),
            favorite("200", "healthy_fav", "Healthy", "dk_healthy_fav"),
            favorite("200", "healthy_shared", "Healthy", "dk_shared"),
            favorite("200", "healthy_idle_shared", "Healthy", "dk_shared_idle"),
        ],
        ..Default::default()
    }
}
