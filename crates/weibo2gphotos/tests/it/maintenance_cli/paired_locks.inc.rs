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
    use w2g_platform::lock::ProcessLock;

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
    use w2g_platform::lock::{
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
    use w2g_platform::lock::{
        GPHOTOS_MAINT_RESOURCE, ProcessLock, resolve_gphotos_maint_lock_path,
    };

    let _log_guard = w2g_core::lock_mutex(LOG_TEST_LOCK);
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
