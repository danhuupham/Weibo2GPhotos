//! Integration tests for platform locks, startup registry, assets, schedule clocks, CPU limiter,
//! Sino-Vietnamese formatting, and signal dispatch.

use std::fs;
#[cfg(windows)]
use std::fs::OpenOptions;
#[cfg(windows)]
use std::os::windows::io::AsRawHandle;
use std::path::Path;
#[cfg(windows)]
use std::sync::atomic::{AtomicUsize, Ordering};

use chrono::NaiveDate;
use serde_json::json;
use tempfile::TempDir;
use w2g_core::config::{load_config_doc, save_config_doc};
use w2g_core::config_profiles::ConfigDocument;
use w2g_core::shutdown::{GracefulShutdown, SignalStage};
use weibo2gphotos::desktop::scheduler::{
    due_schedule_slot, next_combined_run, next_interval_run, next_scheduled_run,
};
use weibo2gphotos::platform::assets::W2G_LOGO_PNG;
use weibo2gphotos::platform::desktop_config::{
    DesktopSettings, MAX_INTERVAL_HOURS, save_desktop_settings, validate_hhmm,
    validate_interval_hours,
};
#[cfg(windows)]
use weibo2gphotos::platform::lock::LOCK_OFFSET;
use weibo2gphotos::platform::lock::{
    GPHOTOS_MAINT_RESOURCE, ProcessLock, acquire_config_lock, parse_holder_pid,
    resolve_config_lock_path, resolve_gphotos_maint_lock_path,
};
use weibo2gphotos::platform::signal::dispatch_signal;
#[cfg(windows)]
use weibo2gphotos::platform::startup::{
    RUN_SUBKEY, RUN_VALUE_NAME, delete_registry_subkey_at, format_startup_command_with_home,
    is_run_at_login_enabled_at, read_startup_command_at, set_run_at_login_at_with_home,
};
use weibo2gphotos::services::sino_vietnamese::{
    HanMode, SinoLookupRespDto, TOKEN_MATCHED, build_han_result_from_payload,
    build_reverse_result_from_payload, format_han_result, format_reverse_result,
};
#[cfg(windows)]
use windows_sys::Win32::Foundation::HANDLE;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx, UnlockFileEx,
};
#[cfg(windows)]
use windows_sys::Win32::System::IO::OVERLAPPED;

#[test]
fn test_process_lock_lifecycle_and_registry() {
    let dir = TempDir::new().unwrap();
    let lock_path = dir.path().join("nested").join("run.lock");

    let mut lock1 = ProcessLock::new(&lock_path);
    assert!(!lock1.probe());
    assert!(!lock_path.exists());

    lock1.acquire().unwrap();
    assert!(lock1.held());
    assert!(lock_path.exists());
    let holder = fs::read_to_string(&lock_path).unwrap();
    assert!(holder.contains(&format!("pid={}", std::process::id())));
    assert!(holder.contains("started="));
    assert_eq!(lock1.read_pid(), Some(std::process::id()));

    let mut lock2 = ProcessLock::new(&lock_path);
    let err = lock2.acquire().unwrap_err();
    assert!(
        err.to_string()
            .contains(&format!("pid={}", std::process::id()))
    );
    assert!(!lock2.held());
    assert!(lock2.probe());

    lock1.release();
    lock1.release();
    assert!(!lock1.held());
    assert!(lock_path.exists());
    assert!(!lock2.probe());

    lock2.acquire().unwrap();
    assert!(lock2.held());
    lock2.release();

    fs::write(&lock_path, "pid=999999 started=2020-01-01 00:00:00\n").unwrap();
    let mut stale = ProcessLock::new(&lock_path);
    assert_eq!(stale.read_pid(), Some(999_999));
    assert!(!stale.probe());
    stale.acquire().unwrap();
    assert_eq!(stale.read_pid(), Some(std::process::id()));
    stale.release();

    assert_eq!(
        parse_holder_pid("owner=me pid=4242 started=now"),
        Some(4242)
    );
    assert_eq!(parse_holder_pid("pid=bad started=now"), None);

    let app_lock_path = dir.path().join(".weibo2gphotos.app.lock");
    let mut app_lock = ProcessLock::new(&app_lock_path);
    app_lock
        .acquire_with_metadata("port=12345 token=deadbeef")
        .unwrap();
    let app_holder = fs::read_to_string(&app_lock_path).unwrap();
    assert!(app_holder.contains(&format!(
        "pid={} port=12345 token=deadbeef",
        std::process::id()
    )));
    app_lock.update_holder("port=54321 token=cafebabe");
    let updated_holder = fs::read_to_string(&app_lock_path).unwrap();
    assert!(updated_holder.contains("port=54321 token=cafebabe"));
    app_lock.release();

    // Resource locks sit beside target directories or app_home
    let maint_lock_path = resolve_gphotos_maint_lock_path(dir.path());
    assert_eq!(maint_lock_path, dir.path().join(".gphotos_maint.lock"));

    let mut maint_lock = ProcessLock::for_resource(&maint_lock_path, GPHOTOS_MAINT_RESOURCE);
    maint_lock.acquire().unwrap();
    let mut maint_lock2 = ProcessLock::for_resource(&maint_lock_path, GPHOTOS_MAINT_RESOURCE);
    let maint_err = maint_lock2.acquire().unwrap_err().to_string();
    assert!(maint_err.contains(GPHOTOS_MAINT_RESOURCE));
    maint_lock.release();
}

#[test]
fn test_config_lock_serializes_config_rewrites() {
    let dir = TempDir::new().unwrap();
    let config_path = dir.path().join("config.toml");
    let lock_path = resolve_config_lock_path(&config_path);
    assert_eq!(
        lock_path,
        w2g_core::paths::resolve_path(&dir.path().join(".config.toml.lock"))
    );

    let first = acquire_config_lock(&config_path).unwrap();
    assert!(first.held());
    assert!(lock_path.exists());
    let contended = acquire_config_lock(&config_path).unwrap_err();
    assert!(contended.to_string().contains("config.toml"));

    drop(first);
    let second = acquire_config_lock(&config_path).unwrap();
    assert!(second.held());
}

#[test]
fn test_lock_holder_update_does_not_leave_stale_tail() {
    let dir = TempDir::new().unwrap();
    let lock_path = dir.path().join("holder.lock");
    let mut lock = ProcessLock::new(&lock_path);
    lock.acquire_with_metadata("port=12345 token=deadbeef0123456789")
        .unwrap();
    lock.update_holder("starting");
    let short = fs::read_to_string(&lock_path).unwrap();
    assert_eq!(short, format!("pid={} starting\n", std::process::id()));
    assert!(!short.contains("deadbeef"));

    lock.update_holder("port=54321 token=cafebabe");
    let updated = fs::read_to_string(&lock_path).unwrap();
    assert_eq!(
        updated,
        format!("pid={} port=54321 token=cafebabe\n", std::process::id())
    );
    assert!(!updated.contains("starting"));
    // Write-before-truncate order is pinned deterministically by the contents visible
    // at `set_len` time in `platform::lock` unit tests (`holder_payload_is_written_before_truncation`).
    lock.release();
}

#[test]
#[cfg(windows)]
fn test_process_lock_windows_lockfileex_contention() {
    let dir = TempDir::new().unwrap();
    let lock_path = dir.path().join("interop.lock");
    let mut rust_lock = ProcessLock::new(&lock_path);
    rust_lock.acquire().unwrap();

    let second = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();

    // SAFETY: `OVERLAPPED` is a plain Win32 POD struct; zero-initialization is valid.
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    overlapped.Anonymous.Anonymous.Offset = (LOCK_OFFSET & 0xFFFF_FFFF) as u32;
    overlapped.Anonymous.Anonymous.OffsetHigh = (LOCK_OFFSET >> 32) as u32;

    let handle = second.as_raw_handle() as HANDLE;
    // SAFETY: `handle` is a live open handle borrowed from `second` and `overlapped` lives for the call.
    let locked_while_held = unsafe {
        LockFileEx(
            handle,
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &raw mut overlapped,
        )
    };
    assert_eq!(locked_while_held, 0);

    let holder = fs::read_to_string(&lock_path).unwrap();
    assert!(holder.contains(&format!("pid={}", std::process::id())));

    rust_lock.release();

    // SAFETY: `handle` is a live open handle borrowed from `second` and `overlapped` lives for the call.
    let locked_after_release = unsafe {
        LockFileEx(
            handle,
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &raw mut overlapped,
        )
    };
    assert_ne!(locked_after_release, 0);
    // SAFETY: `handle` is a live open handle borrowed from `second` and `overlapped` matches the lock above.
    let unlocked = unsafe { UnlockFileEx(handle, 0, 1, 0, &raw mut overlapped) };
    assert_ne!(unlocked, 0);
}

#[test]
fn test_signal_dispatch_escalates_graceful_to_force() {
    let shutdown = GracefulShutdown::new();
    assert_eq!(
        dispatch_signal(&shutdown, "SIGINT / Ctrl+C"),
        SignalStage::Graceful
    );
    assert!(shutdown.is_stopping());
    assert!(!shutdown.force_event.is_set());

    assert_eq!(
        dispatch_signal(&shutdown, "SIGINT / Ctrl+C"),
        SignalStage::Force
    );
    assert!(shutdown.force_event.is_set());
}

#[test]
fn test_sino_vietnamese_parsing_and_formatting() {
    assert_eq!("trad".parse::<HanMode>().unwrap(), HanMode::Trad);
    assert_eq!(HanMode::Simp.to_string(), "simp");
    assert!("bad".parse::<HanMode>().is_err());

    let payload = json!({
        "message": "OK",
        "result": [
            {"t": TOKEN_MATCHED, "i": "王", "o": ["Vương"]},
            {"t": TOKEN_MATCHED, "i": "五", "o": {"by_views": ["Ngũ"]}},
            {"t": 1, "i": "?", "o": []}
        ]
    })
    .to_string();
    let han = build_han_result_from_payload("王五?", &payload).unwrap();
    assert_eq!(han.text, "Vương Ngũ");
    assert_eq!(han.unmatched, vec!["?"]);
    let formatted = format_han_result(&han);
    assert!(formatted.contains("Vương Ngũ"));
    assert!(formatted.contains("unmatched: ?"));

    let rev_payload = json!({
        "message": "OK",
        "result": [
            {"t": TOKEN_MATCHED, "i": "ngũ", "o": ["五", "伍"]}
        ]
    })
    .to_string();
    let rev = build_reverse_result_from_payload("ngũ", HanMode::Simp, &rev_payload).unwrap();
    assert_eq!(rev.hanmode, HanMode::Simp);
    assert_eq!(format_reverse_result(&rev), "  ngũ: 五, 伍");

    let dto = SinoLookupRespDto::Forward(han);
    let roundtrip: SinoLookupRespDto =
        serde_json::from_str(&serde_json::to_string(&dto).unwrap()).unwrap();
    assert_eq!(roundtrip, dto);
}

#[test]
fn test_desktop_config_persistence() {
    let defaults = DesktopSettings::default();
    assert!(!defaults.auto_sync_enabled);
    assert_eq!(defaults.auto_sync_times, Vec::<String>::new());
    assert_eq!(defaults.auto_sync_interval_hours, 0);
    assert!(!defaults.auto_trash_enabled);
    assert_eq!(defaults.auto_trash_times, Vec::<String>::new());
    assert_eq!(defaults.auto_trash_interval_hours, 0);
    assert!(defaults.close_to_tray);

    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("nested").join("config.toml");

    let load_desktop = |path: &Path| load_config_doc(path).map_or_default(|doc| doc.desktop);
    assert_eq!(load_desktop(&cfg_path), defaults);

    fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    fs::write(&cfg_path, "[desktop\nbroken =").unwrap();
    assert_eq!(load_desktop(&cfg_path), defaults);

    fs::write(&cfg_path, "[desktop]\nauto_sync_enabled = true\n").unwrap();
    let partial = load_desktop(&cfg_path);
    assert!(partial.auto_sync_enabled);
    assert!(partial.close_to_tray);

    let mut initial = ConfigDocument::default();
    initial.discovery.wall_page_delay = 4.5;
    save_config_doc(&cfg_path, &initial).unwrap();

    let custom = DesktopSettings {
        auto_sync_enabled: true,
        auto_sync_times: vec!["08:15".to_owned(), "20:45".to_owned()],
        auto_sync_interval_hours: 6,
        auto_trash_enabled: true,
        auto_trash_times: vec!["01:30".to_owned(), "19:15".to_owned()],
        auto_trash_interval_hours: 12,
        live_watch_enabled: true,
        live_watch_interval_minutes: 10,
        close_to_tray: false,
    };
    save_desktop_settings(&cfg_path, &custom).unwrap();
    assert_eq!(load_desktop(&cfg_path), custom);
    assert!(
        (load_config_doc(&cfg_path)
            .unwrap()
            .discovery
            .wall_page_delay
            - 4.5)
            .abs()
            < f64::EPSILON
    );
    assert!(
        fs::read_dir(cfg_path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .all(|e| !e.file_name().to_string_lossy().ends_with(".tmp"))
    );
}

#[test]
fn test_desktop_config_persistence_and_clock_helpers() {
    assert_eq!(validate_hhmm("00:00").unwrap(), "00:00");
    assert_eq!(validate_hhmm(" 09:05 ").unwrap(), "09:05");
    assert_eq!(validate_hhmm("23:59").unwrap(), "23:59");
    for bad in ["9:05", "24:00", "12:60", "9am", "-1:00", "12:34:56", ""] {
        assert!(validate_hhmm(bad).is_err(), "expected error for {bad:?}");
    }

    let now = NaiveDate::from_ymd_opt(2026, 5, 1)
        .unwrap()
        .and_hms_opt(16, 35, 0)
        .unwrap();
    let times = vec!["16:35".to_owned(), "23:05".to_owned(), "bad".to_owned()];
    assert_eq!(
        next_scheduled_run(&times, now),
        Some(
            NaiveDate::from_ymd_opt(2026, 5, 1)
                .unwrap()
                .and_hms_opt(23, 5, 0)
                .unwrap()
        )
    );
    let late = NaiveDate::from_ymd_opt(2026, 5, 1)
        .unwrap()
        .and_hms_opt(23, 5, 30)
        .unwrap();
    assert_eq!(
        next_scheduled_run(&times, late),
        Some(
            NaiveDate::from_ymd_opt(2026, 5, 2)
                .unwrap()
                .and_hms_opt(16, 35, 0)
                .unwrap()
        )
    );
    assert_eq!(next_scheduled_run(&["bad".to_owned()], now), None);
    assert_eq!(next_scheduled_run(&[], now), None);

    let at_1635 = NaiveDate::from_ymd_opt(2026, 5, 1)
        .unwrap()
        .and_hms_opt(16, 35, 42)
        .unwrap();
    assert_eq!(
        due_schedule_slot(&times, at_1635, None).as_deref(),
        Some("2026-05-01 16:35")
    );
    assert_eq!(
        due_schedule_slot(&times, at_1635, Some("2026-05-01 16:35")),
        None
    );

    assert_eq!(validate_interval_hours(0).unwrap(), 0);
    assert_eq!(
        validate_interval_hours(MAX_INTERVAL_HOURS).unwrap(),
        MAX_INTERVAL_HOURS
    );
    assert!(validate_interval_hours(MAX_INTERVAL_HOURS + 1).is_err());

    let anchor = NaiveDate::from_ymd_opt(2026, 5, 1)
        .unwrap()
        .and_hms_opt(12, 0, 0)
        .unwrap();
    assert_eq!(
        next_interval_run(6, Some(anchor), now),
        Some(
            NaiveDate::from_ymd_opt(2026, 5, 1)
                .unwrap()
                .and_hms_opt(18, 0, 0)
                .unwrap()
        )
    );
    assert_eq!(next_interval_run(4, Some(anchor), now), Some(now));
    assert_eq!(
        next_combined_run(&times, 6, Some(anchor), now),
        Some(
            NaiveDate::from_ymd_opt(2026, 5, 1)
                .unwrap()
                .and_hms_opt(18, 0, 0)
                .unwrap()
        )
    );
    assert_eq!(next_combined_run(&[], 0, None, now), None);
}

#[cfg(windows)]
static STARTUP_TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[cfg(windows)]
struct RegistryCleanup(String);

#[cfg(windows)]
impl Drop for RegistryCleanup {
    fn drop(&mut self) {
        let _ = delete_registry_subkey_at(&self.0);
    }
}

#[test]
#[cfg(windows)]
fn test_startup_registry_with_home() {
    assert_eq!(RUN_SUBKEY, r"Software\Microsoft\Windows\CurrentVersion\Run");
    assert_eq!(RUN_VALUE_NAME, "Weibo2GPhotos");

    let exe_with_spaces = Path::new(r"C:\Program Files\Weibo2GPhotos\weibo2gphotos.exe");
    assert_eq!(
        format_startup_command_with_home(exe_with_spaces, Path::new(r"C:\Data\Home\")),
        r#""C:\Program Files\Weibo2GPhotos\weibo2gphotos.exe" --home "C:\Data\Home" --minimized"#
    );
    assert_eq!(
        format_startup_command_with_home(exe_with_spaces, Path::new(r"D:\")),
        r#""C:\Program Files\Weibo2GPhotos\weibo2gphotos.exe" --home "D:\." --minimized"#
    );

    let bin_dir = TempDir::new().unwrap();
    let cli_exe = bin_dir.path().join("weibo2gphotos.exe");
    let studio_exe = bin_dir.path().join("weibo2gphotos-studio.exe");
    fs::write(&cli_exe, b"").unwrap();
    fs::write(&studio_exe, b"").unwrap();
    assert_eq!(
        format_startup_command_with_home(&cli_exe, Path::new(r"D:\")),
        format!("\"{}\" --home \"D:\\.\" --minimized", studio_exe.display())
    );

    let seq = STARTUP_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let test_subkey = format!(
        r"Software\Weibo2GPhotosTest-home-{}-{seq}",
        std::process::id()
    );
    let _cleanup = RegistryCleanup(test_subkey.clone());

    assert!(!is_run_at_login_enabled_at(&test_subkey, RUN_VALUE_NAME));
    assert_eq!(read_startup_command_at(&test_subkey, RUN_VALUE_NAME), None);

    let test_home = Path::new(r"C:\Data\Home");
    set_run_at_login_at_with_home(
        &test_subkey,
        RUN_VALUE_NAME,
        false,
        exe_with_spaces,
        test_home,
    )
    .unwrap();

    set_run_at_login_at_with_home(
        &test_subkey,
        RUN_VALUE_NAME,
        true,
        exe_with_spaces,
        test_home,
    )
    .unwrap();
    assert!(is_run_at_login_enabled_at(&test_subkey, RUN_VALUE_NAME));
    assert_eq!(
        read_startup_command_at(&test_subkey, RUN_VALUE_NAME).as_deref(),
        Some(
            r#""C:\Program Files\Weibo2GPhotos\weibo2gphotos.exe" --home "C:\Data\Home" --minimized"#
        )
    );

    set_run_at_login_at_with_home(
        &test_subkey,
        RUN_VALUE_NAME,
        false,
        exe_with_spaces,
        test_home,
    )
    .unwrap();
    assert!(!is_run_at_login_enabled_at(&test_subkey, RUN_VALUE_NAME));

    // Reject embedded quotes before writing HKCU\...\Run
    let quoted_home = Path::new(r#"C:\Data\"Injected""#);
    let err = set_run_at_login_at_with_home(
        &test_subkey,
        RUN_VALUE_NAME,
        true,
        exe_with_spaces,
        quoted_home,
    )
    .expect_err("embedded quote in app_home must be rejected");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);

    let quoted_exe = Path::new(r#"C:\Program Files\"Bad"\weibo2gphotos.exe"#);
    let err_exe =
        set_run_at_login_at_with_home(&test_subkey, RUN_VALUE_NAME, true, quoted_exe, test_home)
            .expect_err("embedded quote in exe_path must be rejected");
    assert_eq!(err_exe.kind(), std::io::ErrorKind::InvalidInput);
}

#[test]
fn test_embedded_logo_asset_is_valid_png() {
    assert!(W2G_LOGO_PNG.len() > 100);
    assert_eq!(
        &W2G_LOGO_PNG[..8],
        &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]
    );
}

#[test]
fn test_process_lock_writes_holder_before_visible_and_releases_os_before_reacquire() {
    let dir = TempDir::new().unwrap();
    let lock_path = dir.path().join("handoff.lock");

    let mut lock1 = ProcessLock::new(&lock_path);
    lock1.acquire_with_metadata("phase=first").unwrap();
    assert!(lock1.probe());
    assert!(lock1.read_holder().contains("phase=first"));

    let (released_tx, released_rx) = std::sync::mpsc::channel();
    let path_for_thread = lock_path.clone();
    let waiter = std::thread::spawn(move || {
        released_rx.recv().unwrap();
        let mut lock2 = ProcessLock::new(&path_for_thread);
        lock2.acquire_with_metadata("phase=second").unwrap();
        assert!(lock2.read_holder().contains("phase=second"));
        lock2.release();
    });

    lock1.release();
    released_tx.send(()).unwrap();
    waiter.join().unwrap();
    assert!(!ProcessLock::new(&lock_path).probe());
}
