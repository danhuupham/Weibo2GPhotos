fn seed_multi_year_cli_workspace() -> (TempDir, std::path::PathBuf, std::path::PathBuf) {
    use w2g_core::config_profiles::AlbumEntry;
    use w2g_core::datetime::display_year_start_unix_secs;

    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let db_path = dir.path().join("state.sqlite3");
    std::fs::write(&cfg_path, "[runtime]\ndownload_ceiling = 8\n").unwrap();

    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("ArtistSmall", vec!["100".to_owned()]))
        .unwrap();
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("ArtistBig", vec!["200".to_owned()]))
        .unwrap();
    db.albums
        .set_album_id("ArtistBig", "gp-big-primary")
        .unwrap();

    let mut records = Vec::new();
    let mut posts = Vec::new();
    let mut post_ids = Vec::new();
    for (idx, (pid, year)) in [
        ("p1", 2018),
        ("p2", 2020),
        ("p3", 2022),
        ("p4", 2024),
        ("p5", 2024),
        ("p6", 2025),
    ]
    .into_iter()
    .enumerate()
    {
        let mut rec = PhotoRecord::new(pid, format!("post_{idx}"), PhotoStatus::Uploaded);
        rec.taken_ts = Some(display_year_start_unix_secs(year).unwrap() as f64 + 60.0);
        rec.media_key = Some(format!("mk_{pid}"));
        rec.dedup_key = Some(format!("dk_{pid}"));
        records.push(rec);
        posts.push(PostRecord::new(format!("post_{idx}")));
        post_ids.push(format!("post_{idx}"));
    }
    db.photos
        .record_batch_sync("200", 1, &post_ids, &records, Some("ArtistBig"), &posts)
        .unwrap();
    (dir, cfg_path, db_path)
}

#[test]
fn cli_album_shards_and_split_json_dry_run_and_lock_contention() {
    use w2g_platform::lock::ProcessLock;

    let _log_guard = w2g_core::lock_mutex(LOG_TEST_LOCK);
    let (dir, cfg_path, db_path) = seed_multi_year_cli_workspace();

    // 1. `album shards --min-uploaded 2 --by-year --json` filters out ArtistSmall and includes year breakdown.
    let (shards_code, shards_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &[
            "album",
            "shards",
            "--min-uploaded",
            "2",
            "--by-year",
            "--json",
        ],
    );
    assert_eq!(
        (
            shards_code,
            &shards_json["ok"],
            &shards_json["split_threshold"],
            &shards_json["hard_limit"],
            &shards_json["count"],
            &shards_json["albums"][0]["album_name"],
            &shards_json["albums"][0]["total_uploaded"],
            &shards_json["albums"][0]["primary_uploaded"],
            shards_json["albums"][0]["years"].as_array().unwrap().len(),
        ),
        (
            0,
            &json!(true),
            &json!(18_000),
            &json!(20_000),
            &json!(1),
            &json!("ArtistBig"),
            &json!(6),
            &json!(6),
            5,
        )
    );

    // 2. `album shards --album ArtistSmall --json` returns ArtistSmall with 0 uploaded photos.
    let (small_code, small_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["album", "shards", "--album", "ArtistSmall", "--json"],
    );
    assert_eq!(small_code, 0);
    assert_eq!(small_json["count"], 1);
    assert_eq!(small_json["albums"][0]["album_name"], "ArtistSmall");
    assert_eq!(small_json["albums"][0]["total_uploaded"], 0);

    // 3. `album split --threshold 4 --dry-run --json` plans shard `ArtistBig 2018–2020` (pack target 2/3) without mutating DB.
    let (dry_code, dry_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["album", "split", "--threshold", "4", "--dry-run", "--json"],
    );
    assert_eq!(dry_code, 0);
    assert_eq!(dry_json["ok"], true);
    assert_eq!(dry_json["dry_run"], true);
    assert_eq!(dry_json["planned_count"], 1);
    assert_eq!(dry_json["split_count"], 0);
    assert_eq!(
        dry_json["plans"][0]["new_shards"][0]["title"],
        "ArtistBig 2018\u{2013}2020"
    );
    // The primary is reconciled in place and never planned for removal.
    assert_eq!(dry_json["plans"][0]["removed_album_ids"], json!([]));

    // 4. `album shards --album Unknown --json` rejects unknown album even when state DB is absent.
    let absent_db = dir.path().join("absent_shards.sqlite3");
    let (unknown_code, unknown_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &absent_db,
        &["album", "shards", "--album", "Unknown", "--json"],
    );
    assert_eq!(unknown_code, 1);
    assert_eq!(unknown_json["ok"], false);
    assert!(
        unknown_json["error"]
            .as_str()
            .is_some_and(|s| s.contains("Unknown album(s): Unknown"))
    );

    // 5. Live `album split` returns exit code 2 on `.weibo2gphotos.lock` contention.
    let lock_path = dir.path().join(".weibo2gphotos.lock");
    let mut held_lock = ProcessLock::new(&lock_path);
    held_lock.acquire().unwrap();
    let (busy_code, busy_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["album", "split", "--threshold", "4", "--json"],
    );
    held_lock.release();
    assert_eq!(busy_code, 2);
    assert_eq!(busy_json["ok"], false);
}

#[test]
fn cli_album_split_rebalance_rebuild_preview_scoped_to_album() {
    let _log_guard = w2g_core::lock_mutex(LOG_TEST_LOCK);
    let (dir, cfg_path, db_path) = seed_multi_year_cli_workspace();
    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums
        .upsert_album_shard("ArtistBig", 2018, 2022, "gp-big-shard", true)
        .unwrap();
    drop(db);

    let preview = |extra: &[&str]| {
        let mut args = vec![
            "album",
            "split",
            "--album",
            "ArtistBig",
            "--threshold",
            "10",
            "--dry-run",
            "--json",
        ];
        args.extend_from_slice(extra);
        run_json_cli_with_paths(dir.path(), &cfg_path, &db_path, &args)
    };

    // Ordinary `--rebalance` with no new ranges plans nothing (no collapse
    // without explicit `--rebuild`).
    let (rebal_code, rebal_json) = preview(&["--rebalance"]);
    assert_eq!(rebal_code, 0);
    assert_eq!(rebal_json["ok"], true);
    assert_eq!(rebal_json["rebalance"], true);
    assert_eq!(rebal_json["planned_count"], 0);
    assert_eq!(rebal_json["plans"], json!([]));

    // `--rebalance --rebuild` forces the merge-back preview for ArtistBig only.
    let (forced_code, forced_json) = preview(&["--rebalance", "--rebuild"]);
    assert_eq!(forced_code, 0);
    assert_eq!(forced_json["ok"], true);
    assert_eq!(forced_json["rebalance"], true);
    assert_eq!(forced_json["planned_count"], 1);
    assert_eq!(forced_json["plans"][0]["album_name"], "ArtistBig");
    assert_eq!(
        forced_json["plans"][0]["new_shards"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        forced_json["plans"][0]["removed_album_ids"],
        json!(["gp-big-shard"])
    );

    // `--rebuild` alone retains plain split eligibility (no collapse plan here).
    let (rebuild_code, rebuild_json) = preview(&["--rebuild"]);
    assert_eq!(rebuild_code, 0);
    assert_eq!(rebuild_json["ok"], true);
    assert_eq!(rebuild_json["rebalance"], false);
    assert_eq!(rebuild_json["planned_count"], 0);
    assert_eq!(rebuild_json["plans"], json!([]));
}
