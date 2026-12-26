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
use weibo2gphotos::cli::maintenance::{
    cmd_check_db, cmd_reset_account, cmd_stats, cmd_status, cmd_vacuum,
};
use weibo2gphotos::cli::{Cli, OutputFormat, run_with_args, run_with_args_io};
use weibo2gphotos::platform::lock::acquire_config_lock;

static LOG_TEST_LOCK: Mutex<()> = Mutex::new(());

#[expect(
    clippy::unwrap_used,
    reason = "integration test helper parses CLI JSON stdout"
)]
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

#[expect(clippy::unwrap_used, reason = "integration test fixture helper")]
fn seed_two_account_db(db_path: &std::path::Path) -> SyncDatabase {
    let db = SyncDatabase::open(db_path).unwrap();
    let mut post = PostRecord::new("p1");
    post.content = Some("Hello Weibo".to_owned());
    let photo1 = PhotoRecord {
        pid: "pid1".to_owned(),
        post_id: "p1".to_owned(),
        status: PhotoStatus::Uploaded,
        media_key: Some("mk1".to_owned()),
        taken_at: None,
        photo_score: 85.0,
        filename: Some("u100-pp1-i01.jpg".to_owned()),
        ext: ".jpg".to_owned(),
        pic_idx: 1,
        total_pics: 1,
        taken_ts: Some(1_700_000_000.0),
        live_video_url: None,
        phash: Some(1),
        width: Some(500),
        height: Some(500),
        face_count: Some(1),
        face_confidence: Some(0.9),
        face_box_norm: None,
        live_embedded: false,
        live_bytes: None,
        final_bytes: Some(1024),
        screen_version: Some(1),
        mux_version: None,
        dedup_key: Some("dk_photo_1".to_owned()),
        caption_status: CaptionStatus::Pending,
        last_error: None,
    };
    let mut photo2 = photo1.clone();
    "pid2".clone_into(&mut photo2.pid);
    "p2".clone_into(&mut photo2.post_id);
    photo2.media_key = Some("mk2".to_owned());
    photo2.filename = Some("u200-pp2-i01.jpg".to_owned());
    photo2.phash = Some(2);
    photo2.dedup_key = Some("dk_photo_2".to_owned());
    db.photos
        .record_batch_sync(
            "100",
            1,
            &["p1".to_owned()],
            &[photo1],
            Some("Alb"),
            &[post],
        )
        .unwrap();
    db.photos
        .record_batch_sync(
            "200",
            1,
            &["p2".to_owned()],
            &[photo2],
            Some("Alb"),
            &[PostRecord::new("p2")],
        )
        .unwrap();
    db
}

#[test]
fn maintenance_db_commands() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    let db = seed_two_account_db(&db_path);

    let cfg = dir.path().join("config.toml");
    std::fs::write(&cfg, "[runtime]\ndownload_ceiling = 8\n").unwrap();
    db.albums
        .upsert_album_entry(
            None,
            w2g_core::config_profiles::AlbumEntry::new(
                "Alb",
                vec!["100".to_owned(), "200".to_owned()],
            ),
        )
        .unwrap();

    let mut out = Vec::new();
    let mut err = Vec::new();
    assert_eq!(
        cmd_stats(&db.db_path, Some(OutputFormat::Json), &mut out).unwrap(),
        0
    );
    let stats_json: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(stats_json["uploaded_photos"], 2);

    out.clear();
    assert_eq!(
        cmd_status(&db.db_path, dir.path(), Some(OutputFormat::Json), &mut out).unwrap(),
        0
    );
    let overview_json: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(overview_json["running"], false);
    assert_eq!(overview_json["stats"]["uploaded_photos"], 2);

    out.clear();
    err.clear();
    assert_eq!(
        cmd_check_db(&db.db_path, Some(OutputFormat::Json), &mut out, &mut err).unwrap(),
        0
    );
    let check_json: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(check_json["ok"], true);
    assert_eq!(check_json["integrity_ok"], true);
    assert_eq!(check_json["issues"].as_array().unwrap().len(), 0);

    out.clear();
    assert_eq!(
        cmd_vacuum(&db.db_path, Some(OutputFormat::Json), &mut out).unwrap(),
        0
    );
    let vacuum_json: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(vacuum_json["ok"], true);

    // Unified non-polymorphic `reset-account --json`: always returns `{"ok": true, "accounts": [...]}` even for 1 UID.
    out.clear();
    assert_eq!(
        cmd_reset_account(
            &db.db_path,
            &["100".to_owned()],
            ResetMode::Discovery,
            true,
            Some(OutputFormat::Json),
            &mut out,
        )
        .unwrap(),
        0
    );
    let reset_one: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(reset_one["ok"], true);
    assert_eq!(reset_one["accounts"].as_array().unwrap().len(), 1);
    assert_eq!(reset_one["accounts"][0]["uid"], "100");
    assert_eq!(reset_one["accounts"][0]["dry_run"], true);
    assert_reset_preview_contract(&reset_one);

    out.clear();
    assert_eq!(
        cmd_reset_account(
            &db.db_path,
            &["100,200".to_owned()],
            ResetMode::Discovery,
            true,
            Some(OutputFormat::Json),
            &mut out,
        )
        .unwrap(),
        0
    );
    let reset_two: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(reset_two["ok"], true);
    assert_eq!(reset_two["accounts"].as_array().unwrap().len(), 2);
    assert_eq!(reset_two["accounts"][0]["uid"], "100");
    assert_eq!(reset_two["accounts"][1]["uid"], "200");

    out.clear();
    assert_eq!(
        cmd_reset_account(
            &db.db_path,
            &["100".to_owned()],
            ResetMode::Wipe,
            false,
            None,
            &mut out,
        )
        .unwrap(),
        0
    );
    assert_eq!(db.get_stats().unwrap().total_photos, 1);
}

fn assert_reset_preview_contract(preview: &Value) {
    insta::assert_json_snapshot!(preview, @r#"
    {
      "ok": true,
      "accounts": [
        {
          "uid": "100",
          "mode": "discovery",
          "dry_run": true,
          "summary": {
            "uid": "100",
            "screen_name": "",
            "full_sync_completed": false,
            "discovery_completed": false,
            "discovery_cursor": null,
            "batches_synced": 1,
            "full_synced_at": null,
            "posts_count": 1,
            "photos_count": 1,
            "uploaded_photos": 1,
            "pending_photos": 0
          },
          "updated": null,
          "wiped": null
        }
      ]
    }
    "#);
}

#[test]
fn reset_account_validates_all_uids_before_mutating() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    let _db = seed_two_account_db(&db_path);

    let mut out = Vec::new();
    let err = cmd_reset_account(
        &db_path,
        &["100".to_owned(), "999".to_owned()],
        ResetMode::Wipe,
        false,
        Some(OutputFormat::Json),
        &mut out,
    )
    .unwrap_err();
    assert!(err.to_string().contains("999"), "{err}");

    let ro = ReadOnlyDb::open(&db_path).unwrap();
    assert_eq!(ro.get_stats().unwrap().total_photos, 2);
}

#[test]
fn reset_account_dry_run_never_opens_db_read_write() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    let db = seed_two_account_db(&db_path);
    drop(db);
    let before = std::fs::read(&db_path).unwrap();

    // A read-only file makes SyncDatabase::open (which commits a write tx) fail.
    let original_perms = std::fs::metadata(&db_path).unwrap().permissions();
    let mut perms = original_perms.clone();
    perms.set_readonly(true);
    std::fs::set_permissions(&db_path, perms).unwrap();

    let mut out = Vec::new();
    assert_eq!(
        cmd_reset_account(
            &db_path,
            &["100".to_owned(), "200".to_owned()],
            ResetMode::Wipe,
            true,
            Some(OutputFormat::Json),
            &mut out,
        )
        .unwrap(),
        0
    );
    let payload: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(payload["accounts"].as_array().unwrap().len(), 2);
    assert!(payload["accounts"][0]["dry_run"].as_bool().unwrap());
    assert_eq!(std::fs::read(&db_path).unwrap(), before);

    std::fs::set_permissions(&db_path, original_perms).unwrap();
}

fn album_set_args<'a>(cfg: &'a str, db: &'a str) -> [&'a str; 11] {
    [
        "weibo2gphotos",
        "--home",
        ".",
        "--config",
        cfg,
        "--db",
        db,
        "album",
        "set",
        "--name",
        "NewAlbum",
    ]
}

#[test]
fn album_set_refuses_invalid_config_before_db_write() {
    let dir = TempDir::new().unwrap();
    let cfg = dir.path().join("config.toml");
    let db_path = dir.path().join("state.sqlite3");
    std::fs::write(&cfg, "[runtime]\ndownload_ceiling = \"not-a-number\"\n").unwrap();
    let (cfg, db) = (cfg.to_str().unwrap(), db_path.to_str().unwrap());

    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut args = album_set_args(cfg, db).to_vec();
    args.push("--uids");
    args.push("100");
    args.push("--json");
    let code = run_with_args_io(args, &mut out, &mut err);
    assert_ne!(code, 0);
    assert!(
        !db_path.exists(),
        "invalid config must fail before state.sqlite3 is touched"
    );
}

#[test]
fn album_set_fails_while_config_lock_is_held() {
    let dir = TempDir::new().unwrap();
    let cfg = dir.path().join("config.toml");
    let db_path = dir.path().join("state.sqlite3");
    std::fs::write(&cfg, "[runtime]\ndownload_ceiling = 8\n").unwrap();
    let guard = acquire_config_lock(&cfg).unwrap();
    let (cfg, db) = (cfg.to_str().unwrap(), db_path.to_str().unwrap());

    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut args = album_set_args(cfg, db).to_vec();
    args.push("--uids");
    args.push("100");
    args.push("--json");
    let code = run_with_args_io(args, &mut out, &mut err);
    assert_ne!(code, 0);
    assert!(
        !db_path.exists(),
        "contended config lock must fail before state.sqlite3 is touched"
    );
    drop(guard);
}

#[test]
fn album_set_locks_config_before_validating_it() {
    // Order pin: with an invalid config AND the config lock held, the lock error must
    // surface. Preload-first would instead report the configuration error.
    let dir = TempDir::new().unwrap();
    let cfg = dir.path().join("config.toml");
    let db_path = dir.path().join("state.sqlite3");
    std::fs::write(&cfg, "[runtime]\ndownload_ceiling = \"not-a-number\"\n").unwrap();
    let guard = acquire_config_lock(&cfg).unwrap();
    let (cfg, db) = (cfg.to_str().unwrap(), db_path.to_str().unwrap());

    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut args = album_set_args(cfg, db).to_vec();
    args.push("--uids");
    args.push("100");
    let code = run_with_args_io(args, &mut out, &mut err);
    assert_ne!(code, 0);
    let err_text = String::from_utf8(err).unwrap();
    assert!(
        err_text.contains("config.toml update"),
        "expected config-lock contention, got: {err_text}"
    );
    assert!(
        !err_text.contains("Configuration error"),
        "lock must be taken before config preload/validation: {err_text}"
    );
    assert!(
        !db_path.exists(),
        "no DB write may happen on lock contention"
    );
    drop(guard);
}

#[test]
fn album_set_and_remove_refused_while_sync_lock_held() {
    use weibo2gphotos::platform::lock::ProcessLock;

    let dir = TempDir::new().unwrap();
    let cfg = dir.path().join("config.toml");
    let db_path = dir.path().join("library/state.sqlite3");
    let mut held = ProcessLock::new(dir.path().join("library/.weibo2gphotos.lock"));
    held.acquire().unwrap();
    let base = [
        "weibo2gphotos",
        "--home",
        dir.path().to_str().unwrap(),
        "--db",
        "library/state.sqlite3",
        "album",
    ];
    let set = ["set", "--name", "NewAlbum", "--uids", "100", "--json"];
    let remove = ["remove", "--name", "NewAlbum", "--json"];
    for action in [set.as_slice(), remove.as_slice()] {
        let args = || base.into_iter().chain(action.iter().copied());
        let config_guard = acquire_config_lock(&cfg).unwrap();
        let (code, payload, _) = run_json_cli(args());
        assert_eq!(code, 1, "config lock must be taken first");
        assert!(
            payload["error"]
                .as_str()
                .unwrap()
                .contains("config.toml update")
        );
        drop(config_guard);

        let (code, payload, _) = run_json_cli(args());
        assert_eq!(code, 2);
        assert_eq!(payload["ok"], false);
        assert!(
            payload["error"]
                .as_str()
                .unwrap()
                .contains(".weibo2gphotos.lock")
        );
        assert!(!db_path.exists(), "no DB write while sync lock is held");
        assert!(acquire_config_lock(&cfg).is_ok());
    }

    held.release();
    assert_eq!(run_json_cli(base.into_iter().chain(set)).0, 0);
    assert!(db_path.exists());
    assert_eq!(run_json_cli(base.into_iter().chain(remove)).0, 0);
    assert!(!held.probe());
}

#[test]
fn photo_trash_live_refused_while_maint_lock_held() {
    use weibo2gphotos::platform::lock::{
        GPHOTOS_MAINT_RESOURCE, ProcessLock, resolve_gphotos_maint_lock_path,
    };

    let dir = TempDir::new().unwrap();
    let cfg = dir.path().join("config.toml");
    let db_path = dir.path().join("state.sqlite3");
    std::fs::write(&cfg, "[runtime]\ndownload_ceiling = 8\n").unwrap();
    let (cfg, db) = (cfg.to_str().unwrap(), db_path.to_str().unwrap());

    let maint_path = resolve_gphotos_maint_lock_path(dir.path());
    let mut held = ProcessLock::for_resource(&maint_path, GPHOTOS_MAINT_RESOURCE);
    held.acquire().unwrap();

    let home = dir.path().to_str().unwrap();
    let args = vec![
        "weibo2gphotos",
        "--home",
        home,
        "--config",
        cfg,
        "--db",
        db,
        "photo",
        "trash",
        "--pid",
        "pid1",
        "--json",
    ];
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_with_args_io(args.clone(), &mut out, &mut err);
    assert_eq!(code, 2);
    let payload: Value = serde_json::from_str(&String::from_utf8(out).unwrap()).unwrap();
    assert_eq!(payload["ok"], false);

    held.release();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_with_args_io(args, &mut out, &mut err);
    assert_ne!(code, 2, "unlocked photo trash must pass the lock gate");
}

#[test]
fn album_apply_paired_lock_contention() {
    use weibo2gphotos::platform::lock::{
        GPHOTOS_MAINT_RESOURCE, ProcessLock, resolve_gphotos_maint_lock_path,
    };

    let _log_guard = w2g_core::lock_mutex(&LOG_TEST_LOCK);
    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let db_path = dir.path().join("state.sqlite3");
    std::fs::write(&cfg_path, "[runtime]\ndownload_ceiling = 8\n").unwrap();

    let apply_args: [&[&str]; 3] = [
        &["album", "prune-shells", "--apply", "--json"][..],
        &[
            "album",
            "repair-shards",
            "--album",
            "Alb",
            "--apply",
            "--json",
        ],
        &[
            "album",
            "remove-items",
            "--album",
            "Alb",
            "--dedup-key",
            "dk1",
            "--apply",
            "--json",
        ][..],
    ];
    let maint_path = resolve_gphotos_maint_lock_path(dir.path());
    let db_lock_path = dir.path().join(".weibo2gphotos.lock");
    let assert_db_lock_free = || {
        let mut probe = ProcessLock::new(&db_lock_path);
        probe.acquire().unwrap();
        probe.release();
    };

    // Maint held: the DB lock (acquired first) is free again immediately
    // after the maint lock fails, even while maint is still held here.
    let mut held_maint = ProcessLock::for_resource(&maint_path, GPHOTOS_MAINT_RESOURCE);
    held_maint.acquire().unwrap();
    for blocked in apply_args {
        let (code, payload) = run_json_cli_with_paths(dir.path(), &cfg_path, &db_path, blocked);
        assert_eq!(code, 2, "expected paired-lock contention for {blocked:?}");
        assert_eq!(payload["ok"], false);
        let error = payload["error"].as_str().unwrap_or_default();
        assert!(
            error.contains(".gphotos_maint.lock") && !error.contains(".weibo2gphotos.lock"),
            "expected maint-lock contention, got: {error}"
        );
        assert_db_lock_free();
    }
    // Text (non-JSON) contention also exits 2 and releases the DB lock.
    let text_code = run_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["album", "prune-shells", "--apply"],
    );
    assert_eq!(text_code, 2);
    assert_db_lock_free();
    held_maint.release();

    // DB held alone (no maint held): fails at the first lock, maint untouched.
    let mut held_db = ProcessLock::new(&db_lock_path);
    held_db.acquire().unwrap();
    for blocked in apply_args {
        let (code, payload) = run_json_cli_with_paths(dir.path(), &cfg_path, &db_path, blocked);
        assert_eq!(code, 2, "expected DB-lock contention for {blocked:?}");
        assert_eq!(payload["ok"], false);
        let error = payload["error"].as_str().unwrap_or_default();
        assert!(
            error.contains(".weibo2gphotos.lock"),
            "expected DB-lock contention, got: {error}"
        );
        let mut probe_maint = ProcessLock::for_resource(&maint_path, GPHOTOS_MAINT_RESOURCE);
        probe_maint.acquire().unwrap();
        probe_maint.release();
    }
    held_db.release();
}

const CLI_PARSE_SAMPLES: &[&[&str]] = &[
    &["weibo2gphotos", "schedule", "show", "--json"],
    &[
        "weibo2gphotos",
        "schedule",
        "set",
        "--sync",
        "on",
        "--sync-at",
        "08:00",
        "--dry-run",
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

#[expect(
    clippy::panic,
    reason = "integration test helper fails fast on invalid CLI sample"
)]
fn assert_cli_subcommand_parsing() {
    for argv in CLI_PARSE_SAMPLES {
        let _ = Cli::try_parse_from(*argv).unwrap_or_else(|e| panic!("failed {argv:?}: {e}"));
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

#[expect(
    clippy::unwrap_used,
    reason = "integration test helper asserts CLI album CRUD roundtrip"
)]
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

#[expect(
    clippy::unwrap_used,
    reason = "integration test helper asserts CLI album set and list"
)]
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

#[expect(
    clippy::unwrap_used,
    reason = "integration test helper asserts CLI album rename, remove, and metadata preservation"
)]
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

#[test]
fn cli_live_search_and_sort_order_need_both_locks() {
    let _log_guard = w2g_core::lock_mutex(&LOG_TEST_LOCK);
    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let db_path = dir.path().join("state.sqlite3");
    std::fs::write(&cfg_path, "[runtime]\ndownload_ceiling = 8\n").unwrap();

    // Keep an open SyncDatabase writer AND ProcessLock active, mirroring a live sync run.
    let live_sync_db = SyncDatabase::open(&db_path).unwrap();
    live_sync_db
        .albums
        .upsert_album_entry(
            None,
            w2g_core::config_profiles::AlbumEntry::new("Alb", vec!["100".to_owned()]),
        )
        .unwrap();
    live_sync_db
        .photos
        .record_batch_sync(
            "100",
            1,
            &["p1"],
            &[],
            Some("Alb"),
            &[PostRecord::new("p1")],
        )
        .unwrap();

    let lock_path = dir.path().join(".weibo2gphotos.lock");
    let mut sync_lock = weibo2gphotos::platform::lock::ProcessLock::new(&lock_path);
    sync_lock.acquire().unwrap();

    // Exclusive DB maintenance and live paired maintenance return lock contention (2).
    for blocked in [
        &["vacuum", "--json"][..],
        &["reset-account", "--uid", "100", "--mode", "wipe", "--json"][..],
        &["set-sort-order", "--json"][..],
        &["search-and-trash", "--json"][..],
        &["search-and-archive", "--json"][..],
    ] {
        let (code, payload) = run_json_cli_with_paths(dir.path(), &cfg_path, &db_path, blocked);
        assert_eq!(code, 2);
        assert_eq!(payload["ok"], false);
        assert!(payload["error"].as_str().is_some_and(|s| !s.is_empty()));
    }

    // Discovery reset and search previews stay independent of the foreground run.
    for allowed in [
        &["reset-account", "--uid", "100", "--mode", "discovery"][..],
        &["search-and-trash", "--dry-run"][..],
        &["search-and-archive", "--dry-run"][..],
    ] {
        assert_eq!(
            run_cli_with_paths(dir.path(), &cfg_path, &db_path, allowed),
            0
        );
    }

    sync_lock.release();
    live_sync_db.close();

    // Holding `.gphotos_maint.lock` blocks live search-and-trash, search-and-archive,
    // and set-sort-order with exit code 2, while dry-runs and `check-db` succeed.
    let maint_lock_path =
        weibo2gphotos::platform::lock::resolve_gphotos_maint_lock_path(dir.path());
    let mut maint_lock = weibo2gphotos::platform::lock::ProcessLock::for_resource(
        &maint_lock_path,
        weibo2gphotos::platform::lock::GPHOTOS_MAINT_RESOURCE,
    );
    maint_lock.acquire().unwrap();

    for blocked in [
        &["search-and-trash", "--json"][..],
        &["search-and-archive", "--json"][..],
        &["set-sort-order", "--json"][..],
    ] {
        let (code, payload) = run_json_cli_with_paths(dir.path(), &cfg_path, &db_path, blocked);
        assert_eq!(code, 2, "expected lock contention for {blocked:?}");
        assert_eq!(payload["ok"], false);
    }

    for unblocked in [
        &["search-and-trash", "--dry-run"][..],
        &["search-and-archive", "--dry-run"][..],
        &["set-sort-order", "--dry-run"][..],
        &["check-db"][..],
    ] {
        assert_eq!(
            run_cli_with_paths(dir.path(), &cfg_path, &db_path, unblocked),
            0,
            "expected {unblocked:?} to run without .gphotos_maint.lock contention"
        );
    }
    maint_lock.release();
}

#[test]
fn restore_trash_dry_run_succeeds_without_config_toml() {
    let _log_guard = w2g_core::lock_mutex(&LOG_TEST_LOCK);
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    drop(SyncDatabase::open(&db_path).unwrap());
    let missing_cfg = dir.path().join("nonexistent-config.toml");

    let (ok_code, ok_json, _) = run_json_cli([
        "weibo2gphotos",
        "--home",
        dir.path().to_str().unwrap(),
        "--config",
        missing_cfg.to_str().unwrap(),
        "--db",
        db_path.to_str().unwrap(),
        "restore-trash",
        "--keyword",
        "poster",
        "--keyword",
        "Books & magazines",
        "--dry-run",
        "--json",
    ]);
    assert_eq!(ok_code, 0);
    assert_eq!(ok_json["ok"], true);
    assert_eq!(ok_json["dry_run"], true);
    assert_eq!(ok_json["restored"], 0);
    assert_eq!(ok_json["keywords"], json!(["poster", "Books & magazines"]));

    let (bad_code, bad_json, _) = run_json_cli([
        "weibo2gphotos",
        "--home",
        dir.path().to_str().unwrap(),
        "--config",
        missing_cfg.to_str().unwrap(),
        "--db",
        db_path.to_str().unwrap(),
        "restore-trash",
        "--keyword",
        "   ",
        "--dry-run",
        "--json",
    ]);
    assert_ne!(bad_code, 0);
    assert_eq!(bad_json["ok"], false);
    assert!(bad_json["error"].as_str().is_some_and(|s| !s.is_empty()));
}

#[expect(clippy::unwrap_used, reason = "integration test fixture helper")]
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

#[test]
fn cli_cover_subcommands_emit_consistent_json_schemas() {
    let _log_guard = w2g_core::lock_mutex(&LOG_TEST_LOCK);
    let (dir, cfg_path, db_path) = seed_operational_json_workspace();

    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums.set_cover_pick("200", "pid1").unwrap();
    db.close();

    let (cand_code, cand_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["set-covers", "--dry-run", "--json"],
    );
    assert_eq!(cand_code, 0);
    assert_eq!(cand_json["ok"], true);
    assert_eq!(cand_json["planned"].as_array().unwrap().len(), 1);
    assert_eq!(cand_json["planned"][0]["album_name"], "AlbHigh");
}

#[test]
fn cli_set_covers_reports_skipped_applied_pick_and_force_overrides() {
    let _log_guard = w2g_core::lock_mutex(&LOG_TEST_LOCK);
    let (dir, cfg_path, db_path) = seed_operational_json_workspace();

    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums.set_cover_pick("200", "pid1").unwrap();
    let snapshot = db
        .albums
        .list_covers(None)
        .unwrap()
        .into_iter()
        .find(|row| row.pid == "pid1")
        .expect("seeded pick");
    assert!(
        db.albums
            .mark_cover_applied(&snapshot, "gp-aid-high", "mk1")
            .unwrap()
    );
    drop(db);

    let (code, json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["set-covers", "--dry-run", "--json"],
    );
    assert_eq!(code, 0);
    assert_eq!(json["planned"].as_array().unwrap().len(), 1);
    assert_eq!(json["skipped"].as_array().unwrap().len(), 1);
    assert_eq!(json["skipped"][0]["album_name"], "AlbHigh");

    let (code, json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["set-covers", "--dry-run", "--force", "--json"],
    );
    assert_eq!(code, 0);
    assert_eq!(json["planned"].as_array().unwrap().len(), 1);
    assert_eq!(json["skipped"].as_array().unwrap().len(), 0);

    let home_str = dir.path().to_string_lossy();
    let cfg_str = cfg_path.to_string_lossy();
    let db_str = db_path.to_string_lossy();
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
            "set-covers",
            "--dry-run",
        ],
        &mut out,
        &mut err,
    );
    assert_eq!(code, 0);
    let stdout = String::from_utf8(out).unwrap();
    assert!(
        stdout.contains("Skipped 1 already-applied cover(s)."),
        "unexpected stdout: {stdout}"
    );
    assert!(!stdout.contains("[dry-run] AlbHigh"), "stdout: {stdout}");
}

#[test]
fn cli_gphotos_maintenance_subcommands_emit_consistent_json_schemas() {
    let _log_guard = w2g_core::lock_mutex(&LOG_TEST_LOCK);
    let (dir, cfg_path, db_path) = seed_operational_json_workspace();

    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums.set_cover_pick("200", "pid1").unwrap();
    db.close();
    let (covers_code, covers_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["set-covers", "--dry-run", "--json"],
    );
    assert_eq!(covers_code, 0);
    assert_eq!(covers_json["ok"], true);
    assert_eq!(covers_json["dry_run"], true);
    assert_eq!(covers_json["no_matching_albums"], false);
    assert_eq!(covers_json["planned"].as_array().unwrap().len(), 1);
    assert_eq!(covers_json["planned"][0]["album_name"], "AlbHigh");

    let (order_code, order_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["set-sort-order", "--dry-run", "--json"],
    );
    assert_eq!(order_code, 0);
    assert_eq!(order_json["ok"], true);
    assert_eq!(order_json["dry_run"], true);
    assert_eq!(order_json["targets"].as_array().unwrap().len(), 1);
    assert_eq!(order_json["targets"][0]["album_name"], "AlbHigh");

    let (trash_code, trash_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &[
            "search-and-trash",
            "--album",
            "AlbHigh",
            "--exclude-album",
            "AlbLow",
            "--dry-run",
            "--json",
        ],
    );
    assert_eq!(trash_code, 0);
    assert_eq!(trash_json["ok"], true);
    assert_eq!(trash_json["dry_run"], true);
    assert_eq!(trash_json["sources_checked"], 0);
    assert_eq!(trash_json["trashed"], 0);

    let (archive_code, archive_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["search-and-archive", "--dry-run", "--json"],
    );
    assert_eq!(archive_code, 0);
    assert_eq!(archive_json["ok"], true);
    assert_eq!(archive_json["dry_run"], true);
    assert_eq!(archive_json["sources_checked"], 0);
    assert_eq!(archive_json["archived"], 0);

    let (bad_album_code, bad_album_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &[
            "search-and-archive",
            "--album",
            "UnknownAlbum",
            "--dry-run",
            "--json",
        ],
    );
    assert_eq!(bad_album_code, 1);
    assert_eq!(bad_album_json["ok"], false);
    assert!(
        bad_album_json["error"]
            .as_str()
            .unwrap_or_default()
            .contains("not found in configured albums")
    );
}

#[expect(clippy::unwrap_used, reason = "integration test fixture helper")]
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
    use weibo2gphotos::platform::lock::ProcessLock;

    let _log_guard = w2g_core::lock_mutex(&LOG_TEST_LOCK);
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
    let _log_guard = w2g_core::lock_mutex(&LOG_TEST_LOCK);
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

#[expect(clippy::unwrap_used, reason = "integration test fixture helper")]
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
fn output_flags_conflict_on_operational_commands_and_are_unknown_on_app() {
    use clap::error::ErrorKind;

    fn check(command: &clap::Command, path: &[&str]) {
        for child in command.get_subcommands() {
            let mut args = path.to_vec();
            args.push(child.get_name());
            if child.has_subcommands() {
                check(child, &args);
            } else if args == ["weibo2gphotos", "app"] {
                for flag in ["--json", "--toon"] {
                    let err = Cli::try_parse_from(args.iter().copied().chain([flag])).unwrap_err();
                    assert_eq!(err.kind(), ErrorKind::UnknownArgument, "app {flag}");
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
    use weibo2gphotos::platform::lock::ProcessLock;

    let _log_guard = w2g_core::lock_mutex(&LOG_TEST_LOCK);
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
fn cli_photo_list_and_show_emit_agent_friendly_json() {
    let _log_guard = w2g_core::lock_mutex(&LOG_TEST_LOCK);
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
    let _log_guard = w2g_core::lock_mutex(&LOG_TEST_LOCK);
    let (dir, cfg_path, db_path) = seed_operational_json_workspace();

    let (dry_code, dry_json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["photo", "set-cover", "--pid", "pid1", "--dry-run", "--json"],
    );
    assert_eq!(dry_code, 0);
    assert_eq!(dry_json["ok"], true);
    assert_eq!(dry_json["dry_run"], true);
    assert_eq!(dry_json["album_name"], "AlbHigh");
    assert_eq!(dry_json["media_key"], "mk1");
    assert!(
        ReadOnlyDb::open(&db_path)
            .unwrap()
            .query_album_covers(None)
            .unwrap()
            .is_empty(),
        "dry-run must not write a cover pick"
    );

    let (code, json) = run_json_cli_with_paths(
        dir.path(),
        &cfg_path,
        &db_path,
        &["photo", "set-cover", "--pid", "pid1", "--json"],
    );
    assert_eq!(code, 0);
    assert_eq!(json["ok"], true);
    assert_eq!(json["album_name"], "AlbHigh");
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
    let _log_guard = w2g_core::lock_mutex(&LOG_TEST_LOCK);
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
    let _log_guard = w2g_core::lock_mutex(&LOG_TEST_LOCK);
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

#[test]
fn readme_subcommand_list_matches_clap_cli() {
    let readme_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../README.md");
    let readme = std::fs::read_to_string(&readme_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", readme_path.display()));
    let line = readme
        .lines()
        .find(|line| line.contains("runs all subcommands directly ("))
        .expect("README.md must list CLI subcommands");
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
        "README.md CLI subcommand list drifted from Cli"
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
