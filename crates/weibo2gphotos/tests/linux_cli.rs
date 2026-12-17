#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

#[expect(
    clippy::unwrap_used,
    reason = "test helper requires the compiled CLI to be runnable"
)]
fn cli(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_weibo2gphotos"))
        .arg("--home")
        .arg(home)
        .env("W2G_CREDENTIALS_DIR", home)
        .env_remove("CREDENTIALS_DIRECTORY")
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
    assert!(String::from_utf8_lossy(&app.stderr).contains("Desktop Studio requires Windows"));

    let background = cli(home.path(), &["sync", "--background", "--json"]);
    assert!(!background.status.success());
    assert!(String::from_utf8_lossy(&background.stdout).contains("without --background"));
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
    assert_eq!(report["weibo"]["keyring_configured"], true);
    assert!(!String::from_utf8_lossy(&output.stdout).contains(sentinel));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(sentinel));

    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let output = cli(home.path(), &["auth", "status", "--json"]);
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["weibo"]["ok"], false);
    assert!(
        report["weibo"]["detail"]
            .as_str()
            .unwrap()
            .contains("only by its owner")
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains(sentinel));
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
fn linux_schedule_can_preview_save_and_clear_without_launching_jobs() {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("config.toml");
    fs::write(&config, "[runtime]\ndownload_ceiling = 8\n").unwrap();
    let before = fs::read(&config).unwrap();
    for extra in [
        &["schedule", "show", "--json"][..],
        &[
            "schedule",
            "set",
            "--sync",
            "on",
            "--sync-at",
            "08:00,18:30,08:00",
            "--dry-run",
            "--json",
        ][..],
    ] {
        let output = cli(home.path(), extra);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(fs::read(&config).unwrap(), before);
    }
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
fn foreground_services_hide_app_lock_metadata_in_all_formats() {
    use weibo2gphotos::desktop::ipc::app_lock_path_for_db;
    use weibo2gphotos::platform::lock::ProcessLock;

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
