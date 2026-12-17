//! Background Two-Phase Live Feed Watcher polling `最新微博` and injecting or triggering syncs.
//!
//! Key items: `LiveWatchLoop`, `compute_next_watch_delay`, `select_watch_watermarks`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::desktop::types::{
    ActionRespDto, BackendError, ConnectionStatus, LiveWatchState, LiveWatchStatusDto, SyncStartReq,
};
use chrono::{Duration as ChronoDuration, Local};
use rand::RngExt;
use w2g_core::config_profiles::{
    AlbumEntry, DEFAULT_WATCH_INTERVAL_MINUTES, MAX_WATCH_INTERVAL_MINUTES,
    MIN_WATCH_INTERVAL_MINUTES,
};
use w2g_core::credentials::{
    CredentialKey, ResolvedCredential, credential_generation, resolve_credential_with,
};
use w2g_core::logging::{LogFieldValue, log_debug, log_info, log_warn};
use w2g_core::shutdown::StopEvent;
use w2g_core::{lock_mutex, wait_condvar_timeout};
use w2g_db::{FeedWatermark, ReadOnlyDb};
use w2g_sync::SyncError;
use w2g_sync::discovery::feed::FeedDiscoveryConfig;
use w2g_sync::discovery::watch::{
    WATCH_RECHECKS_PER_TICK, WatchBatch, WatchPollOutcome, WatchPollRequest, WatchRecheckUpdate,
    fetch_watch_posts_details, fetch_watch_rechecks, poll_watch_feed,
};
use w2g_weibo::client::WeiboClient;

use crate::desktop::auth_probe::AuthProbe;
use crate::desktop::config_service::ConfigService;
use crate::desktop::jobs::{JobRunner, WatchSyncStart};

const INITIAL_SETTLE_DELAY: Duration = Duration::from_secs(5);
const DISABLED_IDLE_SLICE: Duration = Duration::from_secs(15);
const DEFERRED_RETRY_DELAY: Duration = Duration::from_secs(60);
const MIN_DELAY_SECS: f64 = 5.0;
const MAX_BACKOFF_CAP_SECS: f64 = 3_600.0;

/// Compute the next watcher sleep duration with exponential error backoff and bounded jitter.
#[must_use]
pub(crate) fn compute_next_watch_delay(
    interval_minutes: u32,
    consecutive_errors: u32,
    jitter_factor: f64,
) -> Duration {
    let clamped_mins =
        interval_minutes.clamp(MIN_WATCH_INTERVAL_MINUTES, MAX_WATCH_INTERVAL_MINUTES);
    let base_secs = f64::from(clamped_mins) * 60.0;
    let jitter = jitter_factor.clamp(0.9, 1.1);
    let scaled = if consecutive_errors == 0 {
        base_secs
    } else {
        let exp = consecutive_errors.min(3);
        let mult = f64::from(1_u32 << exp);
        let cap_secs = base_secs.max(MAX_BACKOFF_CAP_SECS);
        (base_secs * mult).min(cap_secs)
    };
    Duration::from_secs_f64((scaled * jitter).max(MIN_DELAY_SECS))
}

fn random_watch_jitter() -> f64 {
    rand::rng().random_range(0.9..=1.1)
}

fn format_local_now() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

fn format_next_check_at(delay: Duration) -> String {
    let secs = i64::try_from(delay.as_secs()).unwrap_or(60);
    (Local::now() + ChronoDuration::seconds(secs))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

/// Poll-target UID set only; the commit-time album map is built under lock.
fn configured_uid_set(configured_albums: &[AlbumEntry]) -> HashSet<String> {
    configured_albums
        .iter()
        .flat_map(|entry| entry.uids.iter().cloned())
        .collect()
}

/// Derive `(session_watermark, db_watermark)` safely without advancing `state.sqlite3` ahead of full sync.
#[must_use]
pub(super) fn select_watch_watermarks(
    outcome: &WatchPollOutcome,
    db_watermark: Option<FeedWatermark>,
    had_transient_failure: bool,
) -> (Option<FeedWatermark>, Option<(i64, i64, i64)>) {
    if had_transient_failure {
        return (None, None);
    }
    let session_wm = outcome.newest_watermark.and_then(|(id, ts)| {
        outcome.group_id_num.map(|gid| FeedWatermark {
            group_id: gid,
            post_id: id,
            posted_ts: ts,
        })
    });
    let db_wm = session_wm
        .filter(|wm| {
            !outcome.seeded_only
                && outcome.reached_watermark
                && db_watermark.is_some_and(|prev| prev.group_id == wm.group_id)
        })
        .map(|wm| (wm.group_id, wm.post_id, wm.posted_ts));
    (session_wm, db_wm)
}

fn newer_watermark(
    a: Option<FeedWatermark>,
    b: Option<FeedWatermark>,
    group_id: Option<i64>,
) -> Option<FeedWatermark> {
    let Some(gid) = group_id else {
        return b.or(a);
    };
    match (
        a.filter(|wm| wm.group_id == gid),
        b.filter(|wm| wm.group_id == gid),
    ) {
        (Some(wa), Some(wb)) => Some(if wa.post_id >= wb.post_id { wa } else { wb }),
        (Some(wa), None) => Some(wa),
        (None, Some(wb)) => Some(wb),
        (None, None) => None,
    }
}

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

impl WatcherSession {
    fn sync_credentials_and_group(&mut self, cred_gen: u64, feed_group_id: &str) -> bool {
        let creds_changed = self.cred_gen != Some(cred_gen);
        let had_prev_creds = self.cred_gen.is_some();
        if creds_changed {
            self.cred_gen = Some(cred_gen);
            self.client = None;
            self.resolved_group_id = None;
            self.session_watermark = None;
            self.auth_expired = false;
            self.consecutive_errors = 0;
        }
        let trimmed_gid = feed_group_id.trim();
        if self.feed_group_id != trimmed_gid {
            trimmed_gid.clone_into(&mut self.feed_group_id);
            self.resolved_group_id = None;
            self.session_watermark = None;
        }
        creds_changed && had_prev_creds
    }

    fn reset_client(&mut self) {
        self.client = None;
        self.resolved_group_id = None;
    }

    fn remember_rotation(&mut self) {
        if let Some(saved) = self
            .client
            .as_ref()
            .and_then(WeiboClient::saved_weibo_credential)
        {
            self.credential = saved;
        }
    }

    fn ensure_client(
        &mut self,
        app_home: &Path,
        auth: &AuthProbe,
        stop_event: StopEvent,
    ) -> Result<(), SyncError> {
        let credentials = auth.credential_store();
        // A different client can rotate the keyring entry without restarting the watch timer.
        let current = resolve_credential_with(CredentialKey::WeiboCookie, credentials.as_ref())
            .map_err(|err| SyncError::Other(err.to_string()))?;
        self.remember_rotation();
        if current != self.credential {
            self.reset_client();
            self.auth_expired = false;
            self.credential = current;
            auth.invalidate();
        } else if self.auth_expired
            && auth.check_cached().weibo_status == ConnectionStatus::Configured
        {
            // Another Studio client successfully read the personal feed with this login.
            self.auth_expired = false;
        }
        if self.auth_expired || self.credential.value.is_none() {
            return Ok(());
        }
        if self.client.is_none() {
            let client = WeiboClient::builder()
                .app_home(app_home)
                .credential_store(credentials)
                .resolved_weibo_cookie(self.credential.clone())
                .stop_event(stop_event)
                .build()
                .map_err(SyncError::from_weibo)?;
            self.client = Some(client);
        }
        Ok(())
    }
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

    fn wait_slice(&self, delay: Duration, seen_wake_seq: u64) -> (bool, bool) {
        let mut ctrl = lock_mutex(&self.control);
        if ctrl.stop || self.stop_event.is_set() {
            return (true, false);
        }
        if ctrl.check_now {
            ctrl.check_now = false;
            return (false, true);
        }
        if ctrl.wake_seq != seen_wake_seq {
            return (false, false);
        }
        let (mut next_ctrl, _) = wait_condvar_timeout(&self.cv, ctrl, delay);
        let stopped = next_ctrl.stop || self.stop_event.is_set();
        let forced = if next_ctrl.check_now {
            next_ctrl.check_now = false;
            true
        } else {
            false
        };
        (stopped, forced)
    }

    fn report_watch_paused(
        &self,
        notify_ui: &Arc<dyn Fn() + Send + Sync>,
        enabled: bool,
        interval: u32,
    ) {
        self.update_status(notify_ui, |st| {
            st.enabled = enabled;
            st.interval_minutes = interval;
            st.next_check_at = None;
            if enabled {
                st.state = LiveWatchState::Backoff;
                st.last_error =
                    Some("Live Feed Watch is paused: fix the invalid config.toml.".to_owned());
            } else {
                st.state = LiveWatchState::Disabled;
                st.last_error = None;
            }
        });
    }

    fn run_loop(
        &self,
        config: &ConfigService,
        auth: &AuthProbe,
        jobs: &Arc<JobRunner>,
        notify_ui: &Arc<dyn Fn() + Send + Sync>,
        foreground_interval: Option<u32>,
    ) {
        let deps = WatcherDeps {
            app_home: &self.app_home,
            db_path: &self.db_path,
            auth,
            jobs,
            notify_ui,
        };
        let mut session = WatcherSession::default();
        let mut manual_wake = false;
        let mut short_retry = false;

        loop {
            if self.stop_event.is_set() {
                break;
            }
            let seen_wake_seq = lock_mutex(&self.control).wake_seq;
            let (doc, config_error) = config.load_cached();
            let enabled = foreground_interval.is_some()
                || doc.desktop.live_watch_enabled
                || (config_error.is_some() && self.snapshot().enabled);
            let interval = foreground_interval
                .unwrap_or(doc.desktop.live_watch_interval_minutes)
                .clamp(MIN_WATCH_INTERVAL_MINUTES, MAX_WATCH_INTERVAL_MINUTES);

            if !enabled || config_error.is_some() {
                session.last_enabled = false;
                session.next_due = None;
                session.auth_expired = false;
                session.consecutive_errors = 0;
                self.report_watch_paused(notify_ui, enabled, interval);
                let (stopped, _) = self.wait_slice(DISABLED_IDLE_SLICE, seen_wake_seq);
                if stopped {
                    break;
                }
                continue;
            }

            let creds_updated = session
                .sync_credentials_and_group(credential_generation(), &doc.discovery.feed_group_id);
            if !session.last_enabled {
                session.last_enabled = true;
                session.last_interval_minutes = interval;
                let settle = INITIAL_SETTLE_DELAY;
                session.next_due = Some(Instant::now() + settle);
                self.update_status(notify_ui, |st| {
                    st.enabled = true;
                    st.interval_minutes = interval;
                    st.state = LiveWatchState::Watching;
                    st.next_check_at = Some(format_next_check_at(settle));
                    st.last_error = None;
                });
            } else if creds_updated {
                session.last_interval_minutes = interval;
                session.next_due = Some(Instant::now());
            } else if session.last_interval_minutes != interval {
                session.last_interval_minutes = interval;
                let delay = compute_next_watch_delay(interval, 0, random_watch_jitter());
                session.next_due = Some(Instant::now() + delay);
                self.update_status(notify_ui, |st| {
                    st.interval_minutes = interval;
                    st.next_check_at = Some(format_next_check_at(delay));
                });
            }

            let wait_dur = session
                .next_due
                .map_or(DISABLED_IDLE_SLICE, |d| {
                    d.saturating_duration_since(Instant::now())
                })
                .min(DISABLED_IDLE_SLICE);
            let forced = self.take_forced_check();
            if !forced && !wait_dur.is_zero() {
                let (stopped, slice_forced) = self.wait_slice(wait_dur, seen_wake_seq);
                if stopped {
                    break;
                }
                if slice_forced {
                    manual_wake = true;
                    session.auth_expired = false;
                    session.reset_client();
                    session.next_due = Some(Instant::now());
                }
                continue; // Recheck config before starting a poll after a wake or wait.
            }
            if forced {
                session.auth_expired = false;
                session.reset_client();
                session.next_due = Some(Instant::now());
            }

            if session.next_due.is_none_or(|due| Instant::now() < due) {
                continue;
            }

            let feed_cfg = FeedDiscoveryConfig::from_discovery_config(&doc.discovery);
            let was_manual = std::mem::take(&mut manual_wake) || forced;
            let next_delay = self.execute_watch_cycle(
                &deps,
                &mut session,
                &feed_cfg,
                doc.discovery.wall_page_delay,
                interval,
                !was_manual && !short_retry,
            );
            short_retry = next_delay == DEFERRED_RETRY_DELAY;
            session.next_due = Some(Instant::now() + next_delay);
            self.update_status(notify_ui, |st| {
                st.enabled = true;
                st.interval_minutes = interval;
                st.next_check_at = if session.auth_expired {
                    None
                } else {
                    Some(format_next_check_at(next_delay))
                };
            });
        }
    }

    fn record_backoff(
        &self,
        deps: &WatcherDeps<'_>,
        session: &mut WatcherSession,
        interval_minutes: u32,
        stamp: Option<String>,
        msg: String,
    ) -> Duration {
        session.consecutive_errors = session.consecutive_errors.saturating_add(1);
        self.update_status(deps.notify_ui, |st| {
            st.state = LiveWatchState::Backoff;
            if let Some(ts) = stamp {
                st.last_check_at = Some(ts);
            }
            st.last_error = Some(msg);
        });
        compute_next_watch_delay(
            interval_minutes,
            session.consecutive_errors,
            random_watch_jitter(),
        )
    }

    /// Read the two watch inputs from `state.sqlite3`, recording backoff on either DB error.
    fn load_watch_db_state(
        &self,
        deps: &WatcherDeps<'_>,
        session: &mut WatcherSession,
        interval_minutes: u32,
        ro: &ReadOnlyDb,
    ) -> Result<(Vec<AlbumEntry>, Option<FeedWatermark>), Duration> {
        let albums = ro.list_configured_albums().map_err(|err| {
            self.record_backoff(
                deps,
                session,
                interval_minutes,
                None,
                format!("Could not list configured albums: {err}"),
            )
        })?;
        let watermark = ro.get_feed_watermark().map_err(|err| {
            self.record_backoff(
                deps,
                session,
                interval_minutes,
                None,
                format!("Could not read feed watermark: {err}"),
            )
        })?;
        Ok((albums, watermark))
    }

    fn prepare_watch_client(
        &self,
        deps: &WatcherDeps<'_>,
        session: &mut WatcherSession,
        interval_minutes: u32,
    ) -> Result<(), Duration> {
        match session.ensure_client(deps.app_home, deps.auth, self.stop_event.clone()) {
            Ok(()) if session.auth_expired => {
                self.update_status(deps.notify_ui, |st| {
                    st.state = LiveWatchState::AuthExpired;
                });
                Err(DISABLED_IDLE_SLICE)
            }
            Ok(())
                if !session
                    .client
                    .as_ref()
                    .is_some_and(WeiboClient::has_personal_cookie) =>
            {
                session.reset_client();
                self.update_status(deps.notify_ui, |st| {
                    st.state = LiveWatchState::NeedsCookie;
                    st.last_error = Some("Personal WEIBO_COOKIE required".to_owned());
                });
                Err(compute_next_watch_delay(
                    interval_minutes,
                    0,
                    random_watch_jitter(),
                ))
            }
            Ok(()) => Ok(()),
            Err(SyncError::LoginRequired(msg)) => Err(self.handle_auth_expired(deps, session, msg)),
            Err(err) => {
                Err(self.record_backoff(deps, session, interval_minutes, None, err.to_string()))
            }
        }
    }

    fn execute_watch_cycle(
        &self,
        deps: &WatcherDeps<'_>,
        session: &mut WatcherSession,
        feed_cfg: &FeedDiscoveryConfig,
        wall_page_delay: f64,
        interval_minutes: u32,
        allow_rechecks: bool,
    ) -> Duration {
        if let Err(delay) = self.prepare_watch_client(deps, session, interval_minutes) {
            return delay;
        }
        if !deps.db_path.is_file() {
            self.update_status(deps.notify_ui, |st| {
                st.state = LiveWatchState::WaitingForLibrary;
                st.last_error = None;
            });
            return compute_next_watch_delay(interval_minutes, 0, random_watch_jitter());
        }

        let (configured_albums, db_watermark) = {
            let ro = match ReadOnlyDb::open(deps.db_path) {
                Ok(db) => db,
                Err(err) => {
                    let msg = format!("Could not open state.sqlite3: {err}");
                    return self.record_backoff(deps, session, interval_minutes, None, msg);
                }
            };
            match self.load_watch_db_state(deps, session, interval_minutes, &ro) {
                Ok(state) => state,
                Err(delay) => return delay,
            }
        };
        let configured_uids = configured_uid_set(&configured_albums);
        if configured_uids.is_empty() {
            self.update_status(deps.notify_ui, |st| {
                st.state = LiveWatchState::WaitingForLibrary;
                st.last_error = None;
            });
            return compute_next_watch_delay(interval_minutes, 0, random_watch_jitter());
        }

        let gid_num = session
            .resolved_group_id
            .as_deref()
            .or(Some(feed_cfg.group_id.as_str()))
            .and_then(|s| s.trim().parse::<i64>().ok())
            .filter(|&n| n > 0);
        let effective_wm = newer_watermark(session.session_watermark, db_watermark, gid_num);

        self.update_status(deps.notify_ui, |st| {
            st.state = LiveWatchState::Polling;
            st.last_error = None;
        });
        let poll_res = {
            let Some(client) = session.client.as_ref() else {
                return compute_next_watch_delay(interval_minutes, 1, random_watch_jitter());
            };
            let req = WatchPollRequest {
                weibo: client,
                cfg: feed_cfg,
                configured_uids: &configured_uids,
                watermark: effective_wm,
                stop_event: Some(&self.stop_event),
                sleep_enabled: true,
                wall_page_delay,
            };
            let db_path = deps.db_path;
            // Open a short-lived read handle only for candidate checks so `state.sqlite3` is never
            // held open across multi-second HTTP polling and pacer sleeps.
            poll_watch_feed(&req, &mut session.resolved_group_id, |uid, post_id| {
                ReadOnlyDb::open(db_path)?.is_post_known(uid, post_id)
            })
        };

        let now_stamp = format_local_now();
        let outcome = match poll_res {
            Ok(Some(out)) => out,
            Ok(None) => {
                return self.record_backoff(
                    deps,
                    session,
                    interval_minutes,
                    Some(now_stamp),
                    "Feed group '最新微博' unavailable".to_owned(),
                );
            }
            Err(SyncError::LoginRequired(msg)) => {
                return self.handle_auth_expired(deps, session, msg);
            }
            Err(SyncError::Interrupted(_)) => return Duration::from_secs(1),
            Err(err) => {
                let msg = err.to_string();
                log_warn(
                    "desktop.watcher",
                    Some("watch_poll_failed"),
                    &[],
                    &format!("Live feed watch poll failed: {msg}"),
                );
                return self.record_backoff(deps, session, interval_minutes, Some(now_stamp), msg);
            }
        };

        self.handle_poll_outcome(
            session,
            &outcome,
            WatchPollCtx {
                deps,
                configured_uids: &configured_uids,
                db_watermark,
                now_stamp,
                interval_minutes,
                allow_rechecks,
            },
        )
    }

    fn handle_auth_expired(
        &self,
        deps: &WatcherDeps<'_>,
        session: &mut WatcherSession,
        msg: String,
    ) -> Duration {
        session.auth_expired = true;
        // A successful request earlier in the same poll may have rotated this very session.
        session.remember_rotation();
        session.reset_client();
        deps.auth.invalidate();
        log_warn(
            "desktop.watcher",
            Some("watch_auth_expired"),
            &[],
            &format!("Live feed watch paused: {msg}"),
        );
        self.update_status(deps.notify_ui, |st| {
            st.state = LiveWatchState::AuthExpired;
            st.last_check_at = Some(format_local_now());
            st.last_error = Some(msg);
        });
        DISABLED_IDLE_SLICE
    }

    fn handle_poll_outcome(
        &self,
        session: &mut WatcherSession,
        outcome: &WatchPollOutcome,
        ctx: WatchPollCtx<'_>,
    ) -> Duration {
        let WatchPollCtx {
            deps,
            db_watermark,
            interval_minutes,
            ..
        } = ctx;
        if !outcome.reached_watermark && !outcome.seeded_only {
            return self.handle_gap_fallback(
                deps,
                session,
                outcome.new_posts.len() as u64,
                ctx.now_stamp,
                interval_minutes,
            );
        }

        let fetch_res = {
            let Some(client) = session.client.as_ref() else {
                return DEFERRED_RETRY_DELAY;
            };
            fetch_watch_posts_details(client, &outcome.new_posts, Some(&self.stop_event), true)
        };
        let fetch = match fetch_res {
            Ok(f) => f,
            Err(SyncError::LoginRequired(msg)) => {
                return self.handle_auth_expired(deps, session, msg);
            }
            Err(SyncError::Interrupted(_)) => return Duration::from_secs(1),
            Err(err) => {
                return self.record_backoff(
                    deps,
                    session,
                    interval_minutes,
                    Some(ctx.now_stamp),
                    err.to_string(),
                );
            }
        };

        if fetch.posts.is_empty() && fetch.had_transient_failure {
            return self.record_backoff(
                deps,
                session,
                interval_minutes,
                Some(ctx.now_stamp),
                "Transient error fetching post details".to_owned(),
            );
        }
        let rechecked = match self.fetch_due_rechecks(session, &ctx) {
            Ok(updates) => updates,
            Err(SyncError::LoginRequired(msg)) => {
                return self.handle_auth_expired(deps, session, msg);
            }
            Err(SyncError::Interrupted(_)) => return Duration::from_secs(1),
            Err(err) => {
                log_warn(
                    "desktop.watcher",
                    Some("watch_late_recheck_deferred"),
                    &[],
                    &format!("Optional Watch recheck could not run: {err}"),
                );
                Vec::new()
            }
        };
        let batch = WatchBatch {
            discovered: &fetch.posts,
            rechecked: &rechecked,
            now: chrono::Utc::now().timestamp(),
        };
        if batch.is_empty() {
            return self.handle_empty_poll(session, outcome, ctx);
        }

        let (session_wm, db_wm) =
            select_watch_watermarks(outcome, db_watermark, fetch.had_transient_failure);
        // As on an ordinary empty-feed poll, a recheck alone cannot advance the DB watermark.
        let db_wm = if batch.discovered.is_empty() {
            None
        } else {
            db_wm
        };
        self.dispatch_hydrated_posts(
            session,
            WatchDispatchInput {
                deps,
                batch,
                session_wm,
                db_wm,
                now_stamp: ctx.now_stamp,
                interval_minutes,
            },
        )
    }

    fn fetch_due_rechecks(
        &self,
        session: &WatcherSession,
        ctx: &WatchPollCtx<'_>,
    ) -> Result<Vec<WatchRecheckUpdate>, SyncError> {
        if !ctx.allow_rechecks || ctx.deps.jobs.scheduler_slots().sync.is_busy() {
            return Ok(Vec::new());
        }
        let Some(client) = session.client.as_ref() else {
            return Ok(Vec::new());
        };
        // Drop the read handle before any Weibo request or pacing sleep.
        let tickets = {
            let db = ReadOnlyDb::open(ctx.deps.db_path)?;
            if db.count_blocked_watch_photos()? > 0 {
                log_warn(
                    "desktop.watcher",
                    Some("watch_late_photo_binding_changed"),
                    &[],
                    "Late photos are waiting because their original configured album binding changed.",
                );
            }
            db.due_watch_rechecks(
                ctx.configured_uids,
                chrono::Utc::now().timestamp(),
                WATCH_RECHECKS_PER_TICK,
            )?
        };
        fetch_watch_rechecks(client, tickets, Some(&self.stop_event), true, |ticket| {
            ctx.deps.jobs.claim_watch_recheck(ticket)
        })
    }

    fn handle_empty_poll(
        &self,
        session: &mut WatcherSession,
        outcome: &WatchPollOutcome,
        ctx: WatchPollCtx<'_>,
    ) -> Duration {
        let (session_wm, _) = select_watch_watermarks(outcome, ctx.db_watermark, false);
        // A clean feed scan establishes the session baseline even if retry dispatch fails.
        if let Some(wm) = session_wm {
            session.session_watermark = Some(wm);
        }
        log_debug(
            "desktop.watcher",
            Some("watch_poll_clean"),
            &[
                ("pages", LogFieldValue::Int(outcome.pages_fetched as i64)),
                ("posts", LogFieldValue::Int(outcome.posts_scanned as i64)),
            ],
            &format!(
                "Watch poll clean: {} page(s), {} post(s), 0 new.",
                outcome.pages_fetched, outcome.posts_scanned
            ),
        );
        let state = match Self::drain_watch_retries(&ctx) {
            Ok(state) => state,
            Err(err) => {
                let msg = format!("Could not start targeted watch drain: {err}");
                log_warn(
                    "desktop.watcher",
                    Some("watch_retry_drain_failed"),
                    &[],
                    &msg,
                );
                return self.record_backoff(
                    ctx.deps,
                    session,
                    ctx.interval_minutes,
                    Some(ctx.now_stamp),
                    msg,
                );
            }
        };
        self.finish_watch_dispatch(
            ctx.deps,
            session,
            WatchDispatchOutcome {
                session_wm: None,
                state,
                committed_posts: 0,
                now_stamp: ctx.now_stamp,
                interval_minutes: ctx.interval_minutes,
            },
        )
    }

    fn drain_watch_retries(ctx: &WatchPollCtx<'_>) -> Result<LiveWatchState, BackendError> {
        let jobs = ctx.deps.jobs;
        if jobs.scheduler_slots().sync.is_busy() {
            return Ok(LiveWatchState::Watching);
        }
        // Check read-only first so a clean poll never takes the run lock or opens a writer.
        let pending = ReadOnlyDb::open(ctx.deps.db_path)
            .and_then(|ro| {
                jobs.watch_pending_attempts(&ro, |uid| ctx.configured_uids.contains(uid))
            })
            .map_err(|err| BackendError::internal(format!("Could not read watch queue: {err}")))?;
        if pending.is_empty() {
            return Ok(LiveWatchState::Watching);
        }
        match jobs.start_watch_sync(WatchBatch::new(&[]), None)? {
            WatchSyncStart::NoNewPhotos(_) => Ok(LiveWatchState::Watching),
            WatchSyncStart::Started(_) => {
                log_info(
                    "desktop.watcher",
                    Some("watch_retry_drain"),
                    &[("uids", LogFieldValue::Int(pending.len() as i64))],
                    "Started a targeted watch drain for pending photos.",
                );
                Ok(LiveWatchState::Syncing)
            }
        }
    }

    fn handle_gap_fallback(
        &self,
        deps: &WatcherDeps<'_>,
        session: &mut WatcherSession,
        new_posts_count: u64,
        now_stamp: String,
        interval_minutes: u32,
    ) -> Duration {
        if !deps.jobs.scheduler_slots().sync.is_busy()
            && deps.jobs.start_sync(&SyncStartReq::default()).is_ok()
        {
            session.consecutive_errors = 0;
            log_info(
                "desktop.watcher",
                Some("watch_gap_fallback"),
                &[("posts", LogFieldValue::Int(new_posts_count as i64))],
                "Feed gap exceeded max_feed_pages; triggered full catch-up sync.",
            );
            self.update_status(deps.notify_ui, |st| {
                st.state = LiveWatchState::Syncing;
                st.last_check_at = Some(now_stamp);
                st.last_new_posts = new_posts_count;
                st.last_error = None;
            });
            return compute_next_watch_delay(interval_minutes, 0, random_watch_jitter());
        }
        log_debug(
            "desktop.watcher",
            Some("watch_deferred"),
            &[("posts", LogFieldValue::Int(new_posts_count as i64))],
            "Feed gap exceeded max_feed_pages while sync lane busy; deferring fallback.",
        );
        self.update_status(deps.notify_ui, |st| {
            st.state = LiveWatchState::Watching;
            st.last_check_at = Some(now_stamp);
        });
        DEFERRED_RETRY_DELAY
    }

    fn finish_watch_dispatch(
        &self,
        deps: &WatcherDeps<'_>,
        session: &mut WatcherSession,
        outcome: WatchDispatchOutcome,
    ) -> Duration {
        let WatchDispatchOutcome {
            session_wm,
            state,
            committed_posts,
            now_stamp,
            interval_minutes,
        } = outcome;
        if let Some(wm) = session_wm {
            session.session_watermark = Some(wm);
        }
        session.consecutive_errors = 0;
        self.update_status(deps.notify_ui, |st| {
            st.state = state;
            st.last_check_at = Some(now_stamp);
            st.last_new_posts = committed_posts;
            st.total_new_posts = st.total_new_posts.saturating_add(committed_posts);
            st.last_error = None;
        });
        compute_next_watch_delay(interval_minutes, 0, random_watch_jitter())
    }

    fn dispatch_hydrated_posts(
        &self,
        session: &mut WatcherSession,
        input: WatchDispatchInput<'_>,
    ) -> Duration {
        let WatchDispatchInput {
            deps,
            batch,
            session_wm,
            db_wm,
            now_stamp,
            interval_minutes,
        } = input;
        let ordinary = WatchBatch {
            rechecked: &[],
            ..batch
        };
        if !ordinary.is_empty()
            && (batch.rechecked.is_empty() || deps.jobs.scheduler_slots().sync.is_busy())
            && let Ok(Some(commit)) = deps.jobs.try_inject_watch_posts(ordinary)
        {
            let committed = commit.posts_committed as u64;
            log_info(
                "desktop.watcher",
                Some("watch_injected"),
                &[
                    ("posts", LogFieldValue::Int(commit.posts_committed as i64)),
                    ("photos", LogFieldValue::Int(commit.photos_inserted as i64)),
                ],
                &format!(
                    "Injected {committed} new watch post(s) ({} photo(s)) into active sync.",
                    commit.photos_inserted
                ),
            );
            return self.finish_watch_dispatch(
                deps,
                session,
                WatchDispatchOutcome {
                    session_wm,
                    state: LiveWatchState::Syncing,
                    committed_posts: committed,
                    now_stamp,
                    interval_minutes,
                },
            );
        }

        if deps.jobs.scheduler_slots().sync.is_busy() {
            log_debug(
                "desktop.watcher",
                Some("watch_deferred"),
                &[("posts", LogFieldValue::Int(batch.discovered.len() as i64))],
                "Sync lane busy without injection bridge; deferring watch posts.",
            );
        } else {
            match deps.jobs.start_watch_sync(batch, db_wm) {
                Ok(WatchSyncStart::Started(commit)) => {
                    let committed = commit.posts_committed as u64;
                    log_info(
                        "desktop.watcher",
                        Some("watch_triggered"),
                        &[
                            ("posts", LogFieldValue::Int(committed as i64)),
                            ("photos", LogFieldValue::Int(commit.photos_inserted as i64)),
                        ],
                        &format!(
                            "Triggered targeted watch sync for {committed} new post(s) ({} photo(s)).",
                            commit.photos_inserted
                        ),
                    );
                    return self.finish_watch_dispatch(
                        deps,
                        session,
                        WatchDispatchOutcome {
                            session_wm,
                            state: LiveWatchState::Syncing,
                            committed_posts: committed,
                            now_stamp,
                            interval_minutes,
                        },
                    );
                }
                Ok(WatchSyncStart::NoNewPhotos(commit)) => {
                    log_debug(
                        "desktop.watcher",
                        Some("watch_poll_no_new_photos"),
                        &[("posts", LogFieldValue::Int(commit.posts_committed as i64))],
                        "Watch posts contained only known PIDs; no sync needed.",
                    );
                    return self.finish_watch_dispatch(
                        deps,
                        session,
                        WatchDispatchOutcome {
                            session_wm,
                            state: LiveWatchState::Watching,
                            committed_posts: 0,
                            now_stamp,
                            interval_minutes,
                        },
                    );
                }
                Err(err) => {
                    log_debug(
                        "desktop.watcher",
                        Some("watch_deferred"),
                        &[("error", LogFieldValue::Str(err.message))],
                        "Watch sync start contended; retrying shortly.",
                    );
                }
            }
        }

        self.update_status(deps.notify_ui, |st| {
            st.state = LiveWatchState::Watching;
            st.last_check_at = Some(now_stamp);
        });
        DEFERRED_RETRY_DELAY
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::desktop_config::{DesktopSettings, save_desktop_settings};
    use tempfile::TempDir;
    use w2g_core::credentials::CredentialStore;

    #[test]
    fn select_watch_watermarks_protects_db_watermark_against_seeding_and_mismatches() {
        let base = WatchPollOutcome {
            group_id: "110001234567890".to_owned(),
            group_id_num: Some(110_001_234_567_890),
            pages_fetched: 1,
            posts_scanned: 25,
            new_posts: Vec::new(),
            newest_watermark: Some((500_200, 1_796_210_000)),
            reached_watermark: true,
            seeded_only: false,
        };
        let existing = FeedWatermark {
            group_id: 110_001_234_567_890,
            post_id: 500_100,
            posted_ts: 1_796_205_000,
        };

        // Transient detail error yields neither session nor DB watermark.
        assert_eq!(
            select_watch_watermarks(&base, Some(existing), true),
            (None, None)
        );

        // seeded_only updates only session memory, never DB.
        let seeded = WatchPollOutcome {
            reached_watermark: false,
            seeded_only: true,
            ..base.clone()
        };
        assert_eq!(
            select_watch_watermarks(&seeded, None, false),
            (
                Some(FeedWatermark {
                    group_id: 110_001_234_567_890,
                    post_id: 500_200,
                    posted_ts: 1_796_210_000,
                }),
                None
            )
        );

        // No existing DB watermark (fresh DB) keeps DB watermark None until full sync commits.
        assert_eq!(select_watch_watermarks(&base, None, false).1, None);

        // Mismatched group ID in DB watermark refuses DB advancement.
        let other_group = FeedWatermark {
            group_id: 999,
            ..existing
        };
        assert_eq!(
            select_watch_watermarks(&base, Some(other_group), false).1,
            None
        );

        // Gap-free poll over matching DB baseline advances both session and DB watermark.
        assert_eq!(
            select_watch_watermarks(&base, Some(existing), false),
            (
                Some(FeedWatermark {
                    group_id: 110_001_234_567_890,
                    post_id: 500_200,
                    posted_ts: 1_796_210_000,
                }),
                Some((110_001_234_567_890, 500_200, 1_796_210_000))
            )
        );
    }

    #[test]
    fn sync_config_snapshot_and_manual_check_update_state_immediately() {
        let dir = TempDir::new().unwrap();
        let cfg_path = dir.path().join("config.toml");
        let db_path = dir.path().join("state.sqlite3");
        let desktop = DesktopSettings {
            live_watch_enabled: true,
            live_watch_interval_minutes: 15,
            ..DesktopSettings::default()
        };
        save_desktop_settings(&cfg_path, &desktop).unwrap();
        let config = ConfigService::new(dir.path().to_path_buf(), cfg_path, db_path.clone());
        let loop_handle = LiveWatchLoop::new(dir.path().to_path_buf(), db_path);

        loop_handle.sync_config_snapshot(true, 15);
        let snap_on = loop_handle.snapshot();
        assert!(snap_on.enabled);
        assert_eq!(snap_on.interval_minutes, 15);

        let check_resp = loop_handle.trigger_check_now(&config).unwrap();
        assert!(check_resp.ok);
        assert!(loop_handle.take_forced_check());
        assert!(!loop_handle.take_forced_check());

        loop_handle.sync_config_snapshot(false, 20);
        let snap_off = loop_handle.snapshot();
        assert!(!snap_off.enabled);
        assert_eq!(snap_off.interval_minutes, 20);
        assert_eq!(snap_off.state, LiveWatchState::Disabled);
        assert!(snap_off.next_check_at.is_none());
    }

    #[test]
    fn idle_watch_only_requests_a_worker_for_configured_retryable_work() {
        use crate::desktop::types::BackendErrorKind;
        use w2g_db::{PhotoFailureParams, SyncDatabase};

        let dir = TempDir::new().unwrap();
        let home = dir.path();
        let path = home.join("state.sqlite3");
        let db = SyncDatabase::open(&path).unwrap();
        let creds: Arc<dyn CredentialStore> =
            Arc::new(w2g_core::credentials::MemoryCredentialStore::new());
        let config = Arc::new(ConfigService::with_credential_store(
            home.to_path_buf(),
            home.join("config.toml"),
            path.clone(),
            Arc::clone(&creds),
        ));
        db.albums
            .upsert_album_entry(None, AlbumEntry::new("Album", vec!["100".to_owned()]))
            .unwrap();
        let auth = Arc::new(AuthProbe::with_credential_store(home.to_path_buf(), creds));
        let noop: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let jobs = JobRunner::new(
            home.to_path_buf(),
            path.clone(),
            config,
            Arc::clone(&auth),
            Arc::clone(&noop),
            Arc::clone(&noop),
        );
        // The shutdown guard rejects worker reservations before any network calls.
        jobs.begin_shutdown();
        let deps = WatcherDeps {
            app_home: home,
            db_path: &path,
            auth: &auth,
            jobs: &jobs,
            notify_ui: &noop,
        };
        let ctx = WatchPollCtx {
            deps: &deps,
            configured_uids: &HashSet::from(["100".to_owned()]),
            db_watermark: None,
            now_stamp: format_local_now(),
            interval_minutes: DEFAULT_WATCH_INTERVAL_MINUTES,
            allow_rechecks: true,
        };
        let poll = || LiveWatchLoop::drain_watch_retries(&ctx);
        assert_eq!(poll().unwrap(), LiveWatchState::Watching);
        for uid in ["unconfigured", "100"] {
            db.photos
                .record_photo_failure(&PhotoFailureParams {
                    uid,
                    pid: "pic",
                    post_id: "post",
                    pic_idx: 1,
                    total_pics: 1,
                    ext: ".jpg",
                    taken_at: None,
                    taken_ts: None,
                    error: "transient 503",
                    live_video_url: None,
                })
                .unwrap();
            if uid == "unconfigured" {
                assert_eq!(poll().unwrap(), LiveWatchState::Watching);
            }
        }
        let lock = jobs.config.acquire_run_lock().unwrap();
        assert_eq!(poll().unwrap(), LiveWatchState::Watching);
        drop(lock);
        assert_eq!(poll().unwrap_err().kind, BackendErrorKind::Unavailable);
        assert_eq!(poll().unwrap_err().kind, BackendErrorKind::Unavailable);
        assert!(!jobs.is_sync_active());

        // A failed retry dispatch must not force a second page-one-only seed poll.
        let watcher = LiveWatchLoop::new(home.to_path_buf(), path.clone());
        let mut session = WatcherSession::default();
        let empty = WatchPollOutcome {
            group_id: "110001234567890".to_owned(),
            group_id_num: Some(110_001_234_567_890),
            pages_fetched: 1,
            posts_scanned: 25,
            new_posts: Vec::new(),
            newest_watermark: Some((500_200, 1_796_210_000)),
            reached_watermark: false,
            seeded_only: true,
        };
        watcher.handle_empty_poll(&mut session, &empty, ctx);
        assert_eq!(watcher.snapshot().state, LiveWatchState::Backoff);
        assert_eq!(
            session.session_watermark.map(|wm| wm.post_id),
            Some(500_200)
        );
        assert!(db.discovery.get_feed_watermark().unwrap().is_none());
    }

    #[test]
    fn compute_next_watch_delay_applies_jitter_and_backoff_cap() {
        assert_eq!(
            compute_next_watch_delay(10, 0, 1.0),
            Duration::from_secs(600)
        );
        assert_eq!(
            compute_next_watch_delay(1, 0, 1.0),
            Duration::from_secs(120)
        );
        assert_eq!(
            compute_next_watch_delay(10, 0, 0.5),
            Duration::from_secs(540)
        );
        assert_eq!(
            compute_next_watch_delay(10, 0, 1.5),
            Duration::from_mins(11)
        );

        // Exponential backoff: 10m -> 20m -> 40m -> 60m cap.
        assert_eq!(
            compute_next_watch_delay(10, 1, 1.0),
            Duration::from_mins(20)
        );
        assert_eq!(
            compute_next_watch_delay(10, 2, 1.0),
            Duration::from_mins(40)
        );
        assert_eq!(
            compute_next_watch_delay(10, 3, 1.0),
            Duration::from_secs(3600)
        );
        assert_eq!(
            compute_next_watch_delay(10, 8, 1.0),
            Duration::from_secs(3600)
        );

        // Large configured interval (>= 60m) keeps its base floor under backoff.
        assert_eq!(
            compute_next_watch_delay(120, 1, 1.0),
            Duration::from_secs(7200)
        );
    }

    #[test]
    fn wait_slice_returns_immediately_when_wake_seq_advances_before_wait() {
        let dir = TempDir::new().unwrap();
        let watcher =
            LiveWatchLoop::new(dir.path().to_path_buf(), dir.path().join("state.sqlite3"));

        let seq1 = lock_mutex(&watcher.control).wake_seq;
        watcher.notify_config_changed();
        let started1 = Instant::now();
        assert_eq!(
            watcher.wait_slice(Duration::from_secs(10), seq1),
            (false, false)
        );
        assert!(started1.elapsed() < Duration::from_millis(500));

        let seq2 = lock_mutex(&watcher.control).wake_seq;
        watcher.sync_config_snapshot(true, 15);
        let started2 = Instant::now();
        assert_eq!(
            watcher.wait_slice(Duration::from_secs(10), seq2),
            (false, false)
        );
        assert!(started2.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn resident_watcher_pauses_on_invalid_reload_and_resumes_after_fix() {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        let db_path = home.join("state.sqlite3"); // No album DB or network polling.
        let config_path = home.join("config.toml");
        let creds: Arc<dyn CredentialStore> =
            Arc::new(w2g_core::credentials::MemoryCredentialStore::new());
        let config = Arc::new(ConfigService::with_credential_store(
            home.to_path_buf(),
            config_path.clone(),
            db_path.clone(),
            Arc::clone(&creds),
        ));
        let auth = Arc::new(AuthProbe::with_credential_store(home.to_path_buf(), creds));
        let (tx, rx) = std::sync::mpsc::channel();
        let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = tx.send(());
        });
        let jobs = JobRunner::new(
            home.to_path_buf(),
            db_path.clone(),
            Arc::clone(&config),
            Arc::clone(&auth),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        let watcher = LiveWatchLoop::new(home.to_path_buf(), db_path);
        let write_interval = |minutes| {
            std::fs::write(
                &config_path,
                format!("[desktop]\nlive_watch_enabled = true\nlive_watch_interval_minutes = {minutes}\n"),
            ).unwrap();
            watcher.notify_config_changed();
        };
        let await_state = |state| {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let snapshot = watcher.snapshot();
                if snapshot.state == state {
                    return Some(snapshot);
                }
                if rx
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .is_err()
                {
                    return None;
                }
            }
        };

        write_interval(10);
        watcher.start(config, auth, jobs, notify, None).unwrap();
        let started = await_state(LiveWatchState::Watching);
        write_interval(1);
        let paused = await_state(LiveWatchState::Backoff);
        write_interval(15);
        let resumed = await_state(LiveWatchState::Watching);
        watcher.stop_and_join();

        assert_eq!(started.unwrap().interval_minutes, 10);
        let paused = paused.unwrap();
        assert!(paused.enabled);
        assert!(paused.next_check_at.is_none());
        assert!(paused.last_error.unwrap().contains("invalid config.toml"));
        let resumed = resumed.unwrap();
        assert_eq!(resumed.interval_minutes, 15);
        assert!(resumed.last_error.is_none());
    }

    #[test]
    fn watcher_rebuilds_client_after_external_keyring_write_on_needs_cookie_and_auth_expired() {
        if std::env::var_os("WEIBO_COOKIE").is_some() {
            return;
        }
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        let db_path = home.join("state.sqlite3");
        let creds: Arc<dyn CredentialStore> =
            Arc::new(w2g_core::credentials::MemoryCredentialStore::new());
        let config = Arc::new(ConfigService::with_credential_store(
            home.to_path_buf(),
            home.join("config.toml"),
            db_path.clone(),
            Arc::clone(&creds),
        ));
        let auth = Arc::new(AuthProbe::with_credential_store(
            home.to_path_buf(),
            Arc::clone(&creds),
        ));
        let noop: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let jobs = JobRunner::new(
            home.to_path_buf(),
            db_path.clone(),
            config,
            Arc::clone(&auth),
            Arc::clone(&noop),
            Arc::clone(&noop),
        );
        let watcher = LiveWatchLoop::new(home.to_path_buf(), db_path.clone());
        let deps = WatcherDeps {
            app_home: home,
            db_path: &db_path,
            auth: &auth,
            jobs: &jobs,
            notify_ui: &noop,
        };
        let mut session = WatcherSession::default();
        let feed_cfg = FeedDiscoveryConfig::default();

        // 1) Without a personal cookie, watcher enters NeedsCookie and clears cached client.
        watcher.execute_watch_cycle(&deps, &mut session, &feed_cfg, 0.0, 10, true);
        assert_eq!(watcher.snapshot().state, LiveWatchState::NeedsCookie);
        assert!(session.client.is_none());

        // 2) External CLI writes cookie directly into store (without bumping credential_generation).
        creds
            .set(CredentialKey::WeiboCookie, "SUB=_2A25external")
            .unwrap();
        watcher.execute_watch_cycle(&deps, &mut session, &feed_cfg, 0.0, 10, true);
        assert_eq!(watcher.snapshot().state, LiveWatchState::WaitingForLibrary);
        assert!(
            session
                .client
                .as_ref()
                .is_some_and(WeiboClient::has_personal_cookie)
        );

        // 3) Another client writes an updated keyring entry without waking the watcher.
        creds
            .set(CredentialKey::WeiboCookie, "SUB=replacement")
            .unwrap();
        watcher.execute_watch_cycle(&deps, &mut session, &feed_cfg, 0.0, 10, true);
        assert_eq!(
            session
                .client
                .as_ref()
                .unwrap()
                .saved_weibo_credential()
                .as_ref(),
            Some(&session.credential)
        );
        assert_eq!(session.credential.value.as_deref(), Some("SUB=replacement"));

        // 4) Even if the pre-poll snapshot is stale, the rejected session stays paused.
        let login = CredentialKey::WeiboCookie.login_id("replacement");
        login.set_rejected(true);
        session.credential.value = Some("SUB=before_rotation".to_owned());
        watcher.handle_auth_expired(&deps, &mut session, "expired".to_owned());
        watcher.execute_watch_cycle(&deps, &mut session, &feed_cfg, 0.0, 10, true);
        assert_eq!(watcher.snapshot().state, LiveWatchState::AuthExpired);
        assert_eq!(watcher.snapshot().state.display_label(), "Login Required");
        assert_eq!(
            auth.check_cached().weibo_status,
            ConnectionStatus::LoginRequired
        );
        assert!(session.client.is_none());
        login.set_rejected(false);
        watcher.execute_watch_cycle(&deps, &mut session, &feed_cfg, 0.0, 10, true);
        assert_eq!(watcher.snapshot().state, LiveWatchState::WaitingForLibrary);
        assert_eq!(
            auth.check_cached().weibo_status,
            ConnectionStatus::Configured
        );
        creds
            .set(
                CredentialKey::WeiboCookie,
                r#"[{"name":"SUB","value":"old","domain":"weibo.com","expires":1}]"#,
            )
            .unwrap();
        watcher.execute_watch_cycle(&deps, &mut session, &feed_cfg, 0.0, 10, true);
        assert_eq!(watcher.snapshot().state, LiveWatchState::AuthExpired);
        assert_eq!(auth.check_cached().weibo_status, ConnectionStatus::Expired);
        assert!(
            watcher
                .snapshot()
                .last_error
                .unwrap()
                .contains("copy a fresh cookie")
        );
        creds.set(CredentialKey::WeiboCookie, "SUB=fresh").unwrap();
        watcher.execute_watch_cycle(&deps, &mut session, &feed_cfg, 0.0, 10, true);
        assert_eq!(
            auth.check_cached().weibo_status,
            ConnectionStatus::Configured
        );
        assert_eq!(watcher.snapshot().state, LiveWatchState::WaitingForLibrary);
    }
}
