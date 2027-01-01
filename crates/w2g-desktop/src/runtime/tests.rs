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

mod credentials;
mod schedule;

pub(super) fn schedule_fixture() -> (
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
        expected: Default::default(),
        auto_sync_enabled: false,
        auto_sync_times: vec![],
        auto_sync_interval_hours: 0,
        auto_sync_interval_start: None,
        auto_trash_enabled: true,
        auto_trash_times: vec![],
        auto_trash_interval_hours: 1,
        auto_trash_interval_start: None,
        cleanup_change: Some(CleanupScheduleChange {
            expected: CleanupScheduleSnapshot {
                enabled: true,
                interval_hours: 1,
                interval_start: None,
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

pub(super) fn sample_google_auth(email: &str, token: &str) -> VerifiedGooglePhotosAuth {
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

pub(super) fn test_runtime_with_store(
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
