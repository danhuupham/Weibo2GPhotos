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
