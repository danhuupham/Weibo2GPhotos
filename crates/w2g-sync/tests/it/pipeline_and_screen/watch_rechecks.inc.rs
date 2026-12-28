#[test]
fn live_watch_recovers_only_new_photo_pids_on_add_or_replace_after_reopening() {
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::PhotoRecord;

    for still_lists_a in [true, false] {
        let fixture = LateWatchFixture::seeded();
        let db = fixture.db();
        let mut original = PhotoRecord::new("pic_watch_1", "500010", PhotoStatus::Uploaded);
        original.media_key = Some("fixture-original-media".to_owned());
        original.dedup_key = Some("fixture-original-key".to_owned());
        let filtered = PhotoRecord::new("already_filtered", "500010", PhotoStatus::NoFace);
        db.photos
            .record_batch_sync(
                "u_cfg",
                1,
                &["500010"],
                &[original, filtered],
                Some("Album A"),
                &[],
            )
            .unwrap();
        let saved_watermark = db.discovery.get_feed_watermark().unwrap();
        let before = db
            .query_photo_detail("u_cfg", "pic_watch_1")
            .unwrap()
            .unwrap();
        drop(db);

        let mut photos = vec![
            "https://wx1.sinaimg.cn/large/pic_late_b.jpg".to_owned(),
            "https://wx1.sinaimg.cn/large/already_filtered.jpg".to_owned(),
        ];
        if still_lists_a {
            photos.push("https://wx1.sinaimg.cn/large/pic_watch_1.jpg".to_owned());
        }
        fixture.detail(Ok(Post {
            id: "500010".to_owned(),
            user_id: "u_cfg".to_owned(),
            is_original: true,
            text: "Edited post text must not replace the original".to_owned(),
            pic_urls: photos,
            ..Post::default()
        }));
        let due = fixture.now + 30 * 60;
        assert_eq!(fixture.due(due - 1), Vec::new());
        let outcome = fixture.apply(due);
        assert_eq!(outcome.photos_inserted, 1);
        assert_eq!(outcome.fresh_posts, []);
        assert_eq!(fixture.apply(due + 60).photos_inserted, 0);
        let db = fixture.db();
        let original = db
            .query_photo_detail("u_cfg", "pic_watch_1")
            .unwrap()
            .unwrap();
        assert_eq!(original.item.status, "uploaded");
        assert_eq!(original.media_key, before.media_key);
        assert_eq!(original.post_content, before.post_content);
        assert_eq!(
            db.query_photo_detail("u_cfg", "already_filtered")
                .unwrap()
                .unwrap()
                .item
                .status,
            PhotoStatus::NoFace.as_str(),
        );
        assert_eq!(db.discovery.get_feed_watermark().unwrap(), saved_watermark);
        let album_num = db
            .read_view()
            .album_num_for_name("Album A")
            .unwrap()
            .unwrap();
        // This is a new DB session; no in-memory post submission grants eligibility.
        let scope = reopened_watch_scope(&db);
        assert_eq!(scope.len(), 1);
        let watch_scope = db
            .discovery
            .collect_album_pending_chunk_filtered(album_num, 10, &[], Some(&scope), None)
            .unwrap();
        assert_eq!(watch_scope.len(), 1);
        assert_eq!(watch_scope[0].1.len(), 1);
        assert_eq!(watch_scope[0].1[0].pid, "pic_late_b");
        let pending = db
            .discovery
            .collect_album_pending_chunk(album_num, 10, &[])
            .unwrap();
        assert_eq!(pending[0].1.len(), 1);
        assert_eq!(pending[0].1[0].pid, "pic_late_b");
        assert_eq!(original.item.pic_idx, 1);
        assert_eq!(pending[0].1[0].pic_idx, 2);
        assert_late_photo_still_subject_to_face_filter(&db, &pending[0].1[0]);
        db.albums
            .set_album_id("Album A", "fixture-rebound-album")
            .unwrap();
        let after_rebind = db
            .discovery
            .collect_album_pending_chunk(album_num, 10, &[])
            .unwrap();
        assert!(
            after_rebind
                .iter()
                .any(|(_, rows)| rows.iter().any(|row| row.pid == "pic_late_b"))
        );
        db.albums
            .set_album_id("Album A", "fixture-bound-album")
            .unwrap();
        assert_late_alias_is_in_metadata_backlog(&db, original);
    }
}

fn assert_late_alias_is_in_metadata_backlog(
    db: &w2g_db::SyncDatabase,
    original: w2g_db::PhotoDetail,
) {
    use w2g_db::records::PhotoRecord;
    let mut uploaded = PhotoRecord::new("pic_late_b", "500010", PhotoStatus::Uploaded);
    uploaded.media_key = original.media_key;
    uploaded.dedup_key = original.dedup_key;
    uploaded.photo_score = 100.0;
    db.photos
        .record_batch_sync("u_cfg", 2, &["500010"], &[uploaded], Some("Album A"), &[])
        .unwrap();
    assert_eq!(
        db.metadata
            .count_pending_captions("u_cfg", &["pic_late_b"])
            .unwrap(),
        1,
    );
    let mut caption_pids: Vec<_> = db
        .metadata
        .get_photos_needing_caption(0)
        .unwrap()
        .into_iter()
        .map(|row| row.pid)
        .collect();
    caption_pids.sort();
    assert_eq!(caption_pids, ["pic_late_b", "pic_watch_1"]);
    let mut favorite_pids: Vec<_> = db
        .metadata
        .get_favorite_candidates(0.0, None, None)
        .unwrap()
        .into_iter()
        .map(|row| row.pid)
        .collect();
    favorite_pids.sort();
    assert_eq!(favorite_pids, ["pic_late_b", "pic_watch_1"]);
}

fn assert_late_photo_still_subject_to_face_filter(
    db: &w2g_db::SyncDatabase,
    queued: &w2g_db::records::PendingPhoto,
) {
    let cand = candidate_from_pending(queued, Some("not replayed")).with_uid("u_cfg", 0);
    assert_eq!(cand.caption.as_deref(), Some("not replayed"));
    let media = MockMedia::default();
    let preview = cand.preview_url.clone();
    media
        .previews
        .lock()
        .unwrap()
        .insert(preview.clone(), make_test_jpeg(120, 120, 10, 20, 30));
    let face = MockFaceAnalyzer::default();
    face.verdict_by_width
        .lock()
        .unwrap()
        .insert(120, FaceVerdict::NoFace);
    let (ratio, gif) = default_screen_filters();
    let context = screening_ctx(db, &media, &face, &ratio, &gif, None);
    let result = process_candidate(cand, &context);
    assert_eq!(result.result.status, ScreenOutcome::NoFace);
    assert_eq!(*media.fetched_urls.lock().unwrap(), [preview]);
}

#[test]
fn live_watch_recheck_limits_retries_and_follows_current_binding() {
    use w2g_sync::discovery::watch::fetch_watch_rechecks;

    let fixture = LateWatchFixture::seeded();
    let due = fixture.now + 30 * 60;
    assert_eq!(fixture.due(due + 3 * 60 * 60), Vec::new());
    let db = fixture.db();
    assert_eq!(
        db.read_view()
            .due_watch_rechecks(&HashSet::new(), due, 3)
            .unwrap(),
        Vec::new()
    );
    db.albums
        .set_album_id("Album A", "fixture-new-binding")
        .unwrap();
    assert_eq!(fixture.due(due).len(), 1);
    db.albums
        .set_album_id("Album A", "fixture-bound-album")
        .unwrap();

    fixture.detail(Err(WeiboError::login_required("fixture login required")));
    let tickets = fixture.due(due);
    let err = fetch_watch_rechecks(
        fixture.weibo.as_ref(),
        tickets.clone(),
        None,
        false,
        |ticket| Ok(db.discovery.claim_watch_recheck(ticket, due)?),
    )
    .unwrap_err();
    assert!(err.is_login_required());
    assert_eq!(
        db.discovery.claim_watch_recheck(&tickets[0], due).unwrap(),
        None
    );
    assert_eq!(fixture.due(due + 599).len(), 0);
    assert_eq!(fixture.due(due + 600).len(), 1);
    assert_eq!(db.discovery.count_pending_photos(Some("u_cfg")).unwrap(), 1);

    for status in [418, 429] {
        let fixture = LateWatchFixture::seeded();
        let due = fixture.now + 30 * 60;
        fixture.detail(Err(WeiboError::network_with(
            "fixture rate control",
            Some(1200.0),
            Some(status),
        )));
        assert_eq!(fixture.apply(due).photos_inserted, 0);
        assert_eq!(fixture.due(due + 1199).len(), 0);
        assert_eq!(fixture.due(due + 1200).len(), 1);
        assert_eq!(fixture.apply(due + 1200).photos_inserted, 0);
        assert_eq!(fixture.due(due + 1800).len(), 0);
    }
}

#[test]
fn watch_recheck_keeps_another_authors_photo_out_of_the_owners_queue() {
    for (author, expected) in [("u_other", false), ("u_cfg", true)] {
        let fixture = LateWatchFixture::seeded();
        let due = fixture.now + 30 * 60;
        assert_eq!(fixture.due(due).len(), 1);
        fixture.detail(Ok(Post {
            id: "500010".into(),
            user_id: author.into(),
            is_original: true,
            pic_urls: vec!["https://fixtures.invalid/large/late_candidate.jpg".into()],
            ..Post::default()
        }));
        assert_eq!(fixture.apply(due).photos_inserted, usize::from(expected));
        let saved = fixture
            .db()
            .query_photo_detail("u_cfg", "late_candidate")
            .unwrap();
        assert_eq!(saved.is_some(), expected, "detail author: {author}");
        assert_eq!(fixture.due(due + 600), Vec::new());
    }
}

#[test]
fn live_watch_recheck_cannot_commit_after_its_album_is_removed() {
    use w2g_sync::discovery::watch::{commit_watch_batch, fetch_watch_rechecks};

    let fixture = LateWatchFixture::seeded();
    let due = fixture.now + 30 * 60;
    fixture.detail(Ok(Post {
        id: "500010".to_owned(),
        user_id: "u_cfg".to_owned(),
        is_original: true,
        pic_urls: vec!["https://wx1.sinaimg.cn/large/pic_late_b.jpg".to_owned()],
        ..Post::default()
    }));
    let details = fetch_watch_rechecks(
        fixture.weibo.as_ref(),
        fixture.due(due),
        None,
        false,
        |ticket| Ok(fixture.db().discovery.claim_watch_recheck(ticket, due)?),
    )
    .unwrap();
    assert_eq!(details.len(), 1);
    let db = fixture.db();
    assert!(db.albums.remove_configured_album("Album A").unwrap());
    let outcome = commit_watch_batch(
        &db,
        WatchBatch {
            discovered: &[],
            rechecked: &details,
            now: due,
        },
        &fixture.albums,
        None,
    )
    .unwrap();
    assert_eq!(outcome.photos_inserted, 0);
    assert!(!db.discovery.is_pid_known("u_cfg", "pic_late_b").unwrap());
    assert_eq!(fixture.due(due), Vec::new());
}

#[test]
fn live_watch_recheck_claim_is_durable_and_removed_on_account_wipe() {
    let fixture = LateWatchFixture::seeded();
    let db = fixture.db();
    let due = fixture.now + 30 * 60;
    let initial = fixture.due(due);
    let first_claim = db
        .discovery
        .claim_watch_recheck(&initial[0], due)
        .unwrap()
        .unwrap();
    drop(db);

    let db = fixture.db();
    assert_eq!(
        db.discovery.claim_watch_recheck(&initial[0], due).unwrap(),
        None
    );
    // A crash after making the first request last tick cannot replay that generation.
    let next = fixture.due(due + 600);
    let second_claim = db
        .discovery
        .claim_watch_recheck(&next[0], due + 600)
        .unwrap()
        .unwrap();
    assert_eq!(fixture.due(due + 1200).len(), 0);
    let late = w2g_db::records::PendingPhoto::new("late_then_wiped", "500010", None, 1, 1);
    assert_eq!(
        db.discovery
            .commit_watch_recheck(&first_claim, std::slice::from_ref(&late), due + 600, None)
            .unwrap(),
        0,
    );
    assert_eq!(
        db.discovery
            .commit_watch_recheck(&second_claim, std::slice::from_ref(&late), due + 600, None)
            .unwrap(),
        1,
    );
    assert!(db.discovery.wipe_account("u_cfg").unwrap().is_some());
    db.albums
        .upsert_album_preserving_metadata(None, "Album A", None, vec!["u_cfg".to_owned()])
        .unwrap();
    db.discovery
        .add_pending("u_cfg", &["500010"], &[late], &[])
        .unwrap();
    assert_eq!(fixture.due(due + 1800).len(), 0);
}

#[test]
fn live_watch_recheck_late_photo_follows_current_binding_after_restart() {
    let fixture = LateWatchFixture::seeded();
    let db = fixture.db();
    db.albums
        .upsert_album_shard("Album A", 2026, 2026, "fixture-target-shard", true)
        .unwrap();
    db.albums
        .upsert_album_shard("Album A", 2025, 2025, "fixture-other-shard", true)
        .unwrap();
    let num = db
        .read_view()
        .album_num_for_name("Album A")
        .unwrap()
        .unwrap();
    fixture.detail(Ok(Post {
        id: "500010".to_owned(),
        user_id: "u_cfg".to_owned(),
        is_original: true,
        created_at: Some(dt("2026-12-02T18:10:00+08:00")),
        pic_urls: vec!["https://wx1.sinaimg.cn/large/pic_late_b.jpg".to_owned()],
        ..Post::default()
    }));
    assert_eq!(fixture.apply(fixture.now + 30 * 60).photos_inserted, 1);
    let has_late = |db: &w2g_db::SyncDatabase| {
        db.discovery
            .collect_album_pending_chunk(num, 10, &[])
            .unwrap()
            .iter()
            .any(|(_, rows)| rows.iter().any(|row| row.pid == "pic_late_b"))
    };
    assert!(has_late(&db));
    db.albums
        .upsert_album_shard("Album A", 2025, 2025, "fixture-other-rebound", true)
        .unwrap();
    assert!(has_late(&db));
    db.albums
        .upsert_album_shard("Album A", 2026, 2026, "fixture-target-rebound", true)
        .unwrap();
    assert!(has_late(&db));
    drop(db);
    let db = fixture.db();
    assert!(has_late(&db));
}

fn reopened_watch_scope(db: &w2g_db::SyncDatabase) -> w2g_db::PendingAttemptsByUid {
    db.read_view()
        .pending_watch_uids(3)
        .unwrap()
        .into_iter()
        .map(|uid| (uid, w2g_db::PendingAttempts::retries(3)))
        .collect()
}

#[test]
fn quiet_watch_uploads_only_the_late_pid_after_restart() {
    let fixture = LateWatchFixture::seeded();
    fixture.detail(Ok(Post {
        id: "500010".to_owned(),
        user_id: "u_cfg".to_owned(),
        created_at: Some(dt("2026-12-02T18:10:00+08:00")),
        is_original: true,
        pic_urls: vec!["https://wx1.sinaimg.cn/large/pic_late_b.jpg".to_owned()],
        ..Post::default()
    }));
    assert_eq!(fixture.apply(fixture.now + 30 * 60).photos_inserted, 1);
    let albums = vec![("Album A".to_owned(), vec!["u_cfg".to_owned()])];
    let (settings, db) = temp_settings_and_db(fixture.db_path.parent().unwrap(), albums);
    let scope = reopened_watch_scope(&db);
    run_watch_drain_check(&settings, &db, &fixture.weibo, "pic_late_b", scope);
    assert_eq!(
        db.query_photo_detail("u_cfg", "pic_late_b")
            .unwrap()
            .unwrap()
            .item
            .status,
        PhotoStatus::Uploaded.as_str(),
    );
    // Original, still unattempted sibling from before the restart stays for ordinary Sync.
    let sibling = db
        .query_photo_detail("u_cfg", "pic_watch_1")
        .unwrap()
        .unwrap()
        .item;
    assert_eq!(sibling.status, PhotoStatus::Pending.as_str());
    assert_eq!(sibling.attempts, 0);
    assert!(reopened_watch_scope(&db).is_empty());
}

fn run_watch_drain_check(
    settings: &w2g_core::config::Settings,
    db: &std::sync::Arc<w2g_db::SyncDatabase>,
    weibo: &std::sync::Arc<WatchMockWeibo>,
    pid: &str,
    scope: w2g_db::PendingAttemptsByUid,
) {
    use crate::support::{MockRpcBackend, make_patterned_jpeg};
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use w2g_core::shutdown::GracefulShutdown;
    use w2g_sync::ports::WeiboClientOps;
    use w2g_sync::sync_run::{SyncDeps, SyncRunOptions, run_sync_with_deps_options};

    let media = Arc::new(MockMedia::default());
    let jpg = make_patterned_jpeg(200, 200, 11);
    media.previews.lock().unwrap().insert(
        format!("https://wx1.sinaimg.cn/mw1024/{pid}.jpg"),
        jpg.clone(),
    );
    media.originals.lock().unwrap().insert(
        format!("https://wx1.sinaimg.cn/large/{pid}.jpg"),
        Ok(Some(jpg)),
    );
    let backend = Arc::new(MockRpcBackend::default());
    let gp_client = MockRpcBackend::client(Arc::clone(&backend));
    let face_filter = Arc::new(MockFaceAnalyzer::default());
    let shutdown = Arc::new(GracefulShutdown::new());

    let weibo_ops: Arc<dyn WeiboClientOps> = Arc::<WatchMockWeibo>::clone(weibo);
    crate::support::bind_test_destinations(settings, db);
    let stats = run_sync_with_deps_options(
        settings,
        SyncDeps {
            db: Arc::clone(db),
            weibo: weibo_ops,
            gp_client,
            media,
            face_filter: Some(face_filter),
            shutdown,
            report_interval_secs: None,
            batch_progress: None,
            activity: None,
        },
        None,
        true,
        SyncRunOptions {
            origin: w2g_sync::run_plan::PlanOrigin::Watch,
            trigger_name: Some("watch"),
            skip_discovery: true,
            skip_startup_metadata: true,
            pending_attempts_by_uid: Some(scope),
            on_bridge_ready: None,
            face_filter_override: None,
        },
    )
    .unwrap();

    assert_eq!(stats.uploaded, 1);
    assert_eq!(weibo.wall_calls.load(Ordering::SeqCst), 0);
    assert_eq!(weibo.follow_calls.load(Ordering::SeqCst), 0);
}
