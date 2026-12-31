const CLI_PARSE_SAMPLES: &[&[&str]] = &[
    &[
        "weibo2gphotos",
        "config",
        "set",
        "--collection",
        "Receipts",
        "--json",
    ],
    &[
        "weibo2gphotos",
        "photo",
        "set-cover",
        "--pid",
        "pid1",
        "--json",
    ],
    &["weibo2gphotos", "schedule", "show", "--json"],
    &[
        "weibo2gphotos",
        "schedule",
        "set",
        "--sync",
        "on",
        "--sync-at",
        "08:00",
        "--json",
    ],
    &[
        "weibo2gphotos",
        "schedule",
        "run",
        "--apply",
        "--with-watch",
        "--json",
    ],
    &["weibo2gphotos", "startup", "status", "--json"],
    &["weibo2gphotos", "watch", "check", "--json"],
    &["weibo2gphotos", "watch", "run", "--apply", "--json"],
    &["weibo2gphotos", "dashboard", "--hours", "24", "--json"],
    &["weibo2gphotos", "issues", "--json"],
    &[
        "weibo2gphotos",
        "album",
        "cover-candidates",
        "--album",
        "Example",
        "--json",
    ],
    &[
        "weibo2gphotos",
        "photo",
        "preview",
        "--pid",
        "p1",
        "--file",
        "preview.jpg",
        "--json",
    ],
    &["weibo2gphotos"],
    &["weibo2gphotos", "--minimized"],
    &["weibo2gphotos", "app", "--minimized"],
    &[
        "weibo2gphotos",
        "--home",
        "C:/w2g",
        "sync",
        "--album",
        "A",
        "--uids",
        "1,2",
        "--wall-pages",
        "5",
        "--background",
        "--json",
    ],
    &["weibo2gphotos", "stop", "--force", "--json"],
    &["weibo2gphotos", "status", "--json"],
    &["weibo2gphotos", "auth", "status", "--json"],
    &[
        "weibo2gphotos",
        "auth",
        "google-login",
        "--expect-email",
        "user@example.com",
        "--dry-run",
        "--toon",
    ],
    &[
        "weibo2gphotos",
        "photo",
        "trash",
        "--pid",
        "pid1",
        "--dry-run",
        "--json",
    ],
    &["weibo2gphotos", "stats", "--json"],
    &["weibo2gphotos", "check-db", "--json"],
    &["weibo2gphotos", "vacuum", "--json"],
    &[
        "weibo2gphotos",
        "reset-account",
        "--uid",
        "100",
        "--mode",
        "wipe",
        "--dry-run",
        "--json",
    ],
    &[
        "weibo2gphotos",
        "find-uid",
        "query",
        "--org",
        "--uid",
        "123",
        "--json",
    ],
    &[
        "weibo2gphotos",
        "weibo-follow",
        "--uid",
        "1",
        "--album",
        "A",
        "--follow",
        "--limit",
        "5",
        "--json",
    ],
    &[
        "weibo2gphotos",
        "sino-vietnamese",
        "示例艺人",
        "--reverse",
        "--han-mode",
        "simplified",
        "--json",
    ],
    &[
        "weibo2gphotos",
        "set-covers",
        "--album",
        "A",
        "--dry-run",
        "--json",
    ],
    &[
        "weibo2gphotos",
        "set-sort-order",
        "--album",
        "A",
        "--dry-run",
        "--json",
    ],
    &["weibo2gphotos", "search-and-trash", "--dry-run", "--json"],
    &["weibo2gphotos", "search-and-archive", "--dry-run", "--json"],
    &["weibo2gphotos", "archive-to-trash", "--dry-run", "--json"],
    &[
        "weibo2gphotos",
        "restore-trash",
        "--keyword",
        "mem",
        "--dry-run",
        "--json",
    ],
    &["weibo2gphotos", "album", "list", "--json"],
    &[
        "weibo2gphotos",
        "album",
        "list",
        "--filter",
        "Album Mẫu",
        "--json",
    ],
    &["weibo2gphotos", "album", "list", "--limit", "2", "--json"],
    &[
        "weibo2gphotos",
        "photo",
        "requeue",
        "--status",
        "no_face",
        "--dry-run",
        "--json",
    ],
    &[
        "weibo2gphotos",
        "album",
        "set",
        "--name",
        "Album Mẫu",
        "--han",
        "示例艺人",
        "--uids",
        "100,200",
        "--json",
    ],
    &[
        "weibo2gphotos",
        "album",
        "remove",
        "--name",
        "Album Mẫu",
        "--json",
    ],
];

fn assert_cli_subcommand_parsing() {
    for argv in CLI_PARSE_SAMPLES {
        let _ = Cli::try_parse_from(*argv).unwrap_or_else(|e| panic!("failed {argv:?}: {e}"));
        // Old automation must fail at argument parsing, before it can save an edit.
        if matches!(
            *argv,
            [_, "config" | "schedule", "set", ..] | [_, "photo", "set-cover", ..]
        ) {
            let err = Cli::try_parse_from(argv.iter().copied().chain(["--dry-run"])).unwrap_err();
            assert_eq!(
                err.kind(),
                clap::error::ErrorKind::UnknownArgument,
                "{argv:?}"
            );
        }
        if let Some(args) = argv.strip_suffix(&["--json"]) {
            assert!(
                Cli::try_parse_from(args.iter().copied().chain(["--toon"])).is_ok(),
                "{args:?}"
            );
        }
    }
    assert!(Cli::try_parse_from(["weibo2gphotos", "sync-metadata"]).is_err());
    assert!(Cli::try_parse_from(["weibo2gphotos", "sort-albums"]).is_err());
    assert!(Cli::try_parse_from(["weibo2gphotos", "dashboard", "--hours", "49"]).is_err());
    assert!(Cli::try_parse_from(["weibo2gphotos", "cover-picker"]).is_err());
    assert!(Cli::try_parse_from(["weibo2gphotos", "schedule-tasks"]).is_err());
    assert!(Cli::try_parse_from(["weibo2gphotos", "sync", "--detach"]).is_err());
    assert!(Cli::try_parse_from(["weibo2gphotos", "auth", "weibo"]).is_err());
    assert!(Cli::try_parse_from(["weibo2gphotos", "auth", "gphotos"]).is_err());
    assert!(Cli::try_parse_from(["weibo2gphotos", "auth", "google-login", "--replace"]).is_err());
    assert!(
        Cli::try_parse_from([
            "weibo2gphotos",
            "auth",
            "weibo",
            "--gphotos-session-dir",
            ".sess"
        ])
        .is_err()
    );
}

fn assert_album_cli_roundtrip(dir: &std::path::Path) {
    let album_cfg = dir.join("albums.toml");
    let album_db = dir.join("albums.sqlite3");
    let mut initial_doc = w2g_core::config_profiles::ConfigDocument::default();
    initial_doc.search_trash.include_albums = Some(vec!["Album Mẫu".to_owned(), "Keep".to_owned()]);
    initial_doc.search_trash.keywords = [(
        "meme".to_owned(),
        KeywordScope::Filtered {
            only: None,
            except: vec!["Album Mẫu".to_owned()],
        },
    )]
    .into();
    w2g_core::config::save_config_doc(&album_cfg, &initial_doc).unwrap();

    assert_album_cli_set_and_list(&album_cfg, &album_db);
    assert_album_cli_rename_remove_and_preserve(&album_cfg, &album_db);
}

fn assert_album_cli_set_and_list(album_cfg: &std::path::Path, album_db: &std::path::Path) {
    let (empty_code, empty_json, _) = run_json_cli([
        "weibo2gphotos",
        "--config",
        album_cfg.to_str().unwrap(),
        "--db",
        album_db.to_str().unwrap(),
        "album",
        "list",
        "--json",
    ]);
    assert_eq!(
        (empty_code, &empty_json["ok"], &empty_json["count"]),
        (0, &json!(true), &json!(0))
    );
    assert!(!album_db.exists());

    let (set_code, set_json, _) = run_json_cli([
        "weibo2gphotos",
        "--config",
        album_cfg.to_str().unwrap(),
        "--db",
        album_db.to_str().unwrap(),
        "album",
        "set",
        "--name",
        "Album Mẫu",
        "--han",
        "示例艺人",
        "--uids",
        "100, 200",
        "--json",
    ]);
    assert_eq!(
        (
            set_code,
            &set_json["ok"],
            &set_json["count"],
            &set_json["album"]["name"],
            &set_json["album"]["han"],
            &set_json["album"]["uids"],
        ),
        (
            0,
            &json!(true),
            &json!(1),
            &json!("Album Mẫu"),
            &json!("示例艺人"),
            &json!(["100", "200"]),
        )
    );
    let expected_db = w2g_core::paths::resolve_path(album_db);
    assert_eq!(
        set_json["db_path"].as_str(),
        Some(expected_db.to_string_lossy().as_ref())
    );

    let ro = ReadOnlyDb::open(album_db).unwrap();
    let stored = ro.list_configured_albums().unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].name, "Album Mẫu");
    assert_eq!(stored[0].han.as_deref(), Some("示例艺人"));
    assert_eq!(stored[0].uids, vec!["100", "200"]);
    drop(ro);

    let (list_code, list_json, _) = run_json_cli([
        "weibo2gphotos",
        "--config",
        album_cfg.to_str().unwrap(),
        "--db",
        album_db.to_str().unwrap(),
        "album",
        "list",
        "--json",
    ]);
    assert_eq!(list_code, 0);
    assert_eq!(list_json["ok"], true);
    assert_eq!(list_json["count"], 1);
    assert_eq!(list_json["albums"].as_array().unwrap().len(), 1);

    for (filter, expected) in [
        ("Album Mẫu", 1),
        ("Album", 1),
        ("album", 1),
        ("示例艺人", 1),
        ("200", 1),
        ("00", 1),
        ("Unknown", 0),
    ] {
        let (code, json, _) = run_json_cli([
            "weibo2gphotos",
            "--config",
            album_cfg.to_str().unwrap(),
            "--db",
            album_db.to_str().unwrap(),
            "album",
            "list",
            "--filter",
            filter,
            "--json",
        ]);
        assert_eq!(code, 0);
        assert_eq!(json["count"], expected);
        assert_eq!(json["albums"].as_array().unwrap().len(), expected);
    }

    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_with_args_io(
        [
            "weibo2gphotos",
            "--config",
            album_cfg.to_str().unwrap(),
            "--db",
            album_db.to_str().unwrap(),
            "album",
            "list",
            "--filter",
            "Unknown",
        ],
        &mut out,
        &mut err,
    );
    assert_eq!(code, 0);
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("No albums match the filter."), "{text}");
}

fn assert_album_cli_rename_remove_and_preserve(
    album_cfg: &std::path::Path,
    album_db: &std::path::Path,
) {
    let (rename_code, rename_json, _) = run_json_cli([
        "weibo2gphotos",
        "--config",
        album_cfg.to_str().unwrap(),
        "--db",
        album_db.to_str().unwrap(),
        "album",
        "set",
        "--rename-from",
        "Album Mẫu",
        "--name",
        "Album Mẫu Mới",
        "--uids",
        "100, 200",
        "--json",
    ]);
    assert_eq!(rename_code, 0);
    assert_eq!(rename_json["album"]["name"], "Album Mẫu Mới");
    assert_eq!(rename_json["album"]["han"], "示例艺人");
    assert_eq!(rename_json["remote_rename"]["attempted"], false);
    assert_eq!(
        rename_json["remote_rename"]["skipped_reason"],
        "gp_auth_unavailable"
    );
    let renamed_doc = w2g_core::config::load_config_doc(album_cfg).unwrap();
    assert_eq!(
        renamed_doc.search_trash.include_albums.as_deref().unwrap(),
        vec!["Album Mẫu Mới", "Keep"]
    );
    assert_eq!(
        renamed_doc.search_trash.keywords["meme"],
        KeywordScope::Filtered {
            only: None,
            except: vec!["Album Mẫu Mới".to_owned()]
        }
    );

    let (rem_code, rem_json, _) = run_json_cli([
        "weibo2gphotos",
        "--config",
        album_cfg.to_str().unwrap(),
        "--db",
        album_db.to_str().unwrap(),
        "album",
        "remove",
        "--name",
        "Album Mẫu Mới",
        "--json",
    ]);
    assert_eq!(rem_code, 0);
    assert_eq!(rem_json["ok"], true);
    assert_eq!(rem_json["removed"], true);
    assert_eq!(rem_json["name"], "Album Mẫu Mới");
    assert_eq!(rem_json["count"], 0);
    let cleaned_doc = w2g_core::config::load_config_doc(album_cfg).unwrap();
    assert_eq!(
        cleaned_doc.search_trash.include_albums.as_deref().unwrap(),
        vec!["Keep"]
    );
    assert_eq!(
        cleaned_doc.search_trash.keywords["meme"],
        KeywordScope::Filtered {
            only: None,
            except: vec!["Album Mẫu Mới".to_owned()]
        }
    );

    let (miss_code, miss_json, _) = run_json_cli([
        "weibo2gphotos",
        "--config",
        album_cfg.to_str().unwrap(),
        "--db",
        album_db.to_str().unwrap(),
        "album",
        "remove",
        "--name",
        "Missing",
        "--json",
    ]);
    assert_eq!(miss_code, 1);
    assert_eq!(miss_json["ok"], false);
    assert_eq!(miss_json["removed"], false);
    assert_eq!(miss_json["count"], 0);

    let db = SyncDatabase::open(album_db).unwrap();
    db.albums
        .upsert_album_entry(
            None,
            w2g_core::config_profiles::AlbumEntry {
                name: "Album Mẫu".to_owned(),
                han: Some("示例艺人".to_owned()),
                uids: vec!["100".to_owned()],
                overrides: w2g_core::config_profiles::AlbumOverrides {
                    solo_only: Some(true),
                    favorite_min_score: Some(72.5),
                    ..Default::default()
                },
            },
        )
        .unwrap();
    db.close();

    assert_eq!(
        run_with_args([
            "weibo2gphotos",
            "--config",
            album_cfg.to_str().unwrap(),
            "--db",
            album_db.to_str().unwrap(),
            "album",
            "set",
            "--name",
            "Album Mẫu",
            "--uids",
            "100, 200",
        ]),
        0
    );
    let ro = ReadOnlyDb::open(album_db).unwrap();
    let preserved = ro.list_configured_albums().unwrap();
    assert_eq!(preserved[0].han.as_deref(), Some("示例艺人"));
    assert_eq!(preserved[0].overrides.solo_only, Some(true));
    assert_eq!(preserved[0].overrides.favorite_min_score, Some(72.5));
    assert_eq!(preserved[0].uids, vec!["100", "200"]);
}

#[test]
fn cli_parses_all_subcommands_and_dispatches_offline_handlers() {
    assert_cli_subcommand_parsing();

    let dir = TempDir::new().unwrap();
    let bad_cfg = dir.path().join("broken.toml");
    std::fs::write(&bad_cfg, "[broken\nnot = valid = toml").unwrap();
    let db_path = dir.path().join("state.sqlite3");
    let (stop_code, stop_json, _) = run_json_cli([
        "weibo2gphotos",
        "--config",
        bad_cfg.to_str().unwrap(),
        "--db",
        db_path.to_str().unwrap(),
        "stop",
        "--json",
    ]);
    assert_eq!(stop_code, 1);
    assert_eq!(stop_json["ok"], false);
    assert!(stop_json["error"].as_str().is_some_and(|s| !s.is_empty()));

    assert_album_cli_roundtrip(dir.path());

    let missing_db = dir.path().join("absent.db");
    let (vac_code, vac_json, _) = run_json_cli([
        "weibo2gphotos",
        "--db",
        missing_db.to_str().unwrap(),
        "vacuum",
        "--json",
    ]);
    assert_eq!(vac_code, 1);
    assert_eq!(vac_json["ok"], false);
    assert!(vac_json["error"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(!missing_db.exists());

    let (reset_code, reset_json, _) = run_json_cli([
        "weibo2gphotos",
        "--db",
        missing_db.to_str().unwrap(),
        "reset-account",
        "--uid",
        "100",
        "--json",
    ]);
    assert_eq!(reset_code, 1);
    assert_eq!(reset_json["ok"], false);
    assert!(reset_json["error"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(!missing_db.exists());
}
