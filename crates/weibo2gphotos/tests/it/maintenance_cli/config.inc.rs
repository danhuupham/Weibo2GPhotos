#[test]
fn metadata_config_cli_keeps_legacy_modes_in_json_toon_and_saved_toml() {
    let dir = TempDir::new().unwrap();
    let cfg = dir.path().join("config.toml");
    let db = dir.path().join("unused.sqlite3");
    let run = |args: &[&str]| run_json_cli_with_paths(dir.path(), &cfg, &db, args);
    let (_, defaults) = run(&["config", "show", "--json"]);
    assert_eq!(defaults["metadata"]["mode"], "curate");

    for mode in ["preserve", "curate"] {
        let assignment = format!("metadata.mode='{mode}'");
        let (code, _) = run(&["config", "set", "--json", &assignment]);
        assert_eq!(code, 0);
        let saved: w2g_core::config_profiles::ConfigDocument =
            w2g_core::config::load_config_doc(&cfg).unwrap();
        assert_eq!(saved.metadata.mode.uses_weibo(), mode == "curate");
        let (code, json) = run(&["config", "show", "--json"]);
        assert_eq!(code, 0);
        assert_eq!(json["metadata"]["mode"], mode);
        let mut toon = Vec::new();
        assert_eq!(
            run_with_args_io(
                [
                    "w2g",
                    "--home",
                    dir.path().to_str().unwrap(),
                    "config",
                    "show",
                    "--toon"
                ],
                &mut toon,
                &mut Vec::new(),
            ),
            0,
        );
        let decoded: Value =
            toon_format::decode_strict(std::str::from_utf8(&toon).unwrap()).unwrap();
        assert_eq!(decoded["metadata"], json["metadata"]);
        // TOON may render whole-valued f64 settings as integers. Compare the same
        // full typed config, not the numeric token representation.
        let toon_doc: w2g_core::config_profiles::ConfigDocument =
            serde_json::from_value(decoded).unwrap();
        let json_doc: w2g_core::config_profiles::ConfigDocument =
            serde_json::from_value(json).unwrap();
        assert_eq!(toon_doc, saved);
        assert_eq!(json_doc, saved);
    }

    let before = std::fs::read(&cfg).unwrap();
    for alias in ["weibo", "original"] {
        assert_ne!(
            run(&[
                "config",
                "set",
                "--json",
                &format!("metadata.mode='{alias}'")
            ])
            .0,
            0
        );
        assert_eq!(std::fs::read(&cfg).unwrap(), before);
    }
    let (code, _) = run(&["config", "set", "--json", "metadata.mode='preserve'"]);
    assert_eq!(code, 0);
    let (code, _) = run(&["config", "set", "--json", "--unset", "metadata.mode"]);
    assert_eq!(code, 0);
    let (_, reset) = run(&["config", "show", "--json"]);
    assert_eq!(reset["metadata"]["mode"], "curate");
    assert!(!db.exists());
}

#[test]
fn faces_only_keeps_the_screening_token_in_config_json_and_toon() {
    let dir = TempDir::new().unwrap();
    let cfg = dir.path().join("config.toml");
    let db = dir.path().join("unused.sqlite3");
    let run = |args: &[&str]| run_json_cli_with_paths(dir.path(), &cfg, &db, args);
    let (code, defaults) = run(&["config", "show", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(defaults["screening"]["mode"], "portrait");

    for mode in ["portrait", "all_photos"] {
        assert_eq!(
            run(&[
                "config",
                "set",
                "--json",
                &format!("screening.mode='{mode}'")
            ])
            .0,
            0
        );
        let saved = w2g_core::config::load_config_doc(&cfg).unwrap();
        assert_eq!(saved.screening.uses_face_screening(), mode == "portrait");
        let (code, json) = run(&["config", "show", "--json"]);
        assert_eq!(code, 0);
        assert_eq!(json["screening"]["mode"], mode);
        let mut toon = Vec::new();
        assert_eq!(
            run_with_args_io(
                [
                    "w2g",
                    "--home",
                    dir.path().to_str().unwrap(),
                    "config",
                    "show",
                    "--toon",
                ],
                &mut toon,
                &mut Vec::new(),
            ),
            0,
        );
        let decoded: Value =
            toon_format::decode_strict(std::str::from_utf8(&toon).unwrap()).unwrap();
        assert_eq!(decoded["screening"]["mode"], mode);
        let toon_doc: w2g_core::config_profiles::ConfigDocument =
            serde_json::from_value(decoded).unwrap();
        let json_doc: w2g_core::config_profiles::ConfigDocument =
            serde_json::from_value(json).unwrap();
        assert_eq!(toon_doc, saved);
        assert_eq!(json_doc, saved);
    }

    let before = std::fs::read(&cfg).unwrap();
    assert_ne!(
        run(&["config", "set", "--json", "screening.mode='faces'"]).0,
        0
    );
    assert_eq!(std::fs::read(&cfg).unwrap(), before);
    assert_eq!(
        run(&["config", "set", "--json", "--unset", "screening.mode"]).0,
        0
    );
    let (code, reset) = run(&["config", "show", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(reset["screening"]["mode"], "portrait");
    assert!(!db.exists());
}

#[test]
fn config_editor_round_trip() {
    let dir = TempDir::new().unwrap();
    let cfg = dir.path().join("custom.toml");
    let db = dir.path().join("unused.sqlite3");
    let run = |args: &[&str]| run_json_cli_with_paths(dir.path(), &cfg, &db, args);
    let (_, choices) = run(&["config", "collections", "--json"]);
    assert!(choices.as_array().unwrap().contains(&json!("Identity")));
    for invalid in [
        "custom",
        "c2FtcGxlMDE=",
        "https://photos.google.com/documents/abc",
    ] {
        assert!(Cli::try_parse_from(["w2g", "config", "set", "--collection", invalid]).is_err());
    }
    let mut compact = Vec::new();
    assert_eq!(
        run_with_args_io(
            [
                "w2g",
                "--home",
                dir.path().to_str().unwrap(),
                "config",
                "collections",
                "--toon"
            ],
            &mut compact,
            &mut Vec::new()
        ),
        0
    );
    assert_eq!(
        toon_format::decode_strict::<Value>(std::str::from_utf8(&compact).unwrap()).unwrap(),
        choices
    );
    let args = [
        "config",
        "set",
        "--json",
        "runtime.cpu_threads=7",
        "runtime.inference_device='cpu'",
        "discovery.feed_group_id=\"42\"",
        "screening.mode=\"all_photos\"",
        "metadata.mode=\"preserve\"",
        "favorites.min_score=65.0",
        "desktop.live_watch_interval_minutes=10",
        "phash.same_uid_overrides={ 2 = [\"111\"] }",
        "search_trash.include_albums=[]",
        "search_trash.keywords={ z = \"all\", a = { except = [\"Keep, Me\"] } }",
        "--collection",
        "Identity",
        "--collection",
        "Books & magazines",
        "--collection",
        "identity",
    ];
    let (code, saved) = run(&args);
    assert_eq!(code, 0, "{saved}");
    let (code, actual) = run(&["config", "show", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(
        actual["search_trash"]["collections"],
        json!(["Identity", "Books & magazines"])
    );
    assert_eq!(actual["runtime"]["cpu_threads"], 7);
    assert_eq!(actual["runtime"]["inference_device"], "cpu");
    assert!(actual.get("safety").is_none());
    assert!(
        w2g_core::config::load_config_doc(&cfg)
            .unwrap()
            .search_trash
            .keywords
            .keys()
            .map(String::as_str)
            .eq(["z", "a"])
    );
    let before = std::fs::read(&cfg).unwrap();
    for invalid in [
        "runtime.cpu_threads=500",
        "runtime.inference_device='gpu:'",
        "discovery.bad=true",
        "desktop.auto_sync_enabled=true",
        "search_trash.collections=[\"unknown\"]",
        "safety.check_remote_duplicates=true",
        "safety.trash_displaced_duplicates=true",
        "safety.trash_displaced_duplicates=false",
        "safety.trash_displaced_duplicates=42",
        "runtime.cpu_threads=5\nupload_ceiling=8",
    ] {
        assert_ne!(run(&["config", "set", "--json", invalid]).0, 0, "{invalid}");
        assert_eq!(std::fs::read(&cfg).unwrap(), before);
    }
    let lock = acquire_config_lock(&cfg).unwrap();
    assert_ne!(
        run(&["config", "set", "--json", "runtime.cpu_threads=8"]).0,
        0
    );
    drop(lock);
    assert_eq!(
        run(&[
            "config",
            "set",
            "--json",
            "--unset",
            "search_trash.include_albums",
            "--unset",
            "search_trash.collections"
        ])
        .0,
        0
    );
    let (_, after) = run(&["config", "show", "--json"]);
    assert!(after["search_trash"].get("include_albums").is_none());
    assert_eq!(after["search_trash"]["collections"], json!([]));
    let legacy = "[search_trash]\ncollections = ['old token'] # keep\n[search_trash.keywords]\nz = 'all' # first\na = 'all'\n";
    std::fs::write(&cfg, legacy).unwrap();
    assert_ne!(
        run(&["config", "set", "--json", "runtime.cpu_threads=7"]).0,
        0
    );
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), legacy);
    assert_eq!(
        run(&["config", "set", "--json", "--collection", "receipts"]).0,
        0
    );
    assert_eq!(
        std::fs::read_to_string(&cfg).unwrap(),
        legacy.replace("'old token'", "\"Receipts\"")
    );
    assert!(!db.exists());
}

#[test]
fn config_show_describes_saved_values_with_defaults() {
    let dir = TempDir::new().unwrap();
    let cfg = dir.path().join("custom.toml");
    let db = dir.path().join("unused.sqlite3");
    for old_opt_in in [true, false] {
        let saved = format!(
            "[safety]\ncheck_remote_duplicates = true\ntrash_displaced_duplicates = {old_opt_in}\n\
             [search_trash]\ncollections = ['receipts', 'Receipts']\n"
        );
        std::fs::write(&cfg, &saved).unwrap();
        let (code, values) =
            run_json_cli_with_paths(dir.path(), &cfg, &db, &["config", "show", "--json"]);
        assert_eq!(code, 0, "{values}");
        assert_eq!(
            values["search_trash"]["collections"],
            json!(["receipts", "Receipts"])
        );
        assert!(values["runtime"].is_object());
        assert!(values.get("safety").is_none());
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), saved);
        let (code, _) = run_json_cli_with_paths(
            dir.path(),
            &cfg,
            &db,
            &[
                "config",
                "set",
                "--json",
                "--unset",
                "safety.trash_displaced_duplicates",
            ],
        );
        assert_ne!(code, 0);
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), saved);
    }
    assert!(!db.exists());

    let mut cli = Cli::command();
    let help = cli
        .find_subcommand_mut("config")
        .unwrap()
        .render_long_help()
        .to_string();
    assert!(help.contains("saved settings with defaults"), "{help}");
}

#[test]
fn offline_inference_diagnostic_rejects_missing_model_without_opening_a_library() {
    let dir = TempDir::new().unwrap();
    let cfg = dir.path().join("config.toml");
    let db = dir.path().join("state.sqlite3");
    let model = dir.path().join("missing.onnx");
    for flag in ["--json", "--toon"] {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_with_args_io(
            [
                "weibo2gphotos",
                "--home",
                dir.path().to_str().unwrap(),
                "inference",
                "check",
                "--model",
                model.to_str().unwrap(),
                "--device",
                "cpu",
                flag,
            ],
            &mut out,
            &mut err,
        );
        assert_ne!(code, 0);
        let text = std::str::from_utf8(&out).unwrap();
        let report: Value = if flag == "--json" {
            serde_json::from_str(text).unwrap()
        } else {
            toon_format::decode_strict(text).unwrap()
        };
        assert_eq!(report["ok"], false);
        assert!(
            report["error"]
                .as_str()
                .unwrap()
                .contains("YuNet model not found")
        );
        assert!(!cfg.exists() && !db.exists());
    }
}
