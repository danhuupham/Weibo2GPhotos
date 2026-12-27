//! Offline unit and loopback IPC tests for Desktop Studio runtime and IPC helpers.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tempfile::TempDir;
use w2g_core::config::{load_config_doc, save_config_doc};
use w2g_core::config_profiles::KeywordScope;
use w2g_core::config_profiles::{AlbumEntry, ConfigDocument};
use w2g_core::credentials::{CredentialKey, CredentialStore, MemoryCredentialStore};
use w2g_db::{ReadOnlyDb, SyncDatabase};
use weibo2gphotos::desktop::ipc::{
    APP_LOCK_FILENAME, AppEndpoint, app_lock_path_for_db, fetch_app_state,
    format_app_holder_metadata, parse_app_holder, probe_or_wait_starting_app, probe_running_app,
    send_app_show, send_app_stop, send_app_sync_start, send_app_sync_stop,
};
use weibo2gphotos::desktop::ipc_server::{AppBackend, IpcServer};
use weibo2gphotos::desktop::runtime::{DesktopRuntime, TrayVisualState};
use weibo2gphotos::desktop::types::{
    AlbumConfigDto, AlbumDeleteReq, AlbumOverrides, AlbumUpsertReq, BackendErrorKind,
    CredentialsUpdateReq, JobKind, JobPhase, JobStartReq, LastJobOutcomeDto, SyncStartReq,
};
use weibo2gphotos::platform::lock::{
    GPHOTOS_MAINT_RESOURCE, ProcessLock, resolve_gphotos_maint_lock_path,
};

static LOG_TEST_LOCK: &Mutex<()> = &crate::LOG_TEST_LOCK;

#[test]
fn test_app_holder_parsing_and_lock_path() {
    let data = Path::new("Data");
    assert_eq!(
        app_lock_path_for_db(&data.join("state.sqlite3")),
        data.join(APP_LOCK_FILENAME)
    );
    assert_eq!(
        app_lock_path_for_db(Path::new("state.sqlite3")),
        Path::new(".").join(APP_LOCK_FILENAME)
    );

    let meta = format_app_holder_metadata(45678, "abc123def");
    assert_eq!(meta, "port=45678 token=abc123def");
    let parsed = parse_app_holder("pid=4242 port=45678 token=abc123def").unwrap();
    assert_eq!(
        parsed,
        AppEndpoint {
            pid: 4242,
            port: 45678,
            token: "abc123def".to_owned(),
        }
    );

    assert_eq!(parse_app_holder("pid=0 port=45678 token=abc"), None);
    assert_eq!(parse_app_holder("pid=42 port=0 token=abc"), None);
    assert_eq!(parse_app_holder("pid=42 port=45678"), None);

    // probe_or_wait_starting_app waits for `"starting"` holder to publish port+token.
    let dir = TempDir::new().unwrap();
    let starting_lock = dir.path().join(".weibo2gphotos.app.lock");
    let mut lock = ProcessLock::new(&starting_lock);
    lock.acquire_with_metadata("starting").unwrap();
    let updater_lock = Arc::new(Mutex::new(lock));
    let updater_ref = Arc::clone(&updater_lock);
    let handle = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(120));
        updater_ref
            .lock()
            .unwrap()
            .update_holder(&format_app_holder_metadata(45679, "tok123"));
    });
    let ep = probe_or_wait_starting_app(&starting_lock).expect("waited for starting app");
    assert_eq!(ep.port, 45679);
    assert_eq!(ep.token, "tok123");
    handle.join().unwrap();
    updater_lock.lock().unwrap().release();
}

#[test]
fn test_probe_running_app_retries_partial_holder() {
    let dir = TempDir::new().unwrap();
    let lock_path = dir.path().join(".weibo2gphotos.app.lock");
    let mut lock = ProcessLock::new(&lock_path);
    // Actually-partial holder: pid + port are published (`pid=<pid> port=45680`) but the
    // token is not, so the holder does not parse yet. Assert that before probing.
    lock.acquire_with_metadata("port=45680").unwrap();
    assert!(lock.probe());
    assert_eq!(
        parse_app_holder(&lock.read_holder()),
        None,
        "holder must be partial before the probe starts"
    );
    let shared = Arc::new(Mutex::new(lock));

    // Publish the full endpoint at 30ms: after the probe's first reads (~0ms, ~25ms) and
    // inside its 3x25ms retry window, so a probe with no retry loop (or only one retry)
    // still sees the partial holder and returns None.
    let updater = {
        let shared = Arc::clone(&shared);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            shared
                .lock()
                .unwrap()
                .update_holder(&format_app_holder_metadata(45680, "tok456"));
        })
    };
    let ep = probe_running_app(&lock_path).expect("endpoint published during retry window");
    assert_eq!(ep.port, 45680);
    assert_eq!(ep.token, "tok456");
    updater.join().unwrap();
    shared.lock().unwrap().release();
}

#[expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration test helper asserts desktop runtime responses"
)]
fn assert_runtime_config_and_check_db(runtime: &DesktopRuntime) {
    let initial_state = runtime.app_state().unwrap();
    assert!(initial_state.db_exists);
    assert!(initial_state.auth.weibo_ok);
    assert_eq!(initial_state.album_count, 0);
    assert!(initial_state.active_job.is_none());

    if std::env::var_os("WEIBO_COOKIE").is_none() {
        let bad_err = runtime
            .update_credentials_sync(&CredentialsUpdateReq {
                gp_auth_data: None,
                weibo_cookie: Some("SUB=;".to_owned()),
            })
            .unwrap_err();
        assert_eq!(bad_err.kind, BackendErrorKind::BadRequest);
        assert!(bad_err.message.contains("SUB"));

        let saved = runtime
            .update_credentials_sync(&CredentialsUpdateReq {
                gp_auth_data: None,
                weibo_cookie: Some(
                    "Cookie: SINAGLOBAL=1.2; SUB=_2A25personal; SUBP=0033xyz; UOR=ref;".to_owned(),
                ),
            })
            .unwrap();
        assert!(saved.auth.weibo_ok, "auth={:?}", saved.auth);
        assert!(saved.auth.weibo_keyring_configured);
        assert!(saved.auth.weibo_personal);
        assert!(
            saved
                .auth
                .weibo_detail
                .contains("Personal cookie configured (SUB, SUBP)")
        );
        assert!(saved.summary.contains("stripped 2 non-essential"));

        let cleared = runtime
            .update_credentials_sync(&CredentialsUpdateReq {
                gp_auth_data: None,
                weibo_cookie: Some(String::new()),
            })
            .unwrap();
        assert!(cleared.auth.weibo_ok);
        assert!(!cleared.auth.weibo_personal);
        assert!(!cleared.auth.weibo_keyring_configured);
    }

    let upserted = runtime
        .upsert_album_sync(AlbumUpsertReq {
            original_name: None,
            name: "Test Album".to_owned(),
            han: Some("测试".to_owned()),
            uids: vec!["10001".to_owned()],
            overrides: AlbumOverrides::default(),
        })
        .unwrap();
    assert_eq!(upserted.albums.len(), 1);
    assert_eq!(upserted.albums[0].name, "Test Album");

    let job_resp = runtime.start_job_sync(JobStartReq::CheckDb).unwrap();
    assert!(job_resp.ok);
    assert_eq!(job_resp.message, "Started Check DB");

    for _ in 0..40 {
        if runtime.app_state().unwrap().active_job.is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let after_job = runtime.app_state().unwrap();
    let outcome = after_job.last_outcome.expect("check_db outcome");
    assert!(outcome.ok, "outcome={outcome:?}");
    assert_eq!(runtime.tray_snapshot().visual, TrayVisualState::Idle);

    let deleted = runtime
        .delete_album_sync(&AlbumDeleteReq {
            name: "Test Album".to_owned(),
        })
        .unwrap();
    assert_eq!(deleted.albums, Vec::<AlbumConfigDto>::new());
}

#[expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration test helper waits for background maintenance completion"
)]
fn wait_for_maint_idle(runtime: &DesktopRuntime) -> LastJobOutcomeDto {
    for _ in 0..40 {
        if runtime.app_state().unwrap().maintenance_job.is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let state = runtime.app_state().unwrap();
    assert!(state.maintenance_job.is_none());
    state.last_outcome.expect("maintenance job outcome")
}

#[expect(
    clippy::unwrap_used,
    reason = "integration test helper asserts concurrent maintenance jobs under sync lock"
)]
fn assert_search_mutations_require_run_lock(runtime: &DesktopRuntime, db_path: &Path) {
    let lock_path = db_path.parent().unwrap().join(".weibo2gphotos.lock");
    let mut sync_lock = ProcessLock::new(&lock_path);
    sync_lock
        .acquire_with_metadata("started=2026-11-27T00:00:00")
        .unwrap();

    // Vacuum and live wipe reset require ProcessLock and must be rejected while sync holds the lock.
    let vac_err = runtime.start_job_sync(JobStartReq::Vacuum).unwrap_err();
    assert_eq!(vac_err.kind, BackendErrorKind::Conflict);
    let wipe_err = runtime
        .start_job_sync(JobStartReq::ResetAccount {
            uid: "10001".to_owned(),
            wipe: true,
            dry_run: false,
        })
        .unwrap_err();
    assert_eq!(wipe_err.kind, BackendErrorKind::Conflict);

    // Discovery reset runs independently while sync holds `.weibo2gphotos.lock`.
    let reset_resp = runtime
        .start_job_sync(JobStartReq::ResetAccount {
            uid: "10001".to_owned(),
            wipe: false,
            dry_run: false,
        })
        .unwrap();
    assert!(reset_resp.ok);
    assert_eq!(reset_resp.message, "Started Reset Account");
    let reset_outcome = wait_for_maint_idle(runtime);
    assert_eq!(reset_outcome.kind, JobKind::ResetAccount);
    assert!(reset_outcome.ok, "outcome={reset_outcome:?}");

    // Live search mutations must hold the DB lock until the remote write is complete.
    for req in [
        JobStartReq::SearchAndTrash { dry_run: false },
        JobStartReq::SearchAndArchive { dry_run: false },
    ] {
        let err = runtime.start_job_sync(req).unwrap_err();
        assert_eq!(err.kind, BackendErrorKind::Conflict);
    }
    // A search preview takes neither of those locks; Sort Order is separately scoped.
    let trash_resp = runtime
        .start_job_sync(JobStartReq::SearchAndTrash { dry_run: true })
        .unwrap();
    assert_eq!(trash_resp.message, "Started Search & Trash");
    assert!(wait_for_maint_idle(runtime).ok);

    let sort_resp = runtime
        .start_job_sync(JobStartReq::SetSortOrder {
            album: None,
            dry_run: false,
        })
        .unwrap();
    assert!(sort_resp.ok);
    assert_eq!(sort_resp.message, "Started Sort Order");
    let sort_outcome = wait_for_maint_idle(runtime);
    assert_eq!(sort_outcome.kind, JobKind::SetSortOrder);
    assert!(sort_outcome.ok, "outcome={sort_outcome:?}");
    assert_eq!(
        sort_outcome.summary,
        "Updated sort order for 0 of 0 album(s)"
    );

    sync_lock.release();

    // Holding external `.gphotos_maint.lock` rejects live search jobs and live
    // SetSortOrder while dry-runs and CheckDb succeed on independent lanes.
    let maint_lock_path = resolve_gphotos_maint_lock_path(db_path.parent().unwrap());
    let mut ext_maint_lock = ProcessLock::for_resource(&maint_lock_path, GPHOTOS_MAINT_RESOURCE);
    ext_maint_lock.acquire().unwrap();

    for req in [
        JobStartReq::SearchAndTrash { dry_run: false },
        JobStartReq::SearchAndArchive { dry_run: false },
        JobStartReq::SetSortOrder {
            album: None,
            dry_run: false,
        },
    ] {
        let err = runtime.start_job_sync(req).unwrap_err();
        assert_eq!(err.kind, BackendErrorKind::Conflict);
    }

    for req in [
        JobStartReq::SearchAndTrash { dry_run: true },
        JobStartReq::CheckDb,
    ] {
        let resp = runtime.start_job_sync(req).unwrap();
        assert!(resp.ok);
        let outcome = wait_for_maint_idle(runtime);
        assert!(outcome.ok, "outcome={outcome:?}");
    }
    ext_maint_lock.release();
}

#[test]
fn test_desktop_runtime_and_loopback_ipc_end_to_end() {
    let _log_guard = w2g_core::lock_mutex(LOG_TEST_LOCK);
    let dir = TempDir::new().unwrap();
    let app_home = dir.path().to_path_buf();
    let config_path = app_home.join("config.toml");
    let db_path = app_home.join("state.sqlite3");
    let app_lock_path = app_lock_path_for_db(&db_path);

    let db = SyncDatabase::open(&db_path).unwrap();
    db.discovery.set_user_screen_name("10001", "Alice").unwrap();
    db.close();

    let state_changes = Arc::new(AtomicUsize::new(0));
    let show_calls = Arc::new(AtomicUsize::new(0));
    let state_counter = Arc::clone(&state_changes);
    let show_counter = Arc::clone(&show_calls);

    let creds: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
    let runtime = DesktopRuntime::with_credential_store(
        app_home,
        config_path,
        db_path.clone(),
        Arc::clone(&creds),
        Arc::new(move || {
            state_counter.fetch_add(1, Ordering::SeqCst);
        }),
        Arc::new(move || {
            show_counter.fetch_add(1, Ordering::SeqCst);
        }),
    );
    assert_eq!(creds.get(CredentialKey::WeiboCookie).unwrap(), None);

    assert_runtime_config_and_check_db(&runtime);
    assert_search_mutations_require_run_lock(&runtime, &db_path);

    let token = "testtokenhex0123456789".to_owned();
    let server = IpcServer::bind(&token, Arc::new(runtime.clone())).unwrap();
    let port = server.port();

    assert!(probe_running_app(&app_lock_path).is_none());
    assert!(send_app_stop(&app_lock_path, false).is_err());

    let mut app_lock = ProcessLock::new(&app_lock_path);
    app_lock
        .acquire_with_metadata(&format_app_holder_metadata(port, &token))
        .unwrap();

    let ep = probe_running_app(&app_lock_path).expect("running app endpoint");
    assert_eq!(ep.port, port);
    assert_eq!(ep.token, token);

    send_app_show(&ep).unwrap();
    assert_eq!(show_calls.load(Ordering::SeqCst), 1);

    let app_state = fetch_app_state(&ep).unwrap();
    assert!(app_state.db_exists);
    assert_eq!(app_state.album_count, 0);

    let err = send_app_sync_start(&ep, &SyncStartReq::default()).unwrap_err();
    assert_ne!(err.to_string(), "");

    let stop_err = send_app_sync_stop(&ep, false).unwrap_err();
    assert!(stop_err.to_string().contains("No active job"));

    app_lock.release();
    server.shutdown();
    runtime.shutdown_blocking();
}

/// Runtime-level proof, not a native title-bar or tray-menu interaction.
#[test]
fn quit_drains_an_active_vacuum_and_preserves_local_state() {
    let _log_guard = w2g_core::lock_mutex(LOG_TEST_LOCK);
    let dir = TempDir::new().unwrap();
    let home = dir.path();
    let db_path = home.join("state.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    db.discovery
        .set_user_screen_name("10001", "Fixture")
        .unwrap();
    db.close();

    let runtime = DesktopRuntime::with_credential_store(
        home.to_owned(),
        home.join("config.toml"),
        db_path.clone(),
        Arc::new(MemoryCredentialStore::new()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    // Reserve SQLite's writer on the disposable database without modifying it. Readers
    // still work, but a real VACUUM cannot finish before we roll back.
    let mut blocker = rusqlite::Connection::open(&db_path).unwrap();
    let transaction = blocker
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    assert!(runtime.start_job_sync(JobStartReq::Vacuum).unwrap().ok);
    let wait_for_job = |phase| {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(job) = runtime.app_state_sync().maintenance_job
                && job.kind == JobKind::Vacuum
                && job.progress.phase == phase
                && job.stop_requested == (phase == JobPhase::Stopping)
            {
                break job.id;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "missing Vacuum phase={phase:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let id = wait_for_job(JobPhase::Vacuum);
    let lock = ProcessLock::new(home.join(".weibo2gphotos.lock"));
    assert!(lock.probe());
    assert!(runtime.quit().unwrap().ok);
    assert!(runtime.quit_requested());
    assert!(!runtime.quit_requested());

    let (drained, done) = std::sync::mpsc::channel();
    let worker_runtime = runtime.clone();
    let shutdown = std::thread::spawn(move || {
        worker_runtime.shutdown_blocking();
        drained.send(()).unwrap();
    });
    assert_eq!(wait_for_job(JobPhase::Stopping), id);
    assert_eq!(
        done.recv_timeout(Duration::from_millis(100)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout),
        "shutdown returned with the blocked VACUUM still running"
    );
    transaction.rollback().unwrap();
    done.recv_timeout(Duration::from_secs(5)).unwrap();
    shutdown.join().unwrap();

    let state = runtime.app_state_sync();
    assert!(state.maintenance_job.is_none());
    let outcome = state.last_outcome.expect("completed maintenance worker");
    assert_eq!((outcome.id, outcome.kind), (id, JobKind::Vacuum));
    assert!(outcome.ok);
    assert!(!lock.probe(), "the worker must release its run lock");
    let reopened = SyncDatabase::open(&db_path).unwrap();
    assert_eq!(
        reopened
            .discovery
            .get_user_state("10001")
            .unwrap()
            .screen_name,
        "Fixture"
    );
}

#[test]
fn test_desktop_runtime_sync_methods() {
    let _log_guard = w2g_core::lock_mutex(LOG_TEST_LOCK);
    let dir = TempDir::new().unwrap();
    let app_home = dir.path().to_path_buf();
    let config_path = app_home.join("config.toml");
    let db_path = app_home.join("state.sqlite3");

    let db = SyncDatabase::open(&db_path).unwrap();
    db.close();

    let runtime = DesktopRuntime::new(
        app_home,
        config_path,
        db_path,
        Arc::new(|| {}),
        Arc::new(|| {}),
    );

    let state = runtime.app_state_sync();
    assert!(state.db_exists);
    assert_eq!(state.album_count, 0);

    let upserted = runtime
        .upsert_album_sync(AlbumUpsertReq {
            original_name: None,
            name: "Album Mẫu".to_owned(),
            han: Some("示例艺人".to_owned()),
            uids: vec!["1000000002".to_owned()],
            overrides: AlbumOverrides::default(),
        })
        .unwrap();
    assert_eq!(upserted.albums.len(), 1);
    assert_eq!(upserted.albums[0].han.as_deref(), Some("示例艺人"));

    let deleted = runtime
        .delete_album_sync(&AlbumDeleteReq {
            name: "Album Mẫu".to_owned(),
        })
        .unwrap();
    assert_eq!(deleted.albums.len(), 0);

    // Live Feed Watch toggle + manual check gating.
    assert!(!runtime.app_state_sync().schedule.live_watch_enabled);
    assert!(runtime.trigger_watch_check_sync().is_err());
    assert!(runtime.toggle_live_watch().unwrap());
    assert!(runtime.app_state_sync().schedule.live_watch_enabled);
    assert_eq!(
        runtime
            .app_state_sync()
            .schedule
            .live_watch_interval_minutes,
        60
    );
    let check_resp = runtime.trigger_watch_check_sync().unwrap();
    assert!(check_resp.ok);
    assert!(!runtime.toggle_live_watch().unwrap());
    assert!(!runtime.app_state_sync().schedule.live_watch_enabled);

    runtime.shutdown_blocking();
}

#[test]
fn test_ui_cover_picker_is_db_backed() {
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::{PhotoRecord, PostRecord};
    use w2g_sync::maint::cover_picker::PickerState;

    let covers_tmp = TempDir::new().unwrap();
    let cover_db_path = covers_tmp.path().join("state.sqlite3");
    let cover_db = SyncDatabase::open(&cover_db_path).unwrap();
    cover_db
        .albums
        .upsert_album_entry(None, AlbumEntry::new("Album Mẫu", vec!["u1".to_owned()]))
        .unwrap();
    cover_db
        .albums
        .set_album_id("Album Mẫu", "gp-album-mau")
        .unwrap();
    let mut rec = PhotoRecord::new("pid001", "p1", PhotoStatus::Uploaded);
    rec.media_key = Some("mk_001".to_owned());
    cover_db
        .photos
        .record_batch_sync(
            "u1",
            1,
            &["p1".to_owned()],
            &[rec],
            Some("Album Mẫu"),
            &[PostRecord::new("p1")],
        )
        .unwrap();
    drop(cover_db);

    let cover_state = PickerState::new(cover_db_path);
    let initial = cover_state.albums_blocking(Some("Album Mẫu")).unwrap();
    assert_eq!(initial.total, 1);
    assert_eq!(initial.picked, 0);
    assert_eq!(initial.albums[0].cells.len(), 1);

    let (title, picked) = cover_state.pick_cover_blocking("u1", "pid001").unwrap();
    assert_eq!(title, "Album Mẫu");
    assert_eq!(picked.picked, 1);
    assert_eq!(picked.albums[0].cover.as_deref(), Some("mk_001"));
}

#[test]
fn test_desktop_runtime_db_backed_albums_and_search_trash_sync() {
    let _log_guard = w2g_core::lock_mutex(LOG_TEST_LOCK);
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.toml");
    let db = tmp.path().join("state.sqlite3");

    let mut doc = ConfigDocument::default();
    doc.search_trash.include_albums = Some(vec!["OldName".to_owned(), "Keep".to_owned()]);
    doc.search_trash.keywords = [(
        "meme".to_owned(),
        KeywordScope::Filtered {
            only: None,
            except: vec!["OldName".to_owned()],
        },
    )]
    .into();
    save_config_doc(&cfg, &doc).unwrap();

    let conn = SyncDatabase::open(&db).unwrap();
    conn.albums
        .upsert_album_entry(
            None,
            AlbumEntry {
                han: Some("旧名".to_owned()),
                ..AlbumEntry::new("OldName", vec!["10001".to_owned()])
            },
        )
        .unwrap();
    drop(conn);

    let rt = DesktopRuntime::new(
        tmp.path().to_path_buf(),
        cfg.clone(),
        db.clone(),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );

    assert_eq!(rt.app_state_sync().album_count, 1);
    let initial_view = rt.get_config_sync();
    assert_eq!(initial_view.albums.len(), 1);
    assert_eq!(initial_view.albums[0].name, "OldName");

    let renamed = rt
        .upsert_album_sync(AlbumUpsertReq {
            original_name: Some("OldName".to_owned()),
            name: "NewName".to_owned(),
            han: Some("新名".to_owned()),
            uids: vec!["10001".to_owned(), "10002".to_owned()],
            overrides: AlbumOverrides::default(),
        })
        .unwrap();
    assert_eq!(renamed.albums.len(), 1);
    assert_eq!(renamed.albums[0].name, "NewName");
    assert_eq!(rt.app_state_sync().album_count, 1);

    let after_rename = load_config_doc(&cfg).unwrap();
    assert_eq!(
        after_rename.search_trash.include_albums.as_deref().unwrap(),
        vec!["NewName", "Keep"]
    );
    assert_eq!(
        after_rename.search_trash.keywords["meme"],
        KeywordScope::Filtered {
            only: None,
            except: vec!["NewName".to_owned()]
        }
    );
    let raw_toml = std::fs::read_to_string(&cfg).unwrap();
    assert!(!raw_toml.contains("[[albums]]"));

    let deleted = rt
        .delete_album_sync(&AlbumDeleteReq {
            name: "NewName".to_owned(),
        })
        .unwrap();
    assert_eq!(deleted.albums, []);
    assert_eq!(rt.app_state_sync().album_count, 0);

    let after_delete = load_config_doc(&cfg).unwrap();
    assert_eq!(
        after_delete.search_trash.include_albums.as_deref().unwrap(),
        vec!["Keep"]
    );
    assert_eq!(
        after_delete.search_trash.keywords["meme"],
        KeywordScope::Filtered {
            only: None,
            except: vec!["NewName".to_owned()]
        }
    );
    let ro = ReadOnlyDb::open(&db).unwrap();
    assert_eq!(ro.list_configured_albums().unwrap(), []);

    rt.shutdown_blocking();
}

#[test]
fn desktop_runtime_apply_photo_action_validates_targets_and_auth() {
    use w2g_core::models::PhotoStatus;
    use w2g_core::shutdown::StopEvent;
    use w2g_db::{PhotoRecord, PostRecord};
    use w2g_sync::maint::photo_actions::PhotoActionKind;

    // DesktopRuntime swaps the process-global log listener; serialize like the other runtime tests.
    let _log_guard = w2g_core::lock_mutex(LOG_TEST_LOCK);

    let dir = TempDir::new().unwrap();
    let cfg = dir.path().join("config.toml");
    let db_path = dir.path().join("state.sqlite3");
    std::fs::write(&cfg, "[runtime]\ndownload_ceiling = 4\n").unwrap();
    let db = SyncDatabase::open(&db_path).unwrap();
    let mut rec = PhotoRecord::new("pid_live", "post_1", PhotoStatus::Uploaded);
    rec.dedup_key = Some("dk_live".to_owned());
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post_1"],
            &[rec],
            None,
            &[PostRecord::new("post_1")],
        )
        .unwrap();
    drop(db);

    let rt = DesktopRuntime::new(
        dir.path().to_path_buf(),
        cfg,
        db_path,
        Arc::new(|| {}),
        Arc::new(|| {}),
    );

    let empty_err = rt
        .apply_photo_action_sync(PhotoActionKind::Trash, Vec::new(), None)
        .unwrap_err();
    assert_eq!(empty_err.kind, BackendErrorKind::BadRequest);

    // Pre-set StopEvent aborts eligible targets cleanly without invoking remote RPC or requiring GP_AUTH_DATA.
    let stop = StopEvent::new();
    stop.set();
    let aborted = rt
        .apply_photo_action_sync(
            PhotoActionKind::Trash,
            vec![("u1".to_owned(), "pid_live".to_owned())],
            Some(&stop),
        )
        .unwrap();
    assert_eq!(aborted.skipped, 1);
    assert_eq!(aborted.applied, 0);
    assert_eq!(aborted.items[0].reason.as_deref(), Some("aborted"));

    // Non-existent target fails resolution cleanly without touching GP_AUTH_DATA.
    let missing = rt
        .apply_photo_action_sync(
            PhotoActionKind::Trash,
            vec![("u_missing".to_owned(), "pid_missing".to_owned())],
            None,
        )
        .unwrap();
    assert_eq!(missing.failed, 1);
    assert_eq!(missing.applied, 0);

    rt.shutdown_blocking();
}
