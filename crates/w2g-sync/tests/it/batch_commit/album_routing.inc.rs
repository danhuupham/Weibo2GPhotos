#[test]
fn commit_album_batch_uploads_once_and_commits_per_uid_metadata() {
    let dir = TempDir::new().unwrap();
    let (_settings, db) = temp_settings_and_db(
        dir.path(),
        vec![("Alb".to_owned(), vec!["100".to_owned(), "200".to_owned()])],
    );
    db.albums
        .ensure_runtime_album_for_uids("Alb", &["100".to_owned(), "200".to_owned()])
        .unwrap();
    let mut p100 = PostRecord::new("post_100");
    p100.content = Some("Caption from 100".to_owned());
    let mut p200 = PostRecord::new("post_200");
    p200.content = Some("Caption from 200".to_owned());
    db.discovery
        .add_pending("100", &["post_100".to_owned()], &[], &[p100])
        .unwrap();
    db.discovery
        .add_pending("200", &["post_200".to_owned()], &[], &[p200])
        .unwrap();

    let backend = Arc::new(MockMobileBackend::default());
    let gp = MockMobileBackend::client(Arc::clone(&backend));
    let worker = PostBatchWorker::start(Arc::clone(&gp), Arc::clone(&db), None);

    let img1 = make_patterned_jpeg(160, 200, 3);
    let img2 = make_patterned_jpeg(180, 220, 7);
    let mut r1 = make_matched_result(
        "post_100",
        "pid_100",
        "u100-ppost_100-i01.jpg",
        img1,
        Some("Caption from 100".to_owned()),
        70.0,
    );
    r1.cand = r1.cand.with_uid("100", 0);
    r1.phash = Some("00000000000000ab".to_owned());

    let mut r2 = make_matched_result(
        "post_200",
        "pid_200",
        "u200-ppost_200-i01.jpg",
        img2,
        Some("Caption from 200".to_owned()),
        80.0,
    );
    r2.cand = r2.cand.with_uid("200", 1);
    r2.phash = Some("00000000000000cd".to_owned());

    let mut stats = SyncStats::default();
    let committer = make_committer(&gp, &db, None, Some(&worker));
    let seen_posts = vec![
        ("100".to_owned(), "post_100".to_owned()),
        ("200".to_owned(), "post_200".to_owned()),
    ];
    let (uploaded, batches) = commit_album_batch(
        &committer,
        &CommitAlbumBatchInput {
            album_name: "Alb",
            batch_num: 1,
            seen_posts: &seen_posts,
            results: &[r1, r2],
            threads: 2,
            force_upload: false,
            staged: None,
            favorite_min_score: None,
        },
        &mut stats,
        &mut [],
    )
    .unwrap();
    assert_eq!(uploaded, 2);
    assert_eq!(batches.len(), 2);
    worker.close(Duration::from_secs(5));

    assert_eq!(backend.created_albums.lock().unwrap().len(), 1);
    assert_eq!(backend.reordered_albums.lock().unwrap().len(), 1);
    assert!(backend.reordered_albums.lock().unwrap()[0].1);
    assert_eq!(db.albums.unsorted_albums().unwrap(), []);
    assert_eq!(backend.captioned_items.lock().unwrap().len(), 2);
    assert_eq!(
        db.query_photo_detail("100", "pid_100")
            .unwrap()
            .unwrap()
            .phash
            .as_deref(),
        Some("00000000000000ab")
    );
    assert_eq!(
        db.query_photo_detail("200", "pid_200")
            .unwrap()
            .unwrap()
            .phash
            .as_deref(),
        Some("00000000000000cd")
    );
}

#[test]
fn commit_batch_sets_sort_order_only_when_creating_album() {
    let dir = TempDir::new().unwrap();
    let (_settings, db) =
        temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);

    let backend = Arc::new(MockMobileBackend::default());
    let gp = MockMobileBackend::client(Arc::clone(&backend));
    let committer = make_committer(&gp, &db, None, None);

    let img1 = make_patterned_jpeg(160, 200, 1);
    let r1 = make_matched_result("post_1", "pid_1", "u100-ppost_1-i01.jpg", img1, None, 50.0);
    let mut stats = SyncStats::default();
    let (uploaded1, _) = commit_batch(
        &committer,
        &CommitBatchInput {
            uid: "100",
            album_name: "Alb",
            batch_num: 1,
            seen_posts: &["post_1".to_owned()],
            results: &[r1],
            post_records: &[PostRecord::new("post_1")],
            threads: 1,
            force_upload: true,
            staged: None,
            favorite_min_score: None,
        },
        &mut stats,
        &mut [],
    )
    .unwrap();
    assert_eq!(uploaded1, 1);
    assert_eq!(
        *backend.reordered_albums.lock().unwrap(),
        vec![("alb-2".to_owned(), true)]
    );
    assert_eq!(db.albums.unsorted_albums().unwrap(), []);

    let img2 = make_patterned_jpeg(160, 200, 2);
    let r2 = make_matched_result("post_2", "pid_2", "u100-ppost_2-i01.jpg", img2, None, 50.0);
    let (uploaded2, _) = commit_batch(
        &committer,
        &CommitBatchInput {
            uid: "100",
            album_name: "Alb",
            batch_num: 2,
            seen_posts: &["post_2".to_owned()],
            results: &[r2],
            post_records: &[PostRecord::new("post_2")],
            threads: 1,
            force_upload: true,
            staged: None,
            favorite_min_score: None,
        },
        &mut stats,
        &mut [],
    )
    .unwrap();
    assert_eq!(uploaded2, 1);
    assert_eq!(backend.reordered_albums.lock().unwrap().len(), 1);
}

#[test]
fn commit_batch_routes_to_existing_year_shard_and_primary() {
    use w2g_core::datetime::display_year_start_unix_secs;

    let dir = TempDir::new().unwrap();
    let (_settings, db) =
        temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);
    db.albums.set_album_id("Alb", "primary-alb-id").unwrap();
    db.albums
        .upsert_album_shard("Alb", 2015, 2022, "shard-2015-2022-id", true)
        .unwrap();

    let backend = Arc::new(MockMobileBackend::default());
    let gp = MockMobileBackend::client(Arc::clone(&backend));
    let committer = make_committer(&gp, &db, None, None);

    let img_old = make_patterned_jpeg(160, 200, 11);
    let mut r_old = make_matched_result(
        "post_old",
        "pid_old",
        "u100-ppost_old-i01.jpg",
        img_old,
        None,
        50.0,
    );
    r_old.cand.created_at =
        ArchiveTimestamp::from_unix_seconds(display_year_start_unix_secs(2019).unwrap() + 100);

    let img_new = make_patterned_jpeg(160, 200, 12);
    let mut r_new = make_matched_result(
        "post_new",
        "pid_new",
        "u100-ppost_new-i01.jpg",
        img_new,
        None,
        50.0,
    );
    r_new.cand.created_at =
        ArchiveTimestamp::from_unix_seconds(display_year_start_unix_secs(2025).unwrap() + 100);

    let mut stats = SyncStats::default();
    let (uploaded, _) = commit_batch(
        &committer,
        &CommitBatchInput {
            uid: "100",
            album_name: "Alb",
            batch_num: 1,
            seen_posts: &["post_old".to_owned(), "post_new".to_owned()],
            results: &[r_old, r_new],
            post_records: &[PostRecord::new("post_old"), PostRecord::new("post_new")],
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

    let added = backend.added_to_album.lock().unwrap().clone();
    assert_eq!(added.len(), 2);
    assert_eq!(added[0].0, "shard-2015-2022-id");
    assert_eq!(added[0].1.len(), 1);
    assert_eq!(added[1].0, "primary-alb-id");
    assert_eq!(added[1].1.len(), 1);
}

#[test]
fn reposts_across_batches_move_once_and_recover_without_reupload() {
    use w2g_core::datetime::display_year_start_unix_secs;
    use w2g_gphotos::uploader::UploadItem;

    let dir = TempDir::new().unwrap();
    let (_, db) = temp_settings_and_db(
        dir.path(),
        vec![
            ("One".into(), vec!["u1".into(), "u2".into()]),
            ("Two".into(), vec!["u3".into()]),
        ],
    );
    let backend = Arc::new(MockMobileBackend::default());
    let key = UploadItem::new("a", b"shared".to_vec(), None, None, None).dedup_key();
    *backend.fixed_media_key.lock().unwrap() = Some(key.clone());
    for (album, primary, old, new) in [("One", "main", "old", "new"), ("Two", "other", "a", "b")] {
        db.albums.set_album_id(album, primary).unwrap();
        for (year, id) in [(2019, old), (2021, new)] {
            db.albums
                .upsert_album_shard(album, year, year, id, true)
                .unwrap();
        }
        for id in [primary, old, new] {
            backend
                .album_members
                .lock()
                .unwrap()
                .insert(id.into(), HashSet::new());
        }
    }
    let commit = |album, uid, pid: &str, year| {
        let mut r = make_matched_result(
            pid,
            pid,
            &format!("{pid}.jpg"),
            b"shared".to_vec(),
            None,
            50.0,
        );
        r.cand.created_at =
            ArchiveTimestamp::from_unix_seconds(display_year_start_unix_secs(year).unwrap());
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        commit_batch(
            &make_committer(&gp, &db, None, None),
            &CommitBatchInput {
                uid,
                album_name: album,
                batch_num: 1,
                seen_posts: &[pid.into()],
                results: &[r],
                post_records: &[PostRecord::new(pid)],
                threads: 1,
                force_upload: true,
                staged: None,
                favorite_min_score: None,
            },
            &mut SyncStats::default(),
            &mut [],
        )
    };
    let locations = || {
        let mut ids: Vec<_> = backend
            .album_members
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, members)| members.contains(&key))
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort();
        ids
    };
    commit("One", "u1", "p1", 2019).unwrap();
    commit("Two", "u3", "p2", 2021).unwrap();
    assert_eq!(locations(), ["b", "old"]);
    assert!(backend.checked_album_ids.lock().unwrap().is_empty());
    // A successful RPC with no visible add must leave the old membership intact.
    backend.ignore_add.store(true, Ordering::SeqCst);
    assert!(commit("One", "u2", "p3", 2021).is_err());
    assert_eq!(locations(), ["b", "old"]);
    assert!(backend.removed_items.lock().unwrap().is_empty());
    let gp = MockMobileBackend::client(Arc::clone(&backend));
    let preview =
        w2g_sync::maint::album_split::repair_shard_membership(&gp, &db.db_path, "One", false, None)
            .unwrap();
    assert_eq!((preview.additions, preview.removals), (1, 1));
    backend.ignore_add.store(false, Ordering::SeqCst);
    backend.ignore_remove.store(true, Ordering::SeqCst);
    assert!(commit("One", "u2", "p3", 2021).is_err());
    assert_eq!(locations(), ["b", "new", "old"]);
    assert!(db.photos.pending_upload("u2", "p3").unwrap().is_some());
    assert_eq!(
        db.albums.count_album_uploaded_years("One").unwrap(),
        HashMap::from([(2021, 1)])
    );
    backend.ignore_remove.store(false, Ordering::SeqCst);
    commit("One", "u2", "p3", 2021).unwrap();
    assert_eq!(locations(), ["b", "new"]);
    assert_eq!(backend.committed_items.lock().unwrap().len(), 3);
    assert_eq!(backend.added_to_album.lock().unwrap().len(), 4);
    assert_eq!(
        db.repair_jobs.physical_state("old").unwrap(),
        (Some(0), false)
    );
    assert_eq!(
        db.repair_jobs.physical_state("new").unwrap(),
        (Some(1), false)
    );
    commit("One", "u1", "p4", 2024).unwrap();
    commit("One", "u1", "p5", 2019).unwrap();
    commit("Two", "u3", "p6", 2019).unwrap();
    assert_eq!(locations(), ["b", "main"]);
    assert_eq!(backend.added_to_album.lock().unwrap().len(), 5);
    assert!(backend.trashed_keys.lock().unwrap().is_empty());
    assert_eq!(db.discovery.count_pending_photos(None).unwrap(), 0);
}

#[test]
fn commit_batch_persists_real_scotty_and_stage2_errors() {
    use w2g_gphotos::error::RpcError;
    use w2g_gphotos::rpc::protocol::ScottyTicket;

    let dir = TempDir::new().unwrap();
    let (_settings, db) =
        temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);

    let backend = Arc::new(MockMobileBackend::default());
    // Attempt 1 (threads=1):
    //   p_ok: Ok
    //   p_timeout: Err(Transport timeout)
    //   p_reject: Ok (rejected at Stage 2)
    // Attempt 2 (retry):
    //   p_timeout: Err(Transport timeout)
    //   p_reject: Ok (rejected at Stage 2 again)
    let timeout_err = RpcError::Transport {
        message: "request timed out after 120s: operation timed out".to_owned(),
        is_timeout: true,
        url: Some("https://photos.googleapis.com/data/upload/uploadmedia/interactive".to_owned()),
    };
    *backend.upload_results.lock().unwrap() = vec![
        Ok(ScottyTicket::default()),
        Err(timeout_err.clone()),
        Ok(ScottyTicket::default()),
        Err(timeout_err),
        Ok(ScottyTicket::default()),
    ];
    backend
        .reject_filenames
        .lock()
        .unwrap()
        .insert("u100-ppost_1-i03.jpg".to_owned());

    let gp = MockMobileBackend::client(Arc::clone(&backend));
    let committer = make_committer(&gp, &db, None, None);

    let img = make_patterned_jpeg(160, 200, 3);
    let r_ok = make_matched_result(
        "post_1",
        "pid_ok",
        "u100-ppost_1-i01.jpg",
        img.clone(),
        None,
        50.0,
    );
    let r_timeout = make_matched_result(
        "post_1",
        "pid_timeout",
        "u100-ppost_1-i02.jpg",
        img.clone(),
        None,
        50.0,
    );
    let r_reject = make_matched_result(
        "post_1",
        "pid_reject",
        "u100-ppost_1-i03.jpg",
        img,
        None,
        50.0,
    );

    let mut stats = SyncStats::default();
    let (uploaded, _) = commit_batch(
        &committer,
        &CommitBatchInput {
            uid: "100",
            album_name: "Alb",
            batch_num: 1,
            seen_posts: &["post_1".to_owned()],
            results: &[r_ok, r_timeout, r_reject],
            post_records: &[PostRecord::new("post_1")],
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

    let rec_timeout = db
        .query_photo_detail("100", "pid_timeout")
        .unwrap()
        .unwrap()
        .item;
    let timeout_msg = rec_timeout.last_error.as_deref().unwrap_or("");
    assert!(
        timeout_msg.contains("request timed out after 120s"),
        "expected timeout cause in last_error, got: {timeout_msg:?}"
    );
    assert_ne!(timeout_msg, "Google Photos upload did not return media_key");

    let rec_reject = db
        .query_photo_detail("100", "pid_reject")
        .unwrap()
        .unwrap()
        .item;
    assert_eq!(
        rec_reject.last_error.as_deref(),
        Some("File upload rejected by api")
    );
}
