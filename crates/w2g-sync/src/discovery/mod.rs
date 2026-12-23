//! Incremental wall discovery, cursor resumption, retryable failures, and page budgeting.

pub mod candidates;
pub mod feed;
pub mod watch;

use std::collections::HashSet;
use std::fmt;

use rand::RngExt;
use w2g_core::logging::{LogFieldValue, log_debug, log_info, log_warn};
use w2g_core::models::PostStatus;
use w2g_core::pacing::{
    AdaptivePacer, RETRY_WEIBO_POST, RETRY_WEIBO_WALL, RetryOutcomeError, retry_with_sleeper,
    sleep_with_stop,
};
use w2g_core::shutdown::StopEvent;
use w2g_db::core::SyncDatabase;
use w2g_db::records::{PendingPhoto, PostRecord};
use w2g_weibo::models::{ImageWallPage, Post, WeiboError};

pub use crate::discovery::candidates::{
    candidate_from_pending, collect_candidates, pending_from_candidates, pending_from_post,
    post_record_from_post,
};
use crate::error::SyncError;
use crate::models::SyncStats;
pub use crate::ports::WeiboClientOps;

/// Number of consecutive distinct known posts needed before incremental discovery stops.
pub const WALL_KNOWN_STREAK_LIMIT: usize = 3;

/// Callback invoked after each discovered wall page is persisted.
pub type PageCommittedCallback<'a> = &'a (dyn Fn(&str, usize) + Send + Sync);

/// Shared runtime dependencies for Weibo discovery passes.
pub struct DiscoveryEnv<'a> {
    pub db: &'a SyncDatabase,
    pub weibo: &'a dyn WeiboClientOps,
    pub stop_event: Option<&'a StopEvent>,
    pub on_page_committed: Option<PageCommittedCallback<'a>>,
    pub sleep_enabled: bool,
}

impl fmt::Debug for DiscoveryEnv<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DiscoveryEnv")
            .field("db_path", &self.db.db_path)
            .field("has_stop_event", &self.stop_event.is_some())
            .field("has_page_callback", &self.on_page_committed.is_some())
            .field("sleep_enabled", &self.sleep_enabled)
            .finish_non_exhaustive()
    }
}

/// Terminal or in-progress status of one UID's discovery pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiscoveryStatus {
    #[default]
    InProgress,
    Exhausted,
    HitKnownPost,
    Interrupted,
}

/// In-memory cursor and seen-ID tracker for one UID's discovery pass.
#[derive(Debug, Clone)]
pub struct DiscoveryState {
    pub uid: String,
    pub screen_name: String,
    pub seen_post_ids: HashSet<String>,
    pub seen_pids: HashSet<String>,
    pub initial_discovery_completed: bool,
    pub resume_cursor: Option<String>,
    pub total_pages_fetched: u64,
    pub total_new_posts: usize,
    pub total_new_photos: usize,
    pub status: DiscoveryStatus,
    pub next_cursor: Option<String>,
    /// Consecutive distinct known posts seen while paging the wall (tracked across pages).
    pub known_post_streak: usize,
    /// Distinct known post IDs making up the current streak.
    pub known_streak_ids: HashSet<String>,
}

impl DiscoveryState {
    /// Return `true` when discovery reached either the end of the wall or a known post.
    #[must_use]
    pub const fn is_exhausted(&self) -> bool {
        matches!(
            self.status,
            DiscoveryStatus::Exhausted | DiscoveryStatus::HitKnownPost
        )
    }

    /// Return `true` when incremental discovery stopped at an already-indexed post.
    #[must_use]
    pub const fn hit_known_post(&self) -> bool {
        matches!(self.status, DiscoveryStatus::HitKnownPost)
    }

    /// Return `true` when discovery stopped early because shutdown was requested.
    #[must_use]
    pub const fn is_interrupted(&self) -> bool {
        matches!(self.status, DiscoveryStatus::Interrupted)
    }
}

/// Sleep a tiny jittered delay after `get_post_detail` unless shutting down.
pub fn post_fetch_jitter(stop_event: Option<&StopEvent>) -> bool {
    if stop_event.is_some_and(StopEvent::is_set) {
        return false;
    }
    let delay = rand::rng().random_range(0.15..=0.45);
    !sleep_with_stop(delay, stop_event)
}

/// Load persisted discovery state for `uid`.
pub fn open_discovery_state(
    db: &SyncDatabase,
    uid: &str,
    screen_name: &str,
) -> Result<DiscoveryState, SyncError> {
    let user_state = db.discovery.get_user_state(uid)?;
    // Earlier caps cleared the flag. Old explicit resets also zeroed the batch count.
    let initial_discovery_completed = user_state.discovery_completed
        || user_state.full_sync_completed
        || (user_state.discovery_cursor.is_some()
            && user_state.last_checked_ts.is_some()
            && user_state.batches_synced > 0);
    let (seen_post_ids, seen_pids) = if initial_discovery_completed {
        (HashSet::new(), HashSet::new())
    } else {
        (
            db.discovery.get_known_post_ids(uid)?,
            db.discovery.get_known_pids(uid)?,
        )
    };
    Ok(DiscoveryState {
        uid: uid.to_owned(),
        screen_name: if screen_name.is_empty() {
            user_state.screen_name
        } else {
            screen_name.to_owned()
        },
        seen_post_ids,
        seen_pids,
        initial_discovery_completed,
        resume_cursor: user_state.discovery_cursor,
        total_pages_fetched: 0,
        total_new_posts: 0,
        total_new_photos: 0,
        status: DiscoveryStatus::InProgress,
        next_cursor: None,
        known_post_streak: 0,
        known_streak_ids: HashSet::new(),
    })
}

pub(crate) fn map_weibo_retry_err(
    err: RetryOutcomeError<WeiboError>,
    interrupt_msg: &str,
) -> SyncError {
    match err {
        RetryOutcomeError::Aborted(_) | RetryOutcomeError::AbortedDuringBackoff { .. } => {
            SyncError::Interrupted(interrupt_msg.to_owned())
        }
        RetryOutcomeError::Failed(inner) => SyncError::from_weibo(inner),
        RetryOutcomeError::InvalidPolicy(n) => {
            SyncError::Other(format!("Invalid retry policy: {n}"))
        }
    }
}

pub(crate) fn sleep_for_discovery(
    sleep_enabled: bool,
    delay: f64,
    stop_event: Option<&StopEvent>,
) -> bool {
    if sleep_enabled {
        sleep_with_stop(delay, stop_event)
    } else {
        stop_event.is_some_and(StopEvent::is_set)
    }
}

fn fetch_wall_page_retried(
    env: &DiscoveryEnv<'_>,
    uid: &str,
    cursor: Option<&str>,
) -> Result<ImageWallPage, SyncError> {
    let label = format!("Image wall uid={uid} cursor={cursor:?}");
    let sleep_enabled = env.sleep_enabled;
    retry_with_sleeper(
        || env.weibo.get_image_wall(uid, cursor),
        RETRY_WEIBO_WALL,
        WeiboError::is_permanent_wall_error,
        &label,
        env.stop_event,
        false,
        |delay, stop| sleep_for_discovery(sleep_enabled, delay, stop),
    )
    .map_err(|err| map_weibo_retry_err(err, "Discovery interrupted"))
}

pub(crate) fn fetch_post_detail_with_client(
    weibo: &dyn WeiboClientOps,
    post_id: &str,
    stop_event: Option<&StopEvent>,
    sleep_enabled: bool,
) -> Result<Post, SyncError> {
    let label = format!("Post detail id={post_id}");
    retry_with_sleeper(
        || weibo.get_post_detail(post_id),
        RETRY_WEIBO_POST,
        WeiboError::is_permanent_post_error,
        &label,
        stop_event,
        false,
        |delay, stop| sleep_for_discovery(sleep_enabled, delay, stop),
    )
    .map_err(|err| map_weibo_retry_err(err, "Post fetch interrupted"))
}

fn fetch_post_detail_retried(env: &DiscoveryEnv<'_>, post_id: &str) -> Result<Post, SyncError> {
    fetch_post_detail_with_client(env.weibo, post_id, env.stop_event, env.sleep_enabled)
}

/// Retry previously failed discovery post IDs before paging the wall.
pub fn retry_discovery_failures(
    env: &DiscoveryEnv<'_>,
    state: &mut DiscoveryState,
) -> Result<(), SyncError> {
    let failed_ids = env.db.discovery.get_discovery_failure_ids(&state.uid)?;
    if failed_ids.is_empty() {
        return Ok(());
    }
    log_debug(
        "discovery",
        None,
        &[("uid", LogFieldValue::Str(state.uid.clone()))],
        &format!(
            "Retrying {} discovery failure(s) for {}.",
            failed_ids.len(),
            state.uid
        ),
    );

    let mut retry_failures: Vec<(String, String)> = Vec::new();
    let mut permanent_clears: Vec<String> = Vec::new();
    let mut batch_seen_pids: HashSet<String> = HashSet::new();

    for post_id in failed_ids {
        if env.stop_event.is_some_and(StopEvent::is_set) {
            state.status = DiscoveryStatus::Interrupted;
            break;
        }
        match fetch_post_detail_retried(env, &post_id) {
            Ok(post) => {
                let pending = collect_unseen_pending(env.db, &post, state, &mut batch_seen_pids)?;
                let rec = post_record_from_post(&post, PostStatus::Pending);
                let touched_ids = [post.id.as_str(), post_id.as_str()];
                env.db
                    .discovery
                    .add_pending(&state.uid, &touched_ids, &pending, &[rec])?;
                if !state.initial_discovery_completed {
                    state.seen_post_ids.insert(post.id);
                }
                state.total_new_posts += 1;
                state.total_new_photos += pending.len();
            }
            Err(err @ SyncError::LoginRequired(_)) => {
                flush_retry_outcomes(env, &state.uid, &retry_failures, &permanent_clears);
                return Err(err);
            }
            Err(SyncError::Interrupted(_)) => {
                state.status = DiscoveryStatus::Interrupted;
                break;
            }
            Err(SyncError::Weibo(err)) if err.is_visitor_restricted() => {
                let msg =
                    format!("Visitor mode cannot access discovery retry post {post_id}: {err}");
                log_warn("discovery", Some("visitor_restricted_post"), &[], &msg);
                retry_failures.push((post_id, err.to_string()));
            }
            Err(SyncError::Weibo(err)) if err.is_permanent_post_error() => {
                let msg = format!("Permanent failure for discovery retry post {post_id}: {err}");
                log_debug("discovery", None, &[], &msg);
                permanent_clears.push(post_id);
            }
            Err(err) => {
                retry_failures.push((post_id, err.to_string()));
            }
        }
        if env.sleep_enabled {
            post_fetch_jitter(env.stop_event);
        }
    }
    flush_retry_outcomes(env, &state.uid, &retry_failures, &permanent_clears);
    Ok(())
}

fn flush_retry_outcomes(
    env: &DiscoveryEnv<'_>,
    uid: &str,
    failures: &[(String, String)],
    permanent_clears: &[String],
) {
    flush_page_failures(env, uid, failures);
    if !permanent_clears.is_empty()
        && let Err(err) = env
            .db
            .discovery
            .clear_discovery_failures(uid, permanent_clears)
    {
        log_warn(
            "discovery",
            Some("clear_discovery_failures_failed"),
            &[
                ("uid", LogFieldValue::Str(uid.to_owned())),
                ("error", LogFieldValue::Str(err.to_string())),
            ],
            &format!("Failed to clear discovery failures for {uid}: {err}"),
        );
    }
}

fn collect_unseen_pending(
    db: &SyncDatabase,
    post: &Post,
    progress: &mut DiscoveryState,
    page_seen_pids: &mut HashSet<String>,
) -> Result<Vec<PendingPhoto>, SyncError> {
    let mut photos = pending_from_post(post);
    if progress.initial_discovery_completed {
        let mut kept = Vec::with_capacity(photos.len());
        for p in photos {
            if page_seen_pids.insert(p.pid.clone())
                && !db.discovery.is_pid_known(&progress.uid, &p.pid)?
            {
                kept.push(p);
            }
        }
        Ok(kept)
    } else {
        photos.retain(|p| progress.seen_pids.insert(p.pid.clone()));
        Ok(photos)
    }
}

struct HydratedWallPage {
    post_ids: Vec<String>,
    photos: Vec<PendingPhoto>,
    posts: Vec<PostRecord>,
    failures: Vec<(String, String)>,
    hit_known: bool,
}

fn hydrate_wall_page(
    env: &DiscoveryEnv<'_>,
    progress: &mut DiscoveryState,
    stats: &mut SyncStats,
    page: &ImageWallPage,
) -> Result<HydratedWallPage, SyncError> {
    let mut post_ids: Vec<String> = Vec::new();
    let mut photos: Vec<PendingPhoto> = Vec::new();
    let mut posts: Vec<PostRecord> = Vec::new();
    let mut page_failures: Vec<(String, String)> = Vec::new();
    let mut fetched_post_ids_this_page: HashSet<String> = HashSet::new();
    let mut page_seen_pids: HashSet<String> = HashSet::new();

    for item in &page.items {
        if env.stop_event.is_some_and(StopEvent::is_set) {
            progress.status = DiscoveryStatus::Interrupted;
            break;
        }
        let pid_id = item.post_id.trim();
        if pid_id.is_empty() {
            continue;
        }
        let is_known_post = if progress.initial_discovery_completed {
            env.db.discovery.is_post_known(&progress.uid, pid_id)?
        } else {
            progress.seen_post_ids.contains(pid_id)
        };
        if is_known_post {
            // One pinned or out-of-order known post must not hide newer unseen posts;
            // only a consecutive streak of distinct known posts ends discovery.
            if progress.initial_discovery_completed
                && progress.known_streak_ids.insert(pid_id.to_owned())
            {
                progress.known_post_streak += 1;
            }
            continue;
        }
        if !progress.known_streak_ids.is_empty() {
            progress.known_streak_ids.clear();
            progress.known_post_streak = 0;
        }
        if !fetched_post_ids_this_page.insert(pid_id.to_owned()) {
            continue;
        }
        if let Some(ref pid_hint) = item.pid_hint {
            let pid_hint_indexed = if progress.initial_discovery_completed {
                env.db.discovery.is_pid_known(&progress.uid, pid_hint)?
            } else {
                progress.seen_pids.contains(pid_hint)
            };
            if pid_hint_indexed {
                log_debug(
                    "discovery",
                    None,
                    &[],
                    &format!("Wall item {pid_id}/{pid_hint} already known."),
                );
            }
        }

        match fetch_post_detail_retried(env, pid_id) {
            Ok(post) => {
                let unseen = collect_unseen_pending(env.db, &post, progress, &mut page_seen_pids)?;
                stats.posts_checked += 1;
                stats.candidates += unseen.len() as u64;
                if !progress.initial_discovery_completed {
                    progress.seen_post_ids.insert(post.id.clone());
                }
                post_ids.push(post.id.clone());
                posts.push(post_record_from_post(&post, PostStatus::Pending));
                photos.extend(unseen);
            }
            Err(err @ SyncError::LoginRequired(_)) => {
                flush_page_failures(env, &progress.uid, &page_failures);
                return Err(err);
            }
            Err(SyncError::Interrupted(_)) => {
                progress.status = DiscoveryStatus::Interrupted;
                break;
            }
            Err(SyncError::Weibo(err)) if err.is_visitor_restricted() => {
                let msg = format!("Deferring visitor-restricted post {pid_id}: {err}");
                log_warn("discovery", Some("visitor_restricted_post"), &[], &msg);
                page_failures.push((pid_id.to_owned(), err.to_string()));
            }
            Err(SyncError::Weibo(err)) if err.is_permanent_post_error() => {
                let msg = format!("Skipping unavailable post {pid_id}: {err}");
                log_debug("discovery", None, &[], &msg);
                if !progress.initial_discovery_completed {
                    progress.seen_post_ids.insert(pid_id.to_owned());
                }
                post_ids.push(pid_id.to_owned());
            }
            Err(err) => {
                page_failures.push((pid_id.to_owned(), err.to_string()));
            }
        }
        if env.sleep_enabled {
            post_fetch_jitter(env.stop_event);
        }
    }

    let hit_known = progress.initial_discovery_completed
        && progress.known_post_streak >= WALL_KNOWN_STREAK_LIMIT;
    Ok(HydratedWallPage {
        post_ids,
        photos,
        posts,
        failures: page_failures,
        hit_known,
    })
}

fn flush_page_failures(env: &DiscoveryEnv<'_>, uid: &str, failures: &[(String, String)]) {
    if failures.is_empty() {
        return;
    }
    let refs: Vec<(&str, &str)> = failures
        .iter()
        .map(|(post_id, err)| (post_id.as_str(), err.as_str()))
        .collect();
    if let Err(err) = env.db.discovery.record_discovery_failures(uid, &refs) {
        log_warn(
            "discovery",
            Some("record_discovery_failures_failed"),
            &[
                ("uid", LogFieldValue::Str(uid.to_owned())),
                ("error", LogFieldValue::Str(err.to_string())),
            ],
            &format!("Failed to record discovery failures for {uid}: {err}"),
        );
    }
}

fn commit_hydrated_page(
    env: &DiscoveryEnv<'_>,
    uid: &str,
    hydrated: &HydratedWallPage,
    next_cursor: Option<&str>,
    completed: bool,
) -> Result<(), SyncError> {
    let failure_refs: Vec<(&str, &str)> = hydrated
        .failures
        .iter()
        .map(|(post_id, err)| (post_id.as_str(), err.as_str()))
        .collect();
    env.db.discovery.record_discovery_page_with_failures(
        uid,
        &hydrated.post_ids,
        &hydrated.photos,
        &failure_refs,
        next_cursor,
        completed,
        &hydrated.posts,
    )?;
    if !hydrated.photos.is_empty()
        && let Some(cb) = env.on_page_committed
    {
        cb(uid, hydrated.photos.len());
    }
    Ok(())
}

/// Page through the Desktop Image Wall, hydrating each unseen post and recording pages atomically.
pub fn discover_pages(
    env: &DiscoveryEnv<'_>,
    progress: &mut DiscoveryState,
    stats: &mut SyncStats,
    mut pacer: Option<&mut AdaptivePacer>,
    max_pages: Option<u64>,
) -> Result<(), SyncError> {
    let mut cursor = progress.resume_cursor.clone();
    let mut pages_this_call: u64 = 0;

    loop {
        if env.stop_event.is_some_and(StopEvent::is_set) {
            progress.status = DiscoveryStatus::Interrupted;
            break;
        }
        if let Some(limit) = max_pages
            && pages_this_call >= limit
        {
            break;
        }
        if let Some(p) = pacer.as_deref_mut() {
            p.wait("Weibo image wall");
        }
        if env.stop_event.is_some_and(StopEvent::is_set) {
            progress.status = DiscoveryStatus::Interrupted;
            break;
        }

        let page = match fetch_wall_page_retried(env, &progress.uid, cursor.as_deref()) {
            Ok(page) => page,
            Err(SyncError::Interrupted(_)) => {
                progress.status = DiscoveryStatus::Interrupted;
                break;
            }
            Err(err) => return Err(err),
        };

        pages_this_call += 1;
        progress.total_pages_fetched += 1;
        stats.wall_pages += 1;

        if page.items.is_empty() {
            progress.status = DiscoveryStatus::Exhausted;
            progress.next_cursor = None;
            let empty_posts: &[&str] = &[];
            env.db.discovery.record_discovery_page(
                &progress.uid,
                empty_posts,
                &[],
                None,
                true,
                &[],
            )?;
            break;
        }

        let hydrated = hydrate_wall_page(env, progress, stats, &page)?;
        if progress.is_interrupted() && progress.initial_discovery_completed {
            // Publishing half a page could turn it into a false known streak on replay.
            flush_page_failures(env, &progress.uid, &hydrated.failures);
            progress.next_cursor = cursor;
            break;
        }
        progress.total_new_posts += hydrated.post_ids.len();
        progress.total_new_photos += hydrated.photos.len();

        if hydrated.hit_known {
            progress.status = DiscoveryStatus::HitKnownPost;
            progress.next_cursor = None;
            commit_hydrated_page(env, &progress.uid, &hydrated, None, true)?;
            break;
        }

        let interrupted = progress.is_interrupted();
        let completed = page.next_cursor.is_none() && !interrupted;
        let persisted_cursor = if interrupted {
            cursor.as_deref()
        } else {
            page.next_cursor.as_deref()
        };
        progress.next_cursor = persisted_cursor.map(str::to_owned);
        commit_hydrated_page(
            env,
            &progress.uid,
            &hydrated,
            persisted_cursor,
            progress.initial_discovery_completed || completed,
        )?;

        if completed {
            progress.status = DiscoveryStatus::Exhausted;
            break;
        }
        if interrupted {
            break;
        }
        cursor = page.next_cursor;
    }

    if progress.is_exhausted() {
        let now_secs = chrono::Utc::now().timestamp();
        env.db.discovery.record_uid_wall_checked(
            &progress.uid,
            now_secs,
            progress.total_new_posts > 0,
        )?;
    }

    Ok(())
}

/// Persist terminal discovery state once a UID's discovery pass wraps up.
pub fn finalize_discovery(state: &DiscoveryState) {
    if state.is_exhausted() {
        log_info(
            "discovery",
            Some("discovery_done"),
            &[
                ("uid", LogFieldValue::Str(state.uid.clone())),
                (
                    "pages",
                    LogFieldValue::Int(state.total_pages_fetched as i64),
                ),
                (
                    "new_posts",
                    LogFieldValue::Int(state.total_new_posts as i64),
                ),
                (
                    "new_photos",
                    LogFieldValue::Int(state.total_new_photos as i64),
                ),
            ],
            &format!(
                "Discovery finished for {} ({}): {} page(s), {} post(s), {} photo(s).",
                state.uid,
                state.screen_name,
                state.total_pages_fetched,
                state.total_new_posts,
                state.total_new_photos,
            ),
        );
    } else if state.is_interrupted() {
        log_warn(
            "discovery",
            None,
            &[("uid", LogFieldValue::Str(state.uid.clone()))],
            &format!(
                "Discovery paused for {} at cursor {:?}.",
                state.uid, state.next_cursor
            ),
        );
    }
}

/// Run a discovery pass (optional failure retries + wall pagination + finalize) for one UID.
pub fn discover_uid_with_options(
    env: &DiscoveryEnv<'_>,
    uid: &str,
    screen_name: &str,
    stats: &mut SyncStats,
    pacer: Option<&mut AdaptivePacer>,
    max_pages: Option<u64>,
    retry_failures: bool,
) -> Result<DiscoveryState, SyncError> {
    let mut progress = open_discovery_state(env.db, uid, screen_name)?;
    if retry_failures {
        retry_discovery_failures(env, &mut progress)?;
    }
    if !progress.is_interrupted() {
        discover_pages(env, &mut progress, stats, pacer, max_pages)?;
    }
    finalize_discovery(&progress);
    Ok(progress)
}

/// Run a full discovery pass (retry failures + wall pagination + finalize) for one UID.
pub fn discover_uid(
    env: &DiscoveryEnv<'_>,
    uid: &str,
    screen_name: &str,
    stats: &mut SyncStats,
    pacer: Option<&mut AdaptivePacer>,
    max_pages: Option<u64>,
) -> Result<DiscoveryState, SyncError> {
    discover_uid_with_options(env, uid, screen_name, stats, pacer, max_pages, true)
}
