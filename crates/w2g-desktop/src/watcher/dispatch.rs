use super::poll::select_watch_watermarks;
use super::timing::{DEFERRED_RETRY_DELAY, compute_next_watch_delay, random_watch_jitter};
use super::{
    LiveWatchLoop, WatchDispatchInput, WatchDispatchOutcome, WatchPollCtx, WatcherDeps,
    WatcherSession,
};
use crate::jobs::WatchSyncStart;
use crate::types::{BackendError, LiveWatchState, SyncStartReq};
use jiff::Timestamp;
use std::time::Duration;
use w2g_core::logging::{LogFieldValue, log_debug, log_info, log_warn};
use w2g_db::ReadOnlyDb;
use w2g_sync::SyncError;
use w2g_sync::discovery::watch::{
    WATCH_RECHECKS_PER_TICK, WatchBatch, WatchPollOutcome, WatchRecheckUpdate, fetch_watch_rechecks,
};
use w2g_sync::run_plan::PlanOrigin;

impl LiveWatchLoop {
    pub(super) fn fetch_due_rechecks(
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
            db.due_watch_rechecks(
                ctx.configured_uids,
                Timestamp::now().as_second(),
                WATCH_RECHECKS_PER_TICK,
            )?
        };
        fetch_watch_rechecks(client, tickets, Some(&self.stop_event), true, |ticket| {
            ctx.deps.jobs.claim_watch_recheck(ticket)
        })
    }

    pub(super) fn handle_empty_poll(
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

    pub(super) fn drain_watch_retries(
        ctx: &WatchPollCtx<'_>,
    ) -> Result<LiveWatchState, BackendError> {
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

    pub(super) fn handle_gap_fallback(
        &self,
        deps: &WatcherDeps<'_>,
        session: &mut WatcherSession,
        new_posts_count: u64,
        now_stamp: String,
        interval_minutes: u32,
    ) -> Duration {
        if !deps.jobs.scheduler_slots().sync.is_busy()
            && deps
                .jobs
                .start_sync_from(&SyncStartReq::default(), None, PlanOrigin::Watch)
                .is_ok()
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

    pub(super) fn dispatch_hydrated_posts(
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
