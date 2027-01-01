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
fn missing_metadata_settings_keep_legacy_weibo_behavior() {
    let dir = TempDir::new().unwrap();
    for raw in ["[favorites]\nbest_photos = true", "[metadata]\n"] {
        let legacy = parse_config_doc_str(raw).unwrap();
        assert_eq!(legacy.metadata.mode, MetadataMode::Weibo);
        assert!(legacy.metadata.mode.uses_weibo());
        assert_eq!(
            load_with_overrides(dir.path(), raw).unwrap().metadata_mode,
            MetadataMode::Weibo
        );
    }
}

#[test]
fn metadata_modes_keep_existing_toml_json_and_sync_contract() {
    let dir = TempDir::new().unwrap();
    for (wire, expected, uses_weibo) in [
        ("curate", MetadataMode::Weibo, true),
        ("preserve", MetadataMode::Original, false),
    ] {
        let raw = format!("[metadata]\nmode = '{wire}'\n");
        let doc = parse_config_doc_str(&raw).unwrap();
        assert_eq!(doc.metadata.mode, expected);
        assert_eq!(doc.metadata.mode.uses_weibo(), uses_weibo);
        let rendered = render_config_toml(&doc).unwrap();
        let table: toml::Table = rendered.parse().unwrap();
        assert_eq!(table["metadata"]["mode"].as_str(), Some(wire));
        assert_eq!(parse_config_doc_str(&rendered).unwrap(), doc);
        let json = serde_json::to_value(&doc).unwrap();
        assert_eq!(json["metadata"]["mode"], wire);
        assert_eq!(serde_json::from_value::<ConfigDocument>(json).unwrap(), doc);
        let settings = load_with_overrides(dir.path(), &raw).unwrap();
        assert_eq!(settings.metadata_mode, expected);
    }
    // New UI/Rust labels are not new wire values, and typos cannot widen metadata actions.
    for unknown in ["weibo", "original", "Curate", "Preserve", "invalid"] {
        assert!(parse_config_doc_str(&format!("[metadata]\nmode = '{unknown}'")).is_err());
        assert!(serde_json::from_value::<MetadataMode>(serde_json::json!(unknown)).is_err());
    }
}

#[test]
fn legacy_duplicate_preferences_are_input_only() {
    for remote in [false, true] {
        for trash in [false, true] {
            let raw = format!(
                "[safety]\ncheck_remote_duplicates = {remote}\ntrash_displaced_duplicates = {trash}\n"
            );
            let doc = parse_config_doc_str(&raw).unwrap();
            assert_eq!(doc, ConfigDocument::default());
            let rendered = render_config_toml(&doc).unwrap();
            assert!(!rendered.contains("[safety]"));
            assert_eq!(parse_config_doc_str(&rendered).unwrap(), doc);
            let json = serde_json::to_value(&doc).unwrap();
            assert!(json.get("safety").is_none());
            assert_eq!(serde_json::from_value::<ConfigDocument>(json).unwrap(), doc);
        }
    }
}

#[test]
fn safety_settings_reject_typos_and_non_booleans() {
    for field in [
        "check_remote_duplicate = true",
        "trash_displaced_duplicate = true",
        "check_remote_duplicates = 'true'",
        "trash_displaced_duplicates = 1",
    ] {
        assert!(
            parse_config_doc_str(&format!("[safety]\n{field}")).is_err(),
            "{field}"
        );
    }
}

#[test]
fn packaged_studio_config_is_valid_and_disables_automatic_actions() {
    let raw = include_str!("../../../../.github/scripts/packaged-studio-config.toml");
    let doc =
        parse_config_doc_str(raw).expect("packaged Studio smoke must use the production schema");
    assert!(!doc.desktop.auto_sync_enabled);
    assert!(!doc.desktop.auto_trash_enabled);
    assert!(!doc.desktop.live_watch_enabled);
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
    assert!(!raw_example.contains("check_remote_duplicates"));
    let doc = load_config_doc(&example_path)
        .unwrap_or_else(|e| panic!("config.example.toml parses: {e}"));
    let mut expected = ConfigDocument::default();
    assert_eq!(expected.screening.mode, ScreeningMode::Faces);
    expected.screening.mode = ScreeningMode::AllPhotos;
    expected.metadata.mode = MetadataMode::Original;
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

include!("config_and_sort/profiles_and_filters.inc.rs");

include!("config_and_sort/scheduled_cleanup.inc.rs");

include!("config_and_sort/runtime_defaults.inc.rs");
