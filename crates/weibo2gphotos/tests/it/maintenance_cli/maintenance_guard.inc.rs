#[test]
fn cli_live_search_and_sort_order_need_both_locks() {
    let _log_guard = w2g_core::lock_mutex(LOG_TEST_LOCK);
    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let db_path = dir.path().join("state.sqlite3");
    std::fs::write(&cfg_path, "[runtime]\ndownload_ceiling = 8\n").unwrap();

    // Keep an open SyncDatabase writer AND ProcessLock active, mirroring a live sync run.
    let live_sync_db = SyncDatabase::open(&db_path).unwrap();
    live_sync_db
        .albums
        .upsert_album_entry(
            None,
            w2g_core::config_profiles::AlbumEntry::new("Alb", vec!["100".to_owned()]),
        )
        .unwrap();
    live_sync_db
        .photos
        .record_batch_sync(
            "100",
            1,
            &["p1"],
            &[],
            Some("Alb"),
            &[PostRecord::new("p1")],
        )
        .unwrap();

    let lock_path = dir.path().join(".weibo2gphotos.lock");
    let mut sync_lock = w2g_platform::lock::ProcessLock::new(&lock_path);
    sync_lock.acquire().unwrap();

    // Exclusive DB maintenance and live paired maintenance return lock contention (2).
    for blocked in [
        &["vacuum", "--json"][..],
        &["reset-account", "--uid", "100", "--mode", "wipe", "--json"][..],
        &["set-sort-order", "--json"][..],
        &["search-and-trash", "--json"][..],
        &["search-and-archive", "--json"][..],
    ] {
        let (code, payload) = run_json_cli_with_paths(dir.path(), &cfg_path, &db_path, blocked);
        assert_eq!(code, 2);
        assert_eq!(payload["ok"], false);
        assert!(payload["error"].as_str().is_some_and(|s| !s.is_empty()));
    }

    // Discovery reset and search previews stay independent of the foreground run.
    for allowed in [
        &["reset-account", "--uid", "100", "--mode", "discovery"][..],
        &["search-and-trash", "--dry-run"][..],
        &["search-and-archive", "--dry-run"][..],
    ] {
        assert_eq!(
            run_cli_with_paths(dir.path(), &cfg_path, &db_path, allowed),
            0
        );
    }

    sync_lock.release();
    live_sync_db.close();

    // Holding `.gphotos_maint.lock` blocks live search-and-trash, search-and-archive,
    // and set-sort-order with exit code 2, while dry-runs and `check-db` succeed.
    let maint_lock_path = w2g_platform::lock::resolve_gphotos_maint_lock_path(dir.path());
    let mut maint_lock = w2g_platform::lock::ProcessLock::for_resource(
        &maint_lock_path,
        w2g_platform::lock::GPHOTOS_MAINT_RESOURCE,
    );
    maint_lock.acquire().unwrap();

    for blocked in [
        &["search-and-trash", "--json"][..],
        &["search-and-archive", "--json"][..],
        &["set-sort-order", "--json"][..],
    ] {
        let (code, payload) = run_json_cli_with_paths(dir.path(), &cfg_path, &db_path, blocked);
        assert_eq!(code, 2, "expected lock contention for {blocked:?}");
        assert_eq!(payload["ok"], false);
    }

    for unblocked in [
        &["search-and-trash", "--dry-run"][..],
        &["search-and-archive", "--dry-run"][..],
        &["set-sort-order", "--dry-run"][..],
        &["check-db"][..],
    ] {
        assert_eq!(
            run_cli_with_paths(dir.path(), &cfg_path, &db_path, unblocked),
            0,
            "expected {unblocked:?} to run without .gphotos_maint.lock contention"
        );
    }
    maint_lock.release();
}

#[test]
fn restore_trash_dry_run_succeeds_without_config_toml() {
    let _log_guard = w2g_core::lock_mutex(LOG_TEST_LOCK);
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    drop(SyncDatabase::open(&db_path).unwrap());
    let missing_cfg = dir.path().join("nonexistent-config.toml");

    let (ok_code, ok_json, _) = run_json_cli([
        "weibo2gphotos",
        "--home",
        dir.path().to_str().unwrap(),
        "--config",
        missing_cfg.to_str().unwrap(),
        "--db",
        db_path.to_str().unwrap(),
        "restore-trash",
        "--keyword",
        "poster",
        "--keyword",
        "Books & magazines",
        "--dry-run",
        "--json",
    ]);
    assert_eq!(ok_code, 0);
    assert_eq!(ok_json["ok"], true);
    assert_eq!(ok_json["dry_run"], true);
    assert_eq!(ok_json["restored"], 0);
    assert_eq!(ok_json["keywords"], json!(["poster", "Books & magazines"]));

    let (bad_code, bad_json, _) = run_json_cli([
        "weibo2gphotos",
        "--home",
        dir.path().to_str().unwrap(),
        "--config",
        missing_cfg.to_str().unwrap(),
        "--db",
        db_path.to_str().unwrap(),
        "restore-trash",
        "--keyword",
        "   ",
        "--dry-run",
        "--json",
    ]);
    assert_ne!(bad_code, 0);
    assert_eq!(bad_json["ok"], false);
    assert!(bad_json["error"].as_str().is_some_and(|s| !s.is_empty()));
}
