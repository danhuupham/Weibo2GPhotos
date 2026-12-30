use super::timing::{
    DEFERRED_RETRY_DELAY, DISABLED_IDLE_SLICE, INITIAL_SETTLE_DELAY, compute_next_watch_delay,
    format_local_now, format_next_check_at, random_watch_jitter,
};
use super::{LiveWatchLoop, WatchDispatchInput, WatchPollCtx, WatcherDeps, WatcherSession};
use crate::auth_probe::AuthProbe;
use crate::config_service::ConfigService;
use crate::jobs::JobRunner;
use crate::types::{ConnectionStatus, LiveWatchState};
use jiff::Timestamp;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use w2g_core::config_profiles::{
    AlbumEntry, MAX_WATCH_INTERVAL_MINUTES, MIN_WATCH_INTERVAL_MINUTES,
};
use w2g_core::credentials::credential_generation;
use w2g_core::credentials::{CredentialKey, resolve_credential_with};
use w2g_core::lock_mutex;
use w2g_core::logging::log_warn;
use w2g_core::shutdown::StopEvent;
use w2g_db::{FeedWatermark, ReadOnlyDb};
use w2g_sync::SyncError;
use w2g_sync::discovery::feed::FeedDiscoveryConfig;
use w2g_sync::discovery::watch::{
    WatchBatch, WatchPollOutcome, WatchPollRequest, fetch_watch_posts_details, poll_watch_feed,
};
use w2g_weibo::client::WeiboClient;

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

/// Poll-target UID set only; the commit-time album map is built under lock.
fn configured_uid_set(configured_albums: &[AlbumEntry]) -> HashSet<String> {
    configured_albums
        .iter()
        .flat_map(|entry| entry.uids.iter().cloned())
        .collect()
}

/// Derive `(session_watermark, db_watermark)` safely without advancing `state.sqlite3` ahead of full sync.
#[must_use]
pub(crate) fn select_watch_watermarks(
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

impl LiveWatchLoop {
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

    pub(super) fn run_loop(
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

    pub(super) fn execute_watch_cycle(
        &self,
        deps: &WatcherDeps<'_>,
        session: &mut WatcherSession,
        feed_cfg: &FeedDiscoveryConfig,
        wall_page_delay: f64,
        interval_minutes: u32,
        allow_rechecks: bool,
    ) -> Duration {
        // Polls can rotate credentials or persist Watch rechecks before reserving
        // a sync slot. Do not start one during an update or interrupt one in flight.
        let Ok(_work) = deps.jobs.begin_inline_work() else {
            return DEFERRED_RETRY_DELAY;
        };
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

    pub(super) fn handle_auth_expired(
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
            now: Timestamp::now().as_second(),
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
}
