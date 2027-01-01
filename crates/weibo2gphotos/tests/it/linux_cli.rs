use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

fn cli(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_weibo2gphotos"))
        .arg("--home")
        .arg(home)
        .env("W2G_CREDENTIALS_DIR", home)
        .env_remove("CREDENTIALS_DIRECTORY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env_remove("DISPLAY")
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn linux_cli_reads_local_state_and_refuses_desktop_jobs() {
    let home = tempfile::tempdir().unwrap();
    drop(w2g_db::SyncDatabase::open(home.path().join("state.sqlite3")).unwrap());
    for args in [["status", "--json"], ["album", "list"]] {
        let output = cli(home.path(), &args);
        assert!(output.status.success(), "{output:?}");
    }

    let app = cli(home.path(), &["app"]);
    assert!(!app.status.success());
    #[cfg(not(feature = "gpui-studio"))]
    let desktop_error = "this Linux build does not include Studio";
    #[cfg(feature = "gpui-studio")]
    let desktop_error = "needs a graphical X11 or Wayland session";
    assert!(String::from_utf8_lossy(&app.stderr).contains(desktop_error));

    let background = cli(home.path(), &["sync", "--background", "--json"]);
    assert!(!background.status.success());
    assert!(String::from_utf8_lossy(&background.stdout).contains("without --background"));
}

#[cfg(feature = "gpui-studio")]
#[test]
fn linux_studio_refuses_tray_only_launch() {
    let home = tempfile::tempdir().unwrap();
    let minimized = cli(home.path(), &["app", "--minimized"]);
    assert!(!minimized.status.success());
    assert!(String::from_utf8_lossy(&minimized.stderr).contains("Linux Studio has no tray"));
}

#[test]
fn linux_cli_reads_private_mounted_credentials_without_printing_them() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("WEIBO_COOKIE");
    let sentinel = "w2g_test_secret_never_in_output";
    fs::write(&path, format!("SUB={sentinel}")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let output = cli(home.path(), &["auth", "status", "--json"]);
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["backend"], "Linux credential files");
    assert_eq!(report["writable"], false);
    assert_eq!(report["weibo"]["ok"], true);
    assert_eq!(report["weibo"]["source"], "credential_file");
    assert_eq!(report["weibo"]["keyring_configured"], false);
    assert_eq!(report["google_photos"]["source"], "unset");
    assert_eq!(report["google_photos"]["keyring_configured"], false);
    assert!(!String::from_utf8_lossy(&output.stdout).contains(sentinel));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(sentinel));

    let text_output = cli(home.path(), &["auth", "status"]);
    assert!(text_output.status.success());
    let text = String::from_utf8(text_output.stdout).unwrap();
    assert!(text.contains("Linux credential files (not writable)"));
    assert!(text.contains("[Credential file]"));
    assert!(!text.contains(sentinel));

    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let output = cli(home.path(), &["auth", "status", "--json"]);
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["weibo"]["ok"], false);
    assert_eq!(report["weibo"]["source"], "unset");
    assert_eq!(report["weibo"]["keyring_configured"], false);
    assert!(
        report["weibo"]["detail"]
            .as_str()
            .unwrap()
            .contains("only by its owner")
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains(sentinel));
}

#[test]
fn linux_auth_help_identifies_mounted_files_as_read_only() {
    let home = tempfile::tempdir().unwrap();
    for action in ["set", "clear"] {
        let help = cli(home.path(), &["auth", action, "--help"]);
        assert!(help.status.success());
        let text = String::from_utf8(help.stdout).unwrap();
        assert!(text.contains("Unavailable on Linux"));
        assert!(text.contains("read-only mounted credential file"));
    }
}

#[test]
fn headless_reports_and_watch_preflight_are_read_only() {
    use w2g_core::config_profiles::AlbumEntry;
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::{PhotoRecord, PostRecord};

    let home = tempfile::tempdir().unwrap();
    let db_path = home.path().join("state.sqlite3");
    let db = w2g_db::SyncDatabase::open(&db_path).unwrap();
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("Example", vec!["100".to_owned()]))
        .unwrap();
    let mut photo = PhotoRecord::new("cover_pid", "post_pid", PhotoStatus::Uploaded);
    photo.media_key = Some("fixture_key_NOT_EXPOSED".to_owned());
    db.photos
        .record_batch_sync(
            "100",
            1,
            &["post_pid"],
            &[photo],
            Some("Example"),
            &[PostRecord::new("post_pid")],
        )
        .unwrap();
    drop(db);
    let before = fs::read(&db_path).unwrap();

    let summary = cli(home.path(), &["dashboard", "--hours", "24", "--json"]);
    assert!(summary.status.success(), "{summary:?}");
    let value: serde_json::Value = serde_json::from_slice(&summary.stdout).unwrap();
    assert_eq!(value["summary"]["photos_total"], 1);
    assert_eq!(value["activity"]["chart_window_minutes"], 1440);

    let issues = cli(home.path(), &["issues", "--json"]);
    assert!(issues.status.success(), "{issues:?}");
    let value: serde_json::Value = serde_json::from_slice(&issues.stdout).unwrap();
    assert_eq!(value["issues"]["dead_total"], 0);

    let covers = cli(
        home.path(),
        &["album", "cover-candidates", "--album", "Example", "--json"],
    );
    assert!(covers.status.success(), "{covers:?}");
    let value: serde_json::Value = serde_json::from_slice(&covers.stdout).unwrap();
    assert_eq!(value["targets"][0]["candidates"][0]["pid"], "cover_pid");
    assert!(!String::from_utf8_lossy(&covers.stdout).contains("fixture_key_NOT_EXPOSED"));

    for (args, hint) in [
        (&["watch", "run", "--json"][..], "requires --apply"),
        (&["watch", "run", "--apply", "--json"][..], "auth status"),
        (&["watch", "check", "--json"][..], "personal WEIBO_COOKIE"),
    ] {
        let output = cli(home.path(), args);
        assert!(!output.status.success(), "{output:?}");
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["ok"], false);
        assert!(value["error"].as_str().unwrap().contains(hint));
    }

    assert_eq!(fs::read(&db_path).unwrap(), before);
    assert!(!home.path().join("config.toml").exists());
}

#[test]
fn schedule_requires_an_execution_time_only_when_enabled() {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("config.toml");
    let original = "# before\n[runtime]\ndownload_ceiling = 8  # workers\n";
    fs::write(&config, original).unwrap();

    for (flag, label, cleanup_mode) in [
        ("--sync", "Sync", None),
        ("--trash", "Scheduled Cleanup", Some("search-and-trash")),
        ("--trash", "Scheduled Cleanup", Some("archive-to-trash")),
        ("--trash", "Scheduled Cleanup", Some("both")),
    ] {
        let mut args = vec!["schedule", "set", flag, "on", "--json"];
        if let Some(mode) = cleanup_mode {
            args.extend(["--cleanup-mode", mode]);
        }
        let result = cli(home.path(), &args);
        let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert!(!result.status.success(), "{args:?}: {result:?}");
        assert_eq!(
            report["error"].as_str().unwrap(),
            format!(
                "Configuration error: {label} needs at least one fixed time or a nonzero interval when enabled. Add a time or turn it off."
            ),
            "{args:?}: {report}"
        );
        assert_eq!(fs::read_to_string(&config).unwrap(), original);
    }

    // A legacy file may contain either or both dormant enabled schedules.
    fs::write(
        &config,
        format!("{original}\n[desktop]\nauto_sync_enabled = true\nauto_trash_enabled = true\n"),
    )
    .unwrap();
    for flag in ["--sync", "--trash"] {
        let result = cli(home.path(), &["schedule", "set", flag, "off", "--json"]);
        assert!(result.status.success(), "{result:?}");
    }
    let result = cli(
        home.path(),
        &[
            "schedule",
            "set",
            "--sync",
            "on",
            "--sync-at",
            "08:00",
            "--trash",
            "on",
            "--trash-every-hours",
            "6",
            "--json",
        ],
    );
    assert!(result.status.success(), "{result:?}");
    let saved = w2g_core::config::load_config_doc(&config).unwrap().desktop;
    assert!(saved.auto_sync_enabled && saved.auto_trash_enabled);
    assert_eq!(saved.auto_sync_times, ["08:00"]);
    assert_eq!(saved.auto_trash_interval_hours, 6);

    let saved_bytes = fs::read(&config).unwrap();
    for args in [
        &["schedule", "set", "--sync-at", "", "--json"][..],
        &["schedule", "set", "--trash-every-hours", "0", "--json"][..],
    ] {
        let result = cli(home.path(), args);
        assert!(!result.status.success(), "{result:?}");
        assert_eq!(fs::read(&config).unwrap(), saved_bytes);
    }
}

#[test]
fn schedule_updates_only_the_requested_value_and_preserves_toml_formatting() {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("config.toml");
    let initial = concat!(
        "\u{feff}# sample configuration\r\n",
        "[runtime] # worker settings\r\n",
        "download_ceiling   =   8 # workers\r\n",
        "\r\n",
        "# schedule settings\r\n",
        "[desktop]\r\n",
        "auto_sync_times  =  [\r\n",
        "  '07:00', # morning run\r\n",
        "]  # local time\r\n",
        "auto_trash_times = [ '05:00', '05:00' ] # leave untouched\r\n",
        "\r\n",
        "# advanced settings\r\n",
        "[discovery]\r\n",
        "wall_page_delay    =  4.50 # leave formatting\r\n",
        "# end of file\r\n"
    );
    fs::write(&config, initial).unwrap();
    let no_op = cli(home.path(), &["schedule", "set", "--json"]);
    assert!(no_op.status.success(), "{no_op:?}");
    assert_eq!(fs::read(&config).unwrap(), initial.as_bytes());
    let edit = cli(
        home.path(),
        &["schedule", "set", "--sync-at", "08:00", "--json"],
    );
    assert!(edit.status.success(), "{edit:?}");
    let expected = initial.replace("'07:00'", "\"08:00\"");
    assert_eq!(fs::read_to_string(&config).unwrap(), expected);

    let padded = expected.replace("\"08:00\"", "' 08:00 '");
    fs::write(&config, padded).unwrap();
    let appended = cli(
        home.path(),
        &["schedule", "set", "--sync-at", "08:00,18:00", "--json"],
    );
    assert!(appended.status.success(), "{appended:?}");
    let two_times = expected.replace(
        "  \"08:00\", # morning run\r\n",
        "  \"08:00\", # morning run\r\n  \"18:00\",\r\n",
    );
    assert_eq!(fs::read_to_string(&config).unwrap(), two_times);

    let reordered = cli(
        home.path(),
        &["schedule", "set", "--sync-at", "18:00,08:00", "--json"],
    );
    assert!(reordered.status.success(), "{reordered:?}");
    let reordered_text = two_times.replace(
        "  \"08:00\", # morning run\r\n  \"18:00\",\r\n",
        "  \"18:00\",\r\n  \"08:00\", # morning run\r\n",
    );
    assert_eq!(fs::read_to_string(&config).unwrap(), reordered_text);

    let removed = cli(
        home.path(),
        &["schedule", "set", "--sync-at", "18:00", "--json"],
    );
    assert!(removed.status.success(), "{removed:?}");
    assert_eq!(
        fs::read_to_string(&config).unwrap(),
        reordered_text.replace("  \"08:00\", # morning run\r\n", ""),
    );

    let unknown = format!("{expected}unknown_key = 7\r\n");
    fs::write(&config, &unknown).unwrap();
    let edit = cli(
        home.path(),
        &["schedule", "set", "--sync-at", "09:00", "--json"],
    );
    assert!(!edit.status.success(), "{edit:?}");
    assert_eq!(fs::read_to_string(&config).unwrap(), unknown);
}

#[test]
fn schedule_preserves_inline_desktop_table_and_unrelated_settings() {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("config.toml");
    let initial = concat!(
        "# inline desktop settings\n",
        "desktop = { auto_sync_enabled = false, auto_sync_times  =  [ '08:00' ] } # desktop\n",
        "\n[runtime]\ndownload_ceiling   =   8 # workers\n"
    );
    fs::write(&config, initial).unwrap();
    let edit = cli(home.path(), &["schedule", "set", "--sync", "on", "--json"]);
    assert!(edit.status.success(), "{edit:?}");
    let expected = initial.replace("enabled = false", "enabled = true");
    assert_eq!(fs::read_to_string(&config).unwrap(), expected);

    let edit = cli(
        home.path(),
        &["schedule", "set", "--sync-every-hours", "6", "--json"],
    );
    assert!(edit.status.success(), "{edit:?}");
    let updated = fs::read_to_string(&config).unwrap();
    assert!(updated.contains("desktop = {"));
    assert!(updated.contains("auto_sync_times  =  [ '08:00' ]"));
    assert!(updated.ends_with("} # desktop\n\n[runtime]\ndownload_ceiling   =   8 # workers\n"));
    assert_eq!(
        w2g_core::config::load_config_doc(&config)
            .unwrap()
            .desktop
            .auto_sync_interval_hours,
        6
    );
}

#[test]
fn studio_schedule_save_uses_the_same_validation_and_toml_editor() {
    use std::fmt::Write as _;
    use std::sync::Arc;
    use w2g_desktop::{runtime::DesktopRuntime, types::ScheduleUpdateReq};

    let _log_guard = w2g_core::lock_mutex(&crate::LOG_TEST_LOCK);
    for explicit_watch_interval in [None, Some(10)] {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config.toml");
        let mut initial = concat!(
            "# worker settings\n",
            "[runtime]\n",
            "download_ceiling    =    8 # untouched\n\n",
            "[desktop]\n",
            "auto_sync_enabled = false # edit only this value\n",
            "auto_sync_times   = [ '08:00' ]\n",
            "auto_trash_times  = [ '05:00', '05:00' ] # untouched\n",
        )
        .to_owned();
        if let Some(minutes) = explicit_watch_interval {
            writeln!(
                initial,
                "live_watch_interval_minutes = {minutes} # untouched"
            )
            .unwrap();
        }
        fs::write(&config, &initial).unwrap();
        let current_watch_interval = w2g_core::config::load_config_doc(&config)
            .unwrap()
            .desktop
            .live_watch_interval_minutes;
        assert_eq!(
            current_watch_interval,
            explicit_watch_interval.unwrap_or(60)
        );
        let runtime = DesktopRuntime::new(
            home.path().to_path_buf(),
            config.clone(),
            home.path().join("state.sqlite3"),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        let mut req = ScheduleUpdateReq {
            expected: (&w2g_desktop::types::ScheduleDto {
                auto_sync_times: vec!["08:00".into()],
                live_watch_interval_minutes: current_watch_interval,
                ..Default::default()
            })
                .into(),
            auto_sync_enabled: true,
            auto_sync_times: vec![],
            auto_sync_interval_hours: 0,
            auto_sync_interval_start: None,
            auto_trash_enabled: false,
            auto_trash_times: vec!["05:00".to_owned()],
            auto_trash_interval_hours: 0,
            auto_trash_interval_start: None,
            cleanup_change: None,
            live_watch_enabled: false,
            live_watch_interval_minutes: current_watch_interval,
            run_at_login: None,
            close_to_tray: Some(true),
        };
        let err = runtime.update_schedule_sync(&req).unwrap_err();
        assert!(err.message.contains("nonzero interval"));
        assert_eq!(fs::read(&config).unwrap(), initial.as_bytes());
        req.auto_sync_times.push("08:00".to_owned());
        assert!(
            runtime
                .update_schedule_sync(&req)
                .unwrap()
                .auto_sync_enabled
        );
        let expected = initial.replace("= false # edit", "= true # edit");
        assert_eq!(fs::read_to_string(&config).unwrap(), expected);
        runtime.update_schedule_sync(&req).unwrap();
        assert_eq!(fs::read(&config).unwrap(), expected.as_bytes());
        runtime.shutdown_blocking();
    }
}

#[test]
fn linux_schedule_can_show_save_and_clear_without_launching_jobs() {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("config.toml");
    fs::write(&config, "[runtime]\ndownload_ceiling = 8\n").unwrap();
    let before = fs::read(&config).unwrap();
    let output = cli(home.path(), &["schedule", "show", "--json"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fs::read(&config).unwrap(), before);
    let invalid = cli(
        home.path(),
        &["schedule", "set", "--sync-at", "28:00", "--json"],
    );
    assert!(!invalid.status.success());
    assert_eq!(fs::read(&config).unwrap(), before);

    let saved = cli(
        home.path(),
        &[
            "schedule",
            "set",
            "--sync",
            "on",
            "--sync-at",
            "08:00,18:30,08:00",
            "--json",
        ],
    );
    assert!(saved.status.success(), "{saved:?}");
    let settings: serde_json::Value = serde_json::from_slice(&saved.stdout).unwrap();
    assert_eq!(settings["schedule"]["auto_sync_enabled"], true);
    assert_eq!(
        settings["schedule"]["auto_sync_times"],
        serde_json::json!(["08:00", "18:30"])
    );
    assert!(
        fs::read_to_string(&config)
            .unwrap()
            .contains("download_ceiling = 8")
    );
    let cleared = cli(
        home.path(),
        &[
            "schedule",
            "set",
            "--sync",
            "off",
            "--sync-at",
            "",
            "--cleanup-mode",
            "both",
            "--json",
        ],
    );
    assert!(cleared.status.success(), "{cleared:?}");
    let settings: serde_json::Value = serde_json::from_slice(&cleared.stdout).unwrap();
    assert_eq!(settings["schedule"]["auto_sync_enabled"], false);
    assert_eq!(
        settings["schedule"]["auto_sync_times"],
        serde_json::json!([])
    );
    assert_eq!(
        settings["schedule"]["cleanup_scope"]["configured_mode"],
        "both"
    );
    assert!(
        fs::read_to_string(&config)
            .unwrap()
            .contains("scheduled_cleanup = \"both\"")
    );
    assert!(!home.path().join("state.sqlite3").exists());
}

#[test]
fn anchored_schedule_zero_hours_clears_persisted_anchors_without_launching_jobs() {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("config.toml");
    let original = "# Keep unrelated settings\n[runtime]\ndownload_ceiling = 8\n";
    fs::write(&config, original).unwrap();
    let set = cli(
        home.path(),
        &[
            "schedule",
            "set",
            "--sync",
            "on",
            "--sync-every-hours",
            "6",
            "--sync-start",
            "2027-01-01T03:00:00Z",
            "--cleanup",
            "on",
            "--cleanup-every-hours",
            "12",
            "--cleanup-start",
            "2027-01-02T03:00:00Z",
            "--json",
        ],
    );
    assert!(set.status.success(), "{set:?}");
    let unrelated = cli(home.path(), &["schedule", "set", "--watch", "on", "--json"]);
    assert!(unrelated.status.success(), "{unrelated:?}");
    let saved = w2g_core::config::load_config_doc(&config).unwrap().desktop;
    assert_eq!(
        saved.auto_sync_interval_start.as_deref(),
        Some("2027-01-01T03:00:00Z")
    );
    assert_eq!(
        saved.auto_trash_interval_start.as_deref(),
        Some("2027-01-02T03:00:00Z")
    );

    let before = fs::read(&config).unwrap();
    for args in [
        [
            "--sync",
            "off",
            "--sync-every-hours",
            "0",
            "--sync-start",
            "2027-01-01T03:00:00Z",
        ],
        [
            "--cleanup",
            "off",
            "--cleanup-every-hours",
            "0",
            "--cleanup-start",
            "2027-01-02T03:00:00Z",
        ],
    ] {
        let mut command = vec!["schedule", "set"];
        command.extend(args);
        command.push("--json");
        let rejected = cli(home.path(), &command);
        assert!(!rejected.status.success(), "{rejected:?}");
        assert_eq!(fs::read(&config).unwrap(), before);
    }

    let clear = cli(
        home.path(),
        &[
            "schedule",
            "set",
            "--sync-every-hours",
            "0",
            "--sync-at",
            "08:00",
            "--trash",
            "off",
            "--trash-every-hours",
            "0",
            "--json",
        ],
    );
    assert!(clear.status.success(), "{clear:?}");
    let doc = w2g_core::config::load_config_doc(&config).unwrap();
    assert!(doc.desktop.auto_sync_enabled);
    assert_eq!(doc.desktop.auto_sync_times, ["08:00"]);
    assert_eq!(doc.desktop.auto_sync_interval_hours, 0);
    assert!(doc.desktop.auto_sync_interval_start.is_none());
    assert!(!doc.desktop.auto_trash_enabled);
    assert_eq!(doc.desktop.auto_trash_interval_hours, 0);
    assert!(doc.desktop.auto_trash_interval_start.is_none());
    let rendered = fs::read_to_string(&config).unwrap();
    assert!(rendered.contains(original));
    assert!(!rendered.contains("auto_sync_interval_start"));
    assert!(!rendered.contains("auto_trash_interval_start"));
    assert!(!home.path().join("state.sqlite3").exists());
}

#[test]
fn startup_reports_unsupported_on_linux_and_requires_explicit_apply_for_schedule() {
    let home = tempfile::tempdir().unwrap();
    let startup = cli(home.path(), &["startup", "status", "--json"]);
    let response: serde_json::Value = serde_json::from_slice(&startup.stdout).unwrap();
    assert_eq!(response["supported"], false);
    assert!(
        !cli(home.path(), &["startup", "enable", "--json"])
            .status
            .success()
    );
    assert!(
        !cli(home.path(), &["schedule", "run", "--json"])
            .status
            .success()
    );
    assert!(!home.path().join("config.toml").exists());
}

#[test]
fn schedule_help_distinguishes_sync_trash_retries_from_separate_maintenance() {
    let home = tempfile::tempdir().unwrap();
    let output = cli(home.path(), &["schedule", "run", "--help"]);
    assert!(output.status.success(), "{output:?}");
    let help = String::from_utf8_lossy(&output.stdout);
    let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        help.contains(
            "move eligible replaced duplicates to Trash in verified selected destinations"
        )
    );
    assert!(help.contains(
        "Enable the configured cleanup schedule and queued album repairs independently of sync"
    ));
    assert!(!home.path().join("state.sqlite3").exists());
}

#[test]
fn foreground_services_hide_app_lock_metadata_in_all_formats() {
    use w2g_desktop::ipc::app_lock_path_for_db;
    use w2g_platform::lock::ProcessLock;

    let home = tempfile::tempdir().unwrap();
    let db = home.path().join("state.sqlite3");
    let mut holder = ProcessLock::new(app_lock_path_for_db(&db));
    holder
        .acquire_with_metadata("port=12345 token=synthetic_test_data")
        .unwrap();

    for service in ["schedule", "watch"] {
        for format in [None, Some("--json"), Some("--toon")] {
            let mut args = vec![service, "run", "--apply"];
            args.extend(format);
            let output = cli(home.path(), &args);
            assert!(!output.status.success(), "{output:?}");
            let stdout = String::from_utf8(output.stdout).unwrap();
            let stderr = String::from_utf8(output.stderr).unwrap();
            let diagnostic = if format.is_some() { &stdout } else { &stderr };
            assert!(diagnostic.contains("already running"), "{diagnostic}");
            for text in [stdout, stderr] {
                assert!(!text.contains("synthetic_test_data"));
                assert!(!text.contains("port=12345"));
            }
        }
    }
}

#[test]
fn watch_actions_reject_invalid_config_before_credentials() {
    let home = tempfile::tempdir().unwrap();
    fs::write(
        home.path().join("config.toml"),
        "[desktop]\nlive_watch_interval_minutes = 1\n",
    )
    .unwrap();
    for args in [
        &["watch", "check", "--json"][..],
        &["watch", "run", "--apply", "--json"][..],
    ] {
        let output = cli(home.path(), args);
        assert!(!output.status.success());
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(
            value["error"]
                .as_str()
                .unwrap()
                .contains("live_watch_interval_minutes")
        );
    }
}

#[test]
fn schedule_only_normalizes_fixed_times_when_explicitly_edited() {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("config.toml");
    let initial = "# preserve original bytes on no-op\n[desktop]\nauto_trash_times = [\"05:00\", \"05:00\"]\n";
    fs::write(&config, initial).unwrap();

    let untouched = cli(home.path(), &["schedule", "set", "--json"]);
    assert!(untouched.status.success(), "{untouched:?}");
    let report: serde_json::Value = serde_json::from_slice(&untouched.stdout).unwrap();
    assert_eq!(report["changed"], false);
    assert_eq!(fs::read(&config).unwrap(), initial.as_bytes());

    let edit = cli(
        home.path(),
        &["schedule", "set", "--sync-at", "08:00,08:00", "--json"],
    );
    assert!(edit.status.success(), "{edit:?}");
    let saved = w2g_core::config::load_config_doc(&config).unwrap();
    assert_eq!(saved.desktop.auto_sync_times, ["08:00"]);
    assert_eq!(saved.desktop.auto_trash_times, ["05:00", "05:00"]);
}

#[test]
fn foreground_status_and_stop_only_report_a_held_service_lock() {
    use w2g_desktop::ipc::app_lock_path_for_db;
    use w2g_platform::lock::ProcessLock;

    let home = tempfile::tempdir().unwrap();
    let db_path = home.path().join("state.sqlite3");
    drop(w2g_db::SyncDatabase::open(&db_path).unwrap());
    let lock_path = app_lock_path_for_db(&db_path);
    for (mode, label) in [
        ("scheduler", "Foreground scheduler"),
        ("watch", "Foreground Live Feed Watch"),
    ] {
        let mut holder = ProcessLock::new(&lock_path);
        holder
            .acquire_with_metadata(&format!("mode={mode}"))
            .unwrap();

        let status = cli(home.path(), &["status", "--json"]);
        assert!(status.status.success(), "{status:?}");
        let report: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
        assert!(report["desktop_app"].is_null());
        assert_eq!(report["running"], false); // A resident service is not an active sync.
        assert_eq!(
            report["foreground_service"],
            serde_json::json!({
                "mode": mode, "pid": std::process::id()
            })
        );
        let text = cli(home.path(), &["status"]);
        assert!(
            String::from_utf8_lossy(&text.stdout)
                .contains(&format!("{label}: running (pid={})", std::process::id()))
        );
        let toon = cli(home.path(), &["status", "--toon"]);
        let toon = String::from_utf8_lossy(&toon.stdout);
        assert!(toon.contains("foreground_service:"));
        assert!(toon.contains(&format!("mode: {mode}")));
        assert!(!toon.contains("mode="));

        let stop = cli(home.path(), &["stop", "--force", "--json"]);
        assert_eq!(stop.status.code(), Some(1));
        let error: serde_json::Value = serde_json::from_slice(&stop.stdout).unwrap();
        assert_eq!(error["ok"], false);
        let guidance = error["error"].as_str().unwrap();
        for expected in [label, "Ctrl+C", "SIGTERM", "service manager"] {
            assert!(guidance.contains(expected), "{guidance}");
        }
        assert!(holder.held());

        drop(holder);
        // A crash can leave syntactically valid metadata in an unlocked file.
        fs::write(
            &lock_path,
            format!("pid={} mode={mode}\n", std::process::id()),
        )
        .unwrap();
        let status = cli(home.path(), &["status", "--json"]);
        let report: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
        assert!(report["foreground_service"].is_null());
        let stop = cli(home.path(), &["stop", "--json"]);
        assert_eq!(stop.status.code(), Some(1));
        assert!(
            String::from_utf8_lossy(&stop.stdout).contains("No active Weibo2GPhotos Desktop App")
        );
        assert!(!String::from_utf8_lossy(&stop.stdout).contains("SIGTERM"));
    }
}
