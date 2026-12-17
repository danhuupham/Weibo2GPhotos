//! Offline unit and loopback IPC tests for Desktop Studio runtime and IPC helpers.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tempfile::TempDir;
use w2g_core::config::{load_config_doc, save_config_doc};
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
    CredentialsUpdateReq, JobKind, JobStartReq, LastJobOutcomeDto, SyncStartReq,
};
use weibo2gphotos::platform::lock::{
    GPHOTOS_MAINT_RESOURCE, ProcessLock, resolve_gphotos_maint_lock_path,
};

static LOG_TEST_LOCK: Mutex<()> = Mutex::new(());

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
    let _log_guard = w2g_core::lock_mutex(&LOG_TEST_LOCK);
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

#[test]
fn test_desktop_runtime_sync_methods() {
    let _log_guard = w2g_core::lock_mutex(&LOG_TEST_LOCK);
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
        10
    );
    let check_resp = runtime.trigger_watch_check_sync().unwrap();
    assert!(check_resp.ok);
    assert!(!runtime.toggle_live_watch().unwrap());
    assert!(!runtime.app_state_sync().schedule.live_watch_enabled);

    runtime.shutdown_blocking();
}

#[test]
#[cfg(windows)]
fn test_ui_formatters_and_chart_axes() {
    use weibo2gphotos::desktop::ui::formatters::{
        Tone, compute_contact_grid_columns, compute_nice_y_axis, format_bytes, format_db_stamp,
        format_duration, format_eta_days, format_int, format_short_bucket_label, format_stamp,
        format_u64, format_weibo_stamp, format_y_axis_tick, status_meta,
    };

    assert_eq!(
        (
            format_int(0),
            format_int(1_621_307),
            format_int(-42_500),
            format_u64(0),
            format_u64(80_000_000),
        ),
        (
            "0".to_owned(),
            "1,621,307".to_owned(),
            "-42,500".to_owned(),
            "0".to_owned(),
            "80,000,000".to_owned(),
        )
    );

    assert_eq!(
        (
            format_bytes(None),
            format_bytes(Some(512)),
            format_bytes(Some(1024 * 1024)),
            format_bytes(Some(3 * 1024_u64.pow(4))),
        ),
        (
            "—".to_owned(),
            "512 B".to_owned(),
            "1.00 MB".to_owned(),
            "3.00 TB".to_owned(),
        )
    );

    assert_eq!(
        (
            format_duration(None),
            format_duration(Some(4.2)),
            format_duration(Some(125.0)),
            format_duration(Some(7320.0)),
        ),
        (
            "—".to_owned(),
            "4.2s".to_owned(),
            "2m 5s".to_owned(),
            "2h 2m".to_owned(),
        )
    );

    assert_eq!(
        format_stamp(Some("2026-11-28T13:45:12Z")),
        "2026-11-28 13:45"
    );
    assert_eq!(format_db_stamp(None), "—");
    assert_eq!(format_db_stamp(Some("")), "—");
    assert_eq!(format_weibo_stamp(None), "—");
    let local = chrono::DateTime::parse_from_rfc3339("2026-12-31T16:30:00Z")
        .unwrap()
        .with_timezone(&chrono::Local)
        .format("%Y-%m-%d %H:%M")
        .to_string();
    for raw in [
        "2027-01-01T00:30:00+08:00",
        "2026-12-31T16:30:00Z",
        "2026-12-31 16:30:00",
    ] {
        assert_eq!(format_db_stamp(Some(raw)), local);
        assert_eq!(format_weibo_stamp(Some(raw)), "2027-01-01 00:30");
    }
    assert_eq!(format_db_stamp(Some("not-a-stamp")), "not-a-stamp");
    assert_eq!(format_short_bucket_label("2026-11-28 13:30"), "11-28 13:30");
    assert_eq!(format_short_bucket_label("2026-11-28"), "11-28");
    assert_eq!(format_short_bucket_label("short"), "short");
    assert_eq!(format_eta_days(Some(0.25)), "~6h");
    assert_eq!(format_eta_days(Some(3.4)), "~3.4d");

    assert_eq!(status_meta("uploaded").tone, Tone::Ok);
    assert_eq!(status_meta("failed").tone, Tone::Danger);

    let (y_max, ticks) = compute_nice_y_axis(185);
    assert!(y_max >= 185);
    assert_eq!(ticks.first().copied(), Some(0));
    assert_eq!(format_y_axis_tick(1_500_000, 2_000_000), "1.5M");
    assert_eq!(compute_contact_grid_columns(1200.0, 172.0, 10.0), 6);
}

#[test]
#[cfg(windows)]
fn test_ui_draft_reducers_and_dirty_guards() {
    use weibo2gphotos::desktop::types::{AlbumConfigDto, ScheduleDto};
    use weibo2gphotos::desktop::ui::state::{
        AlbumDraft, ChartRange, ContactFilters, ScheduleDraft, ThemeChoice, TriBool,
    };

    assert_eq!(ThemeChoice::Dark.cycle(), ThemeChoice::Light);
    assert_eq!(ChartRange::H12.query_window(), (1, Some(12)));
    assert_eq!(ChartRange::default(), ChartRange::D3);
    assert_eq!(ChartRange::D24.query_window(), (24, None));
    for range in ChartRange::ALL {
        let (days, hours) = range.query_window();
        let (keys, _fmt, step) = w2g_db::uploads_axis(days, hours);
        let step_sec = step * 60;
        assert_eq!(keys.len(), 24, "{} must yield 24 slots", range.label());
        assert!(
            86400 % step_sec == 0 || step_sec % 86400 == 0,
            "{} step {step_sec}s must align to day boundaries",
            range.label()
        );
    }

    let mut filters = ContactFilters::default();
    assert!(!filters.has_active_filters());
    filters.status = "uploaded".to_owned();
    assert!(filters.has_active_filters());
    filters.reset();
    assert!(!filters.has_active_filters());

    let alb_dto = AlbumConfigDto {
        name: "Album Mẫu".to_owned(),
        han: Some("示例艺人".to_owned()),
        uids: vec!["1000000001".to_owned()],
        overrides: AlbumOverrides {
            solo_only: Some(true),
            face_confidence_threshold: Some(0.88),
            ..AlbumOverrides::default()
        },
    };
    let baseline = AlbumDraft::from_album(Some(&alb_dto));
    let mut draft = baseline.clone();
    assert_eq!(draft, baseline);
    assert_eq!(draft.solo_only, TriBool::True);

    draft.append_uid("1000000002");
    assert_ne!(draft, baseline);
    let req = draft.to_upsert_req().unwrap();
    assert_eq!(req.uids, vec!["1000000001", "1000000002"]);

    draft.face_confidence = "1.5".to_owned();
    assert!(draft.to_upsert_req().is_err());

    let sch_dto = ScheduleDto {
        auto_sync_enabled: true,
        auto_sync_times: vec!["08:30".to_owned()],
        auto_sync_interval_hours: 6,
        close_to_tray: true,
        ..ScheduleDto::default()
    };
    let mut sch_draft = ScheduleDraft::from_dto(&sch_dto);
    assert!(sch_draft.to_update_req().is_ok());
    sch_draft.sync_times_text = "99:99".to_owned();
    assert!(sch_draft.to_update_req().is_err());
}

#[test]
#[cfg(windows)]
fn test_windows_fonts_rejects_corrupt_ttc_collections() {
    use weibo2gphotos::desktop::ui::fonts::build_font_definitions_from_dir;

    let stub_dir = TempDir::new().unwrap();
    // Valid 12-byte TTCHeader with `num_fonts = 0` must be rejected.
    let mut empty_ttc = Vec::new();
    empty_ttc.extend_from_slice(b"ttcf");
    empty_ttc.extend_from_slice(&0x0001_0000_u32.to_be_bytes());
    empty_ttc.extend_from_slice(&0_u32.to_be_bytes());
    std::fs::write(stub_dir.path().join("msyh.ttc"), &empty_ttc).unwrap();

    // Valid TTCHeader with `num_fonts = 1` and out-of-bounds face-0 TableDirectory offset.
    let mut oob_ttc = Vec::new();
    oob_ttc.extend_from_slice(b"ttcf");
    oob_ttc.extend_from_slice(&0x0001_0000_u32.to_be_bytes());
    oob_ttc.extend_from_slice(&1_u32.to_be_bytes());
    oob_ttc.extend_from_slice(&0x00FF_FFFF_u32.to_be_bytes());
    std::fs::write(stub_dir.path().join("simsun.ttc"), &oob_ttc).unwrap();

    let (_defs, loaded) = build_font_definitions_from_dir(stub_dir.path());
    assert_eq!(
        loaded.len(),
        0,
        "corrupt TTC collections without a parseable face 0 must be rejected"
    );
}

#[test]
#[cfg(windows)]
fn test_ui_bounded_lru_texture_cache_and_fonts() {
    use egui::ColorImage;
    use weibo2gphotos::desktop::ui::formatters::format_stamp;
    use weibo2gphotos::desktop::ui::texture_cache::{
        MAX_TEXTURE_CACHE_ENTRIES, StudioTextureCache, TextureSlot,
    };

    // 0. UTF-8-safe format_stamp regression check (multi-byte char spanning byte 16).
    let utf8_stamp = "2026-11-28 12:3中文";
    assert_eq!(format_stamp(Some(utf8_stamp)), utf8_stamp);

    // 1. Bounded 256-entry GPU texture cache LRU eviction + cover eviction without OS window.
    let ctx = egui::Context::default();
    let mut cache = StudioTextureCache::new(MAX_TEXTURE_CACHE_ENTRIES);
    for idx in 0..(MAX_TEXTURE_CACHE_ENTRIES + 20) {
        let key = format!("small:pid_{idx}");
        assert!(cache.mark_loading(&key));
        assert!(!cache.mark_loading(&key));
        let img = ColorImage::filled([4, 4], egui::Color32::WHITE);
        cache.store_decoded(&ctx, key, img);
        if idx == 0 {
            let _ = cache.probe("small:pid_0");
        }
        // Touch pid_25 repeatedly so it outlives older untouched entries.
        if idx >= 25 {
            let _ = cache.probe("small:pid_25");
        }
    }
    assert_eq!(cache.resident_count(), MAX_TEXTURE_CACHE_ENTRIES);
    assert!(matches!(cache.probe("small:pid_0"), TextureSlot::Missing));
    assert!(matches!(cache.probe("small:pid_25"), TextureSlot::Ready(_)));

    // Cover eviction must purge resident LRU, failed, and in-flight cover keys while preserving small:*.
    let cover_resident = "cover:album-mau/01.jpg:pid001".to_owned();
    cache.store_decoded(
        &ctx,
        cover_resident.clone(),
        ColorImage::filled([4, 4], egui::Color32::WHITE),
    );
    assert!(cache.mark_loading("cover:album-mau/02.jpg:pid002"));
    cache.store_failed(
        "cover:album-mau/03.jpg:pid003".to_owned(),
        "missing".to_owned(),
    );
    cache.evict_cover_textures();
    assert!(matches!(cache.probe(&cover_resident), TextureSlot::Missing));
    assert!(matches!(
        cache.probe("cover:album-mau/02.jpg:pid002"),
        TextureSlot::Missing
    ));
    assert!(matches!(
        cache.probe("cover:album-mau/03.jpg:pid003"),
        TextureSlot::Missing
    ));
    assert!(matches!(cache.probe("small:pid_25"), TextureSlot::Ready(_)));
}

#[test]
#[cfg(windows)]
fn test_ui_windows_fonts_fallback_and_rendering() {
    use egui::FontFamily;
    use weibo2gphotos::desktop::ui::fonts::{
        build_font_definitions_from_dir, default_windows_fonts_dir, install_windows_fonts,
    };

    // Windows font fallback builder rejects corrupt/stub bytes and renders real Windows fonts cleanly.
    let empty_dir = TempDir::new().unwrap();
    let (empty_defs, empty_loaded) = build_font_definitions_from_dir(empty_dir.path());
    assert_eq!(empty_loaded.len(), 0);
    assert_ne!(empty_defs.families[&FontFamily::Proportional].len(), 0);
    let primary = &empty_defs.families[&FontFamily::Proportional][0];
    assert!(empty_defs.font_data.contains_key(primary));
    assert_ne!(
        *primary,
        egui::FontDefinitions::default().families[&FontFamily::Proportional][0]
    );

    let stub_dir = TempDir::new().unwrap();
    std::fs::write(stub_dir.path().join("msyh.ttc"), [0_u8; 32]).unwrap();
    std::fs::write(stub_dir.path().join("seguisym.ttf"), [0_u8; 32]).unwrap();
    let (_stub_defs, stub_loaded) = build_font_definitions_from_dir(stub_dir.path());
    assert_eq!(
        stub_loaded.len(),
        0,
        "corrupt/stub font bytes must be rejected before reaching epaint"
    );

    let win_fonts_dir = default_windows_fonts_dir();
    let (real_defs, real_loaded) = build_font_definitions_from_dir(&win_fonts_dir);
    if win_fonts_dir.join("seguisym.ttf").is_file() {
        assert!(
            real_loaded.iter().any(|f| f == "seguisym.ttf"),
            "seguisym.ttf should load on Windows: {real_loaded:?}"
        );
        assert!(
            real_defs.families[&FontFamily::Proportional]
                .iter()
                .any(|k| k == "win_segoe_symbol")
        );
    }
    let font_ctx = egui::Context::default();
    install_windows_fonts(&font_ctx);
    let mut font_out = font_ctx.run_ui(egui::RawInput::default(), |ui| {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.label("Album Mẫu · 示例艺人 · ▶ ▸ ▾ ◀ ◐ ✓ ✕ 🎞");
        });
    });
    font_out.textures_delta.clear();
    assert_ne!(font_out.shapes.len(), 0);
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
#[cfg(windows)]
fn test_ui_headless_studio_render_all_workspaces() {
    use std::sync::mpsc;
    use weibo2gphotos::desktop::ui::StudioUiApp;
    use weibo2gphotos::desktop::ui::fonts::install_windows_fonts;
    use weibo2gphotos::desktop::ui::theme::configure_studio_style;

    let _log_guard = w2g_core::lock_mutex(&LOG_TEST_LOCK);
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.toml");
    let db = tmp.path().join("state.sqlite3");
    save_config_doc(&cfg, &ConfigDocument::default()).unwrap();
    let conn = SyncDatabase::open(&db).unwrap();
    conn.albums
        .upsert_album_entry(
            None,
            AlbumEntry {
                han: Some("示例艺人".to_owned()),
                ..AlbumEntry::new("Album Mẫu", vec!["1000000002".to_owned()])
            },
        )
        .unwrap();
    drop(conn);

    let rt = DesktopRuntime::new(
        tmp.path().to_path_buf(),
        cfg,
        db,
        Arc::new(|| {}),
        Arc::new(|| {}),
    );

    let (wake_tx, wake_rx) = mpsc::channel::<()>();
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let _ = wake_tx.send(());
    });

    let ctx = egui::Context::default();
    install_windows_fonts(&ctx);
    configure_studio_style(&ctx);

    let mut studio = StudioUiApp::new(rt.clone(), &wake);
    // Wait on worker wakeup signal (no sleeps) so initial startup hydration lands.
    let _ = wake_rx.recv_timeout(Duration::from_secs(2));
    studio.poll_background(&ctx);

    // Step across all 5 workspaces via keyboard shortcuts (1..5) and open/close Ctrl+K.
    let expected = [
        weibo2gphotos::desktop::ui::state::WorkspaceTab::Dashboard,
        weibo2gphotos::desktop::ui::state::WorkspaceTab::Issues,
        weibo2gphotos::desktop::ui::state::WorkspaceTab::Photos,
        weibo2gphotos::desktop::ui::state::WorkspaceTab::Albums,
        weibo2gphotos::desktop::ui::state::WorkspaceTab::Settings,
    ];
    for (key, tab) in [
        egui::Key::Num1,
        egui::Key::Num2,
        egui::Key::Num3,
        egui::Key::Num4,
        egui::Key::Num5,
    ]
    .into_iter()
    .zip(expected)
    {
        let mut input = egui::RawInput::default();
        input.events.push(egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        let mut output = ctx.run_ui(input, |ui| {
            studio.render(ui);
        });
        output.textures_delta.clear();
        assert_ne!(output.shapes.len(), 0);
        assert_eq!(studio.active_workspace(), tab);
        for shape in &output.shapes {
            if let egui::Shape::Text(text) = &shape.shape {
                for section in &text.galley.job.sections {
                    let font = &section.format.font_id;
                    assert!(
                        [12.0, 14.0, 18.0, 24.0].contains(&font.size),
                        "{tab:?} uses {font:?}"
                    );
                }
            }
        }
    }

    // Hotkey `6` is no longer bound after removing the Tools workspace.
    let mut num6_input = egui::RawInput::default();
    num6_input.events.push(egui::Event::Key {
        key: egui::Key::Num6,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    });
    let mut num6_output = ctx.run_ui(num6_input, |ui| {
        studio.render(ui);
    });
    num6_output.textures_delta.clear();
    assert_eq!(
        studio.active_workspace(),
        weibo2gphotos::desktop::ui::state::WorkspaceTab::Settings
    );

    assert!(!studio.active_workspace_is_dirty());
    studio.shutdown();
    rt.shutdown_blocking();
}

#[test]
#[cfg(windows)]
fn test_ui_hidden_startup_defers_hydration_until_shown() {
    use std::sync::mpsc;
    use weibo2gphotos::desktop::ui::StudioUiApp;
    use weibo2gphotos::desktop::ui::theme::configure_studio_style;

    let _log_guard = w2g_core::lock_mutex(&LOG_TEST_LOCK);
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.toml");
    let db = tmp.path().join("state.sqlite3");
    save_config_doc(&cfg, &ConfigDocument::default()).unwrap();
    drop(SyncDatabase::open(&db).unwrap());

    let rt = DesktopRuntime::new(
        tmp.path().to_path_buf(),
        cfg,
        db,
        Arc::new(|| {}),
        Arc::new(|| {}),
    );

    let (wake_tx, wake_rx) = mpsc::channel::<()>();
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let _ = wake_tx.send(());
    });

    let ctx = egui::Context::default();
    configure_studio_style(&ctx);

    let mut studio_hidden = StudioUiApp::new_with_visibility(rt.clone(), &wake, false);
    assert!(!studio_hidden.is_window_visible());
    studio_hidden.on_runtime_state_changed();
    studio_hidden.poll_background(&ctx);
    // Drain any queued worker commands and join `w2g-ui-data` deterministically before checking wakeups.
    studio_hidden.shutdown();
    assert!(
        wake_rx.try_recv().is_err(),
        "hidden StudioUiApp must not hydrate or poll workers before window is shown"
    );

    let mut studio = StudioUiApp::new_with_visibility(rt.clone(), &wake, false);
    studio.set_window_visible(true);
    assert!(studio.is_window_visible());
    assert!(
        wake_rx.recv_timeout(Duration::from_secs(2)).is_ok(),
        "showing StudioUiApp should trigger deferred startup hydration"
    );
    studio.poll_background(&ctx);

    studio.shutdown();
    rt.shutdown_blocking();
}

#[test]
fn test_desktop_runtime_db_backed_albums_and_search_trash_sync() {
    let _log_guard = w2g_core::lock_mutex(&LOG_TEST_LOCK);
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.toml");
    let db = tmp.path().join("state.sqlite3");

    let mut doc = ConfigDocument::default();
    doc.search_trash.keywords = vec!["meme".to_owned()];
    doc.search_trash.include_albums = Some(vec!["OldName".to_owned(), "Keep".to_owned()]);
    doc.search_trash
        .keyword_excludes
        .insert("meme".to_owned(), vec!["OldName".to_owned()]);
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
        after_rename
            .search_trash
            .keyword_excludes
            .get("meme")
            .cloned(),
        Some(vec!["NewName".to_owned()])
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
        after_delete.search_trash.keyword_excludes["meme"],
        vec!["NewName"]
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
    let _log_guard = w2g_core::lock_mutex(&LOG_TEST_LOCK);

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
