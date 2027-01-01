//! Background sync job orchestration, state slots, and tray snapshots for Desktop Studio.

pub(crate) mod maintenance;
mod maintenance_cleanup;
mod maintenance_covers;
mod maintenance_db;
mod maintenance_lane;
mod maintenance_split;
pub mod sync;

mod outcome;
mod slots;
mod workers;

use crate::auth_probe::AuthProbe;
use crate::config_service::ConfigService;
use crate::types::{ActiveJobDto, LastJobOutcomeDto, LiveWatchState, LiveWatchStatusDto};
use outcome::JobCompletion;
use slots::{JobSlotTarget, JobState, MaintLane, ReservedJobSlot, SpawnJobMeta};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;
use w2g_core::config::Settings;
use w2g_platform::startup::{is_run_at_login_enabled, set_run_at_login_with_home};
use w2g_sync::discovery::watch::WatchCommitOutcome;
use w2g_sync::ports::FaceAnalyzer;
use w2g_sync::sync_run::ActiveSyncBridge;

pub use outcome::{DesktopJobError, JobFailure};

/// Inclusive failure count before a watch attempt. Full syncs have no such limit.
pub(super) const WATCH_MAX_PENDING_ATTEMPTS: i32 = 3;

/// Outcome of a synchronous watch-commit attempt before reserving a Desktop sync job slot.
pub(crate) enum WatchSyncStart {
    Started(WatchCommitOutcome),
    NoNewPhotos(WatchCommitOutcome),
}

/// High-level visual state reported to the tray icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayVisualState {
    Idle,
    Watching,
    Running,
    Stopping,
    Error,
}

/// Snapshot consumed by the tray menu and icon updater.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayStatusSnapshot {
    pub visual: TrayVisualState,
    pub sync_active: bool,
    pub sync_start_blocked: bool,
    pub any_job_active: bool,
    pub gphotos_busy: bool,
    pub stop_requested: bool,
    pub run_at_login: bool,
    pub live_watch_enabled: bool,
}

pub(crate) struct JobAppStateSnapshot {
    pub(crate) active_job: Option<ActiveJobDto>,
    pub(crate) maintenance_job: Option<ActiveJobDto>,
    pub(crate) active_jobs: Vec<ActiveJobDto>,
    pub(crate) last_outcome: Option<LastJobOutcomeDto>,
    pub(crate) holds_process_lock: bool,
    pub(crate) sync_start_blocked: bool,
    pub(crate) run_at_login: bool,
}

/// One shared detector per model path and device preference; face thresholds travel per analysis as a policy.
pub(super) struct CachedFaceFilter {
    pub(super) model_path: PathBuf,
    pub(super) device: w2g_core::config_profiles::InferenceDevice,
    pub(super) filter: Arc<dyn FaceAnalyzer>,
}

impl CachedFaceFilter {
    pub(super) fn matches(&self, settings: &Settings) -> bool {
        self.model_path == settings.yunet_model_path
            && self.device == settings.runtime.inference_device
    }
}

/// Manages independent sync and resource-scoped maintenance job lanes for Desktop Studio.
pub(crate) struct JobRunner {
    pub(super) app_home: PathBuf,
    pub(super) db_path: PathBuf,
    pub(super) config: Arc<ConfigService>,
    pub(super) auth: Arc<AuthProbe>,
    pub(super) notify_ui: Arc<dyn Fn() + Send + Sync>,
    pub(super) notify_progress: Arc<dyn Fn() + Send + Sync>,
    state: Mutex<JobState>,
    spawn_cv: Condvar,
    failure_events: Mutex<Option<Sender<JobFailure>>>,
    pub(super) sync_workers: Mutex<Vec<JoinHandle<()>>>,
    pub(super) maint_workers: Mutex<Vec<JoinHandle<()>>>,
    pub(super) active_sync_bridge: Mutex<Option<ActiveSyncBridge>>,
    pub(super) cached_face_filter: Mutex<Option<CachedFaceFilter>>,
    pub(super) watch_fresh_posts: Mutex<HashSet<(String, String)>>,
    #[cfg(all(feature = "test-support", debug_assertions))]
    pub(crate) fixture_sync: Mutex<Option<sync::FixtureSyncPorts>>,
}

impl JobRunner {
    pub(crate) fn new(
        app_home: PathBuf,
        db_path: PathBuf,
        config: Arc<ConfigService>,
        auth: Arc<AuthProbe>,
        notify_ui: Arc<dyn Fn() + Send + Sync>,
        notify_progress: Arc<dyn Fn() + Send + Sync>,
    ) -> Arc<Self> {
        let run_at_login = matches!(config.mode, super::config_service::RuntimeMode::Live)
            && is_run_at_login_enabled();
        Arc::new(Self {
            app_home,
            db_path,
            config,
            auth,
            notify_ui,
            notify_progress,
            state: Mutex::new(JobState {
                sync_job: None,
                maint_jobs: BTreeMap::new(),
                last_outcome: None,
                next_job_id: 1,
                spawning_jobs: 0,
                shutting_down: false,
                update_reserved: false,
                inline_work: 0,
                run_at_login,
            }),
            spawn_cv: Condvar::new(),
            failure_events: Mutex::new(None),
            sync_workers: Mutex::new(Vec::new()),
            maint_workers: Mutex::new(Vec::new()),
            active_sync_bridge: Mutex::new(None),
            cached_face_filter: Mutex::new(None),
            watch_fresh_posts: Mutex::new(HashSet::new()),
            #[cfg(all(feature = "test-support", debug_assertions))]
            fixture_sync: Mutex::new(None),
        })
    }

    pub(crate) fn subscribe_job_failures(&self) -> Receiver<JobFailure> {
        let (sender, receiver) = mpsc::channel();
        *w2g_core::lock_mutex(&self.failure_events) = Some(sender);
        receiver
    }

    pub(crate) fn tray_snapshot(&self, watch_status: &LiveWatchStatusDto) -> TrayStatusSnapshot {
        let state = w2g_core::lock_mutex(&self.state);
        let sync_active = state.sync_job.is_some();
        let sync_start_blocked = state.blocks_sync_start();
        let any_job_active = sync_active || !state.maint_jobs.is_empty();
        let gphotos_busy = state.maint_jobs.contains_key(&MaintLane::GphotosSearch);
        let stop_requested = state
            .sync_job
            .as_ref()
            .or_else(|| state.maint_jobs.values().max_by_key(|j| j.id))
            .is_some_and(|j| j.stop_requested);
        let visual = if any_job_active {
            if stop_requested {
                TrayVisualState::Stopping
            } else {
                TrayVisualState::Running
            }
        } else if watch_status.state == LiveWatchState::AuthExpired
            || state
                .last_outcome
                .as_ref()
                .is_some_and(LastJobOutcomeDto::is_failure)
        {
            TrayVisualState::Error
        } else if watch_status.enabled
            && matches!(
                watch_status.state,
                LiveWatchState::Watching
                    | LiveWatchState::Polling
                    | LiveWatchState::Syncing
                    | LiveWatchState::Backoff
            )
        {
            TrayVisualState::Watching
        } else {
            TrayVisualState::Idle
        };
        let run_at_login = state.run_at_login;
        drop(state);
        TrayStatusSnapshot {
            visual,
            sync_active,
            sync_start_blocked: sync_start_blocked
                || w2g_platform::lock::ProcessLock::new(self.config.lock_path_default()).probe(),
            any_job_active,
            gphotos_busy,
            stop_requested,
            run_at_login,
            live_watch_enabled: watch_status.enabled,
        }
    }

    pub(crate) fn set_run_at_login_flag(&self, enabled: bool) {
        w2g_core::lock_mutex(&self.state).run_at_login = enabled;
    }

    pub(crate) fn toggle_run_at_login(&self) -> Result<bool, DesktopJobError> {
        let next = !w2g_core::lock_mutex(&self.state).run_at_login;
        let exe = std::env::current_exe().map_err(DesktopJobError::CurrentExe)?;
        set_run_at_login_with_home(next, &exe, &self.app_home)
            .map_err(DesktopJobError::StartupUpdate)?;
        self.set_run_at_login_flag(next);
        (self.notify_ui)();
        Ok(next)
    }
}

#[cfg(test)]
mod tests;
