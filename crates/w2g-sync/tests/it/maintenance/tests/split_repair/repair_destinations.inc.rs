fn seed_split_album_fixture(dir: &Path) -> (std::path::PathBuf, Arc<SplitMockBackend>) {
    use w2g_core::datetime::display_year_start_unix_secs;
    use w2g_gphotos::dedup::sha1_bytes_to_dedup_key;

    let (_settings, db) =
        temp_settings_and_db(dir, vec![("Album Mẫu".to_owned(), vec!["u1".to_owned()])]);
    let db_path = db.db_path.clone();
    db.albums.set_album_id("Album Mẫu", "old-primary").unwrap();

    let dk_2020 = sha1_bytes_to_dedup_key(DIGEST_2020);
    let mut records = Vec::new();
    let mut posts = Vec::new();
    let mut post_ids = Vec::new();
    for (idx, (pid, year, mk, dk)) in [
        ("p_2018", 2018, Some("mk-2018"), Some("dk-2018")),
        ("p_2020", 2020, None, Some(dk_2020.as_str())),
        ("p_2022", 2022, Some("mk-2022"), Some("dk-2022")),
        ("p_2024a", 2024, Some("mk-2024a"), Some("dk-2024a")),
        ("p_2024b", 2024, Some("mk-2024b"), Some("dk-2024b")),
        ("p_2025", 2025, Some("mk-2025"), Some("dk-2025")),
    ]
    .into_iter()
    .enumerate()
    {
        let mut rec = PhotoRecord::new(pid, format!("post_{idx}"), PhotoStatus::Uploaded);
        rec.taken_ts = Some(display_year_start_unix_secs(year).unwrap() as f64 + 100.0);
        rec.media_key = mk.map(ToOwned::to_owned);
        rec.dedup_key = dk.map(ToOwned::to_owned);
        records.push(rec);
        posts.push(PostRecord::new(format!("post_{idx}")));
        post_ids.push(format!("post_{idx}"));
    }
    db.photos
        .record_batch_sync("u1", 1, &post_ids, &records, Some("Album Mẫu"), &posts)
        .unwrap();
    let pick = db.albums.set_cover_pick("u1", "p_2025").unwrap().unwrap();
    db.albums
        .mark_cover_applied(&pick, "old-primary", "cover-old")
        .unwrap();

    let backend = Arc::new(SplitMockBackend::new());
    backend
        .hash_to_mk
        .lock()
        .unwrap()
        .insert(DIGEST_2020.to_vec(), "mk-2020-rec".to_owned());
    backend.collections.lock().unwrap().insert(
        "old-primary".to_owned(),
        vec![
            ("web-pid-mk-2018".to_owned(), "dk-2018".to_owned()),
            ("web-pid-mk-2020-rec".to_owned(), dk_2020),
            ("web-pid-mk-2022".to_owned(), "dk-2022".to_owned()),
            ("web-pid-mk-2024a".to_owned(), "dk-2024a".to_owned()),
            ("web-pid-mk-2024b".to_owned(), "dk-2024b".to_owned()),
            ("web-pid-mk-2025".to_owned(), "dk-2025".to_owned()),
        ],
    );
    (db_path, backend)
}

#[test]
fn repair_refuses_aliased_stored_ids_before_remote_writes() {
    let dir = TempDir::new().unwrap();
    let (db_path, backend) = seed_split_album_fixture(dir.path());
    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums
        .upsert_album_shard("Archived", 2012, 2012, "old-primary", true)
        .unwrap();
    let gp = GPhotosClient::with_backend("auth=mock", Arc::<SplitMockBackend>::clone(&backend))
        .with_retry_sleeps(false);
    let err = repair_album_now(
        &RepairRunCtx {
            gp_client: &gp,
            db: &db,
            owner: "test-owner",
            stop_event: None,
            threshold: 4,
            force_rebalance: false,
            force_rebuild: false,
        },
        "Album Mẫu",
        "test",
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("already bound") || err.to_string().contains("also bound"),
        "{err}"
    );
    assert_eq!(
        *backend.created.lock().unwrap(),
        Vec::<(String, String, Vec<String>)>::new()
    );
    assert_eq!(
        *backend.add_media_calls.lock().unwrap(),
        Vec::<(String, usize)>::new()
    );
    assert_eq!(
        *backend.reordered.lock().unwrap(),
        Vec::<(String, bool)>::new()
    );
    assert_eq!(*backend.removed.lock().unwrap(), Vec::<Vec<String>>::new());
    assert_eq!(*backend.removed_items.lock().unwrap(), Vec::<String>::new());
    assert_eq!(
        db.albums.get_album_id("Album Mẫu").unwrap().as_deref(),
        Some("old-primary")
    );
}

#[test]
fn repair_leaves_a_title_match_that_was_never_bound() {
    let dir = TempDir::new().unwrap();
    let (db_path, backend) = seed_split_album_fixture(dir.path());
    let db = SyncDatabase::open(&db_path).unwrap();
    let dry = plan_album_split_ro(&db.read_view(), "Album Mẫu", 4, false)
        .unwrap()
        .unwrap();
    let title = dry.new_shards[0].title.clone();
    backend
        .library_albums
        .lock()
        .unwrap()
        .push(w2g_gphotos::rpc::protocol::AlbumItem {
            album_id: "unowned-match".to_owned(),
            title,
            cover_photo_id: None,
        });
    let gp = GPhotosClient::with_backend("auth=mock", Arc::<SplitMockBackend>::clone(&backend))
        .with_retry_sleeps(false);
    let summary = split_albums_pass_with_client(
        &db_path,
        &[],
        4,
        false,
        false,
        false,
        Some(&gp),
        "",
        false,
        None,
    )
    .unwrap();
    assert_eq!(summary.split_count, 1);
    assert_eq!(*backend.removed.lock().unwrap(), Vec::<Vec<String>>::new());
}

fn seed_primary_cleanup(
    db: &SyncDatabase,
    album: &str,
    pending_removals: Vec<String>,
) -> w2g_db::repair_jobs::RepairJournal {
    let jobs = &db.repair_jobs;
    let job = jobs.enqueue(album, "test").unwrap();
    jobs.claim(job.job_id, job.generation, "seed")
        .unwrap()
        .unwrap();
    let journal = w2g_db::repair_jobs::RepairJournal {
        swap_done: true,
        pending_primary_id: Some("old-primary".into()),
        pending_removals,
        superseded_shells: vec!["old-shard".into()],
        superseded_shells_verified: true,
        ..Default::default()
    };
    assert!(
        jobs.set_journal(job.job_id, "seed", job.generation, &journal)
            .unwrap()
    );
    assert!(
        jobs.fail(job.job_id, "seed", job.generation, "interrupted")
            .unwrap()
    );
    journal
}

fn seed_photo_only_in_old_shard(
    db: &SyncDatabase,
    backend: &SplitMockBackend,
    album: &str,
) -> w2g_db::repair_jobs::RepairJournal {
    db.albums
        .upsert_album_shard(album, 2022, 2022, "archive", true)
        .unwrap();
    let journal = seed_primary_cleanup(db, album, vec!["dk-2022".into()]);
    let mut remote = backend.collections.lock().unwrap();
    remote
        .get_mut("old-primary")
        .unwrap()
        .retain(|(_, key)| key != "dk-2022");
    remote.insert("new-primary".into(), vec![]);
    remote.insert("archive".into(), vec![]);
    remote.insert(
        "old-shard".into(),
        vec![mock_collection_entry("old-shard", "mk-2022")],
    );
    journal
}

#[test]
fn resumed_repair_verifies_the_destination_even_if_the_primary_is_already_clean() {
    let dir = TempDir::new().unwrap();
    let (path, backend) = seed_split_album_fixture(dir.path());
    let db = SyncDatabase::open_existing(path).unwrap();
    let album = "Album Mẫu";
    let journal = seed_photo_only_in_old_shard(&db, &backend, album);
    let jobs = &db.repair_jobs;
    jobs.set_physical_count("old-primary", 6, true).unwrap();
    let gp = reuse_test_client(&backend);
    let resume = || repair_album_now(&reuse_ctx(&gp, &db), album, "resume");
    let err = resume().unwrap_err();
    assert!(
        err.to_string().contains("Unconfirmed shard membership"),
        "{err}"
    );
    let saved = jobs.get_by_album_name(album).unwrap().unwrap();
    assert_eq!(saved.parsed_journal(), journal);
    assert_eq!(jobs.physical_state("old-primary").unwrap(), (Some(6), true));
    assert!(backend.removed.lock().unwrap().is_empty());
    assert!(backend.removed_items.lock().unwrap().is_empty());

    backend.collections.lock().unwrap().insert(
        "archive".into(),
        vec![mock_collection_entry("archive", "mk-2022")],
    );
    resume().unwrap();
    let saved = jobs.get_by_album_name(album).unwrap().unwrap();
    assert_eq!(saved.journal, "");
    assert_eq!(
        jobs.physical_state("old-primary").unwrap(),
        (Some(5), false)
    );
    assert_eq!(*backend.removed.lock().unwrap(), [vec!["old-shard"]]);
    assert!(backend.removed_items.lock().unwrap().is_empty());
    assert!(backend.add_media_calls.lock().unwrap().is_empty());
}

#[test]
fn resumed_repair_keeps_primary_membership_reclaimed_by_a_pending_repost() {
    let dir = TempDir::new().unwrap();
    let (path, mut backend) = seed_split_album_fixture(dir.path());
    Arc::get_mut(&mut backend).unwrap().page_size = 1;
    let db = SyncDatabase::open_existing(path).unwrap();
    let album = "Album Mẫu";
    db.albums
        .upsert_album_shard(album, 2018, 2022, "archive", true)
        .unwrap();
    let jobs = &db.repair_jobs;
    let journal = seed_primary_cleanup(&db, album, vec!["dk-2018".into(), "dk-2022".into()]);
    let mut photo = PhotoRecord::new("again", "later", PhotoStatus::Pending);
    photo.media_key = Some("mk-2018".into());
    photo.dedup_key = Some("dk-2018".into());
    photo.taken_at = Some("2025-02-01T00:00:00Z".into());
    db.photos
        .checkpoint_uploads(&[w2g_db::UploadCheckpoint {
            album_name: album,
            uid: "u1",
            photo,
        }])
        .unwrap();
    backend.collections.lock().unwrap().insert(
        "archive".into(),
        vec![mock_collection_entry("archive", "manual")],
    );
    let resume = |backend: &Arc<SplitMockBackend>| {
        repair_album_now(
            &reuse_ctx(&reuse_test_client(backend), &db),
            album,
            "resume",
        )
    };
    // The repost now belongs in the primary, so its membership also needs proof.
    backend
        .collections
        .lock()
        .unwrap()
        .get_mut("old-primary")
        .unwrap()
        .retain(|(_, key)| key != "dk-2018");
    let err = resume(&backend).unwrap_err();
    assert!(
        err.to_string().contains("Unconfirmed primary membership"),
        "{err}"
    );
    assert!(backend.removed.lock().unwrap().is_empty());
    backend
        .collections
        .lock()
        .unwrap()
        .get_mut("old-primary")
        .unwrap()
        .push(mock_collection_entry("old-primary", "mk-2018"));
    let err = resume(&backend).unwrap_err();
    assert!(
        err.to_string().contains("Unconfirmed shard membership"),
        "{err}"
    );
    assert!(backend.removed_items.lock().unwrap().is_empty());
    let saved = jobs.get_by_album_name(album).unwrap().unwrap();
    assert_eq!(saved.parsed_journal(), journal);

    Arc::get_mut(&mut backend).unwrap().ignore_removals = true;
    backend
        .collections
        .lock()
        .unwrap()
        .get_mut("archive")
        .unwrap()
        .push(mock_collection_entry("archive", "mk-2022"));
    let err = resume(&backend).unwrap_err();
    assert!(
        err.to_string().contains("Unconfirmed primary removal"),
        "{err}"
    );
    assert!(jobs.physical_state("old-primary").unwrap().1);
    let saved = jobs.get_by_album_name(album).unwrap().unwrap();
    assert_eq!(saved.parsed_journal(), journal);

    Arc::get_mut(&mut backend).unwrap().ignore_removals = false;
    resume(&backend).unwrap();
    assert_eq!(
        *backend.removed_items.lock().unwrap(),
        ["web-pid-mk-2022"; 2]
    );
    assert_eq!(
        jobs.physical_state("old-primary").unwrap(),
        (Some(5), false)
    );
}

#[test]
fn resumed_repair_keeps_the_only_copy_in_an_old_shard_after_a_rebind() {
    let dir = TempDir::new().unwrap();
    let (path, backend) = seed_split_album_fixture(dir.path());
    let db = SyncDatabase::open_existing(path).unwrap();
    let album = "Album Mẫu";
    let journal = seed_photo_only_in_old_shard(&db, &backend, album);

    let gp = reuse_test_client(&backend);
    for primary in ["new-primary", ""] {
        db.albums.set_album_id(album, primary).unwrap();
        let err = repair_album_now(&reuse_ctx(&gp, &db), album, "resume").unwrap_err();
        assert!(err.to_string().contains("primary binding"), "{err}");
        let saved = db.repair_jobs.get_by_album_name(album).unwrap().unwrap();
        assert_eq!(saved.parsed_journal(), journal);
        assert!(backend.removed.lock().unwrap().is_empty());
        assert!(backend.removed_items.lock().unwrap().is_empty());
        assert!(backend.add_media_calls.lock().unwrap().is_empty());
    }
}

#[test]
fn resumed_repair_deletes_only_verified_and_unbound_shells() {
    for verified in [false, true] {
        let dir = TempDir::new().unwrap();
        let (db_path, backend) = seed_split_album_fixture(dir.path());
        let db = SyncDatabase::open(&db_path).unwrap();
        db.albums.set_album_id("Archived", "now-bound").unwrap();
        let jobs = &db.repair_jobs;
        let job = jobs.enqueue("Album Mẫu", "test").unwrap();
        jobs.claim(job.job_id, job.generation, "seed")
            .unwrap()
            .unwrap();
        let journal = w2g_db::repair_jobs::RepairJournal {
            swap_done: true,
            superseded_shells: vec!["now-bound".to_owned(), "old-shard".to_owned()],
            superseded_shells_verified: verified,
            ..Default::default()
        };
        assert!(
            jobs.set_journal(job.job_id, "seed", job.generation, &journal)
                .unwrap()
        );
        assert!(
            jobs.fail(job.job_id, "seed", job.generation, "resume")
                .unwrap()
        );
        let gp = GPhotosClient::with_backend("auth=mock", Arc::<SplitMockBackend>::clone(&backend))
            .with_retry_sleeps(false);
        let result = repair_album_now(
            &RepairRunCtx {
                gp_client: &gp,
                db: &db,
                owner: "run",
                stop_event: None,
                threshold: 4,
                force_rebalance: false,
                force_rebuild: false,
            },
            "Album Mẫu",
            "resume",
        )
        .unwrap();
        assert!(result.is_none());
        let removed = backend.removed.lock().unwrap();
        let expected = if verified {
            vec![vec!["old-shard".to_owned()]]
        } else {
            Vec::new()
        };
        assert_eq!(*removed, expected);
        assert_eq!(*backend.removed_items.lock().unwrap(), Vec::<String>::new());
    }
}
