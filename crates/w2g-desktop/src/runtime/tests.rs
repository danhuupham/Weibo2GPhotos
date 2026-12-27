use super::google_auth::{
    GoogleAccountDecision, GoogleCredentialSnapshot, evaluate_google_account_decision,
};
use super::schedule::with_cleanup_scope;
use super::*;
use crate::types::{
    BackendErrorKind, CleanupScheduleChange, CleanupScheduleSnapshot, ScheduledCleanup,
};
use crate::types::{
    CleanupScopeDto, GeneralSettings, GeneralUpdateReq, ScheduleDto, ScheduleUpdateReq,
};
use w2g_core::config::load_config_doc;
use w2g_core::config_profiles::SearchTrashConfig;
use w2g_core::credentials::{CredentialKey, delete_credential_from, save_credential_to};
use w2g_gphotos::auth::extract_gp_auth_email;
use w2g_gphotos::embedded_auth::VerifiedGooglePhotosAuth;
use w2g_platform::desktop_config::CleanupModeSettings;
use w2g_platform::lock::{ProcessLock, acquire_run_lock_for_db};
use w2g_weibo::qr_login::QrLoginResult;
use w2g_weibo::session::{personal_cookies, personal_login_id};

fn schedule_fixture() -> (
    tempfile::TempDir,
    PathBuf,
    DesktopRuntime,
    ScheduleUpdateReq,
) {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("config.toml");
    std::fs::write(&config, "[desktop]\nauto_trash_enabled = true\nauto_trash_interval_hours = 1\n[search_trash.keywords]\nposter = \"all\"\n").unwrap();
    let runtime = DesktopRuntime::new(
        home.path().to_path_buf(),
        config.clone(),
        home.path().join("state.sqlite3"),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let req = ScheduleUpdateReq {
        auto_sync_enabled: false,
        auto_sync_times: vec![],
        auto_sync_interval_hours: 0,
        auto_trash_enabled: true,
        auto_trash_times: vec![],
        auto_trash_interval_hours: 1,
        cleanup_change: Some(CleanupScheduleChange {
            expected: CleanupScheduleSnapshot {
                enabled: true,
                interval_hours: 1,
                ..CleanupScheduleSnapshot::default()
            },
            mode: Some(ScheduledCleanup::Both),
            enabled: None,
            update_times: false,
            update_interval: false,
        }),
        live_watch_enabled: false,
        live_watch_interval_minutes: 61,
        run_at_login: None,
        close_to_tray: Some(true),
    };
    (home, config, runtime, req)
}

#[test]
fn stale_cleanup_edit_cannot_restore_archive_or_touch_startup() {
    let (_home, config, runtime, mut req) = schedule_fixture();
    let calls = std::cell::Cell::new(0);
    let startup = |_| {
        calls.set(calls.get() + 1);
        Ok(())
    };
    runtime
        .update_schedule_with_startup(&req, false, startup)
        .unwrap();
    assert!(
        load_config_doc(&config)
            .unwrap()
            .search_trash
            .scheduled_archive_allow_all_albums
    );
    // Another process changes the saved mode using the same writer as the CLI.
    w2g_platform::desktop_config::edit_schedule_settings(&config, false, |desktop, _| {
        Ok((
            desktop.clone(),
            CleanupModeSettings::selected(ScheduledCleanup::SearchAndTrash),
        ))
    })
    .unwrap();
    let before = std::fs::read(&config).unwrap();
    req.cleanup_change = Some(CleanupScheduleChange {
        expected: CleanupScheduleSnapshot {
            mode: CleanupModeSettings::selected(ScheduledCleanup::Both),
            enabled: true,
            interval_hours: 1,
            ..CleanupScheduleSnapshot::default()
        },
        mode: Some(ScheduledCleanup::ArchiveToTrash),
        enabled: None,
        update_times: false,
        update_interval: false,
    });
    req.run_at_login = Some(true);
    let error = runtime
        .update_schedule_with_startup(&req, false, startup)
        .unwrap_err();
    assert_eq!(error.kind, BackendErrorKind::Conflict);
    assert_eq!(std::fs::read(&config).unwrap(), before);

    req.cleanup_change = None;
    req.run_at_login = None;
    req.live_watch_interval_minutes = 62;
    runtime
        .update_schedule_with_startup(&req, true, startup)
        .unwrap();
    assert_eq!(calls.get(), 0, "no startup registration attempted");
    let saved = load_config_doc(&config).unwrap();
    assert_eq!(saved.desktop.live_watch_interval_minutes, 62);
    assert_eq!(
        saved.search_trash.scheduled_cleanup,
        ScheduledCleanup::SearchAndTrash
    );
    assert!(!saved.search_trash.scheduled_archive_allow_all_albums);
}

#[test]
fn watch_only_save_preserves_cleanup_edits_from_another_process() {
    let (_home, config, runtime, mut req) = schedule_fixture();
    // CLI-style config edit after the Studio draft captured Search/1h/no fixed time.
    w2g_platform::desktop_config::edit_schedule_settings(&config, false, |old, _| {
        let mut next = old.clone();
        next.auto_trash_interval_hours = 24;
        next.auto_trash_times = vec!["05:00".to_owned()];
        Ok((next, CleanupModeSettings::selected(ScheduledCleanup::Both)))
    })
    .unwrap();
    req.cleanup_change = None;
    let schedule = runtime
        .update_schedule_with_startup(&req, false, |_| Ok(()))
        .unwrap();
    let saved = load_config_doc(&config).unwrap();
    assert_eq!(saved.desktop.live_watch_interval_minutes, 61);
    assert_eq!(saved.desktop.auto_trash_interval_hours, 24);
    assert_eq!(saved.desktop.auto_trash_times, ["05:00"]);
    assert!(saved.desktop.auto_trash_enabled);
    assert_eq!(saved.search_trash.scheduled_cleanup, ScheduledCleanup::Both);
    assert!(saved.search_trash.scheduled_archive_allow_all_albums);
    assert_eq!(schedule.auto_trash_interval_hours, 24);
}

#[test]
fn general_save_changes_only_requested_fields_and_schedule_preserves_current_tray() {
    let (_home, config, runtime, mut schedule) = schedule_fixture();
    // Simulate an external schedule/cleanup edit after the draft opened.
    w2g_platform::desktop_config::edit_schedule_settings(&config, false, |old, _| {
        let mut next = old.clone();
        next.auto_trash_interval_hours = 24;
        next.auto_trash_times = vec!["05:00".to_owned()];
        next.live_watch_interval_minutes = 73;
        next.close_to_tray = false;
        Ok((next, CleanupModeSettings::selected(ScheduledCleanup::Both)))
    })
    .unwrap();
    let before = std::fs::read_to_string(&config).unwrap();
    let request = GeneralUpdateReq {
        run_at_login: Some(true),
        close_to_tray: Some(true),
    };
    let calls = std::cell::Cell::new(0);
    let general = runtime
        .update_general_with_startup(request, false, |enabled| {
            assert!(enabled);
            calls.set(calls.get() + 1);
            Ok(())
        })
        .unwrap();
    assert_eq!(calls.get(), 1);
    assert_eq!(
        general,
        GeneralSettings {
            run_at_login: true,
            close_to_tray: true
        }
    );
    assert_eq!(
        std::fs::read_to_string(&config).unwrap(),
        before.replace("close_to_tray = false", "close_to_tray = true")
    );

    // The stale schedule draft may save its own values but never the
    // hidden General draft. Read the latest tray value under the same lock.
    schedule.cleanup_change = None;
    schedule.close_to_tray = None;
    schedule.run_at_login = None;
    schedule.live_watch_interval_minutes = 75;
    let saved = runtime
        .update_schedule_with_startup(&schedule, true, |_| {
            panic!("schedule must not change startup registration");
        })
        .unwrap();
    let doc = load_config_doc(&config).unwrap();
    assert!(doc.desktop.close_to_tray);
    assert!(saved.close_to_tray && saved.run_at_login);
    assert_eq!(doc.desktop.live_watch_interval_minutes, 75);
    assert_eq!(doc.desktop.auto_trash_interval_hours, 24);
    assert_eq!(doc.desktop.auto_trash_times, ["05:00"]);
    assert_eq!(doc.search_trash.scheduled_cleanup, ScheduledCleanup::Both);
}

#[test]
fn tray_startup_edit_is_ordered_with_general_save_omitting_startup() {
    let (_home, _config, runtime, _) = schedule_fixture();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (attempt_tx, attempt_rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let settings = &runtime;
        scope.spawn(move || {
            settings.with_startup_edit(|| {
                ready_tx.send(()).unwrap();
                attempt_rx.recv().unwrap();
                let saved = settings
                    .update_general_with_startup(
                        GeneralUpdateReq {
                            run_at_login: None,
                            close_to_tray: Some(false),
                        },
                        false,
                        |_| panic!("omitted startup cannot write the registry"),
                    )
                    .unwrap();
                assert!(!saved.run_at_login);
            });
        });
        let tray = runtime.clone();
        scope.spawn(move || {
            ready_rx.recv().unwrap();
            assert!(tray.inner.startup_edit.try_lock().is_err());
            attempt_tx.send(()).unwrap();
            // Simulate the tray command's publication under the exact shared
            // lock, with no real Registry interaction.
            tray.with_startup_edit(|| tray.inner.jobs.set_run_at_login_flag(true));
        });
    });
    assert!(runtime.app_state_sync().schedule.run_at_login);
}

#[test]
fn general_startup_failure_preserves_disk_and_partial_success_is_reported() {
    let (_home, config, runtime, _schedule) = schedule_fixture();
    w2g_platform::desktop_config::edit_schedule_settings(&config, false, |old, mode| {
        let mut next = old.clone();
        next.close_to_tray = false;
        Ok((next, mode))
    })
    .unwrap();
    let before = std::fs::read(&config).unwrap();
    let request = GeneralUpdateReq {
        run_at_login: Some(true),
        close_to_tray: Some(true),
    };
    let error = runtime
        .update_general_with_startup(request, false, |enabled| {
            assert!(enabled);
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "fixture denial",
            ))
        })
        .unwrap_err();
    assert!(error.message.contains("fixture denial"));
    assert_eq!(std::fs::read(&config).unwrap(), before);

    let backup = config.with_extension("original");
    let error = runtime
        .update_general_with_startup(request, false, |enabled| {
            assert!(enabled);
            std::fs::rename(&config, &backup)?;
            std::fs::create_dir_all(&config)
        })
        .unwrap_err();
    assert!(
        error
            .message
            .contains("Run at login changed, but the general settings were not saved")
    );
    assert_eq!(std::fs::read(&backup).unwrap(), before);
    let invalid = runtime.app_state_sync();
    assert!(invalid.config_error.is_some());
    assert!(invalid.schedule.run_at_login);
    // The fallback happens to equal the desired but unsaved tray value.
    assert!(invalid.schedule.close_to_tray);

    std::fs::remove_dir(&config).unwrap();
    std::fs::rename(&backup, &config).unwrap();
    let restored = runtime.app_state_sync();
    assert!(restored.config_error.is_none());
    assert!(restored.schedule.run_at_login);
    assert!(!restored.schedule.close_to_tray);
    let saved = runtime
        .update_general_with_startup(
            GeneralUpdateReq {
                run_at_login: None,
                close_to_tray: Some(true),
            },
            true,
            |_| panic!("retry must not rewrite the startup registration"),
        )
        .unwrap();
    assert!(saved.run_at_login && saved.close_to_tray);
    assert!(load_config_doc(&config).unwrap().desktop.close_to_tray);
}

#[test]
fn schedule_write_failure_reports_already_applied_startup_without_claiming_schedule_saved() {
    let (_home, config, runtime, mut req) = schedule_fixture();
    let backup = config.with_extension("original");
    let before = std::fs::read(&config).unwrap();
    req.run_at_login = Some(true);
    let result = runtime.update_schedule_with_startup(&req, false, |enabled| {
        assert!(enabled);
        // Make the destination unwritable after validation, without a real registry write.
        std::fs::rename(&config, &backup)?;
        std::fs::create_dir_all(&config)
    });
    let error = result.unwrap_err();
    assert!(
        error
            .message
            .contains("Run at login changed, but the schedule was not saved")
    );
    assert_eq!(std::fs::read(&backup).unwrap(), before);
}

#[test]
fn startup_registration_failure_cannot_enable_archive_on_disk() {
    let (_home, config, runtime, mut req) = schedule_fixture();
    let before = std::fs::read(&config).unwrap();
    req.run_at_login = Some(true);
    let result = runtime.update_schedule_with_startup(&req, false, |enabled| {
        assert!(enabled);
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "fixture denial",
        ))
    });
    assert!(result.unwrap_err().message.contains("fixture denial"));
    assert_eq!(std::fs::read(&config).unwrap(), before);
    let doc = load_config_doc(&config).unwrap();
    assert!(!doc.search_trash.scheduled_archive_allow_all_albums);
    assert_eq!(
        doc.search_trash.scheduled_cleanup,
        ScheduledCleanup::SearchAndTrash
    );
}

#[test]
fn cleanup_snapshot_shows_only_the_effective_passes_and_hides_blocked_clock() {
    let schedule = ScheduleDto {
        auto_trash_enabled: true,
        next_trash_at: Some("2026-12-18 03:00".to_owned()),
        ..ScheduleDto::default()
    };
    let mut config = SearchTrashConfig {
        scheduled_cleanup: ScheduledCleanup::Both,
        scheduled_search_allow_all_albums: true,
        scheduled_archive_allow_all_albums: true,
        keywords: [(
            "fixture".to_owned(),
            w2g_core::config_profiles::KeywordScope::All,
        )]
        .into(),
        include_albums: Some(Vec::new()),
        ..SearchTrashConfig::default()
    };
    let one_pass = with_cleanup_scope(schedule.clone(), Some(&config), true);
    assert_eq!(one_pass.next_trash_at, schedule.next_trash_at);
    assert_eq!(
        one_pass.cleanup_scope,
        Some(CleanupScopeDto {
            configured_mode: ScheduledCleanup::Both,
            allowed_mode: Some(ScheduledCleanup::ArchiveToTrash),
            configured_search_sources: 1,
            active_search_sources: 0,
            skipped_search_sources: 1,
            unrestricted_search_sources: 0,
            restricted_albums: false,
            archive_allowed: true,
        })
    );

    config.include_albums = None;
    let both = with_cleanup_scope(schedule.clone(), Some(&config), true);
    assert_eq!(
        both.cleanup_scope,
        Some(CleanupScopeDto {
            configured_mode: ScheduledCleanup::Both,
            allowed_mode: Some(ScheduledCleanup::Both),
            configured_search_sources: 1,
            active_search_sources: 1,
            skipped_search_sources: 0,
            unrestricted_search_sources: 1,
            restricted_albums: false,
            archive_allowed: true,
        })
    );

    let no_db = with_cleanup_scope(schedule.clone(), Some(&config), false);
    assert_eq!(no_db.cleanup_scope.unwrap().allowed_mode, None);
    assert!(no_db.next_trash_at.is_none());

    let invalid = with_cleanup_scope(schedule.clone(), None, true);
    assert!(invalid.cleanup_scope.is_none());
    assert!(invalid.next_trash_at.is_none());

    config.scheduled_cleanup = ScheduledCleanup::SearchAndTrash;
    config.include_albums = Some(Vec::new());
    let no_scope = with_cleanup_scope(schedule, Some(&config), true);
    assert!(no_scope.auto_trash_enabled);
    assert_eq!(no_scope.cleanup_scope.unwrap().allowed_mode, None);
    assert!(no_scope.next_trash_at.is_none());
}

#[test]
fn disabled_cleanup_clock_does_not_hide_the_saved_scope() {
    let config = SearchTrashConfig {
        scheduled_cleanup: ScheduledCleanup::ArchiveToTrash,
        scheduled_archive_allow_all_albums: true,
        ..SearchTrashConfig::default()
    };
    let schedule = with_cleanup_scope(ScheduleDto::default(), Some(&config), true);
    assert!(!schedule.auto_trash_enabled);
    assert!(schedule.next_trash_at.is_none());
    assert_eq!(
        schedule.cleanup_scope.unwrap().allowed_mode,
        Some(ScheduledCleanup::ArchiveToTrash)
    );
    let bare = serde_json::to_value(ScheduleDto::default()).unwrap();
    assert!(bare.get("cleanup_scope").is_none());
    assert!(
        serde_json::from_value::<ScheduleDto>(bare)
            .unwrap()
            .cleanup_scope
            .is_none()
    );
}

#[test]
fn save_weibo_qr_session_clears_rejected_login_and_blocks_demo_mode() {
    use w2g_core::credentials::{CredentialSource, MemoryCredentialStore, ResolvedCredential};

    let temp = tempfile::tempdir().unwrap();
    let store = Arc::new(MemoryCredentialStore::default());
    let cloned = Arc::clone(&store);
    let runtime_store: Arc<dyn CredentialStore> = cloned;
    let runtime = DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        temp.path().join("state.sqlite3"),
        runtime_store,
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let serialized = serde_json::json!([
        {
            "name": "SUB",
            "value": "_2A25RuntimeQrClearRejected",
            "domain": ".weibo.com",
            "path": "/",
            "expires": 4_102_444_800.0,
            "secure": true,
            "httpOnly": true
        }
    ])
    .to_string();
    let cookies = personal_cookies(&ResolvedCredential {
        source: CredentialSource::Keyring,
        value: Some(serialized.clone()),
    })
    .unwrap();
    let login = personal_login_id(&cookies).unwrap();
    login.set_rejected(true);
    assert!(login.is_rejected());

    let baseline = runtime.snapshot_weibo_credential_baseline().unwrap();
    let result = QrLoginResult::from_parts(serialized.clone(), vec!["SUB".to_owned()]);
    let resp = runtime
        .save_weibo_qr_session_sync(&result, &baseline, None)
        .unwrap();
    assert!(!login.is_rejected());
    assert!(resp.updated_weibo_cookie);
    assert_eq!(
        resp.auth.weibo_status,
        crate::types::ConnectionStatus::Configured
    );

    let invalid = QrLoginResult::from_parts("[]".to_owned(), Vec::new());
    let baseline2 = runtime.snapshot_weibo_credential_baseline().unwrap();
    assert!(
        runtime
            .save_weibo_qr_session_sync(&invalid, &baseline2, None)
            .is_err()
    );

    // Concurrent Clear discards stale QR result without restoring old or QR cookies.
    let before_clear = runtime.snapshot_weibo_credential_baseline().unwrap();
    delete_credential_from(store.as_ref(), CredentialKey::WeiboCookie).unwrap();
    let stale_after_clear = runtime
        .save_weibo_qr_session_sync(&result, &before_clear, None)
        .unwrap_err();
    assert_eq!(stale_after_clear.kind, BackendErrorKind::Conflict);
    assert_eq!(store.get(CredentialKey::WeiboCookie).unwrap(), None);

    // Concurrent Replace discards stale QR result without overwriting newer login.
    let before_replace = runtime.snapshot_weibo_credential_baseline().unwrap();
    let manual = "SUB=_2A25ManualNewerLogin";
    save_credential_to(store.as_ref(), CredentialKey::WeiboCookie, manual).unwrap();
    let stale_after_replace = runtime
        .save_weibo_qr_session_sync(&result, &before_replace, None)
        .unwrap_err();
    assert_eq!(stale_after_replace.kind, BackendErrorKind::Conflict);
    assert_eq!(
        store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
        Some(manual)
    );

    // Cancellation before persistence leaves stored credentials untouched.
    let before_cancel = runtime.snapshot_weibo_credential_baseline().unwrap();
    let stop = StopEvent::new();
    stop.set();
    let canceled = runtime
        .save_weibo_qr_session_sync(&result, &before_cancel, Some(&stop))
        .unwrap_err();
    assert_eq!(canceled.kind, BackendErrorKind::Unavailable);
    assert_eq!(
        store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
        Some(manual)
    );

    // Fresh baseline commits deliberately switching from manual account to QR account.
    let switch_baseline = runtime.snapshot_weibo_credential_baseline().unwrap();
    let switched = runtime
        .save_weibo_qr_session_sync(&result, &switch_baseline, None)
        .unwrap();
    assert!(switched.updated_weibo_cookie);
    assert_eq!(
        store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
        Some(serialized.as_str())
    );

    #[cfg(feature = "demo")]
    {
        let demo_runtime = DesktopRuntime::demo(temp.path(), w2g_db::demo::Scenario::Empty);
        assert!(demo_runtime.snapshot_weibo_credential_baseline().is_err());
        assert!(
            demo_runtime
                .save_weibo_qr_session_sync(&result, &switch_baseline, None)
                .is_err()
        );
    }
}

#[test]
fn save_google_photos_connection_enforces_baseline_cancellation_and_demo_guard() {
    use w2g_core::credentials::{
        CredentialKey, CredentialStore, MemoryCredentialStore, delete_credential_from,
        save_credential_to,
    };
    use w2g_gphotos::auth::REQUIRED_AUTH_KEYS;

    let make_cred = |email: &str, token: &str| {
        REQUIRED_AUTH_KEYS
            .iter()
            .map(|key| match *key {
                "Email" => format!("Email={}", email.replace('@', "%40")),
                "Token" => format!("Token={token}"),
                other => format!("{other}=v"),
            })
            .collect::<Vec<_>>()
            .join("&")
    };

    let temp = tempfile::tempdir().unwrap();
    let store = Arc::new(MemoryCredentialStore::default());
    let cloned_store = Arc::clone(&store);
    let dyn_store: Arc<dyn CredentialStore> = cloned_store;
    let runtime = DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        temp.path().join("state.sqlite3"),
        dyn_store,
        Arc::new(|| {}),
        Arc::new(|| {}),
    );

    let initial_raw = make_cred("first@example.com", "aas_et/first_token");
    let verified = VerifiedGooglePhotosAuth::from_verified_credential(&initial_raw).unwrap();
    let login = CredentialKey::GpAuthData.login_id(verified.serialized());
    login.set_rejected(true);
    assert!(login.is_rejected());

    let baseline = runtime.snapshot_google_photos_baseline().unwrap();
    assert!(!baseline.has_value());
    assert_eq!(baseline.revision(), 0);
    let resp = runtime
        .save_google_photos_connection_sync(&verified, &baseline, None)
        .unwrap();
    assert!(!login.is_rejected());
    assert!(resp.updated_gp_auth);
    assert!(!resp.updated_weibo_cookie);
    assert_eq!(
        resp.auth.gp_auth_status,
        crate::types::ConnectionStatus::Configured
    );

    // Concurrent Clear discards stale verified connection.
    let before_clear = runtime.snapshot_google_photos_baseline().unwrap();
    assert_eq!(
        before_clear
            .map_value(extract_gp_auth_email)
            .flatten()
            .as_deref(),
        Some("first@example.com")
    );
    delete_credential_from(store.as_ref(), CredentialKey::GpAuthData).unwrap();
    let stale_after_clear = runtime
        .save_google_photos_connection_sync(&verified, &before_clear, None)
        .unwrap_err();
    assert_eq!(stale_after_clear.kind, BackendErrorKind::Conflict);
    assert_eq!(store.get(CredentialKey::GpAuthData).unwrap(), None);

    // Concurrent Replace discards stale verified connection without overwriting newer manual save.
    let manual = make_cred("manual@example.com", "aas_et/manual_token");
    save_credential_to(store.as_ref(), CredentialKey::GpAuthData, &manual).unwrap();
    let before_replace = runtime.snapshot_google_photos_baseline().unwrap();
    let manual_newer = make_cred("manual@example.com", "aas_et/manual_newer");
    save_credential_to(store.as_ref(), CredentialKey::GpAuthData, &manual_newer).unwrap();
    let manual_refresh = VerifiedGooglePhotosAuth::from_verified_credential(&make_cred(
        "manual@example.com",
        "aas_et/embedded_refresh",
    ))
    .unwrap();
    let stale_after_replace = runtime
        .save_google_photos_connection_sync(&manual_refresh, &before_replace, None)
        .unwrap_err();
    assert_eq!(stale_after_replace.kind, BackendErrorKind::Conflict);
    assert_eq!(
        store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
        Some(manual_newer.as_str())
    );

    // Cancellation leaves stored credentials untouched.
    let before_cancel = runtime.snapshot_google_photos_baseline().unwrap();
    let stop = StopEvent::new();
    stop.set();
    let canceled = runtime
        .save_google_photos_connection_sync(&manual_refresh, &before_cancel, Some(&stop))
        .unwrap_err();
    assert_eq!(canceled.kind, BackendErrorKind::Unavailable);
    assert_eq!(
        store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
        Some(manual_newer.as_str())
    );

    // Fresh baseline commits proven same-account refresh.
    let refresh_baseline = runtime.snapshot_google_photos_baseline().unwrap();
    let refreshed = runtime
        .save_google_photos_connection_sync(&manual_refresh, &refresh_baseline, None)
        .unwrap();
    assert!(refreshed.updated_gp_auth);
    assert_eq!(
        store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
        Some(manual_refresh.serialized())
    );

    #[cfg(feature = "demo")]
    {
        let demo_runtime = DesktopRuntime::demo(temp.path(), w2g_db::demo::Scenario::Empty);
        assert!(demo_runtime.snapshot_google_photos_baseline().is_err());
        assert!(
            demo_runtime
                .save_google_photos_connection_sync(&manual_refresh, &refresh_baseline, None)
                .is_err()
        );
    }
}

fn sample_google_auth(email: &str, token: &str) -> VerifiedGooglePhotosAuth {
    let raw = w2g_gphotos::auth::REQUIRED_AUTH_KEYS
        .iter()
        .map(|key| match *key {
            "Email" => format!("Email={}", email.replace('@', "%40")),
            "Token" => format!("Token={token}"),
            other => format!("{other}=v"),
        })
        .collect::<Vec<_>>()
        .join("&");
    VerifiedGooglePhotosAuth::from_verified_credential(&raw).unwrap()
}

fn test_runtime_with_store(
    home: &Path,
    store: &Arc<w2g_core::credentials::MemoryCredentialStore>,
) -> DesktopRuntime {
    let cloned = Arc::clone(store);
    let dyn_store: Arc<dyn CredentialStore> = cloned;
    DesktopRuntime::with_credential_store(
        home.to_path_buf(),
        home.join("config.toml"),
        home.join("state.sqlite3"),
        dyn_store,
        Arc::new(|| {}),
        Arc::new(|| {}),
    )
}

#[test]
fn google_photos_shared_store_blocks_cross_home_switch_and_clear_then_connect() {
    use w2g_core::credentials::{
        CredentialKey, CredentialStore, MemoryCredentialStore, delete_credential_from,
        save_credential_to,
    };

    // Two synthetic homes (populated Home A and clean secondary Home B) share one OS store.
    let home_a = tempfile::tempdir().unwrap();
    let home_b = tempfile::tempdir().unwrap();
    let db_a = home_a.path().join("state.sqlite3");
    let store = Arc::new(MemoryCredentialStore::default());
    let runtime_a = test_runtime_with_store(home_a.path(), &store);
    let runtime_b = test_runtime_with_store(home_b.path(), &store);

    let alice = sample_google_auth("alice@example.com", "aas_et/alice_1");
    let alice_refresh = sample_google_auth("alice@example.com", "aas_et/alice_2");
    let bob = sample_google_auth("bob@example.com", "aas_et/bob_1");

    // Home A connects first on untouched store, then accumulates bound Google Photos state.
    save_credential_to(
        store.as_ref(),
        CredentialKey::GpAuthData,
        alice.serialized(),
    )
    .unwrap();
    let db = w2g_db::SyncDatabase::open(&db_a).unwrap();
    db.albums.set_album_id("Saved", "ga-album-a").unwrap();
    db.close();

    // 1. Clean secondary Home B cannot replace global credential with Bob.
    let b_baseline = runtime_b.snapshot_google_photos_baseline().unwrap();
    assert!(matches!(
        runtime_b.evaluate_google_photos_connection(&b_baseline, bob.email()),
        GoogleAccountDecision::Blocked(msg) if msg.contains("shared GP_AUTH_DATA")
    ));
    assert_eq!(
        runtime_b
            .save_google_photos_connection_sync(&bob, &b_baseline, None)
            .unwrap_err()
            .kind,
        BackendErrorKind::Conflict
    );
    assert_eq!(
        store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
        Some(alice.serialized())
    );

    // 2. Active run lock and foreground watch lock on Home A block even same-account refresh.
    let a_baseline = runtime_a.snapshot_google_photos_baseline().unwrap();
    let held_run = acquire_run_lock_for_db(&db_a, home_a.path()).unwrap();
    assert!(matches!(
        runtime_a.evaluate_google_photos_connection(&a_baseline, alice_refresh.email()),
        GoogleAccountDecision::Blocked(msg) if msg.contains("Stop active sync")
    ));
    drop(held_run);

    let mut fg_watch = ProcessLock::new(crate::ipc::app_lock_path_for_db(&db_a));
    fg_watch.acquire_with_metadata("mode=watch").unwrap();
    assert!(matches!(
        runtime_a.evaluate_google_photos_connection(&a_baseline, alice_refresh.email()),
        GoogleAccountDecision::Blocked(msg) if msg.contains("foreground watch/scheduler")
    ));
    assert_eq!(
        runtime_a
            .save_google_photos_connection_sync(&alice_refresh, &a_baseline, None)
            .unwrap_err()
            .kind,
        BackendErrorKind::Conflict
    );
    drop(fg_watch);

    // Once Home A is idle, proven same-account refresh succeeds.
    assert_eq!(
        runtime_a.evaluate_google_photos_connection(&a_baseline, alice_refresh.email()),
        GoogleAccountDecision::RefreshSameAccount
    );
    runtime_a
        .save_google_photos_connection_sync(&alice_refresh, &a_baseline, None)
        .unwrap();
    assert_eq!(
        store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
        Some(alice_refresh.serialized())
    );

    // 3. Clear-then-Connect from clean secondary Home B is also blocked (revision > 0).
    delete_credential_from(store.as_ref(), CredentialKey::GpAuthData).unwrap();
    let b_after_clear = runtime_b.snapshot_google_photos_baseline().unwrap();
    assert!(!b_after_clear.has_value());
    assert!(b_after_clear.revision() > 0);
    assert!(matches!(
        runtime_b.evaluate_google_photos_connection(&b_after_clear, bob.email()),
        GoogleAccountDecision::Blocked(msg) if msg.contains("previously cleared")
    ));
    assert_eq!(
        runtime_b
            .save_google_photos_connection_sync(&bob, &b_after_clear, None)
            .unwrap_err()
            .kind,
        BackendErrorKind::Conflict
    );
    assert_eq!(store.get(CredentialKey::GpAuthData).unwrap(), None);

    // 4. Even on an untouched store (revision == 0), a populated DB rejects unproven connect.
    let fresh_store = Arc::new(MemoryCredentialStore::default());
    let runtime_populated = test_runtime_with_store(home_a.path(), &fresh_store);
    let fresh_base = runtime_populated.snapshot_google_photos_baseline().unwrap();
    assert_eq!(fresh_base.revision(), 0);
    assert!(matches!(
        runtime_populated.evaluate_google_photos_connection(&fresh_base, bob.email()),
        GoogleAccountDecision::Blocked(msg) if msg.contains("saved Google Photos bindings")
    ));
}

#[test]
fn google_photos_blocks_unparseable_existing_credential_without_email() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    let snapshot = GoogleCredentialSnapshot {
        existing_email: None,
        has_existing_value: true,
        prior_history: false,
    };
    assert!(matches!(
        evaluate_google_account_decision(&snapshot, "alice@example.com", &db_path, false),
        GoogleAccountDecision::Blocked(msg) if msg.contains("account email could not be parsed")
    ));
}

#[test]
fn google_photos_blocking_store_distinguishes_pre_commit_cancel_from_committed_write() {
    use std::sync::mpsc;
    use w2g_core::credentials::{
        CredentialError, CredentialKey, CredentialSource, CredentialStore, MemoryCredentialStore,
    };

    #[derive(Debug)]
    struct BlockingCredentialStore {
        inner: MemoryCredentialStore,
        entered_set: Mutex<Option<mpsc::Sender<()>>>,
        release_set: Mutex<Option<mpsc::Receiver<()>>>,
    }

    impl CredentialStore for BlockingCredentialStore {
        fn get(&self, key: CredentialKey) -> Result<Option<String>, CredentialError> {
            self.inner.get(key)
        }

        fn set(&self, key: CredentialKey, value: &str) -> Result<(), CredentialError> {
            let entered = self.entered_set.lock().unwrap().take();
            if let Some(tx) = entered {
                let _ = tx.send(());
            }
            let release = self.release_set.lock().unwrap().take();
            if let Some(rx) = release {
                let _ = rx.recv();
            }
            self.inner.set(key, value)
        }

        fn delete(&self, key: CredentialKey) -> Result<(), CredentialError> {
            self.inner.delete(key)
        }

        fn backend_label(&self) -> &'static str {
            "Blocking mock keyring"
        }

        fn source(&self) -> CredentialSource {
            CredentialSource::Keyring
        }

        fn key_revision(&self, key: CredentialKey) -> Result<u64, CredentialError> {
            self.inner.key_revision(key)
        }
    }

    let verified = sample_google_auth("blocking@example.com", "aas_et/blocking_tok");

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let store = Arc::new(BlockingCredentialStore {
        inner: MemoryCredentialStore::default(),
        entered_set: Mutex::new(Some(entered_tx)),
        release_set: Mutex::new(Some(release_rx)),
    });
    let cloned_store = Arc::clone(&store);
    let dyn_store: Arc<dyn CredentialStore> = cloned_store;

    let temp = tempfile::tempdir().unwrap();
    let runtime = DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        temp.path().join("state.sqlite3"),
        dyn_store,
        Arc::new(|| {}),
        Arc::new(|| {}),
    );

    let baseline = runtime.snapshot_google_photos_baseline().unwrap();
    let stop = StopEvent::new();
    let stop_bg = stop.clone();
    let verified_bg = verified.clone();

    let handle = std::thread::spawn(move || {
        runtime.save_google_photos_connection_sync(&verified_bg, &baseline, Some(&stop_bg))
    });

    // Wait until the OS keyring write has passed pre-commit cancellation and is in flight.
    entered_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    stop.set();
    release_tx.send(()).unwrap();

    // In-flight write returns authoritative Ok (committed), never falsely claiming Canceled.
    let resp = handle.join().unwrap().unwrap();
    assert!(resp.updated_gp_auth);
    assert_eq!(
        store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
        Some(verified.serialized())
    );
}
