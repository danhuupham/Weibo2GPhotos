//! Thin [`DesktopRuntime`] facade implementing [`AppBackend`] over focused headless collaborators.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use jiff::civil::DateTime;
#[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
use w2g_core::config::Settings;
use w2g_core::config::{load_config_doc, resolve_lock_path_with_root};
#[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
use w2g_core::config_profiles::ScreeningConfig;
use w2g_core::config_profiles::SearchTrashConfig;
use w2g_core::credentials::{
    ConditionalSaveOutcome, CredentialBaseline, CredentialKey, CredentialStore,
    default_credential_store, delete_credential_from, save_credential_if_unchanged,
    save_credential_to, snapshot_credential_baseline,
};
use w2g_core::datetime::local_now;
use w2g_core::logging::{LoggerInitOptions, setup_logging, shutdown_logging};
use w2g_core::pacing::sleep_with_stop;
#[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
use w2g_core::paths::YUNET_DEFAULT_REL_PATH;
use w2g_core::shutdown::StopEvent;
use w2g_db::{DbError, ReadOnlyDb, db_version_token};
use w2g_gphotos::auth::{extract_gp_auth_email, normalize_gp_auth_data};
use w2g_gphotos::embedded_auth::VerifiedGooglePhotosAuth;
use w2g_gphotos::rpc::client::GPhotosClient;
use w2g_sync::maint::MaintError;
use w2g_sync::maint::cover_picker::PickerState;
use w2g_sync::maint::photo_actions::{
    PhotoActionKind, PhotoActionSummary, PhotoTargetSpec, apply_photo_action_pass_with_sleep,
};
#[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
use w2g_sync::maint::photo_actions::{PhotoCleanupPreview, apply_photo_cleanup_preview};
#[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
use w2g_sync::ports::FaceAnalyzer;
#[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
use w2g_sync::sync_run::FaceFilterError;
use w2g_weibo::client::WeiboClient;
use w2g_weibo::find_uid::{FindUidRequest, lookup_find_uid};
use w2g_weibo::qr_login::QrLoginResult;
use w2g_weibo::session::{normalize_weibo_cookie, personal_cookies, personal_login_id};

use crate::desktop::auth_probe::AuthProbe;
use crate::desktop::config_service::{
    AlbumSave, ConfigService, RuntimeMode, SettingsEdit, validate_schedule_req,
};
use crate::desktop::ipc_server::AppBackend;
pub use crate::desktop::jobs::{DesktopJobError, TrayStatusSnapshot, TrayVisualState};
use crate::desktop::jobs::{JobFailure, JobRunner};
use crate::desktop::scheduler::{ScheduleLoop, next_combined_run};
use crate::desktop::types::{
    ActionRespDto, AlbumDeleteReq, AlbumUpsertReq, AppStateDto, BackendError, CleanupScopeDto,
    ConfigViewDto, CredentialsUpdateReq, CredentialsUpdateResp, FindUidErrorDto, FindUidReq,
    FindUidRespDto, FindUidUserDto, GeneralSettings, GeneralUpdateReq, JobStartReq, LiveWatchState,
    LiveWatchStatusDto, ScheduleDto, ScheduleUpdateReq, SinoLookupReq, SinoLookupRespDto,
    SyncStartReq, SyncStopReq,
};
use crate::desktop::watcher::LiveWatchLoop;
use crate::platform::SINGLETON_LOG_THREADS;
use crate::platform::desktop_config::DesktopSettings;
use crate::platform::lock::{
    GPHOTOS_MAINT_RESOURCE, ProcessLock, acquire_run_lock_for_db, resolve_gphotos_maint_lock_path,
};
use crate::platform::startup::{is_run_at_login_enabled, set_run_at_login_with_home};
use crate::services::sino_vietnamese::{HanMode, han_to_sino_vietnamese, sino_vietnamese_to_han};

#[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
mod album_preview;
#[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
pub(super) use album_preview::AlbumPreview;

/// Decision controlling whether a verified Google Photos credential may be written to the shared
/// OS keyring without conflicting with active jobs, scheduled runs, or existing library state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GoogleAccountDecision {
    /// First-time connection on a library with no saved Google Photos state.
    ConnectFresh,
    /// Re-authenticating the proven same Google account.
    RefreshSameAccount,
    /// Replacing a different configured account on a clean library with schedules paused.
    ReplaceCleanLibrary { previous_email: String },
    /// Refused until active jobs, schedules, or account-specific library state are resolved.
    Blocked(String),
}

pub(crate) fn probe_google_auth_locks_busy(db_path: &Path, app_home: &Path) -> bool {
    ProcessLock::new(resolve_lock_path_with_root(db_path, app_home)).probe()
        || ProcessLock::for_resource(
            resolve_gphotos_maint_lock_path(app_home),
            GPHOTOS_MAINT_RESOURCE,
        )
        .probe()
        || crate::cli::foreground::has_running_foreground_service(db_path)
}

fn map_google_auth_lock_err(err: &crate::platform::lock::LockError) -> String {
    match err {
        crate::platform::lock::LockError::Contended(_) => {
            "Stop active sync, maintenance, or foreground watch/scheduler jobs before updating Google Photos credentials."
                .to_owned()
        }
        crate::platform::lock::LockError::Io { .. } => {
            format!(
                "Cannot acquire workspace lock before updating Google Photos credentials: {err}"
            )
        }
    }
}

pub(crate) fn acquire_google_auth_write_locks(
    db_path: &Path,
    app_home: &Path,
) -> Result<(ProcessLock, ProcessLock), String> {
    let run_lock =
        acquire_run_lock_for_db(db_path, app_home).map_err(|err| map_google_auth_lock_err(&err))?;
    let mut maint_lock = ProcessLock::for_resource(
        resolve_gphotos_maint_lock_path(app_home),
        GPHOTOS_MAINT_RESOURCE,
    );
    maint_lock
        .acquire()
        .map_err(|err| map_google_auth_lock_err(&err))?;
    if crate::cli::foreground::has_running_foreground_service(db_path) {
        return Err(
            "Stop active sync, maintenance, or foreground watch/scheduler jobs before updating Google Photos credentials."
                .to_owned(),
        );
    }
    Ok((run_lock, maint_lock))
}

fn inspect_local_google_photos_state(db_path: &Path) -> Result<bool, String> {
    if !db_path.is_file() {
        return Ok(false);
    }
    match ReadOnlyDb::open_for(db_path, "google-auth-check") {
        Ok(db) => db.has_google_photos_account_state().map_err(|err| {
            format!(
                "Cannot inspect local library state before updating Google Photos account: {err}"
            )
        }),
        Err(DbError::NotFound(_)) => Ok(false),
        Err(err) => Err(format!(
            "Cannot inspect local library state before updating Google Photos account: {err}"
        )),
    }
}

fn has_enabled_google_schedules(config_path: &Path) -> Result<bool, String> {
    if !config_path.is_file() {
        return Ok(false);
    }
    load_config_doc(config_path)
        .map(|doc| {
            doc.desktop.auto_sync_enabled
                || doc.desktop.auto_trash_enabled
                || doc.desktop.live_watch_enabled
        })
        .map_err(|err| {
            format!(
                "Cannot inspect scheduled jobs in config.toml before replacing the Google Photos account: {err}"
            )
        })
}

pub(crate) fn evaluate_google_account_decision(
    existing_email: Option<&str>,
    verified_email: &str,
    db_path: &Path,
    config_path: &Path,
    has_active_work: bool,
) -> GoogleAccountDecision {
    if has_active_work {
        return GoogleAccountDecision::Blocked(
            "Stop active sync, maintenance, or foreground watch/scheduler jobs before updating Google Photos credentials."
                .to_owned(),
        );
    }
    if existing_email.is_some_and(|prev| prev.eq_ignore_ascii_case(verified_email)) {
        return GoogleAccountDecision::RefreshSameAccount;
    }
    match inspect_local_google_photos_state(db_path) {
        Err(err) => return GoogleAccountDecision::Blocked(err),
        Ok(true) => {
            let msg = match existing_email {
                Some(prev) => format!(
                    "Cannot switch Google Photos account from {prev} to {verified_email} while this library has saved Google Photos bindings, queued photos, or upload history. Use a separate library for a different account, or reconnect {prev}."
                ),
                None => format!(
                    "Cannot prove that {verified_email} matches the account previously used with this library (existing Google Photos bindings, queued photos, or upload history are present). Use a separate library for a new account, or restore the original GP_AUTH_DATA manually."
                ),
            };
            return GoogleAccountDecision::Blocked(msg);
        }
        Ok(false) => {}
    }

    match existing_email {
        Some(prev) => match has_enabled_google_schedules(config_path) {
            Err(err) => GoogleAccountDecision::Blocked(err),
            Ok(true) => GoogleAccountDecision::Blocked(format!(
                "Disable scheduled sync, cleanup, and Live Feed Watch in Sync & schedules before replacing the connected Google Photos account ({prev})."
            )),
            Ok(false) => GoogleAccountDecision::ReplaceCleanLibrary {
                previous_email: prev.to_owned(),
            },
        },
        None => GoogleAccountDecision::ConnectFresh,
    }
}

/// Maximum number of search results returned by desktop find-uid.
const MAX_FIND_UID_LIMIT: usize = 50;

#[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
type PreviewFaceFilter = (Arc<dyn FaceAnalyzer>, ScreeningConfig);

#[cfg(all(test, feature = "gpui-ui-test"))]
type FixtureFirstPage =
    dyn Fn(&str) -> Result<w2g_weibo::ImageWallPage, w2g_weibo::WeiboError> + Send + Sync;

struct RuntimeInner {
    app_home: PathBuf,
    config_path: PathBuf,
    db_path: PathBuf,
    credentials: Arc<dyn CredentialStore>,
    picker: PickerState,
    config: Arc<ConfigService>,
    auth: Arc<AuthProbe>,
    jobs: Arc<JobRunner>,
    startup_edit: Mutex<()>,
    scheduler: Arc<ScheduleLoop>,
    watcher: Arc<LiveWatchLoop>,
    state_rev: Arc<AtomicU64>,
    lookup_stop: StopEvent,
    notify_ui: Arc<dyn Fn() + Send + Sync>,
    on_show_window: Arc<dyn Fn() + Send + Sync>,
    quit_flag: Arc<AtomicBool>,
}

/// Unified Desktop Studio backend driving sync, maintenance jobs, config CRUD, and scheduling.
#[derive(Clone)]
pub struct DesktopRuntime {
    inner: Arc<RuntimeInner>,
    #[cfg(all(test, feature = "gpui-ui-test"))]
    pub(super) fixture_cdn: Option<Arc<dyn super::dashboard_cache::CdnFetcher>>,
    #[cfg(all(test, feature = "gpui-ui-test"))]
    pub(super) fixture_gphotos: Option<Arc<dyn w2g_gphotos::rpc::client::RpcBackend>>,
    #[cfg(all(test, feature = "gpui-ui-test"))]
    pub(super) fixture_first_page: Option<Arc<FixtureFirstPage>>,
}

impl std::fmt::Debug for DesktopRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopRuntime")
            .field("app_home", &self.inner.app_home)
            .field("config_path", &self.inner.config_path)
            .field("db_path", &self.inner.db_path)
            .finish_non_exhaustive()
    }
}

impl DesktopRuntime {
    /// Construct a new runtime rooted at `app_home` using the default OS keyring backend.
    #[must_use]
    pub fn new(
        app_home: PathBuf,
        config_path: PathBuf,
        db_path: PathBuf,
        on_state_change: Arc<dyn Fn() + Send + Sync>,
        on_show_window: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self::with_credential_store(
            app_home,
            config_path,
            db_path,
            default_credential_store(),
            on_state_change,
            on_show_window,
        )
    }

    /// Construct a new runtime with an explicit [`CredentialStore`] (primarily for isolated tests).
    #[must_use]
    pub fn with_credential_store(
        app_home: PathBuf,
        config_path: PathBuf,
        db_path: PathBuf,
        credentials: Arc<dyn CredentialStore>,
        on_state_change: Arc<dyn Fn() + Send + Sync>,
        on_show_window: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self::build(
            app_home,
            config_path,
            db_path,
            credentials,
            on_state_change,
            on_show_window,
            RuntimeMode::Live,
        )
    }

    #[cfg(feature = "studio-demo")]
    pub(super) fn demo(home: &Path, scenario: w2g_db::demo::Scenario) -> Self {
        Self::build(
            home.to_path_buf(),
            home.join("config.toml"),
            home.join("demo.sqlite3"),
            Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
            RuntimeMode::Demo(scenario),
        )
    }

    pub(super) fn is_demo(&self) -> bool {
        !matches!(self.inner.config.mode, RuntimeMode::Live)
    }

    fn build(
        app_home: PathBuf,
        config_path: PathBuf,
        db_path: PathBuf,
        credentials: Arc<dyn CredentialStore>,
        on_state_change: Arc<dyn Fn() + Send + Sync>,
        on_show_window: Arc<dyn Fn() + Send + Sync>,
        mode: RuntimeMode,
    ) -> Self {
        if matches!(mode, RuntimeMode::Live) {
            let log_dir = app_home.join("logs");
            let _ = setup_logging(&LoggerInitOptions {
                log_dir: Some(&log_dir),
                job: Some("desktop"),
                enable_stderr: false,
                singleton_threads: Some(SINGLETON_LOG_THREADS),
            });
        }
        let state_rev = Arc::new(AtomicU64::new(1));
        let rev_for_notify = Arc::clone(&state_rev);
        let notify_ui: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            rev_for_notify.fetch_add(1, Ordering::Relaxed);
            (on_state_change)();
        });
        let rev_for_progress = Arc::clone(&state_rev);
        let notify_progress: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            rev_for_progress.fetch_add(1, Ordering::Relaxed);
        });

        let mut config = ConfigService::with_credential_store(
            app_home.clone(),
            config_path.clone(),
            db_path.clone(),
            Arc::clone(&credentials),
        );
        config.mode = mode;
        let config = Arc::new(config);
        let auth = Arc::new(AuthProbe::with_credential_store(
            app_home.clone(),
            Arc::clone(&credentials),
        ));
        let jobs = JobRunner::new(
            app_home.clone(),
            db_path.clone(),
            Arc::clone(&config),
            Arc::clone(&auth),
            Arc::clone(&notify_ui),
            notify_progress,
        );
        let picker = PickerState::new(db_path.clone());
        let scheduler = ScheduleLoop::new();
        let watcher = LiveWatchLoop::new(app_home.clone(), db_path.clone());

        Self {
            #[cfg(all(test, feature = "gpui-ui-test"))]
            fixture_cdn: None,
            #[cfg(all(test, feature = "gpui-ui-test"))]
            fixture_gphotos: None,
            #[cfg(all(test, feature = "gpui-ui-test"))]
            fixture_first_page: None,
            inner: Arc::new(RuntimeInner {
                app_home,
                config_path,
                db_path,
                credentials,
                picker,
                config,
                auth,
                jobs,
                startup_edit: Mutex::new(()),
                scheduler,
                watcher,
                state_rev,
                lookup_stop: StopEvent::new(),
                notify_ui,
                on_show_window,
                quit_flag: Arc::new(AtomicBool::new(false)),
            }),
        }
    }

    /// Return a cloned handle to the shared cover [`PickerState`] database path.
    #[must_use]
    pub fn picker(&self) -> PickerState {
        self.inner.picker.clone()
    }

    /// Return the resolved `state.sqlite3` path.
    #[must_use]
    pub fn db_path(&self) -> &Path {
        &self.inner.db_path
    }

    #[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
    pub(super) fn preferences_path(&self) -> PathBuf {
        self.inner.app_home.join("studio-preferences.json")
    }

    #[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
    pub(super) fn window_size_path(&self) -> PathBuf {
        self.inner.app_home.join("studio-window-size.json")
    }

    #[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
    pub(super) fn dashboard_cache_path(&self) -> PathBuf {
        self.inner.app_home.join("studio-dashboard-cache.json")
    }

    /// Use the shared detector without loading credentials or downloading a model while browsing.
    #[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
    pub(super) fn preview_face_filter(
        &self,
    ) -> Result<Option<PreviewFaceFilter>, w2g_sync::SyncError> {
        let mut model = self.inner.app_home.clone();
        model.extend(Path::new(YUNET_DEFAULT_REL_PATH));
        if !model.is_file() {
            return Ok(None);
        }
        let (doc, error) = self.inner.config.load_cached();
        if error.is_some() {
            return Ok(None);
        }
        let settings = Settings {
            yunet_model_path: model,
            screening: doc.screening,
            ..Settings::default()
        };
        let detector = self
            .inner
            .jobs
            .get_or_build_face_filter(&settings, |_, _| {
                Err(FaceFilterError::DownloadFailed(
                    "preview requires a local model".to_owned(),
                ))
            })?;
        Ok(detector.map(|detector| (detector, settings.screening)))
    }

    /// Snapshot current state for tray icon & menu updates.
    #[must_use]
    pub fn tray_snapshot(&self) -> TrayStatusSnapshot {
        let watch_status = self.effective_watch_status();
        self.inner.jobs.tray_snapshot(&watch_status)
    }

    fn effective_watch_status(&self) -> LiveWatchStatusDto {
        #[cfg(feature = "studio-demo")]
        if let RuntimeMode::Demo(scenario) = self.inner.config.mode {
            return super::demo::watch_status(scenario);
        }
        let mut status = self.inner.watcher.snapshot();
        if status.state == LiveWatchState::Syncing && !self.inner.jobs.is_sync_active() {
            status.state = LiveWatchState::Watching;
        }
        status
    }

    /// Ask the native shell to shut down on its next UI frame.
    pub fn request_quit(&self) {
        self.inner.quit_flag.store(true, Ordering::SeqCst);
        (self.inner.notify_ui)();
    }

    /// Consume a pending quit request from the native shell.
    #[must_use]
    pub fn quit_requested(&self) -> bool {
        self.inner.quit_flag.swap(false, Ordering::SeqCst)
    }

    /// Toggle the Windows Run-at-Login registry entry from the tray menu.
    pub fn toggle_run_at_login(&self) -> Result<bool, DesktopJobError> {
        self.inner
            .config
            .require_live()
            .map_err(|err| DesktopJobError::Settings(err.message))?;
        self.with_startup_edit(|| self.inner.jobs.toggle_run_at_login())
    }

    /// Toggle `[desktop].live_watch_enabled` from the tray menu and notify the live watcher.
    pub fn toggle_live_watch(&self) -> Result<bool, DesktopJobError> {
        let (mut doc, _) = self.inner.config.load_cached();
        doc.desktop.live_watch_enabled = !doc.desktop.live_watch_enabled;
        let next = doc.desktop.live_watch_enabled;
        self.inner
            .config
            .save_desktop_settings(&doc.desktop)
            .map_err(|e| DesktopJobError::Settings(e.message))?;
        self.inner
            .watcher
            .sync_config_snapshot(next, doc.desktop.live_watch_interval_minutes);
        (self.inner.notify_ui)();
        Ok(next)
    }

    /// Trigger an immediate Live Feed Watch check on the background watcher thread.
    pub fn trigger_watch_check_sync(&self) -> Result<ActionRespDto, BackendError> {
        self.inner.config.require_live()?;
        self.inner.watcher.trigger_check_now(&self.inner.config)
    }

    /// Return `true` when closing the window should hide to the tray rather than quitting.
    #[must_use]
    pub fn should_close_to_tray(&self) -> bool {
        self.inner.config.should_close_to_tray()
    }

    /// Start the built-in background clock scheduler and live feed watcher threads (idempotent).
    pub fn start_scheduler(&self) {
        if self.is_demo() {
            return;
        }
        if let Err(err) = self.start_clock_scheduler(true) {
            w2g_core::logging::log_warn(
                "desktop.scheduler",
                Some("scheduler_start_failed"),
                &[],
                &format!("Failed to spawn scheduler thread: {err}"),
            );
        }
        if let Err(err) = self.start_live_watcher(None) {
            w2g_core::logging::log_warn(
                "desktop.watcher",
                Some("watcher_start_failed"),
                &[],
                &format!("Failed to spawn LiveWatchLoop thread: {err}"),
            );
        }
    }

    /// Start the clock scheduler without launching the desktop UI or Live Feed Watch.
    pub(crate) fn start_clock_scheduler(&self, allow_maintenance: bool) -> std::io::Result<()> {
        self.inner.scheduler.start(
            Arc::clone(&self.inner.config),
            Arc::clone(&self.inner.jobs),
            allow_maintenance,
        )
    }

    /// Start just the Live Feed Watcher, optionally overriding the interval for this process.
    pub(crate) fn start_live_watcher(
        &self,
        foreground_interval: Option<u32>,
    ) -> std::io::Result<()> {
        self.inner.watcher.start(
            Arc::clone(&self.inner.config),
            Arc::clone(&self.inner.auth),
            Arc::clone(&self.inner.jobs),
            Arc::clone(&self.inner.notify_ui),
            foreground_interval,
        )
    }

    /// Subscribe before starting a foreground service so no early failures are missed.
    pub(crate) fn subscribe_job_failures(&self) -> std::sync::mpsc::Receiver<JobFailure> {
        self.inner.jobs.subscribe_job_failures()
    }

    /// Read watcher status without building a full dashboard snapshot.
    pub(crate) fn live_watch_status(&self) -> LiveWatchStatusDto {
        self.effective_watch_status()
    }

    /// Gracefully stop scheduler + any active worker, escalating to force-stop after 20s, and close logging.
    pub fn shutdown_blocking(&self) {
        self.inner.lookup_stop.set();
        self.inner.jobs.begin_shutdown();
        self.inner.scheduler.stop_and_join();
        self.inner.watcher.stop_and_join();
        self.inner.jobs.drain_worker_blocking();
        shutdown_logging();
    }

    /// Cheap refresh signal for GUI hosts; also advances on in-flight job progress.
    #[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
    pub(crate) fn state_revision(&self) -> u64 {
        self.inner.state_rev.load(Ordering::Relaxed)
    }

    /// Snapshot live [`AppStateDto`] synchronously without spawning a Tokio blocking task.
    #[must_use]
    pub fn app_state_sync(&self) -> AppStateDto {
        self.build_app_state()
    }

    /// Force the next [`Self::app_state_sync`] call to re-read OS keyring credentials.
    pub fn invalidate_auth_cache(&self) {
        self.inner.auth.invalidate();
    }

    /// Read the cached [`ConfigViewDto`] synchronously.
    #[must_use]
    pub fn get_config_sync(&self) -> ConfigViewDto {
        self.inner.config.build_config_view()
    }

    /// Create or update one configured album entry in `state.sqlite3` and notify UI subscribers.
    pub fn upsert_album_sync(&self, req: AlbumUpsertReq) -> Result<ConfigViewDto, BackendError> {
        self.save_album_sync(req, AlbumSave::Upsert)
    }

    /// Create a new local album profile without replacing another profile or binding.
    pub fn create_album_sync(&self, req: AlbumUpsertReq) -> Result<ConfigViewDto, BackendError> {
        self.save_album_sync(req, AlbumSave::Create)
    }

    fn save_album_sync(
        &self,
        req: AlbumUpsertReq,
        mode: AlbumSave,
    ) -> Result<ConfigViewDto, BackendError> {
        let view = self.inner.config.save_album(req, mode)?;
        self.inner.watcher.notify_config_changed();
        (self.inner.notify_ui)();
        Ok(view)
    }

    /// Remove one configured album entry from `state.sqlite3` and notify UI subscribers.
    pub fn delete_album_sync(&self, req: &AlbumDeleteReq) -> Result<ConfigViewDto, BackendError> {
        let view = self.inner.config.delete_album(&req.name)?;
        self.inner.watcher.notify_config_changed();
        (self.inner.notify_ui)();
        Ok(view)
    }

    /// Save schedule preferences and intentional cleanup or Windows Run-at-Login changes.
    pub fn update_schedule_sync(
        &self,
        req: &ScheduleUpdateReq,
    ) -> Result<ScheduleDto, BackendError> {
        self.with_startup_edit(|| {
            self.update_schedule_with_startup(req, is_run_at_login_enabled(), |enabled| {
                let exe = std::env::current_exe()?;
                set_run_at_login_with_home(enabled, &exe, &self.inner.app_home)
            })
        })
    }

    fn update_schedule_with_startup(
        &self,
        req: &ScheduleUpdateReq,
        current_startup: bool,
        set_startup: impl FnOnce(bool) -> std::io::Result<()>,
    ) -> Result<ScheduleDto, BackendError> {
        self.inner.config.require_live()?;
        let (desktop, _) = validate_schedule_req(req).map_err(BackendError::bad_request)?;
        let (desktop, run_at_login) = self.save_settings_with_startup(
            SettingsEdit::Schedule {
                desktop: &desktop,
                cleanup: req.cleanup_change.as_ref(),
                close_to_tray: req.close_to_tray,
            },
            req.run_at_login,
            current_startup,
            set_startup,
        )?;
        let now = local_now().datetime();
        self.inner.jobs.set_run_at_login_flag(run_at_login);
        let (sync_anchor, trash_anchor) = self.inner.scheduler.sync_and_anchors(&desktop, now);
        self.inner.watcher.sync_config_snapshot(
            desktop.live_watch_enabled,
            desktop.live_watch_interval_minutes,
        );
        let (doc, config_error) = self.inner.config.load_cached();
        (self.inner.notify_ui)();
        let schedule = build_schedule_dto(&desktop, run_at_login, sync_anchor, trash_anchor, now);
        Ok(with_cleanup_scope(
            schedule,
            config_error.is_none().then_some(&doc.search_trash),
            self.inner.db_path.is_file(),
        ))
    }

    /// Save only the selected device startup/window settings, never a schedule draft.
    pub fn update_general_sync(
        &self,
        req: GeneralUpdateReq,
    ) -> Result<GeneralSettings, BackendError> {
        self.with_startup_edit(|| {
            self.update_general_with_startup(req, is_run_at_login_enabled(), |enabled| {
                let exe = std::env::current_exe()?;
                set_run_at_login_with_home(enabled, &exe, &self.inner.app_home)
            })
        })
    }

    fn update_general_with_startup(
        &self,
        req: GeneralUpdateReq,
        current_startup: bool,
        set_startup: impl FnOnce(bool) -> std::io::Result<()>,
    ) -> Result<GeneralSettings, BackendError> {
        self.inner.config.require_live()?;
        let (desktop, run_at_login) = self.save_settings_with_startup(
            SettingsEdit::General {
                close_to_tray: req.close_to_tray,
            },
            req.run_at_login,
            current_startup,
            set_startup,
        )?;
        self.inner.jobs.set_run_at_login_flag(run_at_login);
        (self.inner.notify_ui)();
        Ok(GeneralSettings {
            run_at_login,
            close_to_tray: desktop.close_to_tray,
        })
    }

    // Tray and Settings both run off the UI thread. Hold this lock from the
    // startup read through the config write and publication of the tray flag.
    fn with_startup_edit<T>(&self, edit: impl FnOnce() -> T) -> T {
        let _guard = w2g_core::lock_mutex(&self.inner.startup_edit);
        edit()
    }

    fn save_settings_with_startup(
        &self,
        edit: SettingsEdit<'_>,
        requested_startup: Option<bool>,
        current_startup: bool,
        set_startup: impl FnOnce(bool) -> std::io::Result<()>,
    ) -> Result<(DesktopSettings, bool), BackendError> {
        let label = match &edit {
            SettingsEdit::General { .. } => "general settings were",
            SettingsEdit::Schedule { .. } => "schedule was",
        };
        let run_at_login = requested_startup.unwrap_or(current_startup);
        let mut startup_changed = false;
        let saved = self.inner.config.save_settings(edit, || {
            if run_at_login != current_startup {
                set_startup(run_at_login).map_err(|error| {
                    w2g_core::config_profiles::ConfigError::Validation(format!(
                        "Failed to update startup registration: {error}"
                    ))
                })?;
                startup_changed = true;
            }
            Ok(())
        });
        match saved {
            Ok(desktop) => Ok((desktop, run_at_login)),
            Err(error) if startup_changed => {
                self.inner.jobs.set_run_at_login_flag(run_at_login);
                (self.inner.notify_ui)();
                Err(BackendError::internal(format!(
                    "Run at login changed, but the {label} not saved: {}",
                    error.message
                )))
            }
            Err(error) => Err(error),
        }
    }

    /// Validate, normalize, and persist or clear OS keyring credentials synchronously.
    pub fn update_credentials_sync(
        &self,
        req: &CredentialsUpdateReq,
    ) -> Result<CredentialsUpdateResp, BackendError> {
        self.inner.config.require_live()?;
        let gp_plan = match req.gp_auth_data.as_deref() {
            Some(raw) => Some(normalize_gp_auth_data(raw).map_err(BackendError::bad_request)?),
            None => None,
        };
        let weibo_plan = match req.weibo_cookie.as_deref() {
            Some(raw) => Some(
                normalize_weibo_cookie(raw)
                    .map_err(|e| BackendError::bad_request(e.to_string()))?,
            ),
            None => None,
        };

        let store = self.inner.credentials.as_ref();
        let mut parts: Vec<String> = Vec::new();
        if let Some(gp_opt) = gp_plan {
            if let Some(norm) = gp_opt {
                save_credential_to(store, CredentialKey::GpAuthData, &norm.serialized)
                    .map_err(|e| BackendError::internal(e.to_string()))?;
                let target = norm.email.as_deref().map_or_else(
                    || "Google Photos".to_owned(),
                    |e| format!("Google Photos ({e})"),
                );
                if norm.dropped_count > 0 {
                    parts.push(format!(
                        "Saved {target} (stripped {} extra field(s))",
                        norm.dropped_count
                    ));
                } else {
                    parts.push(format!("Saved {target}"));
                }
            } else {
                delete_credential_from(store, CredentialKey::GpAuthData)
                    .map_err(|e| BackendError::internal(e.to_string()))?;
                parts.push("Cleared Google Photos credentials from the keyring".to_owned());
            }
        }

        let mut cleared_weibo = false;
        if let Some(weibo_opt) = weibo_plan {
            if let Some(norm) = weibo_opt {
                save_credential_to(store, CredentialKey::WeiboCookie, &norm.serialized)
                    .map_err(|e| BackendError::internal(e.to_string()))?;
                let kept = norm.kept_names.join(", ");
                if norm.dropped_count > 0 {
                    parts.push(format!(
                        "Saved Weibo cookie ({kept}; stripped {} non-essential cookie(s))",
                        norm.dropped_count
                    ));
                } else {
                    parts.push(format!("Saved Weibo cookie ({kept})"));
                }
            } else {
                delete_credential_from(store, CredentialKey::WeiboCookie)
                    .map_err(|e| BackendError::internal(e.to_string()))?;
                cleared_weibo = true;
            }
        }

        self.inner.auth.invalidate();
        self.inner.watcher.notify_credentials_changed();
        (self.inner.notify_ui)();
        let auth = self.inner.auth.check_cached();
        if cleared_weibo {
            parts.push("Cleared Weibo cookie from the keyring".to_owned());
        }
        let summary = if parts.is_empty() {
            "No credential changes".to_owned()
        } else {
            parts.join(" · ")
        };
        Ok(CredentialsUpdateResp {
            auth,
            summary,
            updated_gp_auth: req.gp_auth_data.is_some(),
            updated_weibo_cookie: req.weibo_cookie.is_some(),
        })
    }

    /// Snapshot the current Weibo keyring entry under the shared write lock before starting QR sign-in.
    pub fn snapshot_weibo_credential_baseline(&self) -> Result<CredentialBaseline, BackendError> {
        self.inner.config.require_live()?;
        snapshot_credential_baseline(self.inner.credentials.as_ref(), CredentialKey::WeiboCookie)
            .map_err(|e| BackendError::internal(e.to_string()))
    }

    /// Persist a verified Weibo QR sign-in session to the OS keyring only if the entry still
    /// matches `baseline` under the shared write lock and `stop_event` has not been set.
    pub fn save_weibo_qr_session_sync(
        &self,
        result: &QrLoginResult,
        baseline: &CredentialBaseline,
        stop_event: Option<&StopEvent>,
    ) -> Result<CredentialsUpdateResp, BackendError> {
        self.inner.config.require_live()?;
        if stop_event.is_some_and(StopEvent::is_set) {
            return Err(BackendError::unavailable("Weibo QR sign-in canceled."));
        }
        let store = self.inner.credentials.as_ref();
        let cookies = personal_cookies(&w2g_core::credentials::ResolvedCredential {
            source: w2g_core::credentials::CredentialSource::Keyring,
            value: Some(result.serialized().to_owned()),
        })
        .map_err(|e| BackendError::bad_request(e.to_string()))?;
        match save_credential_if_unchanged(
            store,
            CredentialKey::WeiboCookie,
            baseline,
            result.serialized(),
            stop_event,
        )
        .map_err(|e| BackendError::internal(e.to_string()))?
        {
            ConditionalSaveOutcome::Saved => {}
            ConditionalSaveOutcome::Stale => {
                self.inner.auth.invalidate();
                (self.inner.notify_ui)();
                return Err(BackendError::conflict(
                    "Weibo credentials changed while QR sign-in was in progress. The pending QR sign-in was discarded.",
                ));
            }
            ConditionalSaveOutcome::Canceled => {
                return Err(BackendError::unavailable("Weibo QR sign-in canceled."));
            }
        }
        if let Some(login) = personal_login_id(&cookies) {
            login.set_rejected(false);
        }
        self.inner.auth.invalidate();
        self.inner.watcher.notify_credentials_changed();
        (self.inner.notify_ui)();
        let auth = self.inner.auth.check_cached();
        let kept = result.kept_names().join(", ");
        Ok(CredentialsUpdateResp {
            auth,
            summary: format!("Signed in to Weibo via QR ({kept})"),
            updated_gp_auth: false,
            updated_weibo_cookie: true,
        })
    }

    /// Snapshot the current Google Photos keyring entry and saved account email before starting
    /// an Option 1 Embedded Setup connection.
    pub fn snapshot_google_photos_baseline(
        &self,
    ) -> Result<(CredentialBaseline, Option<String>), BackendError> {
        self.inner.config.require_live()?;
        let store = self.inner.credentials.as_ref();
        let baseline = snapshot_credential_baseline(store, CredentialKey::GpAuthData)
            .map_err(|e| BackendError::internal(e.to_string()))?;
        let existing_email = baseline.map_value(extract_gp_auth_email).flatten();
        Ok((baseline, existing_email))
    }

    /// Evaluate whether `verified_email` may be saved given active jobs, external locks, enabled
    /// schedules, and local Google Photos library state.
    #[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux"), test))]
    pub(crate) fn evaluate_google_photos_connection(
        &self,
        existing_email: Option<&str>,
        verified_email: &str,
    ) -> GoogleAccountDecision {
        let has_active_work = !self
            .inner
            .jobs
            .snapshot_for_app_state()
            .active_jobs
            .is_empty()
            || probe_google_auth_locks_busy(&self.inner.db_path, &self.inner.app_home);
        evaluate_google_account_decision(
            existing_email,
            verified_email,
            &self.inner.db_path,
            &self.inner.config_path,
            has_active_work,
        )
    }

    /// Persist a verified Google Photos Embedded Setup credential to the OS keyring only if
    /// active jobs/locks are idle, account-state guards allow the save, `baseline` still matches
    /// under the shared write lock, and `stop_event` has not fired.
    pub fn save_google_photos_connection_sync(
        &self,
        verified: &VerifiedGooglePhotosAuth,
        baseline: &CredentialBaseline,
        stop_event: Option<&StopEvent>,
    ) -> Result<CredentialsUpdateResp, BackendError> {
        self.inner.config.require_live()?;
        if stop_event.is_some_and(StopEvent::is_set) {
            return Err(BackendError::unavailable(
                "Google Photos connection canceled.",
            ));
        }
        if !self
            .inner
            .jobs
            .snapshot_for_app_state()
            .active_jobs
            .is_empty()
        {
            return Err(BackendError::conflict(
                "Stop active sync or maintenance jobs before updating Google Photos credentials.",
            ));
        }
        let _write_locks =
            acquire_google_auth_write_locks(&self.inner.db_path, &self.inner.app_home)
                .map_err(BackendError::conflict)?;
        let existing_email = baseline.map_value(extract_gp_auth_email).flatten();
        if let GoogleAccountDecision::Blocked(reason) = evaluate_google_account_decision(
            existing_email.as_deref(),
            verified.email(),
            &self.inner.db_path,
            &self.inner.config_path,
            false,
        ) {
            return Err(BackendError::conflict(reason));
        }
        let store = self.inner.credentials.as_ref();
        match save_credential_if_unchanged(
            store,
            CredentialKey::GpAuthData,
            baseline,
            verified.serialized(),
            stop_event,
        )
        .map_err(|e| BackendError::internal(e.to_string()))?
        {
            ConditionalSaveOutcome::Saved => {}
            ConditionalSaveOutcome::Stale => {
                self.inner.auth.invalidate();
                (self.inner.notify_ui)();
                return Err(BackendError::conflict(
                    "Google Photos credentials changed while connection was in progress. The pending connection was discarded.",
                ));
            }
            ConditionalSaveOutcome::Canceled => {
                return Err(BackendError::unavailable(
                    "Google Photos connection canceled.",
                ));
            }
        }
        CredentialKey::GpAuthData
            .login_id(verified.serialized())
            .set_rejected(false);
        self.inner.auth.invalidate();
        (self.inner.notify_ui)();
        let auth = self.inner.auth.check_cached();
        Ok(CredentialsUpdateResp {
            auth,
            summary: format!("Connected Google Photos ({})", verified.email()),
            updated_gp_auth: true,
            updated_weibo_cookie: false,
        })
    }

    /// Start a background sync job synchronously.
    pub fn start_sync_sync(&self, req: &SyncStartReq) -> Result<ActionRespDto, BackendError> {
        self.inner.jobs.start_sync(req)
    }

    #[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
    pub(super) fn start_album_sync(
        &self,
        req: &SyncStartReq,
        sources: &[String],
    ) -> Result<ActionRespDto, BackendError> {
        self.inner.jobs.start_sync_checked(req, Some(sources))
    }

    /// Request graceful or force stop on an active sync or maintenance job synchronously.
    pub fn stop_sync_sync(&self, req: &SyncStopReq) -> Result<ActionRespDto, BackendError> {
        self.inner.jobs.stop_sync(req)
    }

    /// Preview or apply covers to one exact local album or persisted shard slot.
    pub fn start_exact_cover_job(
        &self,
        scope: w2g_sync::maint::set_covers::ExactCoverScope,
        dry_run: bool,
        force: bool,
    ) -> Result<ActionRespDto, BackendError> {
        self.inner.config.require_live()?;
        self.inner.jobs.start_exact_cover_job(scope, dry_run, force)
    }

    /// Start a background maintenance (or scoped sync) job synchronously.
    pub fn start_job_sync(&self, req: JobStartReq) -> Result<ActionRespDto, BackendError> {
        self.inner.config.require_live()?;
        self.inner.jobs.start_job(req)
    }

    /// Execute a manual Google Photos action (`Trash`, `Archive`, `Unarchive`, `Restore`) on selected `(uid, pid)` rows.
    pub fn apply_photo_action_sync(
        &self,
        action: PhotoActionKind,
        targets: Vec<(String, String)>,
        stop_event: Option<&StopEvent>,
    ) -> Result<PhotoActionSummary, BackendError> {
        let _locks = self.acquire_photo_action_locks()?;
        let gp_auth_data =
            crate::app_ops::load_gp_auth_data_with_store(self.inner.credentials.as_ref()).map_err(
                |e| BackendError::internal(format!("Failed to load GP_AUTH_DATA credential: {e}")),
            )?;
        let spec = PhotoTargetSpec {
            targets,
            ..Default::default()
        };
        #[cfg(all(test, feature = "gpui-ui-test"))]
        let fixture = self.fixture_gphotos_client(&gp_auth_data);
        #[cfg(not(all(test, feature = "gpui-ui-test")))]
        let fixture: Option<GPhotosClient> = None;
        let summary = apply_photo_action_pass_with_sleep(
            &gp_auth_data,
            &self.inner.db_path,
            fixture.as_ref(),
            action,
            &spec,
            None,
            false,
            stop_event,
            fixture.is_none(),
        )
        .map_err(|err| match err {
            MaintError::InvalidInput(msg) => BackendError::bad_request(msg),
            other => BackendError::unavailable(other.to_string()),
        })?;
        (self.inner.notify_ui)();
        Ok(summary)
    }

    #[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
    pub(super) fn apply_photo_cleanup_sync(
        &self,
        preview: PhotoCleanupPreview,
        stop_event: Option<&StopEvent>,
    ) -> Result<PhotoActionSummary, BackendError> {
        let _locks = self.acquire_photo_action_locks()?;
        let gp_auth_data =
            crate::app_ops::load_gp_auth_data_with_store(self.inner.credentials.as_ref()).map_err(
                |e| BackendError::internal(format!("Failed to load GP_AUTH_DATA credential: {e}")),
            )?;
        #[cfg(all(test, feature = "gpui-ui-test"))]
        let fixture = self.fixture_gphotos_client(&gp_auth_data);
        #[cfg(not(all(test, feature = "gpui-ui-test")))]
        let fixture: Option<GPhotosClient> = None;
        let summary = apply_photo_cleanup_preview(
            &self.inner.db_path,
            &gp_auth_data,
            fixture.as_ref(),
            preview,
            stop_event,
            fixture.is_none(),
        )
        .map_err(|err| match err {
            MaintError::InvalidInput(msg) => BackendError::bad_request(msg),
            MaintError::Validation(msg) => BackendError::conflict(msg),
            other => BackendError::unavailable(other.to_string()),
        })?;
        (self.inner.notify_ui)();
        Ok(summary)
    }

    #[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
    pub(super) fn retry_failed_sync(&self, failure: &w2g_db::FailureExample) -> Result<(), String> {
        // The disposable library has no sync workers or competing maintenance jobs.
        let _locks = if self.is_demo() {
            None
        } else {
            Some(self.acquire_photo_action_locks().map_err(|e| e.message)?)
        };
        w2g_db::SyncDatabase::open(self.db_path())
            .and_then(|db| db.photos.retry_failed_photo(failure))
            .map_err(|e| e.to_string())?;
        (self.inner.notify_ui)();
        Ok(())
    }

    #[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
    pub(super) fn bind_primary_sync(&self, name: &str, num: u32, id: &str) -> Result<(), String> {
        if id.is_empty()
            || id.len() > 512
            || !id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return Err("Paste the album ID only, without the Google Photos URL.".into());
        }
        let _locks = self.acquire_photo_action_locks().map_err(|e| e.message)?;
        let auth = crate::app_ops::load_gp_auth_data_with_store(self.inner.credentials.as_ref())
            .map_err(|e| e.to_string())?;
        #[cfg(not(all(test, feature = "gpui-ui-test")))]
        let client = GPhotosClient::new(&auth, "", "", None);
        #[cfg(all(test, feature = "gpui-ui-test"))]
        let client = self.fixture_gphotos.as_ref().map_or_else(
            || GPhotosClient::new(&auth, "", "", None),
            |backend| Ok(GPhotosClient::with_backend(&auth, Arc::clone(backend))),
        );
        let client = client.map_err(|e| e.to_string())?;
        client
            .verify_album_destination(id)
            .map_err(|e| e.to_string())?;
        w2g_db::SyncDatabase::open(self.db_path())
            .and_then(|db| db.albums.bind_empty_primary(num, name, id))
            .map_err(|e| e.to_string())?;
        (self.inner.notify_ui)();
        Ok(())
    }

    #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
    pub(super) fn install_fixture_sync(&mut self, fixture: super::jobs_sync::FixtureSyncPorts) {
        self.fixture_gphotos = Some(Arc::clone(&fixture.gphotos));
        *w2g_core::lock_mutex(&self.inner.jobs.fixture_sync) = Some(fixture);
    }

    #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
    pub(super) fn drain_fixture_workers(&self, disconnect: impl FnOnce()) {
        // Publish the run stop before waking a held provider request, and
        // disconnect before joining so the request cannot block shutdown.
        self.inner.jobs.begin_shutdown();
        disconnect();
        self.inner.jobs.drain_worker_blocking();
    }

    #[cfg(all(test, feature = "gpui-ui-test"))]
    fn fixture_gphotos_client(&self, auth: &str) -> Option<GPhotosClient> {
        self.fixture_gphotos.as_ref().map(|backend| {
            GPhotosClient::with_backend(auth, Arc::clone(backend)).with_retry_sleeps(false)
        })
    }

    fn acquire_photo_action_locks(&self) -> Result<(ProcessLock, ProcessLock), BackendError> {
        self.inner.config.require_live()?;
        // Serialize with sync (DB run lock) and other Google Photos
        // maintenance jobs (maint lock), acquired in db->maint order.
        let mut db_lock = ProcessLock::new(self.inner.config.lock_path_default());
        db_lock
            .acquire()
            .map_err(|e| BackendError::conflict(e.to_string()))?;
        let mut maint_lock = ProcessLock::for_resource(
            resolve_gphotos_maint_lock_path(&self.inner.app_home),
            GPHOTOS_MAINT_RESOURCE,
        );
        maint_lock
            .acquire()
            .map_err(|e| BackendError::conflict(e.to_string()))?;
        Ok((db_lock, maint_lock))
    }

    /// Execute a forward or reverse Sino-Vietnamese dictionary lookup synchronously.
    pub fn lookup_sino_sync(&self, req: &SinoLookupReq) -> Result<SinoLookupRespDto, BackendError> {
        self.inner.config.require_live()?;
        if req.reverse {
            let mode = req.hanmode.unwrap_or(HanMode::Trad);
            let res = sino_vietnamese_to_han(&req.text, mode)
                .map_err(|e| BackendError::unavailable(e.to_string()))?;
            Ok(SinoLookupRespDto::Reverse(res))
        } else {
            let res = han_to_sino_vietnamese(&req.text)
                .map_err(|e| BackendError::unavailable(e.to_string()))?;
            Ok(SinoLookupRespDto::Forward(res))
        }
    }

    /// Search Weibo accounts or inspect UIDs synchronously via [`WeiboClient`].
    pub fn lookup_find_uid_sync(&self, req: &FindUidReq) -> Result<FindUidRespDto, BackendError> {
        self.inner.config.require_live()?;
        let album_map = self.inner.config.uid_to_album_map();
        let client = WeiboClient::builder()
            .app_home(&self.inner.app_home)
            .credential_store(Arc::clone(&self.inner.credentials))
            .stop_event(self.inner.lookup_stop.clone())
            .build()
            .map_err(|e| BackendError::unavailable(e.to_string()))?;

        let find_req = FindUidRequest {
            queries: req.query.clone().into_iter().collect(),
            uids: req.uid.clone().into_iter().collect(),
            limit: req.limit.clamp(1, MAX_FIND_UID_LIMIT),
            org_only: req.org_only,
            post_keywords: Vec::new(),
            post_limit: w2g_weibo::find_uid::DEFAULT_POST_SEARCH_LIMIT,
        };
        let stop = &self.inner.lookup_stop;
        let outcome = lookup_find_uid(&client, &find_req, &mut |d| {
            let _ = sleep_with_stop(d.as_secs_f64(), Some(stop));
        });
        let (found_users, found_errors) = outcome.flat_unique_users(&album_map);

        let users = found_users
            .into_iter()
            .map(|rec| FindUidUserDto {
                uid: rec.uid,
                screen_name: rec.screen_name,
                followers_count: rec.followers_count,
                following: rec.following,
                verification: rec.verification.as_str().to_owned(),
                verified_reason: rec.verified_reason,
                description: rec.description,
                album: rec.album,
            })
            .collect();
        let errors = found_errors
            .into_iter()
            .map(|err| FindUidErrorDto {
                target: err.target,
                error: err.error,
            })
            .collect();

        Ok(FindUidRespDto { users, errors })
    }

    fn build_app_state(&self) -> AppStateDto {
        let rev = self.inner.state_rev.load(Ordering::Relaxed);
        let (doc, config_error) = self.inner.config.load_cached();
        let lock_path = self.inner.config.lock_path_default();
        let auth = match self.inner.config.mode {
            RuntimeMode::Live => self.inner.auth.check_cached(),
            #[cfg(feature = "studio-demo")]
            RuntimeMode::Demo(scenario) => super::demo::auth_status(scenario),
        };
        let now = local_now().datetime();
        let (sync_anchor, trash_anchor) = self.inner.scheduler.sync_and_anchors(&doc.desktop, now);
        let job_snap = self.inner.jobs.snapshot_for_app_state();
        let db_exists = self.inner.db_path.is_file();

        let schedule = build_schedule_dto(
            &doc.desktop,
            job_snap.run_at_login,
            sync_anchor,
            trash_anchor,
            now,
        );
        let schedule = with_cleanup_scope(
            schedule,
            config_error.is_none().then_some(&doc.search_trash),
            db_exists,
        );

        let external_lock_holder = if job_snap.holds_process_lock {
            None
        } else {
            let lock = ProcessLock::new(&lock_path);
            if lock.probe() {
                let holder = lock.read_holder();
                if holder.is_empty() {
                    Some("external process".to_owned())
                } else {
                    Some(holder)
                }
            } else {
                None
            }
        };

        let db_version = if db_exists {
            db_version_token(&self.inner.db_path)
        } else {
            "missing".to_owned()
        };

        let live_watch = self.effective_watch_status();
        AppStateDto {
            active_job: job_snap.active_job,
            maintenance_job: job_snap.maintenance_job,
            active_jobs: job_snap.active_jobs,
            last_outcome: job_snap.last_outcome,
            external_lock_holder,
            db_exists,
            db_path: self.inner.db_path.display().to_string(),
            config_path: self.inner.config_path.display().to_string(),
            config_error,
            auth,
            schedule,
            live_watch,
            album_count: self.inner.config.album_count_for_version(&db_version),
            rev,
            db_version,
        }
    }
}

pub(crate) fn with_cleanup_scope(
    mut schedule: ScheduleDto,
    config: Option<&SearchTrashConfig>,
    db_exists: bool,
) -> ScheduleDto {
    schedule.cleanup_scope = config.map(|config| {
        let summary = config.search_scope_summary();
        CleanupScopeDto {
            configured_mode: config.scheduled_cleanup,
            allowed_mode: if db_exists {
                config.effective_scheduled_cleanup()
            } else {
                None
            },
            configured_search_sources: summary.configured_sources,
            active_search_sources: summary.active_sources,
            skipped_search_sources: summary.skipped_sources,
            unrestricted_search_sources: summary.unrestricted_search_sources,
            restricted_albums: summary.restricted_albums,
            archive_allowed: config.scheduled_archive_allow_all_albums,
        }
    });
    if schedule
        .cleanup_scope
        .is_none_or(|scope| scope.allowed_mode.is_none())
    {
        schedule.next_trash_at = None;
    }
    schedule
}

pub(crate) fn build_schedule_dto(
    desktop: &DesktopSettings,
    run_at_login: bool,
    sync_anchor: Option<DateTime>,
    trash_anchor: Option<DateTime>,
    now: DateTime,
) -> ScheduleDto {
    let next_sync_at = if desktop.auto_sync_enabled {
        next_combined_run(
            &desktop.auto_sync_times,
            desktop.auto_sync_interval_hours,
            sync_anchor,
            now,
        )
        .map(|dt| dt.strftime("%Y-%m-%d %H:%M").to_string())
    } else {
        None
    };
    let next_trash_at = if desktop.auto_trash_enabled {
        next_combined_run(
            &desktop.auto_trash_times,
            desktop.auto_trash_interval_hours,
            trash_anchor,
            now,
        )
        .map(|dt| dt.strftime("%Y-%m-%d %H:%M").to_string())
    } else {
        None
    };
    ScheduleDto {
        auto_sync_enabled: desktop.auto_sync_enabled,
        auto_sync_times: desktop.auto_sync_times.clone(),
        auto_sync_interval_hours: desktop.auto_sync_interval_hours,
        auto_trash_enabled: desktop.auto_trash_enabled,
        auto_trash_times: desktop.auto_trash_times.clone(),
        auto_trash_interval_hours: desktop.auto_trash_interval_hours,
        live_watch_enabled: desktop.live_watch_enabled,
        live_watch_interval_minutes: desktop.live_watch_interval_minutes,
        run_at_login,
        close_to_tray: desktop.close_to_tray,
        next_sync_at,
        next_trash_at,
        cleanup_scope: None,
    }
}

impl AppBackend for DesktopRuntime {
    fn app_state(&self) -> Result<AppStateDto, BackendError> {
        Ok(self.app_state_sync())
    }

    fn start_sync(&self, req: SyncStartReq) -> Result<ActionRespDto, BackendError> {
        self.start_sync_sync(&req)
    }

    fn stop_sync(&self, req: SyncStopReq) -> Result<ActionRespDto, BackendError> {
        self.stop_sync_sync(&req)
    }

    fn show_window(&self) -> Result<ActionRespDto, BackendError> {
        (self.inner.on_show_window)();
        Ok(ActionRespDto {
            ok: true,
            message: "Window shown".to_owned(),
        })
    }

    fn quit(&self) -> Result<ActionRespDto, BackendError> {
        self.request_quit();
        Ok(ActionRespDto {
            ok: true,
            message: "Quit requested".to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::types::{
        BackendErrorKind, CleanupScheduleChange, CleanupScheduleSnapshot, ScheduledCleanup,
    };
    use crate::platform::desktop_config::CleanupModeSettings;
    use w2g_core::config::load_config_doc;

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
        crate::platform::desktop_config::edit_schedule_settings(&config, false, |desktop, _| {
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
        crate::platform::desktop_config::edit_schedule_settings(&config, false, |old, _| {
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
        crate::platform::desktop_config::edit_schedule_settings(&config, false, |old, _| {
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
        crate::platform::desktop_config::edit_schedule_settings(&config, false, |old, mode| {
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
            crate::desktop::types::ConnectionStatus::Configured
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

        #[cfg(feature = "studio-demo")]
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

        let (baseline, existing_email) = runtime.snapshot_google_photos_baseline().unwrap();
        assert_eq!(existing_email, None);
        let resp = runtime
            .save_google_photos_connection_sync(&verified, &baseline, None)
            .unwrap();
        assert!(!login.is_rejected());
        assert!(resp.updated_gp_auth);
        assert!(!resp.updated_weibo_cookie);
        assert_eq!(
            resp.auth.gp_auth_status,
            crate::desktop::types::ConnectionStatus::Configured
        );

        // Concurrent Clear discards stale verified connection.
        let (before_clear, existing_before_clear) =
            runtime.snapshot_google_photos_baseline().unwrap();
        assert_eq!(existing_before_clear.as_deref(), Some("first@example.com"));
        delete_credential_from(store.as_ref(), CredentialKey::GpAuthData).unwrap();
        let stale_after_clear = runtime
            .save_google_photos_connection_sync(&verified, &before_clear, None)
            .unwrap_err();
        assert_eq!(stale_after_clear.kind, BackendErrorKind::Conflict);
        assert_eq!(store.get(CredentialKey::GpAuthData).unwrap(), None);

        // Concurrent Replace discards stale verified connection without overwriting newer manual save.
        let (before_replace, _) = runtime.snapshot_google_photos_baseline().unwrap();
        let manual = make_cred("manual@example.com", "aas_et/manual_token");
        save_credential_to(store.as_ref(), CredentialKey::GpAuthData, &manual).unwrap();
        let stale_after_replace = runtime
            .save_google_photos_connection_sync(&verified, &before_replace, None)
            .unwrap_err();
        assert_eq!(stale_after_replace.kind, BackendErrorKind::Conflict);
        assert_eq!(
            store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
            Some(manual.as_str())
        );

        // Cancellation leaves stored credentials untouched.
        let (before_cancel, _) = runtime.snapshot_google_photos_baseline().unwrap();
        let stop = StopEvent::new();
        stop.set();
        let canceled = runtime
            .save_google_photos_connection_sync(&verified, &before_cancel, Some(&stop))
            .unwrap_err();
        assert_eq!(canceled.kind, BackendErrorKind::Unavailable);
        assert_eq!(
            store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
            Some(manual.as_str())
        );

        // Fresh baseline commits deliberate account switch.
        let second_raw = make_cred("second@example.com", "aas_et/second_token");
        let second = VerifiedGooglePhotosAuth::from_verified_credential(&second_raw).unwrap();
        let (switch_baseline, existing_for_switch) =
            runtime.snapshot_google_photos_baseline().unwrap();
        assert_eq!(existing_for_switch.as_deref(), Some("manual@example.com"));
        let switched = runtime
            .save_google_photos_connection_sync(&second, &switch_baseline, None)
            .unwrap();
        assert!(switched.updated_gp_auth);
        assert_eq!(
            store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
            Some(second.serialized())
        );

        #[cfg(feature = "studio-demo")]
        {
            let demo_runtime = DesktopRuntime::demo(temp.path(), w2g_db::demo::Scenario::Empty);
            assert!(demo_runtime.snapshot_google_photos_baseline().is_err());
            assert!(
                demo_runtime
                    .save_google_photos_connection_sync(&second, &switch_baseline, None)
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

    #[test]
    fn google_photos_connection_enforces_active_lock_schedule_and_account_state_guards() {
        use w2g_core::credentials::{
            CredentialKey, CredentialStore, MemoryCredentialStore, delete_credential_from,
            save_credential_to,
        };

        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("state.sqlite3");
        let config_path = temp.path().join("config.toml");
        let store = Arc::new(MemoryCredentialStore::default());
        let cloned_store = Arc::clone(&store);
        let dyn_store: Arc<dyn CredentialStore> = cloned_store;
        let runtime = DesktopRuntime::with_credential_store(
            temp.path().to_path_buf(),
            config_path.clone(),
            db_path.clone(),
            dyn_store,
            Arc::new(|| {}),
            Arc::new(|| {}),
        );

        let first = sample_google_auth("first@example.com", "aas_et/first_1");
        let first_refresh = sample_google_auth("first@example.com", "aas_et/first_2");
        let second = sample_google_auth("second@example.com", "aas_et/second_1");
        save_credential_to(
            store.as_ref(),
            CredentialKey::GpAuthData,
            first.serialized(),
        )
        .unwrap();

        // 1. Clean library + enabled auto_sync blocks replacing with a different account.
        std::fs::write(
            &config_path,
            "[desktop]\nauto_sync_enabled = true\nauto_sync_interval_hours = 6\n",
        )
        .unwrap();
        let (baseline_sched, email_sched) = runtime.snapshot_google_photos_baseline().unwrap();
        assert!(matches!(
            runtime.evaluate_google_photos_connection(email_sched.as_deref(), second.email()),
            GoogleAccountDecision::Blocked(msg) if msg.contains("Disable scheduled")
        ));
        let sched_err = runtime
            .save_google_photos_connection_sync(&second, &baseline_sched, None)
            .unwrap_err();
        assert_eq!(sched_err.kind, BackendErrorKind::Conflict);
        assert_eq!(
            store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
            Some(first.serialized())
        );

        // 2. Populated library blocks both different-account switch and Clear-then-Connect,
        //    while still allowing proven same-account refresh when idle.
        std::fs::write(&config_path, "[desktop]\nauto_sync_enabled = false\n").unwrap();
        let db = w2g_db::SyncDatabase::open(&db_path).unwrap();
        db.albums.set_album_id("Saved", "ga-album-1").unwrap();
        db.close();

        let (baseline_pop, email_pop) = runtime.snapshot_google_photos_baseline().unwrap();
        assert!(matches!(
            runtime.evaluate_google_photos_connection(email_pop.as_deref(), second.email()),
            GoogleAccountDecision::Blocked(msg) if msg.contains("saved Google Photos bindings")
        ));
        assert_eq!(
            runtime
                .save_google_photos_connection_sync(&second, &baseline_pop, None)
                .unwrap_err()
                .kind,
            BackendErrorKind::Conflict
        );

        // Proven same-account refresh is blocked while a run lock is active, then succeeds once released.
        let held_lock = acquire_run_lock_for_db(&db_path, temp.path()).unwrap();
        assert!(matches!(
            runtime.evaluate_google_photos_connection(email_pop.as_deref(), first_refresh.email()),
            GoogleAccountDecision::Blocked(msg) if msg.contains("Stop active sync")
        ));
        assert_eq!(
            runtime
                .save_google_photos_connection_sync(&first_refresh, &baseline_pop, None)
                .unwrap_err()
                .kind,
            BackendErrorKind::Conflict
        );
        drop(held_lock);

        assert_eq!(
            runtime.evaluate_google_photos_connection(email_pop.as_deref(), first_refresh.email()),
            GoogleAccountDecision::RefreshSameAccount
        );
        runtime
            .save_google_photos_connection_sync(&first_refresh, &baseline_pop, None)
            .unwrap();
        assert_eq!(
            store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
            Some(first_refresh.serialized())
        );

        // Clear-then-Connect on populated library cannot prove account ownership -> blocked.
        delete_credential_from(store.as_ref(), CredentialKey::GpAuthData).unwrap();
        let (baseline_cleared, email_cleared) = runtime.snapshot_google_photos_baseline().unwrap();
        assert_eq!(email_cleared, None);
        assert!(matches!(
            runtime.evaluate_google_photos_connection(None, second.email()),
            GoogleAccountDecision::Blocked(msg) if msg.contains("Cannot prove")
        ));
        assert_eq!(
            runtime
                .save_google_photos_connection_sync(&second, &baseline_cleared, None)
                .unwrap_err()
                .kind,
            BackendErrorKind::Conflict
        );
        assert_eq!(store.get(CredentialKey::GpAuthData).unwrap(), None);
    }

    #[test]
    fn google_photos_blocking_store_distinguishes_pre_commit_cancel_from_committed_write() {
        use std::sync::mpsc;
        use w2g_core::credentials::{
            CredentialError, CredentialKey, CredentialSource, CredentialStore,
            MemoryCredentialStore,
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

        let (baseline, _) = runtime.snapshot_google_photos_baseline().unwrap();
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

    #[test]
    fn google_photos_connection_blocks_live_watch_schedule_and_foreground_service() {
        use w2g_core::credentials::{
            CredentialKey, CredentialStore, MemoryCredentialStore, save_credential_to,
        };

        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("state.sqlite3");
        let config_path = temp.path().join("config.toml");
        let store = Arc::new(MemoryCredentialStore::default());
        let cloned_store = Arc::clone(&store);
        let dyn_store: Arc<dyn CredentialStore> = cloned_store;
        let runtime = DesktopRuntime::with_credential_store(
            temp.path().to_path_buf(),
            config_path.clone(),
            db_path.clone(),
            dyn_store,
            Arc::new(|| {}),
            Arc::new(|| {}),
        );

        let first = sample_google_auth("first@example.com", "aas_et/first_1");
        let second = sample_google_auth("second@example.com", "aas_et/second_1");
        save_credential_to(
            store.as_ref(),
            CredentialKey::GpAuthData,
            first.serialized(),
        )
        .unwrap();

        // 1. live_watch_enabled alone blocks switching accounts on a clean library.
        std::fs::write(
            &config_path,
            "[desktop]\nauto_sync_enabled = false\nauto_trash_enabled = false\nlive_watch_enabled = true\n",
        )
        .unwrap();
        let (baseline, existing) = runtime.snapshot_google_photos_baseline().unwrap();
        assert!(matches!(
            runtime.evaluate_google_photos_connection(existing.as_deref(), second.email()),
            GoogleAccountDecision::Blocked(msg) if msg.contains("Live Feed Watch")
        ));
        assert_eq!(
            runtime
                .save_google_photos_connection_sync(&second, &baseline, None)
                .unwrap_err()
                .kind,
            BackendErrorKind::Conflict
        );

        // 2. A running foreground `mode=watch` daemon blocks updates even when config schedules are off.
        std::fs::write(
            &config_path,
            "[desktop]\nauto_sync_enabled = false\nauto_trash_enabled = false\nlive_watch_enabled = false\n",
        )
        .unwrap();
        let mut fg_lock = ProcessLock::new(crate::desktop::ipc::app_lock_path_for_db(&db_path));
        fg_lock.acquire_with_metadata("mode=watch").unwrap();
        assert!(matches!(
            runtime.evaluate_google_photos_connection(existing.as_deref(), first.email()),
            GoogleAccountDecision::Blocked(msg) if msg.contains("foreground watch/scheduler")
        ));
        assert_eq!(
            runtime
                .save_google_photos_connection_sync(&first, &baseline, None)
                .unwrap_err()
                .kind,
            BackendErrorKind::Conflict
        );
        drop(fg_lock);

        // Once the foreground service stops and schedules are off, clean replacement succeeds.
        assert_eq!(
            runtime.evaluate_google_photos_connection(existing.as_deref(), second.email()),
            GoogleAccountDecision::ReplaceCleanLibrary {
                previous_email: "first@example.com".to_owned(),
            }
        );
    }
}
