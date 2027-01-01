fn seed_photo_cli_workspace() -> (TempDir, std::path::PathBuf, std::path::PathBuf) {
    let (dir, cfg_path, db_path) = seed_operational_json_workspace();
    let db = SyncDatabase::open(&db_path).unwrap();

    let mut trashed = PhotoRecord::new("pid_trashed", "p_tr", PhotoStatus::Trashed);
    trashed.dedup_key = Some("dk_tr".to_owned());
    trashed.last_error = Some("manual".to_owned());
    let mut dup_pid_u1 = PhotoRecord::new("pid_shared", "p1", PhotoStatus::Uploaded);
    dup_pid_u1.dedup_key = Some("dk_sh_1".to_owned());
    let noface = PhotoRecord::new("pid_nf", "p_tr", PhotoStatus::NoFace);
    db.photos
        .record_batch_sync(
            "200",
            2,
            &["p_tr", "p1"],
            &[trashed, dup_pid_u1, noface],
            Some("AlbHigh"),
            &[PostRecord::new("p_tr")],
        )
        .unwrap();

    let mut dup_pid_u2 = PhotoRecord::new("pid_shared", "p_low", PhotoStatus::Uploaded);
    dup_pid_u2.dedup_key = Some("dk_sh_2".to_owned());
    db.photos
        .record_batch_sync(
            "100",
            1,
            &["p_low"],
            &[dup_pid_u2],
            Some("AlbLow"),
            &[PostRecord::new("p_low")],
        )
        .unwrap();
    drop(db);
    (dir, cfg_path, db_path)
}

#[test]
fn output_flags_conflict_on_reports_and_are_unknown_on_fixed_format_commands() {
    use clap::error::ErrorKind;

    fn check(command: &clap::Command, path: &[&str]) {
        for child in command.get_subcommands() {
            let mut args = path.to_vec();
            args.push(child.get_name());
            if child.has_subcommands() {
                check(child, &args);
            } else if matches!(
                args.as_slice(),
                ["weibo2gphotos", "app" | "mcp"] | ["weibo2gphotos", "skills", "show" | "guide"]
            ) {
                for flag in ["--json", "--toon"] {
                    let err = Cli::try_parse_from(args.iter().copied().chain([flag])).unwrap_err();
                    assert_eq!(err.kind(), ErrorKind::UnknownArgument, "{args:?} {flag}");
                }
            } else {
                args.extend(["--json", "--toon"]);
                let err = Cli::try_parse_from(&args).unwrap_err();
                assert_eq!(err.kind(), ErrorKind::ArgumentConflict, "{args:?}");
            }
        }
    }

    check(&Cli::command(), &["weibo2gphotos"]);
}

#[test]
fn toon_reports_match_json_and_keep_exit_codes() {
    use w2g_platform::lock::ProcessLock;

    let _log_guard = w2g_core::lock_mutex(LOG_TEST_LOCK);
    let (dir, _, _) = seed_photo_cli_workspace();
    let home = dir.path().to_str().unwrap();
    let mut lock = ProcessLock::new(dir.path().join(".weibo2gphotos.lock"));
    lock.acquire().unwrap();
    for (args, expected_code) in [
        (vec!["photo", "list", "--post-id", "p1"], 0),
        (vec!["album", "list", "--limit", "1"], 0),
        (vec!["stats"], 0),
        (vec!["status"], 0),
        (vec!["auth", "status"], 0),
        (vec!["photo", "show", "--pid", "pid_shared"], 1),
        (vec!["find-uid"], 1),
        (vec!["stop"], 1),
        (vec!["sync", "--dry-run"], 2),
    ] {
        let argv = ["weibo2gphotos", "--home", home]
            .into_iter()
            .chain(args.iter().copied());
        let (json_code, json, stderr) = run_json_cli(argv.clone().chain(["--json"]));
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_with_args_io(argv.chain(["--toon"]), &mut out, &mut err);
        assert_eq!(code, expected_code, "{args:?}");
        assert_eq!(code, json_code);
        assert_eq!(String::from_utf8(err).unwrap(), stderr, "{args:?}");
        let text = String::from_utf8(out).unwrap();
        assert!(text.ends_with('\n'));
        let decoded: Value = toon_format::decode_strict(&text).unwrap();
        if args.starts_with(&["photo", "list"]) {
            assert!(text.contains("items[2]{uid,pid,post_id,"));
            assert_eq!(decoded["items"][0]["uid"], "200");
            // TOON writes whole-valued floats as integers.
            assert_eq!(text.trim_end(), toon_format::encode_default(&json).unwrap());
        } else {
            assert_eq!(decoded, json, "{args:?}");
        }
    }
}

#[test]
fn photo_not_found_reports_do_not_misdiagnose_missing_database() {
    let dir = TempDir::new().unwrap();
    let home = dir.path().to_str().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    let assert_error = |extra: &[&str], expected: &str, message: &str| {
        let argv = ["weibo2gphotos", "--home", home]
            .into_iter()
            .chain(extra.iter().copied());
        let (code, json, stderr) = run_json_cli(argv.clone().chain(["--json"]));
        assert_eq!(code, 1);
        assert!(stderr.is_empty(), "{stderr}");
        assert_eq!(json["ok"], false);
        assert_eq!(json["code"], expected);
        assert!(json["error"].as_str().unwrap().contains(message), "{json}");
        if expected != "database_not_found" {
            assert!(
                !json["error"]
                    .as_str()
                    .unwrap()
                    .contains("State database not found")
            );
        }
        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(
            run_with_args_io(argv.chain(["--toon"]), &mut out, &mut err),
            1
        );
        assert!(err.is_empty());
        assert_eq!(
            toon_format::decode_strict::<Value>(std::str::from_utf8(&out).unwrap()).unwrap(),
            json
        );
    };

    assert_error(
        &["photo", "show", "--pid", "missing"],
        "database_not_found",
        "State database not found",
    );
    assert!(!db_path.exists());
    drop(SyncDatabase::open(&db_path).unwrap());
    assert_error(
        &["photo", "show", "--pid", "missing"],
        "photo_not_found",
        "Photo PID not found",
    );
    assert_error(
        &["photo", "show", "--uid", "123", "--pid", "missing"],
        "photo_not_found",
        "Photo 123:missing not found",
    );
    let preview = dir.path().join("never-created.jpg");
    assert_error(
        &[
            "photo",
            "preview",
            "--uid",
            "123",
            "--pid",
            "missing",
            "--file",
            preview.to_str().unwrap(),
        ],
        "photo_not_found",
        "Photo 123:missing not found",
    );
    assert!(!dir.path().join("never-created.jpg").exists());
    assert_error(
        &["reset-account", "--uid", "123", "--dry-run"],
        "record_not_found",
        "Account UID(s) not found",
    );
}

#[test]
fn photo_list_brief_projects_only_identity_and_status_with_the_same_page() {
    let _log_guard = w2g_core::lock_mutex(LOG_TEST_LOCK);
    let (dir, _, _) = seed_photo_cli_workspace();
    let run = |filters: &[&str], flags: &[&str]| {
        let args = [
            "weibo2gphotos",
            "--home",
            dir.path().to_str().unwrap(),
            "photo",
            "list",
        ];
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = run_with_args_io(
            args.into_iter()
                .chain(filters.iter().copied())
                .chain(flags.iter().copied()),
            &mut stdout,
            &mut stderr,
        );
        assert!(stderr.is_empty());
        (code, String::from_utf8(stdout).unwrap())
    };
    for filters in [
        &["--status", "trashed"][..],
        &["--per-page", "2", "--page", "2"][..],
        &["--post-id", "not_a_real_post"][..],
    ] {
        let (code, full) = run(filters, &["--json"]);
        assert_eq!(code, 0);
        let mut expected: Value = serde_json::from_str(&full).unwrap();
        let items = expected["items"].as_array_mut().unwrap();
        if filters[0] != "--post-id" {
            assert!(!items.is_empty());
        } else {
            assert!(items.is_empty());
        }
        for item in items {
            assert!(item.get("last_error").is_some());
            *item = json!({"uid": item["uid"], "pid": item["pid"], "status": item["status"]});
        }
        for format in ["--json", "--toon"] {
            let (code, brief) = run(filters, &["--brief", format]);
            assert_eq!(code, 0);
            let value: Value = if format == "--json" {
                serde_json::from_str(&brief).unwrap()
            } else {
                toon_format::decode_strict(&brief).unwrap()
            };
            assert_eq!(value, expected);
        }
    }

    let (code, text) = run(&["--status", "trashed"], &["--brief"]);
    assert_eq!(code, 0);
    assert!(text.contains("200:pid_trashed  [trashed]"));
    assert!(!text.contains("note="));
    for format in ["--json", "--toon"] {
        let (full_code, full_error) = run(&["--db", "not-a-database"], &[format]);
        assert_ne!(full_code, 0);
        assert_eq!(
            run(&["--db", "not-a-database"], &["--brief", format]),
            (full_code, full_error)
        );
    }
}

#[test]
fn cli_photo_list_and_show_emit_agent_friendly_json() {
    let _log_guard = w2g_core::lock_mutex(LOG_TEST_LOCK);
    let (dir, cfg_path, db_path) = seed_photo_cli_workspace();

    let (list_code, list_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["photo", "list", "--post-id", "p1", "--json"],
    );
    assert_eq!(list_code, 0);
    assert_eq!(list_json["ok"], true);
    assert_eq!(list_json["total"], 2);

    let (show_code, show_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["photo", "show", "--pid", "pid1", "--json"],
    );
    assert_eq!(show_code, 0);
    assert_eq!(show_json["ok"], true);
    assert_eq!(show_json["photo"]["pid"], "pid1");
    assert_eq!(show_json["weibo_url"], "https://m.weibo.cn/detail/p1");

    let (amb_code, amb_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["photo", "show", "--pid", "pid_shared", "--json"],
    );
    assert_eq!(amb_code, 1);
    assert_eq!(amb_json["ok"], false);
    assert!(
        amb_json["error"]
            .as_str()
            .unwrap_or_default()
            .contains("multiple UIDs")
    );

    let (disamb_code, disamb_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &[
            "photo",
            "show",
            "--pid",
            "pid_shared",
            "--uid",
            "100",
            "--json",
        ],
    );
    assert_eq!(disamb_code, 0);
    assert_eq!(disamb_json["photo"]["uid"], "100");
}

#[test]
fn cli_photo_set_cover_resolves_album_and_writes_db() {
    let _log_guard = w2g_core::lock_mutex(LOG_TEST_LOCK);
    let (dir, cfg_path, db_path) = seed_operational_json_workspace();

    let (code, json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["photo", "set-cover", "--pid", "pid1", "--json"],
    );
    assert_eq!(code, 0);
    assert_eq!(json["ok"], true);
    assert_eq!(json["album_name"], "AlbHigh");
    assert_eq!(json["media_key"], "mk1");
    let covers = ReadOnlyDb::open(&db_path)
        .unwrap()
        .query_album_covers(None)
        .unwrap();
    assert_eq!(covers.len(), 1);
    assert_eq!(covers[0].pid, "pid1");
    assert_eq!(covers[0].media_key, "mk1");

    let (missing_code, missing_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["photo", "set-cover", "--pid", "no_such_pid", "--json"],
    );
    assert_eq!(missing_code, 1);
    assert_eq!(missing_json["ok"], false);
}

#[test]
fn cli_photo_actions_dry_run_previews_and_validation() {
    let _log_guard = w2g_core::lock_mutex(LOG_TEST_LOCK);
    let (dir, cfg_path, db_path) = seed_photo_cli_workspace();

    let (trash_dry_code, trash_dry_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &[
            "photo",
            "trash",
            "--pid",
            "pid1,pid_trashed,pid_nf",
            "--target",
            "100:pid_shared",
            "--dry-run",
            "--json",
        ],
    );
    assert_eq!(trash_dry_code, 0);
    assert_eq!(trash_dry_json["ok"], true);
    assert_eq!(trash_dry_json["dry_run"], true);
    assert_eq!(trash_dry_json["eligible"], 2);
    assert_eq!(trash_dry_json["skipped"], 2);
    assert_eq!(trash_dry_json["failed"], 0);

    let (nf_code, nf_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &[
            "photo",
            "archive",
            "--pid",
            "missing_pid",
            "--dry-run",
            "--json",
        ],
    );
    assert_eq!(nf_code, 1);
    assert_eq!(nf_json["ok"], false);
    assert_eq!(nf_json["failed"], 1);

    let (rest_code, rest_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &[
            "photo",
            "restore",
            "--post-id",
            "p_tr",
            "--dry-run",
            "--json",
        ],
    );
    assert_eq!(rest_code, 0);
    assert_eq!(rest_json["eligible"], 1);
    assert_eq!(rest_json["skipped"], 1);

    let (unarch_code, unarch_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["photo", "unarchive", "--pid", "pid1", "--dry-run", "--json"],
    );
    assert_eq!(unarch_code, 0);
    assert_eq!(unarch_json["ok"], true);
    assert_eq!(unarch_json["eligible"], 1);

    let (empty_code, empty_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["photo", "trash", "--dry-run", "--json"],
    );
    assert_eq!(empty_code, 1);
    assert_eq!(empty_json["ok"], false);
}

#[test]
fn cli_rebuild_indexes_and_photo_list_oldest_score() {
    let _log_guard = w2g_core::lock_mutex(LOG_TEST_LOCK);
    let (dir, cfg_path, db_path) = seed_photo_cli_workspace();

    let (rb_code, rb_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["rebuild-indexes", "--json"],
    );
    assert_eq!(rb_code, 0);
    assert_eq!(rb_json["ok"], true);
    assert!(rb_json["photos_indexed"].as_u64().unwrap_or(0) >= 1);

    let (old_code, old_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["photo", "list", "--order", "oldest", "--json"],
    );
    assert_eq!(old_code, 0);
    assert_eq!(old_json["ok"], true);

    let (score_code, score_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["photo", "list", "--order", "score", "--json"],
    );
    assert_eq!(score_code, 0);
    assert_eq!(score_json["ok"], true);
}

#[test]
fn cli_album_list_emit_agent_friendly_filter_and_limit() {
    let (dir, cfg_path, db_path) = seed_operational_json_workspace();

    for (filter, expected) in [("alb", 2), ("ALB", 2), ("00", 2), ("high", 1)] {
        let (code, json) = run_json_cli_with_paths(
            dir.path(),
            &cfg_path,
            &db_path,
            &["album", "list", "--filter", filter, "--json"],
        );
        assert_eq!(code, 0);
        assert_eq!(json["total"], expected);
        assert_eq!(json["count"], expected);
        assert!(
            json["albums"]
                .as_array()
                .is_some_and(|albums| albums.len() == expected)
        );
    }

    for (limit, expected) in [(1, 1), (0, 0)] {
        let (code, json) = run_json_cli_with_paths(
            dir.path(),
            &cfg_path,
            &db_path,
            &["album", "list", "--limit", &limit.to_string(), "--json"],
        );
        assert_eq!(code, 0);
        assert_eq!(json["total"], 2);
        assert_eq!(json["count"], expected);
        assert!(
            json["albums"]
                .as_array()
                .is_some_and(|albums| albums.len() == expected)
        );
    }

    let (code, json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["album", "list", "--filter", "alb", "--limit", "1", "--json"],
    );
    assert_eq!(code, 0);
    assert_eq!(json["total"], 2);
    assert_eq!(json["count"], 1);

    let home = dir.path().to_string_lossy();
    let cfg = cfg_path.to_string_lossy();
    let db = db_path.to_string_lossy();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_with_args_io(
        [
            "weibo2gphotos",
            "--home",
            home.as_ref(),
            "--config",
            cfg.as_ref(),
            "--db",
            db.as_ref(),
            "album",
            "list",
            "--limit",
            "0",
        ],
        &mut out,
        &mut err,
    );
    assert_eq!(code, 0);
    let text = String::from_utf8_lossy(&out);
    assert!(!text.contains("No albums configured"), "{text}");
    assert!(text.contains("Showing 0 of 2 albums"), "{text}");

    let (code, set_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &[
            "album", "set", "--name", "UidAlpha", "--uids", "ABC123", "--json",
        ],
    );
    assert_eq!(code, 0);
    // No GP_AUTH_DATA in the temp home: remote title reconcile is skipped, explicitly.
    assert_eq!(set_json["remote_rename"]["attempted"], false);
    assert_eq!(
        set_json["remote_rename"]["skipped_reason"],
        "gp_auth_unavailable"
    );
    for filter in ["ABC123", "abc123", "BC1"] {
        let (code, json) = run_json_cli_with_paths(
            dir.path(),
            &cfg_path,
            &db_path,
            &["album", "list", "--filter", filter, "--json"],
        );
        assert_eq!(code, 0);
        assert_eq!(json["total"], 1, "filter {filter}");
        assert_eq!(json["count"], 1, "filter {filter}");
    }
}

#[test]
fn cli_create_only_never_adopts_a_removed_album_or_its_sources() {
    let (dir, cfg, path) = seed_operational_json_workspace();
    let run = |args: &[&str]| run_json_cli_with_paths(dir.path(), &cfg, &path, args);
    let db = SyncDatabase::open(&path).unwrap();
    let original = db.albums.album_num_for_name("AlbHigh").unwrap().unwrap();
    drop(db);
    assert_eq!(
        run(&["album", "remove", "--name", "AlbHigh", "--json"]).0,
        0
    );
    let (code, listed) = run(&["album", "list", "--filter", "AlbHigh", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(listed["total"], 0);

    for (name, uids) in [
        (" AlbHigh ", "300"),
        ("Fresh", "300, 200"),
        ("AlbLow", "300"),
        ("Fresh", "100"),
    ] {
        let (code, error) = run(&[
            "album",
            "set",
            "--create-only",
            "--name",
            name,
            "--uids",
            uids,
            "--json",
        ]);
        assert_eq!(code, 1, "{error}");
        assert_eq!(error["ok"], false);
        assert!(error["error"].as_str().unwrap().contains("already"));
    }
    let db = SyncDatabase::open(&path).unwrap();
    let albums = &db.albums;
    assert_eq!(
        albums.album_num_for_name("AlbHigh").unwrap(),
        Some(original)
    );
    assert_eq!(
        albums.get_album_id("AlbHigh").unwrap().as_deref(),
        Some("gp-aid-high")
    );
    assert_eq!(albums.album_uploaded_count("AlbHigh").unwrap(), 1);
    assert_eq!(
        albums.album_name_for_uid("200").unwrap().as_deref(),
        Some("AlbHigh")
    );
    assert_eq!(albums.album_name_for_uid("300").unwrap(), None);
    assert_eq!(albums.album_num_for_name("Fresh").unwrap(), None);
    let configured = albums.list_configured_albums().unwrap();
    assert_eq!(configured.len(), 1);
    assert_eq!(configured[0].name, "AlbLow");
    assert_eq!(configured[0].uids, ["100"]);
}

#[test]
fn cli_create_only_saves_an_unbound_profile_in_both_formats_and_rejects_rename() {
    let args = [
        "album",
        "set",
        "--create-only",
        "--name",
        "Fresh",
        "--han",
        "示例",
        "--uids",
        "302,301",
    ];
    assert!(
        Cli::try_parse_from(
            ["w2g"]
                .into_iter()
                .chain(args)
                .chain(["--rename-from", "Old"])
        )
        .is_err()
    );
    let dir = TempDir::new().unwrap();
    let create = |format: &str| {
        let home = dir.path().join(format);
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_with_args_io(
            ["w2g", "--home", home.to_str().unwrap()]
                .into_iter()
                .chain(args)
                .chain([format]),
            &mut out,
            &mut err,
        );
        assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
        assert!(err.is_empty());
        let db = ReadOnlyDb::open(home.join("state.sqlite3")).unwrap();
        assert_eq!(db.get_album_id("Fresh").unwrap(), None);
        out
    };
    let mut json: Value = serde_json::from_slice(&create("--json")).unwrap();
    let mut toon: Value =
        toon_format::decode_strict(std::str::from_utf8(&create("--toon")).unwrap()).unwrap();
    json.as_object_mut().unwrap().remove("db_path");
    toon.as_object_mut().unwrap().remove("db_path");
    assert_eq!(json, toon);
    assert_eq!(json["album"]["uids"], json!(["302", "301"]));
    assert_eq!(json["album"]["han"], "示例");
    assert_eq!(json["remote_rename"]["attempted"], false);
    assert_eq!(
        json["remote_rename"]["skipped_reason"],
        "no_remote_collections"
    );
}

#[test]
fn cli_album_list_folds_vietnamese_without_rewriting_saved_title() {
    let (dir, cfg_path, db_path) = seed_operational_json_workspace();
    let title = "Ảnh sự kiện";
    let han = "活動照片";
    let (code, saved) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &[
            "album", "set", "--name", title, "--han", han, "--uids", "300", "--json",
        ],
    );
    assert_eq!(code, 0);
    assert_eq!(saved["album"]["name"], title);
    assert_eq!(saved["album"]["han"], han);

    for filter in ["anh su kien", "ẢNH SỰ KIỆN", "活動"] {
        let (code, listed) = run_json_cli_with_paths(
            dir.path(),
            &cfg_path,
            &db_path,
            &["album", "list", "--filter", filter, "--json"],
        );
        assert_eq!(code, 0);
        assert_eq!(listed["count"], 1, "filter {filter}");
        assert_eq!(listed["albums"][0]["name"], title);
        assert_eq!(listed["albums"][0]["han"], han);
    }
}

#[test]
fn cli_photo_requeue_handles_dry_run_live_and_protected_statuses() {
    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let db_path = dir.path().join("state.sqlite3");
    std::fs::write(&cfg_path, "").unwrap();

    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums.set_album_id("AlbumA", "aid_a").unwrap();
    db.discovery
        .record_discovery_page(
            "u1",
            &["p1"],
            &[
                PendingPhoto::new("pid_nf", "p1", Some("2026-05-01T10:00:00".to_owned()), 1, 2),
                PendingPhoto::new("pid_up", "p1", Some("2026-05-01T10:00:01".to_owned()), 2, 2),
            ],
            None,
            false,
            &[],
        )
        .unwrap();
    let nf = PhotoRecord::new("pid_nf", "p1", PhotoStatus::NoFace);
    let mut up = PhotoRecord::new("pid_up", "p1", PhotoStatus::Uploaded);
    up.media_key = Some("mk1".to_owned());
    db.photos
        .record_batch_sync("u1", 1, &["p1"], &[nf, up], Some("AlbumA"), &[])
        .unwrap();
    drop(db);

    let (bad_code, bad_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["photo", "requeue", "--status", "uploaded", "--json"],
    );
    assert_eq!(bad_code, 1);
    assert_eq!(bad_json["ok"], false);

    let (dry_code, dry_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &[
            "photo",
            "requeue",
            "--status",
            "no_face",
            "--dry-run",
            "--json",
        ],
    );
    assert_eq!(dry_code, 0);
    assert_eq!(dry_json["ok"], true);
    assert_eq!(dry_json["dry_run"], true);
    assert_eq!(dry_json["matched"], 1);
    assert_eq!(dry_json["requeued"], 0);

    let (run_code, run_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["photo", "requeue", "--status", "no_face", "--json"],
    );
    assert_eq!(run_code, 0);
    assert_eq!(run_json["ok"], true);
    assert_eq!(run_json["dry_run"], false);
    assert_eq!(run_json["matched"], 1);
    assert_eq!(run_json["requeued"], 1);
    assert_eq!(run_json["affected_uids"], 1);
    assert_eq!(run_json["affected_posts"], 1);
}

#[test]
fn photo_requeue_missing_db_dry_run_is_rejected_without_creating_file() {
    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let missing_db = dir.path().join("missing-state.sqlite3");
    std::fs::write(&cfg_path, "").unwrap();

    let home_str = dir.path().to_string_lossy();
    let cfg_str = cfg_path.to_string_lossy();
    let db_str = missing_db.to_string_lossy();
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
            "photo",
            "requeue",
            "--status",
            "failed",
            "--dry-run",
        ],
        &mut out,
        &mut err,
    );

    assert_ne!(code, 0, "missing --db must fail");
    assert!(
        !missing_db.exists(),
        "photo requeue must not create an empty state.sqlite3"
    );
}
