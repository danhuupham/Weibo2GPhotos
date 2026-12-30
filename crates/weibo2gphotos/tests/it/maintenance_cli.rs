//! Offline unit/integration tests for DB maintenance commands and CLI dispatch.

use std::collections::BTreeSet;
use std::sync::Mutex;

use clap::{CommandFactory, Parser};
use serde_json::{Value, json};
use tempfile::TempDir;
use w2g_core::config_profiles::KeywordScope;
use w2g_core::models::{CaptionStatus, PhotoStatus};
use w2g_db::records::{PendingPhoto, PhotoRecord, PostRecord};
use w2g_db::{ReadOnlyDb, ResetMode, SyncDatabase};
use w2g_platform::lock::acquire_config_lock;
use weibo2gphotos::cli::maintenance::{
    cmd_check_db, cmd_reset_account, cmd_stats, cmd_status, cmd_vacuum,
};
use weibo2gphotos::cli::{Cli, OutputFormat, run_with_args, run_with_args_io};

static LOG_TEST_LOCK: &Mutex<()> = &crate::LOG_TEST_LOCK;

fn run_json_cli<I, T>(args: I) -> (i32, Value, String)
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_with_args_io(args, &mut out, &mut err);
    let stdout = String::from_utf8(out).unwrap();
    let stderr = String::from_utf8(err).unwrap();
    let parsed: Result<Value, _> = serde_json::from_str(&stdout);
    assert!(
        parsed.is_ok(),
        "invalid JSON stdout ({:?}): {stdout:?}\nstderr: {stderr:?}",
        parsed.as_ref().err()
    );
    (code, parsed.unwrap(), stderr)
}

include!("maintenance_cli/database_reset.inc.rs");

include!("maintenance_cli/paired_locks.inc.rs");

include!("maintenance_cli/command_contracts.inc.rs");

include!("maintenance_cli/config.inc.rs");

fn run_cli_with_paths(
    home: &std::path::Path,
    cfg_path: &std::path::Path,
    db_path: &std::path::Path,
    extra: &[&str],
) -> i32 {
    let home_str = home.to_string_lossy();
    let cfg_str = cfg_path.to_string_lossy();
    let db_str = db_path.to_string_lossy();
    let mut argv = vec![
        "weibo2gphotos",
        "--home",
        home_str.as_ref(),
        "--config",
        cfg_str.as_ref(),
        "--db",
        db_str.as_ref(),
    ];
    argv.extend_from_slice(extra);
    run_with_args(argv)
}

fn run_json_cli_with_paths(
    home: &std::path::Path,
    cfg_path: &std::path::Path,
    db_path: &std::path::Path,
    extra: &[&str],
) -> (i32, Value) {
    let home_str = home.to_string_lossy();
    let cfg_str = cfg_path.to_string_lossy();
    let db_str = db_path.to_string_lossy();
    let mut argv = vec![
        "weibo2gphotos",
        "--home",
        home_str.as_ref(),
        "--config",
        cfg_str.as_ref(),
        "--db",
        db_str.as_ref(),
    ];
    argv.extend_from_slice(extra);
    let (code, val, _) = run_json_cli(argv);
    (code, val)
}

include!("maintenance_cli/maintenance_guard.inc.rs");

fn seed_operational_json_workspace() -> (TempDir, std::path::PathBuf, std::path::PathBuf) {
    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let db_path = dir.path().join("state.sqlite3");
    std::fs::write(&cfg_path, "[runtime]\ndownload_ceiling = 8\n").unwrap();

    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums
        .upsert_album_entry(
            None,
            w2g_core::config_profiles::AlbumEntry::new("AlbLow", vec!["100".to_owned()]),
        )
        .unwrap();
    db.albums
        .upsert_album_entry(
            None,
            w2g_core::config_profiles::AlbumEntry::new("AlbHigh", vec!["200".to_owned()]),
        )
        .unwrap();
    db.albums.set_album_id("AlbHigh", "gp-aid-high").unwrap();
    let now_ts = jiff::Timestamp::now().as_second() as f64;
    let mut photo = PhotoRecord::new("pid1", "p1", PhotoStatus::Uploaded);
    photo.media_key = Some("mk1".to_owned());
    photo.dedup_key = Some("dk1".to_owned());
    photo.filename = Some("u200-pp1-i01.jpg".to_owned());
    photo.taken_ts = Some(now_ts);
    photo.photo_score = 92.5;
    db.photos
        .record_batch_sync(
            "200",
            1,
            &["p1".to_owned()],
            &[photo],
            Some("AlbHigh"),
            &[PostRecord::new("p1")],
        )
        .unwrap();
    db.close();
    (dir, cfg_path, db_path)
}

include!("maintenance_cli/cover_and_sort_reports.inc.rs");

include!("maintenance_cli/album_shards.inc.rs");

include!("maintenance_cli/library_queries_and_actions.inc.rs");

#[test]
fn cli_guide_subcommand_list_matches_clap_cli() {
    let readme = include_str!("../../../../README.md");
    assert!(
        readme.contains("](docs/cli-and-automation.md)"),
        "README must link the CLI guide"
    );
    let line = include_str!("../../../../docs/cli-and-automation.md")
        .lines()
        .find(|line| line.contains("runs all subcommands directly ("))
        .expect("CLI guide must list CLI subcommands");
    let (_, after_open) = line.split_once('(').expect("opening paren");
    let (inside, _) = after_open.split_once(')').expect("closing paren");
    let documented: BTreeSet<String> = inside
        .split(',')
        .map(|part| part.trim().trim_matches('`').to_owned())
        .filter(|name| !name.is_empty())
        .collect();
    let actual: BTreeSet<String> = Cli::command()
        .get_subcommands()
        .filter(|cmd| !cmd.is_hide_set() && cmd.get_name() != "help")
        .map(|cmd| cmd.get_name().to_owned())
        .collect();
    assert_eq!(
        documented, actual,
        "CLI guide subcommand list drifted from Cli"
    );
}

#[test]
fn cli_auth_status_json_reports_local_readiness() {
    let dir = TempDir::new().unwrap();
    let home = dir.path().to_string_lossy().into_owned();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_with_args_io(
        ["weibo2gphotos", "--home", &home, "auth", "status", "--json"],
        &mut out,
        &mut err,
    );
    assert_eq!(code, 0, "stderr={}", String::from_utf8_lossy(&err));
    let payload: Value = serde_json::from_slice(&out).expect("valid auth status json");
    assert_eq!(payload["ok"], true);
    assert!(payload["backend"].is_string());
    assert!(payload["weibo"]["ok"].is_boolean());
    assert!(payload["google_photos"]["ok"].is_boolean());

    // Offline CLI tests default to NullCredentialStore so `auth clear --json` returns the
    // shared error envelope without touching the machine's live OS keyring.
    let mut clear_out = Vec::new();
    let mut clear_err = Vec::new();
    let clear_code = run_with_args_io(
        [
            "weibo2gphotos",
            "--home",
            &home,
            "auth",
            "clear",
            "gp-auth",
            "--json",
        ],
        &mut clear_out,
        &mut clear_err,
    );
    assert_eq!(clear_code, 1);
    let clear_payload: Value =
        serde_json::from_slice(&clear_out).expect("valid auth clear json error envelope");
    assert_eq!(clear_payload["ok"], false);
    assert!(
        clear_payload["error"]
            .as_str()
            .is_some_and(|m| m.contains("OS keyring"))
    );
}

#[test]
fn album_cover_candidates_cli_returns_up_to_36_ranked_candidates_without_repeats() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("state.sqlite3");
    let db = SyncDatabase::open(&db_path).expect("open db");
    db.albums
        .upsert_album_entry(
            None,
            w2g_core::config_profiles::AlbumEntry::new("Ranked", vec!["100".to_owned()]),
        )
        .expect("seed album");
    let photos: Vec<_> = (1..=40)
        .map(|n| {
            let mut photo =
                PhotoRecord::new(format!("pid_{n:02}"), "post_1", PhotoStatus::Uploaded);
            photo.media_key = Some(format!("secret_key_{n:02}"));
            photo.photo_score = 100.0 - f64::from(n);
            photo
        })
        .collect();
    db.photos
        .record_batch_sync(
            "100",
            1,
            &["post_1"],
            &photos,
            Some("Ranked"),
            &[PostRecord::new("post_1")],
        )
        .expect("seed 40 candidates");
    drop(db);

    let home = dir.path().to_string_lossy().into_owned();
    let (code, payload, stderr) = run_json_cli([
        "weibo2gphotos",
        "--home",
        &home,
        "album",
        "cover-candidates",
        "--album",
        "Ranked",
        "--json",
    ]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(payload["ok"], true);
    let candidates = payload["targets"][0]["candidates"]
        .as_array()
        .expect("candidates array");
    assert_eq!(candidates.len(), 36);
    assert_eq!(candidates[0]["pid"], "pid_01");
    assert_eq!(candidates[35]["pid"], "pid_36");
    let unique: BTreeSet<&str> = candidates
        .iter()
        .map(|c| c["pid"].as_str().expect("pid string"))
        .collect();
    assert_eq!(unique.len(), 36);
    assert!(!payload.to_string().contains("secret_key_"));
}
