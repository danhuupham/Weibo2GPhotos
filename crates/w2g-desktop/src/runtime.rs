//! Thin [`DesktopRuntime`] facade implementing [`AppBackend`] over focused headless collaborators.

mod album_preview;
mod bootstrap;
mod credentials;
mod destination;
mod google_auth;
mod library;
mod schedule;
mod status;
mod update_restart;

use crate::auth_probe::AuthProbe;
use crate::config_service::ConfigService;
use crate::ipc_server::AppBackend;
pub use crate::jobs::{DesktopJobError, TrayStatusSnapshot, TrayVisualState};
use crate::jobs::{JobFailure, JobRunner};
use crate::scheduler::ScheduleLoop;
use crate::types::{
    ActionRespDto, AppStateDto, BackendError, JobStartReq, SyncStartReq, SyncStopReq,
};
use crate::watcher::LiveWatchLoop;
pub use album_preview::AlbumPreview;
pub use destination::DestinationProbeResult;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use w2g_core::credentials::CredentialStore;
use w2g_core::logging::shutdown_logging;
use w2g_core::shutdown::StopEvent;
#[cfg(all(feature = "test-support", debug_assertions))]
use w2g_gphotos::rpc::client::GPhotosClient;
use w2g_sync::maint::cover_picker::PickerState;

pub use google_auth::{
    GoogleAccountDecision, GoogleCredentialSnapshot, acquire_google_auth_write_locks,
    evaluate_google_account_decision, probe_google_auth_locks_busy,
};
pub use schedule::{build_schedule_dto, with_cleanup_scope};

/// Stable Studio-owned messages for manual cleanup validation.
pub const CLEANUP_SCOPE_CHANGED: &str = "Saved cleanup scope changed. Review it again.";
pub const CLEANUP_SCOPE_UNAUTHORIZED: &str = "Scheduled cleanup has no authorized scope.";
pub use update_restart::{
    UpdateRestartReservation, UpdateWorkspaceLocks, acquire_update_workspace_locks,
};

#[cfg(all(feature = "test-support", debug_assertions))]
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
    observed_sync_start_blocked: AtomicBool,
    lookup_stop: StopEvent,
    notify_ui: Arc<dyn Fn() + Send + Sync>,
    on_show_window: Arc<dyn Fn() + Send + Sync>,
    quit_flag: Arc<AtomicBool>,
    agent_notes_pending: AtomicBool,
    agent_sessions: crate::opencode::AgentSessions,
}

/// Unified Desktop Studio backend driving sync, maintenance jobs, config CRUD, and scheduling.
#[derive(Clone)]
pub struct DesktopRuntime {
    inner: Arc<RuntimeInner>,
    #[cfg(all(feature = "test-support", debug_assertions))]
    pub fixture_cdn: Option<Arc<dyn crate::dashboard_cache::CdnFetcher>>,
    #[cfg(all(feature = "test-support", debug_assertions))]
    pub fixture_gphotos: Option<Arc<dyn w2g_gphotos::rpc::client::RpcBackend>>,
    #[cfg(all(feature = "test-support", debug_assertions))]
    pub fixture_first_page: Option<Arc<FixtureFirstPage>>,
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
    /// Save one library settings page without applying another page's draft.
    pub fn update_library_settings_sync(
        &self,
        group: crate::config_service::ConfigGroup,
        expected: &w2g_core::config_profiles::ConfigDocument,
        draft: &w2g_core::config_profiles::ConfigDocument,
    ) -> Result<(), BackendError> {
        let _work = self.inner.jobs.begin_inline_work()?;
        self.inner
            .config
            .save_library_settings(group, expected, draft)?;
        (self.inner.notify_ui)();
        Ok(())
    }

    /// Return a cloned handle to the shared cover [`PickerState`] database path.
    #[must_use]
    pub fn picker(&self) -> PickerState {
        self.inner.picker.clone()
    }

    /// Open the agent's isolated workspace only after a user opens the panel.
    /// All three locations reflect this running instance, including CLI overrides.
    pub fn open_agent_workspace(
        &self,
    ) -> Result<w2g_platform::workflow::StudioWorkspace, w2g_platform::workflow::WorkflowError>
    {
        use w2g_platform::workflow::{StudioWorkspace, WorkflowError};
        if self.is_demo() {
            return Err(WorkflowError::InvalidLocation);
        }
        let exe = std::env::current_exe().map_err(|_| WorkflowError::InvalidLocation)?;
        StudioWorkspace::open(
            &self.inner.app_home,
            &exe,
            &self.inner.config_path,
            &self.inner.db_path,
        )
    }

    /// Register every companion launch with this runtime before it can
    /// create a child. Shutdown closes admission even if Studio exits while
    /// the background launch task is still preparing the session.
    pub fn spawn_agent_session(
        &self,
        workspace: &w2g_platform::workflow::StudioWorkspace,
    ) -> Result<
        (
            crate::opencode::AgentSession,
            async_channel::Receiver<crate::opencode::AgentEvent>,
        ),
        crate::opencode::AgentError,
    > {
        if self.is_demo() {
            return Err(crate::opencode::AgentError::Unavailable);
        }
        self.inner.agent_sessions.spawn(workspace.directory())
    }

    /// Return the resolved `state.sqlite3` path.
    #[must_use]
    pub fn db_path(&self) -> &Path {
        &self.inner.db_path
    }

    #[must_use]
    pub fn preferences_path(&self) -> PathBuf {
        self.inner.app_home.join("studio-preferences.json")
    }

    #[must_use]
    pub fn dashboard_cache_path(&self) -> PathBuf {
        self.inner.app_home.join("studio-dashboard-cache.json")
    }

    /// A hidden Agent sheet may still own a draft or queued atomic write.
    pub fn set_agent_notes_pending(&self, pending: bool) {
        if self
            .inner
            .agent_notes_pending
            .swap(pending, Ordering::AcqRel)
            != pending
        {
            (self.inner.notify_ui)();
        }
    }

    #[must_use]
    pub fn agent_notes_pending(&self) -> bool {
        self.inner.agent_notes_pending.load(Ordering::Acquire)
    }

    /// A pending tray/IPC quit needs one wake even when a save failed and
    /// the pending-draft flag therefore did not change.
    pub fn notify_agent_save_finished(&self) {
        (self.inner.notify_ui)();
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

    /// Subscribe before starting a foreground service so no early failures are missed.
    #[must_use]
    pub fn subscribe_job_failures(&self) -> std::sync::mpsc::Receiver<JobFailure> {
        self.inner.jobs.subscribe_job_failures()
    }

    /// Drain tracked OpenCode sessions, stop scheduler and active workers,
    /// and close logging during orderly shutdown.
    pub fn shutdown_blocking(&self) {
        self.inner.lookup_stop.set();
        self.inner.jobs.begin_shutdown();
        self.inner.agent_sessions.shutdown_blocking();
        self.inner.scheduler.stop_and_join();
        self.inner.watcher.stop_and_join();
        self.inner.jobs.drain_worker_blocking();
        shutdown_logging();
    }

    /// Force the next [`Self::app_state_sync`] call to re-read OS keyring credentials.
    pub fn invalidate_auth_cache(&self) {
        self.inner.auth.invalidate();
    }

    /// Start a background sync job synchronously.
    pub fn start_sync_sync(&self, req: &SyncStartReq) -> Result<ActionRespDto, BackendError> {
        self.inner.jobs.start_sync(req)
    }

    pub fn start_album_sync(
        &self,
        req: &SyncStartReq,
        sources: &[String],
    ) -> Result<ActionRespDto, BackendError> {
        self.inner.jobs.start_sync_checked(req, Some(sources))
    }

    /// Start the saved scheduled cleanup scope immediately, without enabling its clock.
    /// Refuse a changed or blocked scope, including changes made after confirmation.
    pub fn start_scheduled_cleanup_sync(
        &self,
        expected: w2g_core::config_profiles::SearchTrashConfig,
    ) -> Result<ActionRespDto, BackendError> {
        self.inner.config.require_live()?;
        // Read the current file rather than relying on the UI's cached snapshot.
        let doc = w2g_core::config::load_config_doc(&self.inner.config_path)
            .map_err(|e| BackendError::bad_request(e.to_string()))?;
        let validated = w2g_core::config_profiles::validate_config_doc(&doc)
            .map_err(|e| BackendError::bad_request(e.to_string()))?;
        if !JobRunner::same_cleanup_scope(&expected, &doc.search_trash) {
            return Err(BackendError::conflict(CLEANUP_SCOPE_CHANGED));
        }
        if !self.inner.config.has_trash_targets(&doc)
            || !validated.search_trash.has_scheduled_targets()
        {
            return Err(BackendError::bad_request(CLEANUP_SCOPE_UNAUTHORIZED));
        }
        self.inner
            .jobs
            .start_confirmed_cleanup(validated.search_trash)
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

    #[cfg(all(feature = "test-support", debug_assertions))]
    pub fn install_fixture_sync(&mut self, fixture: crate::jobs::sync::FixtureSyncPorts) {
        self.fixture_gphotos = Some(Arc::clone(&fixture.gphotos));
        *w2g_core::lock_mutex(&self.inner.jobs.fixture_sync) = Some(fixture);
    }

    #[cfg(all(feature = "test-support", debug_assertions))]
    pub fn drain_fixture_workers(&self, disconnect: impl FnOnce()) {
        // Publish the run stop before waking a held provider request, and
        // disconnect before joining so the request cannot block shutdown.
        self.inner.jobs.begin_shutdown();
        disconnect();
        self.inner.jobs.drain_worker_blocking();
    }

    #[cfg(all(feature = "test-support", debug_assertions))]
    fn fixture_gphotos_client(&self, auth: &str) -> Option<GPhotosClient> {
        self.fixture_gphotos.as_ref().map(|backend| {
            GPhotosClient::with_backend(auth, Arc::clone(backend)).with_retry_sleeps(false)
        })
    }
}

impl AppBackend for DesktopRuntime {
    fn app_state(&self) -> Result<AppStateDto, BackendError> {
        Ok(self.app_state_sync())
    }

    fn start_sync(&self, req: SyncStartReq) -> Result<ActionRespDto, BackendError> {
        self.inner
            .jobs
            .start_sync_from(&req, None, w2g_sync::run_plan::PlanOrigin::Cli)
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
mod tests;
