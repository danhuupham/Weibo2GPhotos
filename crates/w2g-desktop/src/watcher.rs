//! Background Two-Phase Live Feed Watcher polling `最新微博` and injecting or triggering syncs.
//!
//! Key items: `LiveWatchLoop`, `timing::compute_next_watch_delay`, `poll::select_watch_watermarks`.

mod dispatch;
mod poll;
mod timing;

use crate::auth_probe::AuthProbe;
use crate::config_service::ConfigService;
use crate::jobs::JobRunner;
use crate::types::{ActionRespDto, BackendError, LiveWatchState, LiveWatchStatusDto};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::thread::JoinHandle;
use std::time::Instant;
use w2g_core::config_profiles::{
    DEFAULT_WATCH_INTERVAL_MINUTES, MAX_WATCH_INTERVAL_MINUTES, MIN_WATCH_INTERVAL_MINUTES,
};
use w2g_core::credentials::ResolvedCredential;
use w2g_core::lock_mutex;
use w2g_core::shutdown::StopEvent;
use w2g_db::FeedWatermark;
use w2g_sync::discovery::watch::WatchBatch;
use w2g_weibo::client::WeiboClient;

#[derive(Debug)]
struct WatcherControl {
    stop: bool,
    wake_seq: u64,
    check_now: bool,
    status: LiveWatchStatusDto,
}

impl Default for WatcherControl {
    fn default() -> Self {
        Self {
            stop: false,
            wake_seq: 0,
            check_now: false,
            status: LiveWatchStatusDto {
                interval_minutes: DEFAULT_WATCH_INTERVAL_MINUTES,
                ..Default::default()
            },
        }
    }
}

#[derive(Default)]
struct WatcherSession {
    cred_gen: Option<u64>,
    credential: ResolvedCredential,
    feed_group_id: String,
    client: Option<WeiboClient>,
    resolved_group_id: Option<String>,
    session_watermark: Option<FeedWatermark>,
    auth_expired: bool,
    consecutive_errors: u32,
    next_due: Option<Instant>,
    last_enabled: bool,
    last_interval_minutes: u32,
}

struct WatcherDeps<'a> {
    app_home: &'a Path,
    db_path: &'a Path,
    auth: &'a AuthProbe,
    jobs: &'a Arc<JobRunner>,
    notify_ui: &'a Arc<dyn Fn() + Send + Sync>,
}

/// Poll inputs shared by the watch outcome handlers for one cycle.
struct WatchPollCtx<'a> {
    deps: &'a WatcherDeps<'a>,
    configured_uids: &'a HashSet<String>,
    db_watermark: Option<FeedWatermark>,
    now_stamp: String,
    interval_minutes: u32,
    allow_rechecks: bool,
}

/// Terminal state for one watch dispatch result.
struct WatchDispatchOutcome {
    session_wm: Option<FeedWatermark>,
    state: LiveWatchState,
    committed_posts: u64,
    now_stamp: String,
    interval_minutes: u32,
}

/// Hydrated watch posts plus watermark and cycle metadata for dispatch.
struct WatchDispatchInput<'a> {
    deps: &'a WatcherDeps<'a>,
    batch: WatchBatch<'a>,
    session_wm: Option<FeedWatermark>,
    db_wm: Option<(i64, i64, i64)>,
    now_stamp: String,
    interval_minutes: u32,
}

/// Resident background thread running lightweight `最新微博` feed polling for Desktop Studio.
pub(crate) struct LiveWatchLoop {
    app_home: PathBuf,
    db_path: PathBuf,
    stop_event: StopEvent,
    control: Mutex<WatcherControl>,
    cv: Condvar,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl LiveWatchLoop {
    pub(crate) fn new(app_home: PathBuf, db_path: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            app_home,
            db_path,
            stop_event: StopEvent::new(),
            control: Mutex::new(WatcherControl::default()),
            cv: Condvar::new(),
            thread: Mutex::new(None),
        })
    }

    #[must_use]
    pub(crate) fn snapshot(&self) -> LiveWatchStatusDto {
        lock_mutex(&self.control).status.clone()
    }

    pub(crate) fn notify_config_changed(&self) {
        let mut ctrl = lock_mutex(&self.control);
        ctrl.wake_seq = ctrl.wake_seq.saturating_add(1);
        self.cv.notify_all();
    }

    pub(crate) fn notify_credentials_changed(&self) {
        self.notify_config_changed();
    }

    pub(crate) fn sync_config_snapshot(&self, enabled: bool, interval_minutes: u32) {
        let clamped =
            interval_minutes.clamp(MIN_WATCH_INTERVAL_MINUTES, MAX_WATCH_INTERVAL_MINUTES);
        let mut ctrl = lock_mutex(&self.control);
        ctrl.status.enabled = enabled;
        ctrl.status.interval_minutes = clamped;
        if !enabled {
            ctrl.status.state = LiveWatchState::Disabled;
            ctrl.status.next_check_at = None;
            ctrl.status.last_error = None;
        }
        ctrl.wake_seq = ctrl.wake_seq.saturating_add(1);
        self.cv.notify_all();
    }

    fn take_forced_check(&self) -> bool {
        let mut ctrl = lock_mutex(&self.control);
        if ctrl.check_now {
            ctrl.check_now = false;
            true
        } else {
            false
        }
    }

    pub(crate) fn trigger_check_now(
        &self,
        config: &ConfigService,
    ) -> Result<ActionRespDto, BackendError> {
        let (doc, config_error) = config.load_cached();
        if config_error.is_some() {
            return Err(BackendError::bad_request(
                "Fix config.toml before running a Live Feed Watch check.",
            ));
        }
        if !doc.desktop.live_watch_enabled {
            return Err(BackendError::conflict(
                "Enable Live Feed Watch before running a manual check.",
            ));
        }
        let mut ctrl = lock_mutex(&self.control);
        ctrl.check_now = true;
        ctrl.wake_seq = ctrl.wake_seq.saturating_add(1);
        self.cv.notify_all();
        Ok(ActionRespDto {
            ok: true,
            message: "Live Feed Watch check triggered".to_owned(),
        })
    }

    pub(crate) fn start(
        self: &Arc<Self>,
        config: Arc<ConfigService>,
        auth: Arc<AuthProbe>,
        jobs: Arc<JobRunner>,
        notify_ui: Arc<dyn Fn() + Send + Sync>,
        foreground_interval: Option<u32>,
    ) -> std::io::Result<()> {
        let mut guard = lock_mutex(&self.thread);
        if guard.is_some() {
            return Ok(());
        }
        self.stop_event.clear();
        let mut ctrl = lock_mutex(&self.control);
        ctrl.stop = false;
        ctrl.check_now = foreground_interval.is_some();
        drop(ctrl);
        let this = Arc::clone(self);
        *guard = Some(
            thread::Builder::new()
                .name("w2g-desktop-watcher".to_owned())
                .spawn(move || {
                    this.run_loop(&config, &auth, &jobs, &notify_ui, foreground_interval);
                })?,
        );
        Ok(())
    }

    pub(crate) fn stop_and_join(&self) {
        self.stop_event.set();
        let mut ctrl = lock_mutex(&self.control);
        ctrl.stop = true;
        ctrl.wake_seq = ctrl.wake_seq.saturating_add(1);
        self.cv.notify_all();
        drop(ctrl);
        let handle = lock_mutex(&self.thread).take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }

    fn update_status(
        &self,
        notify_ui: &Arc<dyn Fn() + Send + Sync>,
        f: impl FnOnce(&mut LiveWatchStatusDto),
    ) {
        let changed = {
            let mut ctrl = lock_mutex(&self.control);
            let before = ctrl.status.clone();
            f(&mut ctrl.status);
            ctrl.status != before
        };
        if changed {
            (notify_ui)();
        }
    }
}

#[cfg(test)]
mod tests;
