fn seed_reuse_album(dir: &Path) -> Arc<SyncDatabase> {
    use w2g_core::datetime::display_year_start_unix_secs;

    let (_settings, db) =
        temp_settings_and_db(dir, vec![("BigAlbReuse".to_owned(), vec!["u1".to_owned()])]);
    db.albums
        .set_album_id("BigAlbReuse", "orig-primary")
        .unwrap();
    let mut records = Vec::new();
    for (year, prefix, count) in [(2022, "22", 600), (2023, "23", 600), (2025, "25", 10)] {
        let ts = display_year_start_unix_secs(year).unwrap() as f64 + 100.0;
        for i in 0..count {
            let mut rec = PhotoRecord::new(
                format!("p{prefix}_{i}"),
                format!("post{prefix}"),
                PhotoStatus::Uploaded,
            );
            rec.taken_ts = Some(ts + f64::from(i));
            rec.media_key = Some(format!("mk-{prefix}-{i}"));
            rec.dedup_key = Some(format!("dk-{prefix}-{i}"));
            records.push(rec);
        }
    }
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post22", "post23", "post25"],
            &records,
            Some("BigAlbReuse"),
            &[
                PostRecord::new("post22"),
                PostRecord::new("post23"),
                PostRecord::new("post25"),
            ],
        )
        .unwrap();
    db
}

fn reuse_test_client(backend: &Arc<SplitMockBackend>) -> GPhotosClient {
    backend
        .collections
        .lock()
        .unwrap()
        .insert("orig-primary".to_owned(), Vec::new());
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<SplitMockBackend>::clone(backend);
    GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false)
}

fn reuse_ctx<'a>(gp: &'a GPhotosClient, db: &'a SyncDatabase) -> RepairRunCtx<'a> {
    RepairRunCtx {
        gp_client: gp,
        db,
        owner: "test-owner",
        stop_event: None,
        threshold: 510,
        force_rebalance: false,
        force_rebuild: false,
    }
}

/// Pass 1 against the reuse fixture: the 2022 shard fills, the 2023 shard's
/// second chunk exhausts retries. Returns the filled 2022 shell id.
fn run_failing_first_pass(db: &SyncDatabase, backend: &Arc<SplitMockBackend>) -> String {
    backend.add_media_results.lock().unwrap().extend([
        Ok(()),
        Err(RpcError::HttpStatus {
            status: 404,
            url: String::new(),
            body: String::new(),
            retry_after: None,
        }),
        Err(RpcError::HttpStatus {
            status: 404,
            url: String::new(),
            body: String::new(),
            retry_after: None,
        }),
        Err(RpcError::HttpStatus {
            status: 404,
            url: String::new(),
            body: String::new(),
            retry_after: None,
        }),
    ]);
    let gp = reuse_test_client(backend);
    let err = repair_album_now(&reuse_ctx(&gp, db), "BigAlbReuse", "test").unwrap_err();
    assert!(err.to_string().contains("404"), "err={err}");
    let created = backend.created.lock().unwrap();
    assert_eq!(created.len(), 2, "created={created:?}");
    created[0].1.clone()
}

#[test]
fn album_repair_reuses_filled_shell_from_failed_pass() {
    let dir = TempDir::new().unwrap();
    let db = seed_reuse_album(dir.path());
    let backend = Arc::new(SplitMockBackend::new());
    let filled_id = run_failing_first_pass(&db, &backend);
    let (first_title, second_title, removed_first_pass) = {
        let created = backend.created.lock().unwrap();
        (
            created[0].0.clone(),
            created[1].0.clone(),
            backend.removed.lock().unwrap().clone(),
        )
    };
    assert_eq!(first_title, "BigAlbReuse 2022");
    assert_eq!(second_title, "BigAlbReuse 2023");
    // Only the in-flight 2023 shell was deleted; the filled 2022 shell survives.
    assert_eq!(
        removed_first_pass,
        vec![vec![backend.created.lock().unwrap()[1].1.clone()]]
    );
    let journal = db
        .repair_jobs
        .get_by_album_name("BigAlbReuse")
        .unwrap()
        .unwrap()
        .parsed_journal();
    assert_eq!(journal.created_shard_shells.len(), 1);
    assert_eq!(journal.created_shard_shells[0].start_year, 2022);
    assert_eq!(journal.created_shard_shells[0].album_id, filled_id);

    let gp = reuse_test_client(&backend);
    let done = repair_album_now(&reuse_ctx(&gp, &db), "BigAlbReuse", "test")
        .unwrap()
        .expect("second pass completes the split");
    assert_eq!(done.album_name, "BigAlbReuse");

    let created = backend.created.lock().unwrap();
    let titles: Vec<&str> = created.iter().map(|c| c.0.as_str()).collect();
    assert_eq!(
        titles,
        ["BigAlbReuse 2022", "BigAlbReuse 2023", "BigAlbReuse 2023"],
        "the filled 2022 shell must be reused, not re-created"
    );
    let shards = db.albums.get_album_shards("BigAlbReuse").unwrap();
    let by_start: HashMap<i32, String> = shards
        .iter()
        .map(|s| (s.start_year, s.album_id.clone()))
        .collect();
    assert_eq!(by_start[&2022], filled_id);
    assert_eq!(by_start[&2023], created[2].1);
}

#[test]
fn album_repair_deletes_journal_shell_with_count_mismatch() {
    let dir = TempDir::new().unwrap();
    let db = seed_reuse_album(dir.path());
    let backend = Arc::new(SplitMockBackend::new());
    let filled_id = run_failing_first_pass(&db, &backend);
    db.repair_jobs
        .set_physical_count(&filled_id, 599, false)
        .unwrap();

    let gp = reuse_test_client(&backend);
    repair_album_now(&reuse_ctx(&gp, &db), "BigAlbReuse", "test")
        .unwrap()
        .expect("second pass completes with a rebuilt 2022 shard");

    let created = backend.created.lock().unwrap();
    let titles: Vec<&str> = created.iter().map(|c| c.0.as_str()).collect();
    assert_eq!(
        titles,
        [
            "BigAlbReuse 2022",
            "BigAlbReuse 2023",
            "BigAlbReuse 2022",
            "BigAlbReuse 2023",
        ]
    );
    let removed_flat: Vec<String> = backend
        .removed
        .lock()
        .unwrap()
        .iter()
        .flatten()
        .cloned()
        .collect();
    assert!(
        removed_flat.contains(&filled_id),
        "removed={removed_flat:?}"
    );
    let shards = db.albums.get_album_shards("BigAlbReuse").unwrap();
    let by_start: HashMap<i32, String> = shards
        .iter()
        .map(|s| (s.start_year, s.album_id.clone()))
        .collect();
    assert_eq!(by_start[&2022], created[2].1);
}

#[test]
fn album_repair_deletes_old_format_journal_shell() {
    use w2g_db::repair_jobs::RepairJournal;

    let dir = TempDir::new().unwrap();
    let db = seed_reuse_album(dir.path());
    let backend = Arc::new(SplitMockBackend::new());
    backend
        .collections
        .lock()
        .unwrap()
        .insert("orphan-old".to_owned(), Vec::new());
    db.repair_jobs
        .set_physical_count("orphan-old", 600, false)
        .unwrap();

    // This other album acquired a shell once referenced by the aborted repair.
    db.albums
        .upsert_album_entry(
            None,
            w2g_core::config_profiles::AlbumEntry::new("OtherBound", vec!["u2".to_owned()]),
        )
        .unwrap();
    db.albums.set_album_id("OtherBound", "now-bound").unwrap();
    assert!(
        db.albums
            .conflicting_album_binding("now-bound", None)
            .unwrap()
            .is_some()
    );
    backend.collections.lock().unwrap().insert(
        "now-bound".to_owned(),
        vec![mock_collection_entry("now-bound", "mk-keep")],
    );

    // Seed an old-format journal (ids only, no range metadata) under a claim.
    let job = db.repair_jobs.enqueue("BigAlbReuse", "test").unwrap();
    let claimed = db
        .repair_jobs
        .claim(job.job_id, job.generation, "test-owner")
        .unwrap()
        .unwrap();
    db.repair_jobs
        .set_journal(
            claimed.job_id,
            "test-owner",
            claimed.generation,
            &RepairJournal {
                created_shells: vec!["orphan-old".to_owned(), "now-bound".to_owned()],
                ..RepairJournal::default()
            },
        )
        .unwrap();
    db.repair_jobs
        .fail(claimed.job_id, "test-owner", claimed.generation, "seed")
        .unwrap();

    let gp = reuse_test_client(&backend);
    repair_album_now(&reuse_ctx(&gp, &db), "BigAlbReuse", "test")
        .unwrap()
        .expect("pass completes with a fresh rebuild");

    let removed_flat: Vec<String> = backend
        .removed
        .lock()
        .unwrap()
        .iter()
        .flatten()
        .cloned()
        .collect();
    assert!(
        removed_flat.contains(&"orphan-old".to_owned()),
        "old-format journal shells take the delete path; removed={removed_flat:?}"
    );
    assert!(
        !removed_flat.contains(&"now-bound".to_owned()),
        "repair must not delete a shell now bound to another album; removed={removed_flat:?}"
    );
    assert_eq!(
        db.albums.get_album_id("OtherBound").unwrap().as_deref(),
        Some("now-bound")
    );
    let created = backend.created.lock().unwrap();
    let titles: Vec<&str> = created.iter().map(|c| c.0.as_str()).collect();
    assert_eq!(titles, ["BigAlbReuse 2022", "BigAlbReuse 2023"]);
}
