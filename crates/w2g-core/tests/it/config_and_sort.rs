use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use w2g_core::config::{
    LoadSettingsArgs, Settings, is_maintenance_mode, load_config_doc, load_settings_with_albums,
    load_settings_with_albums_and_store, parse_config_doc_str, render_config_toml, resolve_albums,
    resolve_lock_path_with_root, save_config_doc, sync_search_trash_album_remove,
    sync_search_trash_album_rename,
};
use w2g_core::config_profiles::{
    AlbumEntry, AlbumOverrides, ConfigDocument, KeywordScope, MAX_INTERVAL_HOURS, MetadataMode,
    ScreeningMode, parse_csv_values, parse_uid_list_str, validate_album_entry, validate_hhmm,
};
use w2g_core::credentials::{CredentialKey, MemoryCredentialStore, save_credential_to};
use w2g_core::paths::resolve_path_from_root;

fn write_cfg(dir: &Path, name: &str, text: &str) -> PathBuf {
    let p = dir.join(name);
    let write_res = fs::write(&p, text);
    assert!(write_res.is_ok(), "write config: {write_res:?}");
    p
}

fn load_with_overrides(dir: &Path, config_toml: &str) -> Result<Settings, String> {
    let cfg_path = write_cfg(dir, "config.toml", config_toml);
    let args = LoadSettingsArgs {
        config: cfg_path,
        db: dir.join("state.sqlite3"),
        uids: Some("12345".to_owned()),
        ..Default::default()
    };
    load_settings_with_albums_and_store(&args, dir, &[], &MemoryCredentialStore::new())
        .map_err(|e| e.to_string())
}

fn load_with_configured_albums(
    dir: &Path,
    config_toml: &str,
    albums: &[AlbumEntry],
) -> Result<Settings, String> {
    let cfg_path = write_cfg(dir, "config.toml", config_toml);
    let args = LoadSettingsArgs {
        config: cfg_path,
        db: dir.join("state.sqlite3"),
        ..Default::default()
    };
    load_settings_with_albums(&args, dir, albums).map_err(|e| e.to_string())
}

#[test]
fn missing_metadata_settings_keep_legacy_curation() {
    let legacy = parse_config_doc_str("[favorites]\nbest_photos = true").unwrap();
    assert_eq!(legacy.metadata.mode, MetadataMode::Curate);
}

#[test]
fn test_shipped_config_toml_loading() {
    let repo_root = std::env::current_dir().unwrap().join("../..");
    let example_path = repo_root.join("config.example.toml");
    assert!(
        example_path.is_file(),
        "config.example.toml must exist at {}",
        example_path.display()
    );
    let raw_example = fs::read_to_string(&example_path)
        .unwrap_or_else(|e| panic!("read config.example.toml: {e}"));
    let doc = load_config_doc(&example_path)
        .unwrap_or_else(|e| panic!("config.example.toml parses: {e}"));
    let mut expected = ConfigDocument::default();
    assert_eq!(expected.screening.mode, ScreeningMode::Portrait);
    expected.screening.mode = ScreeningMode::AllPhotos;
    expected.metadata.mode = MetadataMode::Preserve;
    assert_eq!(
        doc, expected,
        "config.example.toml should select all_photos and preserve metadata, keeping all other defaults"
    );
    let example_table: toml::Table = raw_example
        .parse()
        .unwrap_or_else(|e| panic!("parse config.example.toml as TOML table: {e}"));
    let expected_table: toml::Table = toml::Table::try_from(&expected)
        .unwrap_or_else(|e| panic!("serialize expected example settings to TOML table: {e}"));
    for (section, expected_val) in &expected_table {
        let Some(actual_section) = example_table.get(section).and_then(toml::Value::as_table)
        else {
            panic!("config.example.toml is missing section [{section}]");
        };
        if let Some(expected_section) = expected_val.as_table() {
            for key in expected_section.keys() {
                assert!(
                    actual_section.contains_key(key),
                    "config.example.toml is missing key [{section}].{key}"
                );
            }
        }
    }
    let rendered =
        render_config_toml(&doc).unwrap_or_else(|e| panic!("render config.example.toml: {e}"));
    let reparsed = parse_config_doc_str(&rendered)
        .unwrap_or_else(|e| panic!("reparse rendered config.example.toml: {e}"));
    assert_eq!(reparsed, doc);
    for slot in &doc.desktop.auto_sync_times {
        validate_hhmm(slot).expect("valid HH:MM");
    }
    assert!(doc.desktop.auto_sync_interval_hours <= MAX_INTERVAL_HOURS);
    for slot in &doc.desktop.auto_trash_times {
        validate_hhmm(slot).expect("valid HH:MM");
    }
    assert!(doc.desktop.auto_trash_interval_hours <= MAX_INTERVAL_HOURS);
    assert!(!doc.desktop.auto_sync_enabled);
    assert_eq!(doc.desktop.auto_sync_times, Vec::<String>::new());
    assert_eq!(doc.desktop.auto_sync_interval_hours, 0);
    assert!(!doc.desktop.auto_trash_enabled);
    assert_eq!(doc.desktop.auto_trash_times, Vec::<String>::new());
    assert_eq!(doc.desktop.auto_trash_interval_hours, 0);

    let args = LoadSettingsArgs {
        config: PathBuf::from("config.example.toml"),
        db: PathBuf::from("state.sqlite3"),
        maintenance: true,
        ..Default::default()
    };
    let settings = load_settings_with_albums(&args, &repo_root, &[])
        .unwrap_or_else(|e| panic!("config.example.toml loads: {e}"));
    assert_eq!(settings.app_home, repo_root);
    let model_path = Path::new("models/face_detection_yunet_2026may.onnx");
    assert_eq!(
        settings.yunet_model_path,
        resolve_path_from_root(&repo_root, model_path)
    );
    assert_eq!(settings.albums, Vec::<(String, Vec<String>)>::new());
    assert_eq!(settings.max_wall_pages, 0);

    let defaults = Settings::default();
    assert_eq!(defaults.app_home, Path::new("."));
    assert_eq!(defaults.yunet_model_path, model_path);
}

#[test]
fn test_unknown_fields_and_gp_auth_data_rejected() {
    let dir = TempDir::new().unwrap();
    let err =
        load_with_overrides(dir.path(), "[screening]\nenable_gif_fliter = false\n").unwrap_err();
    assert!(err.contains("enable_gif_fliter"), "err={err}");

    let err_auth = load_with_overrides(dir.path(), "gp_auth_data = \"secret\"\n").unwrap_err();
    assert!(err_auth.contains("gp_auth_data"), "err={err_auth}");

    let err_weibo_cookie =
        load_with_overrides(dir.path(), "weibo_cookie = \"_2A25secret\"\n").unwrap_err();
    assert!(
        err_weibo_cookie.contains("weibo_cookie"),
        "err={err_weibo_cookie}"
    );

    let err_legacy_albums = load_with_overrides(
        dir.path(),
        "[[albums]]\nname = \"Album\"\nuids = [\"12345\"]\n",
    )
    .unwrap_err();
    assert!(
        err_legacy_albums.contains("albums"),
        "err={err_legacy_albums}"
    );

    let err_legacy_hold =
        load_with_overrides(dir.path(), "[discovery]\nprimary_hold_days = 30\n").unwrap_err();
    assert!(
        err_legacy_hold.contains("primary_hold_days"),
        "err={err_legacy_hold}"
    );

    let err_fixed_keys = [
        "[runtime]\npipeline_depth = 2\n",
        "[discovery]\nmax_wall_pages = 5\n",
        "[discovery]\nphotos_per_batch = 40\n",
        "[discovery]\nmax_feed_pages = 10\n",
        "[discovery]\nfeed_reconcile_hours = 12\n",
        "[screening]\nenable_gif_filter = false\n",
        "[screening]\nauto_orient_aspect_ratios = false\n",
        "[phash]\nenable_phash = false\n",
        "[safety]\nlock_file = \"custom.lock\"\n",
    ];
    for snippet in err_fixed_keys {
        let err = load_with_overrides(dir.path(), snippet).unwrap_err();
        assert!(
            err.contains("unknown field"),
            "fixed key should be rejected: snippet={snippet:?} err={err}"
        );
    }

    let err_trash_time =
        load_with_overrides(dir.path(), "[desktop]\nauto_trash_times = [\"25:00\"]\n").unwrap_err();
    assert!(
        err_trash_time.contains("auto_trash_times"),
        "err={err_trash_time}"
    );

    let err_sync_interval =
        load_with_overrides(dir.path(), "[desktop]\nauto_sync_interval_hours = 721\n").unwrap_err();
    assert!(
        err_sync_interval.contains("auto_sync_interval_hours"),
        "err={err_sync_interval}"
    );

    let err_trash_interval =
        load_with_overrides(dir.path(), "[desktop]\nauto_trash_interval_hours = 999\n")
            .unwrap_err();
    assert!(
        err_trash_interval.contains("auto_trash_interval_hours"),
        "err={err_trash_interval}"
    );
}

#[test]
fn test_settings_credentials_precedence_with_keyring_store() {
    let dir = TempDir::new().unwrap();
    let cfg_path = write_cfg(
        dir.path(),
        "cookie.toml",
        "[runtime]\ndownload_ceiling = 4\n",
    );
    let args = LoadSettingsArgs {
        config: cfg_path,
        db: dir.path().join("state.sqlite3"),
        uids: Some("12345".to_owned()),
        ..Default::default()
    };

    let store = MemoryCredentialStore::new();
    save_credential_to(&store, CredentialKey::GpAuthData, "gp_tok").unwrap();
    save_credential_to(&store, CredentialKey::WeiboCookie, "SUB=_2A25sub_tok").unwrap();

    let loaded = load_settings_with_albums_and_store(&args, dir.path(), &[], &store).unwrap();
    assert_eq!(loaded.gp_auth_data, "gp_tok");
    assert_eq!(
        loaded.weibo_cookie.value.as_deref(),
        Some("SUB=_2A25sub_tok")
    );
    assert_eq!(
        loaded.weibo_cookie.source,
        w2g_core::credentials::CredentialSource::Keyring
    );
}

#[test]
fn test_search_collections_and_excludes_normalization() {
    let dir = TempDir::new().unwrap();
    let token = "c2FtcGxlMDE=";
    let canonical = "https://photos.google.com/documents/c2FtcGxlMDE%3D";
    for form in [
        token,
        canonical,
        "/documents/c2FtcGxlMDE=",
        "https://photos.google.com/u/0/documents/c2FtcGxlMDE%3D?hl=en",
        "http://photos.google.com/documents/c2FtcGxlMDE=",
        "photos.google.com/documents/c2FtcGxlMDE=",
    ] {
        let cfg = format!("[search_trash]\ncollections = [\"{form}\"]\n");
        let s = load_with_overrides(dir.path(), &cfg).unwrap();
        assert_eq!(s.search_trash.collections, vec![canonical.to_owned()]);
    }

    let dedup = load_with_overrides(
        dir.path(),
        &format!("[search_trash]\ncollections = [\"{token}\", \"{canonical}\", \"{token}\"]\n"),
    )
    .unwrap();
    assert_eq!(dedup.search_trash.collections, vec![canonical.to_owned()]);

    // Base64url /documents/ tokens remain case-sensitive while plain names deduplicate case-insensitively.
    let case_tokens = load_with_overrides(
        dir.path(),
        "[search_trash]\ncollections = [\"https://photos.google.com/documents/C3ludGhldGlj\", \"https://photos.google.com/documents/c3ludGhldGlj\", \"Screenshots & recordings\", \"screenshots & recordings\", \"Ảnh tài liệu\", \"ảnh tài liệu\"]\n",
    )
    .unwrap();
    assert_eq!(
        case_tokens.search_trash.collections,
        vec![
            "https://photos.google.com/documents/C3ludGhldGlj",
            "https://photos.google.com/documents/c3ludGhldGlj",
            "Screenshots & recordings",
            "Ảnh tài liệu",
        ]
    );

    assert!(
        load_with_overrides(
            dir.path(),
            "[search_trash]\ncollections = [\"https://evil.com/documents/x\"]\n"
        )
        .is_err()
    );
    assert!(
        load_with_overrides(
            dir.path(),
            "[search_trash]\ncollections = [\"https://photos.google.com/album/abc\"]\n"
        )
        .is_err()
    );
    assert!(
        load_with_overrides(
            dir.path(),
            "[search_trash]\ncollections = [\"https://photos.google.com/documents\"]\n"
        )
        .is_err()
    );
    assert!(
        load_with_overrides(
            dir.path(),
            "[search_trash]\ncollections = [\"https://photos.google.com/screenshots\"]\n"
        )
        .is_err()
    );

    // A long plain single-word name (no padding, no `-`/`_`) is a collection
    // name, not a raw documents token.
    let plain_long = load_with_overrides(
        dir.path(),
        "[search_trash]\ncollections = [\"FamilyVacationPhotos2026\"]\n",
    )
    .unwrap();
    assert_eq!(
        plain_long.search_trash.collections,
        vec!["FamilyVacationPhotos2026".to_owned()]
    );
}

#[test]
fn test_search_keywords_and_album_scopes_normalization() {
    let dir = TempDir::new().unwrap();
    let ex = load_with_overrides(
        dir.path(),
        r#"[search_trash]
include_albums = [" Album ", "Album", "Second"]
exclude_albums = ["Other"]
[search_trash.keywords]
" kid " = { only = [" Album ", "Album", "Third"], except = ["Other", "Fourth", "Fourth", " "] }
mask = "all"
t-shirt = "all"
'"-literal"' = "all"
"#,
    )
    .unwrap();
    assert_eq!(
        ex.search_trash.keywords.keys().collect::<Vec<_>>(),
        ["kid", "mask", "t-shirt", "\"-literal\""]
    );
    assert_eq!(
        ex.search_trash.include_albums.as_deref().unwrap(),
        ["Album", "Second"]
    );
    assert_eq!(ex.search_trash.exclude_albums, ["Other"]);
    assert_eq!(
        ex.search_trash.keywords["kid"],
        KeywordScope::Filtered {
            only: Some(vec!["Album".to_owned(), "Third".to_owned()]),
            except: vec!["Other".to_owned(), "Fourth".to_owned()],
        }
    );
    assert_eq!(
        ex.search_trash.effective_keyword_albums("kid"),
        (
            Some(vec!["Album".to_owned()]),
            vec!["Other".to_owned(), "Fourth".to_owned()]
        )
    );
    assert_eq!(
        ex.search_trash.effective_keyword_albums("mask"),
        (
            Some(vec!["Album".to_owned(), "Second".to_owned()]),
            vec!["Other".to_owned()]
        )
    );
    assert_eq!(
        ex.search_trash.effective_collection_albums(),
        ex.search_trash.effective_keyword_albums("mask")
    );
}

#[test]
fn keyword_scope_rejects_ambiguous_or_invalid_rules() {
    let dir = TempDir::new().unwrap();
    for rule in [
        r#""-meme" = "all""#,
        r#""poster -white" = { only = ["Album"] }"#,
        r#"" " = "all""#,
        r#"poster = "any""#,
        "poster = {}",
        "poster = { all = {} }",
        "poster = [[], []]",
        r#"poster = { except = [" "] }"#,
        r#"poster = { only = ["Album"], excep = ["Other"] }"#,
        r#"poster = { only = "Album" }"#,
        "poster = \"all\"\n\" poster \" = { only = [] }",
        "poster = \"all\"\nposter = { only = [] }",
    ] {
        let text = format!("[search_trash.keywords]\n{rule}\n");
        assert!(
            load_with_overrides(dir.path(), &text).is_err(),
            "accepted {rule}"
        );
    }
    for old in [
        "allow_all_albums = true",
        "keywords = [\"poster\"]",
        "[search_trash.keyword_includes]",
        "[search_trash.keyword_excludes]",
    ] {
        assert!(parse_config_doc_str(&format!("[search_trash]\n{old}")).is_err());
    }
}

#[test]
fn test_album_profiles_bom_and_validation() {
    let dir = TempDir::new().unwrap();
    let bom_cfg = "\u{FEFF}# comment\n[runtime]\ndownload_ceiling = 6\n";
    let configured = vec![
        AlbumEntry::new("Plain", vec!["123".to_owned()]),
        AlbumEntry {
            name: "Solo".to_owned(),
            han: Some("单人".to_owned()),
            uids: vec!["77".to_owned()],
            overrides: AlbumOverrides {
                solo_only: Some(false),
                favorite_min_score: Some(80.5),
                ..Default::default()
            },
        },
    ];
    let s = load_with_configured_albums(dir.path(), bom_cfg, &configured).unwrap();
    assert_eq!(
        s.albums,
        vec![
            ("Plain".to_owned(), vec!["123".to_owned()]),
            ("Solo".to_owned(), vec!["77".to_owned()]),
        ]
    );
    assert!(s.settings_for_album(Some("Plain")).screening.solo_only);
    let view = s.settings_for_album(Some("Solo"));
    assert!(!view.screening.solo_only);
    assert_eq!(view.favorites.min_score, 80.5);

    let plain_only = load_settings_with_albums_and_store(
        &LoadSettingsArgs {
            config: dir.path().join("config.toml"),
            db: dir.path().join("state.sqlite3"),
            album: Some("Plain".to_owned()),
            ..Default::default()
        },
        dir.path(),
        &configured,
        &MemoryCredentialStore::new(),
    )
    .unwrap();
    assert!(
        plain_only
            .settings_for_album(Some("Solo"))
            .screening
            .solo_only
    );
    let (normalized, _) = validate_album_entry(&configured[1], &[]).unwrap();
    assert_eq!(normalized.han.as_deref(), Some("单人"));
}

#[test]
fn album_profile_validation_checks_ratios_confidence_and_ownership() {
    let dir = TempDir::new().unwrap();
    let default_ratios = vec!["3:4".to_owned()];
    assert!(
        validate_album_entry(
            &AlbumEntry {
                overrides: AlbumOverrides {
                    aspect_ratios: Some(Vec::new()),
                    ..Default::default()
                },
                ..AlbumEntry::new("Typo", vec!["12".to_owned()])
            },
            &default_ratios,
        )
        .is_err()
    );
    // Disabled aspect-ratio filter allows empty override list.
    assert!(
        validate_album_entry(
            &AlbumEntry {
                overrides: AlbumOverrides {
                    aspect_ratios: Some(Vec::new()),
                    ..Default::default()
                },
                ..AlbumEntry::new("Typo", vec!["12".to_owned()])
            },
            &[],
        )
        .is_ok()
    );

    for bad_val in [f64::NAN, f64::INFINITY, -0.01, 1.01] {
        assert!(
            validate_album_entry(
                &AlbumEntry {
                    overrides: AlbumOverrides {
                        face_confidence_threshold: Some(bad_val),
                        ..Default::default()
                    },
                    ..AlbumEntry::new("A", vec!["12".to_owned()])
                },
                &default_ratios,
            )
            .is_err(),
            "val={bad_val}"
        );
    }

    assert!(load_with_overrides(dir.path(), "[screening]\nsolo_only = \"false\"\n").is_err());

    assert!(
        load_with_configured_albums(
            dir.path(),
            "",
            &[
                AlbumEntry::new("A", vec!["12".to_owned()]),
                AlbumEntry::new("A", vec!["34".to_owned()]),
            ]
        )
        .is_err()
    );

    let dup_cross = load_with_configured_albums(
        dir.path(),
        "",
        &[
            AlbumEntry::new("A", vec!["12".to_owned()]),
            AlbumEntry::new("B", vec!["12".to_owned()]),
        ],
    )
    .unwrap_err();
    assert!(
        dup_cross.contains("Duplicate Weibo UID '12'"),
        "{dup_cross}"
    );

    let dup_same = load_with_configured_albums(
        dir.path(),
        "",
        &[AlbumEntry::new("A", vec!["12".to_owned(), "12".to_owned()])],
    )
    .unwrap_err();
    assert!(dup_same.contains("Duplicate Weibo UID '12'"), "{dup_same}");
}

#[test]
fn screening_receives_each_configured_aspect_ratio() {
    let dir = TempDir::new().unwrap();
    let settings = load_with_overrides(
        dir.path(),
        r#"[screening]
aspect_ratios = [" 3:2, 4:3 ", "", "1:1"]
"#,
    )
    .unwrap();
    assert_eq!(settings.screening.aspect_ratios, ["3:2", "4:3", "1:1"]);
}

#[test]
fn equal_same_and_cross_owner_phash_limits_are_valid() {
    let dir = TempDir::new().unwrap();
    let settings = load_with_overrides(
        dir.path(),
        "[phash]\nsame_uid_threshold = 4\ncross_uid_threshold = 4",
    )
    .unwrap();
    assert_eq!(settings.phash.same_uid_threshold, 4);
    assert_eq!(settings.phash.cross_uid_threshold, 4);
}

#[test]
fn test_phash_and_path_helpers() {
    let dir = TempDir::new().unwrap();
    assert!(
        load_with_overrides(
            dir.path(),
            "[phash]\nsame_uid_threshold = 6\ncross_uid_threshold = 2\n"
        )
        .is_err()
    );
    assert!(load_with_overrides(dir.path(), "[phash]\ncross_uid_threshold = 9\n").is_err());

    let ok = load_with_overrides(
        dir.path(),
        "[phash]\ncross_uid_threshold = 8\n[phash.same_uid_overrides]\n0 = [\" 12345 \"]\n8 = [\"67890\"]\n",
    )
    .unwrap();
    assert_eq!(ok.phash.same_uid_overrides.get("12345"), Some(&0));
    assert_eq!(ok.phash.same_uid_overrides.get("67890"), Some(&8));

    assert!(
        load_with_overrides(dir.path(), "[phash.same_uid_overrides]\n1 = [\"../bad\"]\n").is_err()
    );
    assert!(
        load_with_overrides(
            dir.path(),
            "[phash.same_uid_overrides]\n6 = [\"12345\", \"12345\"]\n"
        )
        .is_err()
    );
    assert!(
        load_with_overrides(
            dir.path(),
            "[phash]\ncross_uid_threshold = 2\n[phash.same_uid_overrides]\n6 = [\"12345\"]\n"
        )
        .is_err()
    );
    let trimmed_key = load_with_overrides(
        dir.path(),
        "[phash.same_uid_overrides]\n\" 6 \" = [\"12345\"]\n",
    )
    .unwrap();
    assert_eq!(trimmed_key.phash.same_uid_overrides.get("12345"), Some(&6));
    assert!(
        load_with_overrides(dir.path(), "[phash.same_uid_overrides]\nx = [\"12345\"]\n").is_err()
    );

    assert_eq!(
        parse_csv_values(&[
            "Album B, Album A".to_owned(),
            " Album A , Album C ".to_owned()
        ]),
        vec!["Album B", "Album A", "Album C"]
    );
    assert_eq!(
        parse_uid_list_str("123, 456,789").unwrap(),
        vec!["123", "456", "789"]
    );
    assert!(parse_uid_list_str("../evil").is_err());

    let all = vec![
        (
            "Album A".to_owned(),
            vec!["111".to_owned(), "222".to_owned()],
        ),
        ("Album B".to_owned(), vec!["333".to_owned()]),
    ];
    assert_eq!(
        resolve_albums(&all, Some("My Target"), Some("999, 888")).unwrap(),
        vec![(
            "My Target".to_owned(),
            vec!["999".to_owned(), "888".to_owned()]
        )]
    );
    assert_eq!(
        resolve_albums(&all, Some("Album A"), None).unwrap(),
        vec![(
            "Album A".to_owned(),
            vec!["111".to_owned(), "222".to_owned()]
        )]
    );
    assert!(resolve_albums(&all, Some("Unknown"), None).is_err());

    let db_path = dir.path().join("nested").join("state.sqlite3");
    assert_eq!(
        resolve_lock_path_with_root(&db_path, dir.path()),
        resolve_path_from_root(dir.path(), &dir.path().join("nested/.weibo2gphotos.lock"))
    );

    assert!(is_maintenance_mode(&LoadSettingsArgs {
        maintenance: true,
        ..Default::default()
    }));
    assert!(!is_maintenance_mode(&LoadSettingsArgs {
        maintenance: false,
        ..Default::default()
    }));
}

#[test]
fn test_config_search_trash_sync_and_atomic_save() {
    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("config.toml");

    fs::write(
        &cfg_path,
        "\u{FEFF}[discovery]\nwall_page_delay = 4.5\n\n\
         [search_trash]\ninclude_albums = [\"Album A\", \"Album B\"]\n\
         exclude_albums = [\"Album A\"]\n\
         [search_trash.keywords]\nposter = { only = [\" Album A \"], except = [\"Album A\"] }\n\
         '\"MENU\"' = \"all\"\n\
         \"group photo\" = { only = [\"Album A\", \"Another album with a long title\", \"One more album with a long title\"] }\n",
    )
    .unwrap();

    let clean = load_config_doc(&cfg_path).unwrap();
    assert!((clean.discovery.wall_page_delay - 4.5).abs() < f64::EPSILON);

    sync_search_trash_album_rename(&cfg_path, "Album A", "Album Alpha").unwrap();
    let after_rename = load_config_doc(&cfg_path).unwrap();
    assert_eq!(
        after_rename.search_trash.include_albums.as_deref().unwrap(),
        vec!["Album Alpha", "Album B"]
    );
    assert_eq!(
        after_rename.search_trash.exclude_albums,
        vec!["Album Alpha"]
    );
    assert_eq!(
        after_rename.search_trash.keywords["poster"],
        KeywordScope::Filtered {
            only: Some(vec!["Album Alpha".to_owned()]),
            except: vec!["Album Alpha".to_owned()]
        }
    );
    assert_eq!(
        after_rename
            .search_trash
            .keywords
            .keys()
            .collect::<Vec<_>>(),
        ["poster", "\"MENU\"", "group photo"]
    );
    let saved = fs::read_to_string(&cfg_path).unwrap();
    assert!(saved.contains("poster = { only = "), "{saved}");
    assert!(saved.contains("only = [\n    \"Album Alpha\","), "{saved}");
    assert!(!saved.contains("[search_trash.keywords."));

    sync_search_trash_album_remove(&cfg_path, " Album Alpha ").unwrap();
    let after_remove = load_config_doc(&cfg_path).unwrap();
    assert_eq!(
        after_remove.search_trash.include_albums.as_deref().unwrap(),
        vec!["Album B"]
    );
    assert_eq!(
        after_remove.search_trash.exclude_albums,
        vec!["Album Alpha"]
    );
    assert_eq!(
        after_remove.search_trash.keywords["poster"],
        KeywordScope::Filtered {
            only: Some(vec![]),
            except: vec!["Album Alpha".to_owned()]
        }
    );
    assert_eq!(
        after_remove
            .search_trash
            .effective_keyword_albums("poster")
            .0,
        Some(Vec::new())
    );

    sync_search_trash_album_remove(&cfg_path, "Album B").unwrap();
    let no_albums = load_config_doc(&cfg_path).unwrap();
    assert_eq!(no_albums.search_trash.include_albums, Some(Vec::new()));
    assert!(!no_albums.search_trash.has_scheduled_targets());

    // Atomic save leaves no sibling temp files behind.
    save_config_doc(&cfg_path, &ConfigDocument::default()).unwrap();
    let dir_entries: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(dir_entries, vec!["config.toml".to_owned()]);
}

#[test]
fn scheduled_cleanup_requires_explicit_scope() {
    use w2g_core::config_profiles::{ScheduledCleanup, SearchScopeSummary, validate_config_doc};

    for flags in [
        "",
        "scheduled_search_allow_all_albums = false\nscheduled_archive_allow_all_albums = false\n",
    ] {
        let config = format!(
            "[desktop]\nauto_trash_enabled = true\n[search_trash]\n{flags}\
             [search_trash.keywords]\nposter = {{ only = [\"Album A\"] }}\nmenu = \"all\""
        );
        let doc = parse_config_doc_str(&config).unwrap();
        assert!(validate_config_doc(&doc).is_ok());
        assert!(doc.desktop.auto_trash_enabled);
        assert_eq!(
            doc.search_trash.effective_scheduled_cleanup(),
            Some(ScheduledCleanup::SearchAndTrash)
        );
        assert_eq!(
            doc.search_trash.search_scope_summary(),
            SearchScopeSummary {
                configured_sources: 2,
                active_sources: 1,
                skipped_sources: 1,
                unrestricted_search_sources: 0,
                restricted_albums: true,
            }
        );
    }

    let mut doc = parse_config_doc_str(
        "[search_trash]\nscheduled_search_allow_all_albums = true\n\
         scheduled_cleanup = \"both\"\nscheduled_archive_allow_all_albums = true\n\
         [search_trash.keywords]\nposter = { only = [\"Album A\"] }\nmenu = \"all\"",
    )
    .unwrap();
    assert!(validate_config_doc(&doc).is_ok());
    assert_eq!(
        doc.search_trash.effective_scheduled_cleanup(),
        Some(ScheduledCleanup::Both)
    );
    assert_eq!(
        doc.search_trash.search_scope_summary(),
        SearchScopeSummary {
            configured_sources: 2,
            active_sources: 2,
            skipped_sources: 0,
            unrestricted_search_sources: 1,
            restricted_albums: true,
        }
    );

    // A stale or previously invalid mode cannot authorize the all-albums Archive sweep.
    doc.search_trash.scheduled_archive_allow_all_albums = false;
    assert_eq!(
        doc.search_trash.effective_scheduled_cleanup(),
        Some(ScheduledCleanup::SearchAndTrash)
    );

    // Explicit [] still matches nothing, even with an old true opt-in.
    doc.search_trash.include_albums = Some(Vec::new());
    assert!(validate_config_doc(&doc).is_ok());
    assert_eq!(doc.search_trash.effective_scheduled_cleanup(), None);
    assert_eq!(
        doc.search_trash.search_scope_summary(),
        SearchScopeSummary {
            configured_sources: 2,
            active_sources: 0,
            skipped_sources: 2,
            unrestricted_search_sources: 0,
            restricted_albums: false,
        }
    );

    doc.search_trash.scheduled_archive_allow_all_albums = true;
    assert_eq!(
        doc.search_trash.effective_scheduled_cleanup(),
        Some(ScheduledCleanup::ArchiveToTrash)
    );
}

#[test]
fn scheduled_cleanup_respects_selected_pass_and_excluded_album() {
    use w2g_core::config_profiles::ScheduledCleanup;

    let dir = TempDir::new().unwrap();
    for (mode, excluded, expected) in [
        ("search_and_trash", "Album A", None),
        (
            "search_and_trash",
            "Album B",
            Some(ScheduledCleanup::SearchAndTrash),
        ),
        (
            "archive_to_trash",
            "Album B",
            Some(ScheduledCleanup::ArchiveToTrash),
        ),
    ] {
        let config = format!(
            r#"[search_trash]
scheduled_cleanup = "{mode}"
scheduled_search_allow_all_albums = true
scheduled_archive_allow_all_albums = true
exclude_albums = ["{excluded}"]
[search_trash.keywords]
poster = {{ only = ["Album A"] }}
"#
        );
        let settings = load_with_overrides(dir.path(), &config).unwrap();
        let search = &settings.search_trash;
        assert_eq!(
            search.effective_scheduled_cleanup(),
            expected,
            "{mode}/{excluded}"
        );
        assert_eq!(
            search.has_scheduled_targets(),
            expected.is_some(),
            "{mode}/{excluded}"
        );
    }
}

#[test]
fn scheduled_search_summary_normalizes_source_identity_and_counts_actual_filters() {
    use w2g_core::config_profiles::{SearchScopeSummary, validate_config_doc};

    let mut doc = ConfigDocument::default();
    assert_eq!(
        doc.search_trash.search_scope_summary(),
        SearchScopeSummary::default()
    );
    doc.search_trash.scheduled_search_allow_all_albums = true;
    doc.search_trash.collections = vec![
        "https://photos.google.com/documents/AbCdEf".to_owned(),
        "documents/AbCdEf".to_owned(),
        "documents/ABCDEF".to_owned(),
    ];
    doc.search_trash
        .keywords
        .insert("poster".to_owned(), KeywordScope::All);
    doc.search_trash.exclude_albums = vec!["  ".to_owned()];
    assert!(validate_config_doc(&doc).is_ok());
    assert_eq!(
        doc.search_trash.search_scope_summary(),
        SearchScopeSummary {
            configured_sources: 3, // Two distinct document tokens and one keyword.
            active_sources: 3,
            skipped_sources: 0,
            unrestricted_search_sources: 3,
            restricted_albums: false,
        }
    );
    doc.search_trash.keywords.insert(
        "poster".to_owned(),
        KeywordScope::Filtered {
            only: None,
            except: vec!["Album A".to_owned()],
        },
    );
    assert_eq!(
        doc.search_trash
            .search_scope_summary()
            .unrestricted_search_sources,
        2
    );
}

#[test]
fn test_feed_discovery_config_defaults_validation_and_scoped_flag() {
    let dir = TempDir::new().unwrap();

    // Omitting [discovery] feed keys keeps default values.
    let minimal = load_with_overrides(dir.path(), "[discovery]\nwall_page_delay = 2.0\n").unwrap();
    assert!(minimal.discovery.feed_discovery);
    assert_eq!(minimal.discovery.feed_group_id, "");
    assert_eq!(minimal.max_wall_pages, 0);
    assert!(minimal.scoped); // load_with_overrides sets --uids

    // Unscoped album load sets scoped = false and trims feed_group_id.
    let album_entry = AlbumEntry {
        name: "Alb".to_owned(),
        han: None,
        uids: vec!["12345".to_owned()],
        overrides: AlbumOverrides::default(),
    };
    let unscoped = load_with_configured_albums(
        dir.path(),
        "[discovery]\nfeed_discovery = false\nfeed_group_id = \" 110001000000001 \"\n",
        std::slice::from_ref(&album_entry),
    )
    .unwrap();
    assert!(!unscoped.scoped);
    assert!(!unscoped.discovery.feed_discovery);
    assert_eq!(unscoped.discovery.feed_group_id, "110001000000001");

    // --album sets scoped = true and --wall-pages populates Settings.max_wall_pages.
    let cfg_path = write_cfg(dir.path(), "scoped.toml", "");
    let scoped_album = load_settings_with_albums(
        &LoadSettingsArgs {
            config: cfg_path,
            db: dir.path().join("state.sqlite3"),
            album: Some("Alb".to_owned()),
            wall_pages: Some(3),
            ..Default::default()
        },
        dir.path(),
        &[album_entry],
    )
    .unwrap();
    assert!(scoped_album.scoped);
    assert_eq!(scoped_album.max_wall_pages, 3);

    // Validation rejects invalid feed_group_id.
    for bad_gid in ["abc", "0", "99999999999999999999999"] {
        let err_gid = load_with_overrides(
            dir.path(),
            &format!("[discovery]\nfeed_group_id = \"{bad_gid}\"\n"),
        )
        .unwrap_err();
        assert!(
            err_gid.contains("feed_group_id"),
            "gid={bad_gid} err={err_gid}"
        );
    }
}

#[test]
fn live_watch_default_is_hourly_and_explicit_intervals_win() {
    use w2g_core::config::parse_config_doc_str;

    let omitted = parse_config_doc_str("[desktop]\nlive_watch_enabled = true\n").unwrap();
    assert_eq!(omitted.desktop.live_watch_interval_minutes, 60);
    for interval in [10, 60, 35] {
        let config = format!("[desktop]\nlive_watch_interval_minutes = {interval}\n");
        let explicit = parse_config_doc_str(&config).unwrap();
        assert_eq!(explicit.desktop.live_watch_interval_minutes, interval);
    }
}

#[test]
fn test_desktop_live_watch_config_roundtrip_and_bounds() {
    use w2g_core::config::{load_config_doc, parse_config_doc_str, save_config_doc};
    use w2g_core::config_profiles::{
        DEFAULT_WATCH_INTERVAL_MINUTES, MAX_WATCH_INTERVAL_MINUTES, MIN_WATCH_INTERVAL_MINUTES,
        validate_config_doc, validate_watch_interval_minutes,
    };

    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("config.toml");

    let defaults = parse_config_doc_str("").unwrap();
    assert!(!defaults.desktop.live_watch_enabled);
    assert_eq!(
        defaults.desktop.live_watch_interval_minutes,
        DEFAULT_WATCH_INTERVAL_MINUTES
    );

    let mut custom = defaults;
    custom.desktop.live_watch_enabled = true;
    custom.desktop.live_watch_interval_minutes = MIN_WATCH_INTERVAL_MINUTES;
    save_config_doc(&cfg_path, &custom).unwrap();
    let reloaded = load_config_doc(&cfg_path).unwrap();
    assert!(reloaded.desktop.live_watch_enabled);
    assert_eq!(
        reloaded.desktop.live_watch_interval_minutes,
        MIN_WATCH_INTERVAL_MINUTES
    );

    assert_eq!(
        validate_watch_interval_minutes(MAX_WATCH_INTERVAL_MINUTES).unwrap(),
        MAX_WATCH_INTERVAL_MINUTES
    );

    for bad_mins in [0, 1, MAX_WATCH_INTERVAL_MINUTES + 1] {
        assert!(validate_watch_interval_minutes(bad_mins).is_err());
        let doc = parse_config_doc_str(&format!(
            "[desktop]\nlive_watch_enabled = true\nlive_watch_interval_minutes = {bad_mins}\n"
        ))
        .unwrap();
        let err = validate_config_doc(&doc).unwrap_err().to_string();
        assert!(
            err.contains("live_watch_interval_minutes"),
            "bad_mins={bad_mins} err={err}"
        );
    }
}

#[test]
fn test_runtime_cpu_threads_default_and_roundtrip() {
    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("config.toml");

    // Missing `cpu_threads` defaults to 0 (auto) and preserves `0` through load_settings_with_albums.
    let omitted = load_with_overrides(dir.path(), "[runtime]\ndownload_ceiling = 6\n").unwrap();
    assert_eq!(omitted.runtime.cpu_threads, 0);

    // Explicit `cpu_threads` parses and round-trips through save_config_doc / load_config_doc.
    let mut doc = parse_config_doc_str("[runtime]\ncpu_threads = 3\n").unwrap();
    assert_eq!(doc.runtime.cpu_threads, 3);
    save_config_doc(&cfg_path, &doc).unwrap();
    let reloaded = load_config_doc(&cfg_path).unwrap();
    assert_eq!(reloaded.runtime.cpu_threads, 3);

    let explicit = load_with_overrides(dir.path(), "[runtime]\ncpu_threads = 3\n").unwrap();
    assert_eq!(explicit.runtime.cpu_threads, 3);

    doc.runtime.cpu_threads = 0;
    save_config_doc(&cfg_path, &doc).unwrap();
    assert_eq!(load_config_doc(&cfg_path).unwrap().runtime.cpu_threads, 0);
}

#[test]
fn test_runtime_auto_ceilings_and_ready_pool_mb() {
    use w2g_core::constants::{
        DEFAULT_AUTO_DOWNLOAD_CEILING, DEFAULT_AUTO_UPLOAD_CEILING, DEFAULT_READY_POOL_MB,
        MAX_READY_POOL_MB,
    };

    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("config.toml");

    // Defaults preserve 0 (auto ceiling) for download/upload and 1024 MiB for ready_pool_mb.
    let defaults = load_with_overrides(dir.path(), "").unwrap();
    assert_eq!(defaults.runtime.download_ceiling, 0);
    assert_eq!(defaults.runtime.upload_ceiling, 0);
    assert_eq!(
        defaults.runtime.resolved_download_ceiling(),
        DEFAULT_AUTO_DOWNLOAD_CEILING
    );
    assert_eq!(
        defaults.runtime.resolved_upload_ceiling(),
        DEFAULT_AUTO_UPLOAD_CEILING
    );
    assert_eq!(defaults.runtime.ready_pool_mb, DEFAULT_READY_POOL_MB);
    assert_eq!(
        defaults.runtime.resolved_ready_pool_bytes(),
        DEFAULT_READY_POOL_MB * 1024 * 1024
    );

    // Explicit > 0 values act as ceilings and round-trip cleanly.
    let explicit = load_with_overrides(
        dir.path(),
        "[runtime]\ndownload_ceiling = 12\nupload_ceiling = 6\nready_pool_mb = 2048\n",
    )
    .unwrap();
    assert_eq!(explicit.runtime.download_ceiling, 12);
    assert_eq!(explicit.runtime.upload_ceiling, 6);
    assert_eq!(explicit.runtime.resolved_download_ceiling(), 12);
    assert_eq!(explicit.runtime.resolved_upload_ceiling(), 6);
    assert_eq!(explicit.runtime.ready_pool_mb, 2048);
    assert_eq!(
        explicit.runtime.resolved_ready_pool_bytes(),
        2048 * 1024 * 1024
    );

    // ready_pool_mb = 0 resolves to the shipped default; values above MAX_READY_POOL_MB fail validation.
    let zero_pool = load_with_overrides(dir.path(), "[runtime]\nready_pool_mb = 0\n").unwrap();
    assert_eq!(zero_pool.runtime.ready_pool_mb, 0);
    assert_eq!(
        zero_pool.runtime.resolved_ready_pool_bytes(),
        DEFAULT_READY_POOL_MB * 1024 * 1024
    );

    let mut bad_doc = parse_config_doc_str("[runtime]\nready_pool_mb = 1024\n").unwrap();
    bad_doc.runtime.ready_pool_mb = MAX_READY_POOL_MB + 1;
    assert!(w2g_core::config_profiles::validate_config_doc(&bad_doc).is_err());

    bad_doc.runtime.ready_pool_mb = 4096;
    save_config_doc(&cfg_path, &bad_doc).unwrap();
    assert_eq!(
        load_config_doc(&cfg_path).unwrap().runtime.ready_pool_mb,
        4096
    );

    // Thread counts are capped too (typo guard against spawning thousands).
    for field in ["download_ceiling", "upload_ceiling"] {
        let mut bad = parse_config_doc_str("[runtime]\nready_pool_mb = 1024\n").unwrap();
        match field {
            "download_ceiling" => bad.runtime.download_ceiling = 100_000,
            _ => bad.runtime.upload_ceiling = 100_000,
        }
        assert!(
            w2g_core::config_profiles::validate_config_doc(&bad).is_err(),
            "{field}"
        );
    }
    let mut bad_cpu = parse_config_doc_str("[runtime]\nready_pool_mb = 1024\n").unwrap();
    bad_cpu.runtime.cpu_threads = 100_000;
    assert!(w2g_core::config_profiles::validate_config_doc(&bad_cpu).is_err());
}
