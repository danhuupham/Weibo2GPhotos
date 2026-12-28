#[test]
fn cli_cover_subcommands_emit_consistent_json_schemas() {
    let _log_guard = w2g_core::lock_mutex(LOG_TEST_LOCK);
    let (dir, cfg_path, db_path) = seed_operational_json_workspace();

    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums.set_cover_pick("200", "pid1").unwrap();
    db.close();

    let (cand_code, cand_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["set-covers", "--dry-run", "--json"],
    );
    assert_eq!(cand_code, 0);
    assert_eq!(cand_json["ok"], true);
    assert_eq!(cand_json["planned"].as_array().unwrap().len(), 1);
    assert_eq!(cand_json["planned"][0]["album_name"], "AlbHigh");
}

#[test]
fn cli_set_covers_reports_skipped_applied_pick_and_force_overrides() {
    let _log_guard = w2g_core::lock_mutex(LOG_TEST_LOCK);
    let (dir, cfg_path, db_path) = seed_operational_json_workspace();

    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums.set_cover_pick("200", "pid1").unwrap();
    let snapshot = db
        .albums
        .list_covers(None)
        .unwrap()
        .into_iter()
        .find(|row| row.pid == "pid1")
        .expect("seeded pick");
    assert!(
        db.albums
            .mark_cover_applied(&snapshot, "gp-aid-high", "mk1")
            .unwrap()
    );
    drop(db);

    let (code, json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["set-covers", "--dry-run", "--json"],
    );
    assert_eq!(code, 0);
    assert_eq!(json["planned"].as_array().unwrap().len(), 1);
    assert_eq!(json["skipped"].as_array().unwrap().len(), 1);
    assert_eq!(json["skipped"][0]["album_name"], "AlbHigh");

    let (code, json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["set-covers", "--dry-run", "--force", "--json"],
    );
    assert_eq!(code, 0);
    assert_eq!(json["planned"].as_array().unwrap().len(), 1);
    assert_eq!(json["skipped"].as_array().unwrap().len(), 0);

    let home_str = dir.path().to_string_lossy();
    let cfg_str = cfg_path.to_string_lossy();
    let db_str = db_path.to_string_lossy();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_with_args_io(
        [
            "weibo2gphotos",
            "--home",
            home_str.as_ref(),
            "--config",
            cfg_str.as_ref(),
            "--db",
            db_str.as_ref(),
            "set-covers",
            "--dry-run",
        ],
        &mut out,
        &mut err,
    );
    assert_eq!(code, 0);
    let stdout = String::from_utf8(out).unwrap();
    assert!(
        stdout.contains("Skipped 1 already-applied cover(s)."),
        "unexpected stdout: {stdout}"
    );
    assert!(!stdout.contains("[dry-run] AlbHigh"), "stdout: {stdout}");
}

#[test]
fn cli_gphotos_maintenance_subcommands_emit_consistent_json_schemas() {
    let _log_guard = w2g_core::lock_mutex(LOG_TEST_LOCK);
    let (dir, cfg_path, db_path) = seed_operational_json_workspace();

    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums.set_cover_pick("200", "pid1").unwrap();
    db.close();
    let (covers_code, covers_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["set-covers", "--dry-run", "--json"],
    );
    assert_eq!(covers_code, 0);
    assert_eq!(covers_json["ok"], true);
    assert_eq!(covers_json["dry_run"], true);
    assert_eq!(covers_json["no_matching_albums"], false);
    assert_eq!(covers_json["planned"].as_array().unwrap().len(), 1);
    assert_eq!(covers_json["planned"][0]["album_name"], "AlbHigh");

    let (order_code, order_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["set-sort-order", "--dry-run", "--json"],
    );
    assert_eq!(order_code, 0);
    assert_eq!(order_json["ok"], true);
    assert_eq!(order_json["dry_run"], true);
    assert_eq!(order_json["targets"].as_array().unwrap().len(), 1);
    assert_eq!(order_json["targets"][0]["album_name"], "AlbHigh");

    let (trash_code, trash_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &[
            "search-and-trash",
            "--album",
            "AlbHigh",
            "--exclude-album",
            "AlbLow",
            "--dry-run",
            "--json",
        ],
    );
    assert_eq!(trash_code, 0);
    assert_eq!(trash_json["ok"], true);
    assert_eq!(trash_json["dry_run"], true);
    assert_eq!(trash_json["sources_checked"], 0);
    assert_eq!(trash_json["trashed"], 0);

    let (archive_code, archive_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["search-and-archive", "--dry-run", "--json"],
    );
    assert_eq!(archive_code, 0);
    assert_eq!(archive_json["ok"], true);
    assert_eq!(archive_json["dry_run"], true);
    assert_eq!(archive_json["sources_checked"], 0);
    assert_eq!(archive_json["archived"], 0);

    let (bad_album_code, bad_album_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &[
            "search-and-archive",
            "--album",
            "UnknownAlbum",
            "--dry-run",
            "--json",
        ],
    );
    assert_eq!(bad_album_code, 1);
    assert_eq!(bad_album_json["ok"], false);
    assert!(
        bad_album_json["error"]
            .as_str()
            .unwrap_or_default()
            .contains("not found in configured albums")
    );
}
