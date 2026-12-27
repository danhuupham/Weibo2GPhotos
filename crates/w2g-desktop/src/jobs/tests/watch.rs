use super::*;

#[test]
fn watch_commit_scopes_albums_and_keeps_unattempted_work_until_drained() {
    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let mut settings = Settings::with_defaults(
        vec![
            (
                "Album A".to_owned(),
                vec!["u_a".to_owned(), "same_album_sibling".to_owned()],
            ),
            ("Album B".to_owned(), vec!["u_b".to_owned()]),
        ],
        runner.db_path.clone(),
    );
    let mut scoped = settings.clone();
    let post = sample_watch_post("u_a", "500100", "pid_new_1");
    let (db, commit, attempts) = runner
        .prepare_watch_sync_commit(&mut scoped, WatchBatch::new(&[post]), None)
        .unwrap();
    assert_eq!(commit.photos_inserted, 1);
    assert_eq!(
        commit.fresh_posts,
        [("u_a".to_owned(), "500100".to_owned())]
    );
    assert_eq!(
        scoped.albums,
        [("Album A".to_owned(), vec!["u_a".to_owned()])]
    );
    assert!(scoped.scoped);
    assert!(!attempts.contains_key("same_album_sibling"));
    assert_eq!(
        attempts["u_a"].for_post("500100"),
        0..=WATCH_MAX_PENDING_ATTEMPTS
    );
    assert_eq!(
        attempts["u_a"].for_post("other"),
        1..=WATCH_MAX_PENDING_ATTEMPTS
    );
    assert!(db.discovery.get_feed_watermark().unwrap().is_none());

    // Untouched ordinary backlog in the same album is not a Watch attempt.
    let sibling = sample_watch_post("same_album_sibling", "500099", "sibling_pic");
    db.discovery
        .add_pending(
            &sibling.uid,
            std::slice::from_ref(&sibling.post_id),
            &sibling.photos,
            &[sibling.record],
        )
        .unwrap();
    // A failed worker start leaves the fresh photo available on an idle check.
    let (_, idle, pending) = runner
        .prepare_watch_sync_commit(&mut settings, WatchBatch::new(&[]), None)
        .unwrap();
    assert_eq!(idle.photos_inserted, 0);
    assert_eq!(pending, attempts);
    assert_eq!(settings.albums, scoped.albums);
    assert_eq!(
        db.discovery
            .count_pending_photos(Some("same_album_sibling"))
            .unwrap(),
        1
    );

    // Neither known PIDs nor unconfigured UIDs start new work on their own.
    let restarted = make_test_runner(dir.path());
    let duplicate = sample_watch_post("u_a", "500101", "pid_new_1");
    let unowned = sample_watch_post("u_unconfigured", "500102", "pid_ghost_1");
    let (db, commit, attempts) = restarted
        .prepare_watch_sync_commit(
            &mut scoped,
            WatchBatch::new(&[duplicate, unowned]),
            Some((110_001_234_567_890, 500_101, 1_796_207_400)),
        )
        .unwrap();
    assert_eq!(commit.photos_inserted, 0);
    assert!(attempts.is_empty());
    assert_eq!(scoped.albums, []);
    assert_eq!(
        db.discovery.get_feed_watermark().unwrap().unwrap().post_id,
        500_101
    );
}

#[test]
fn quiet_watch_after_restart_scopes_a_late_pid_without_reopening_its_whole_post() {
    use w2g_db::PendingPhoto;

    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let mut settings = Settings::with_defaults(
        vec![("Album".to_owned(), vec!["u1".to_owned()])],
        runner.db_path.clone(),
    );
    let now = parse_offset_datetime("2026-12-02T18:30:00+08:00")
        .unwrap()
        .timestamp();
    let due = now + 30 * 60;
    let db = SyncDatabase::open(&runner.db_path).unwrap();
    db.albums
        .upsert_album_preserving_metadata(None, "Album", None, vec!["u1".to_owned()])
        .unwrap();
    let album = db.albums.album_num_for_name("Album").unwrap().unwrap();
    let post = sample_watch_post("u1", "500100", "original");
    db.discovery
        .add_watch_discovery("u1", &post.record, &post.photos, now)
        .unwrap();
    let tickets = db
        .read_view()
        .due_watch_rechecks(&HashSet::from(["u1".to_owned()]), due, 1)
        .unwrap();
    let ticket = db
        .discovery
        .claim_watch_recheck(&tickets[0], due)
        .unwrap()
        .unwrap();
    assert_eq!(
        db.discovery
            .commit_watch_recheck(
                &ticket,
                &[PendingPhoto::new("late", "500100", None, 1, 1)],
                due,
                None,
            )
            .unwrap(),
        1
    );
    drop(db);
    drop(runner);

    let restarted = make_test_runner(dir.path());
    let (db, commit, attempts) = restarted
        .prepare_watch_sync_commit(&mut settings, WatchBatch::new(&[]), None)
        .unwrap();
    assert_eq!(commit.photos_inserted, 0);
    assert!(attempts["u1"].fresh_posts.is_empty());
    assert!(
        restarted
            .watch_pending_attempts(&db.read_view(), |_| false)
            .unwrap()
            .is_empty()
    );
    let rows = db
        .discovery
        .collect_album_pending_chunk_filtered(album, 10, &[], Some(&attempts), None)
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1.len(), 1);
    assert_eq!(rows[0].1[0].pid, "late");
}

#[test]
fn watch_retries_survive_restart_join_new_posts_and_stop_at_the_limit() {
    use w2g_db::PhotoFailureParams;

    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let settings = Settings::with_defaults(
        vec![
            ("Album A".to_owned(), vec!["u_retry".to_owned()]),
            ("Album B".to_owned(), vec!["u_fresh".to_owned()]),
            ("Album C".to_owned(), vec!["u_other".to_owned()]),
        ],
        runner.db_path.clone(),
    );
    let post = sample_watch_post("u_retry", "500100", "pid_retry");
    let (db, _, _) = runner
        .prepare_watch_sync_commit(&mut settings.clone(), WatchBatch::new(&[post]), None)
        .unwrap();
    let failure = PhotoFailureParams {
        uid: "u_retry",
        pid: "pid_retry",
        post_id: "500100",
        pic_idx: 1,
        total_pics: 1,
        ext: ".jpg",
        taken_at: None,
        taken_ts: None,
        error: "transient 503",
        live_video_url: None,
    };
    db.photos.record_photo_failure(&failure).unwrap();
    let before = runner
        .watch_pending_attempts(&db.read_view(), |_| true)
        .unwrap();
    assert_eq!(
        before["u_retry"].for_post("500100"),
        1..=WATCH_MAX_PENDING_ATTEMPTS
    );
    assert!(w2g_core::lock_mutex(&runner.watch_fresh_posts).is_empty());
    drop(db);
    drop(runner);

    let restarted = make_test_runner(dir.path());
    let mut scoped = settings.clone();
    let (db, _, idle) = restarted
        .prepare_watch_sync_commit(&mut scoped, WatchBatch::new(&[]), None)
        .unwrap();
    assert_eq!(idle, before);
    assert_eq!(scoped.albums, settings.albums[..1]);
    assert!(
        restarted
            .watch_pending_attempts(&db.read_view(), |_| false)
            .unwrap()
            .is_empty()
    );

    let mut scoped = settings.clone();
    let new = sample_watch_post("u_fresh", "500101", "pid_new");
    let (_, commit, mixed) = restarted
        .prepare_watch_sync_commit(&mut scoped, WatchBatch::new(&[new]), None)
        .unwrap();
    assert_eq!(commit.photos_inserted, 1);
    assert_eq!(scoped.albums, settings.albums[..2]);
    assert_eq!(mixed["u_retry"], before["u_retry"]);
    assert_eq!(
        mixed["u_fresh"].for_post("500101"),
        0..=WATCH_MAX_PENDING_ATTEMPTS
    );

    for _ in 1..WATCH_MAX_PENDING_ATTEMPTS {
        db.photos.record_photo_failure(&failure).unwrap();
    }
    let retries = || {
        restarted
            .watch_pending_attempts(&db.read_view(), |_| true)
            .unwrap()
    };
    assert!(retries().contains_key("u_retry"));
    db.photos.record_photo_failure(&failure).unwrap();
    assert!(!retries().contains_key("u_retry"));
    assert_eq!(
        db.discovery.count_pending_photos(Some("u_retry")).unwrap(),
        1
    );
}

#[test]
fn completed_watch_post_does_not_select_later_backlog_for_the_same_uid() {
    use w2g_core::models::PhotoStatus;
    use w2g_db::{PendingPhoto, PhotoRecord, PostRecord};

    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let mut settings = Settings::with_defaults(
        vec![("Album".to_owned(), vec!["100".to_owned()])],
        runner.db_path.clone(),
    );
    let post = sample_watch_post("100", "500100", "picwatch");
    let (db, _, _) = runner
        .prepare_watch_sync_commit(&mut settings, WatchBatch::new(&[post]), None)
        .unwrap();
    let record = PhotoRecord::new("picwatch", "500100", PhotoStatus::Uploaded);
    db.photos
        .record_batch_sync("100", 1, &["500100"], &[record], Some("Album"), &[])
        .unwrap();
    // A regular sync adds untouched photos before the next idle watch poll.
    db.discovery
        .add_pending(
            "100",
            &["500001"],
            &[PendingPhoto::new("other", "500001", None, 1, 1)],
            &[PostRecord::new("500001")],
        )
        .unwrap();
    let (_, _, attempts) = runner
        .prepare_watch_sync_commit(&mut settings, WatchBatch::new(&[]), None)
        .unwrap();
    assert!(attempts.is_empty());
    assert_eq!(settings.albums, []);
    assert_eq!(db.discovery.count_pending_photos(Some("100")).unwrap(), 1);
}

#[test]
fn watch_commit_uses_current_album_after_a_rename_during_polling() {
    let dir = TempDir::new().unwrap();
    let runner = make_test_runner(dir.path());
    let album = AlbumUpsertReq {
        original_name: None,
        name: "Before".to_owned(),
        han: None,
        uids: vec!["100".to_owned()],
        overrides: w2g_core::config_profiles::AlbumOverrides::default(),
    };
    runner
        .config
        .save_album(album.clone(), AlbumSave::Upsert)
        .unwrap();
    // Simulate polling/hydration before the rename: the cheap configured
    // UID set and the hydrated post are captured under the old name.
    let polled_uids: HashSet<String> = album.uids.iter().cloned().collect();
    let mut post = sample_watch_post("100", "500100", "pid1");
    assert!(polled_uids.contains(&post.uid));
    post.photos.clear(); // Commit without spawning a network worker.
    runner
        .config
        .save_album(
            AlbumUpsertReq {
                original_name: Some(album.name),
                name: "After".to_owned(),
                ..album
            },
            AlbumSave::Upsert,
        )
        .unwrap();

    let _config = acquire_config_lock(&dir.path().join("config.toml")).unwrap();
    let WatchSyncStart::NoNewPhotos(commit) = runner
        .start_watch_sync(WatchBatch::new(&[post]), None)
        .unwrap()
    else {
        panic!("empty post should not start a drain");
    };
    assert_eq!(commit.posts_committed, 1);
    assert_eq!(commit.fresh_posts, []);
    let db = SyncDatabase::open(&runner.db_path).unwrap();
    assert!(db.discovery.is_post_known("100", "500100").unwrap());
    assert_eq!(db.albums.album_num_for_name("Before").unwrap(), None);
    assert_eq!(db.albums.uid_to_album_map().unwrap()["100"], "After");
    assert!(!ProcessLock::new(runner.config.lock_path_default()).probe());
}
