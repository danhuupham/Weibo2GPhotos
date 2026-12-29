//! Album-scoped selection, two-tier round-robin sliced backfill, adaptive freshness, and completion.

use std::collections::{HashMap, HashSet};

use w2g_core::logging::{
    LogFieldValue, LogLevel, log_debug, log_error, log_record, log_warn, with_log_context,
};
use w2g_core::pacing::AdaptivePacer;
use w2g_db::core::SyncDatabase;

use crate::discovery::feed::{
    FEED_MIN_COMPLETED_UIDS, FEED_RECONCILE_BUDGET_PER_PASS, FeedScanOutcome, FeedSessionCache,
    scan_latest_feed, select_reconcile_due_indices,
};
use crate::discovery::{DiscoveryEnv, discover_uid_with_options};
use crate::error::SyncError;
use crate::models::SyncStats;
use crate::ports::WeiboClientOps;
use crate::scheduler::state::{
    AlbumRunState, SyncRunContext, UidDiscoveryPhase, UidDiscoveryTrack,
};

/// Maximum pages crawled per turn for an uncompleted backfill UID before rotating round-robin.
pub const BACKFILL_SLICE_PAGES: u64 = 8;

const SECONDS_PER_DAY: f64 = 86_400.0;
const COALESCE_WINDOW_SECS: f64 = 14.0 * SECONDS_PER_DAY;
const TTL_RECENT_SECS: i64 = 30 * 60;
const TTL_MEDIUM_SECS: i64 = 2 * 3_600;
const TTL_QUIET_SECS: i64 = 6 * 3_600;
const TTL_DORMANT_SECS: i64 = 12 * 3_600;

/// Compute adaptive incremental wall-check TTL (seconds) from account recency and empty streak.
#[must_use]
pub fn adaptive_wall_ttl_secs(
    latest_posted_ts: Option<f64>,
    empty_streak: u32,
    now_secs: i64,
) -> i64 {
    let age_secs = latest_posted_ts.map(|ts| (now_secs as f64) - ts);
    if age_secs.is_some_and(|age| age <= 7.0 * SECONDS_PER_DAY) {
        TTL_RECENT_SECS
    } else if age_secs.is_some_and(|age| age <= 60.0 * SECONDS_PER_DAY) {
        TTL_MEDIUM_SECS
    } else if empty_streak >= 3 {
        TTL_DORMANT_SECS
    } else {
        TTL_QUIET_SECS
    }
}

/// Return `true` when `uid` is completed, failure-free, uncapped, live-paced, and within its adaptive TTL.
#[must_use]
pub fn should_skip_fresh_uid(
    db: &SyncDatabase,
    uid: &str,
    sleep_enabled: bool,
    max_wall_pages: Option<u64>,
    now_secs: i64,
) -> bool {
    if !sleep_enabled || max_wall_pages.is_some() {
        return false;
    }
    let Ok(user_state) = db.discovery.get_user_state(uid) else {
        return false;
    };
    if !user_state.discovery_finished() {
        return false;
    }
    let Some(last_checked) = user_state.last_checked_ts else {
        return false;
    };
    if db
        .discovery
        .count_discovery_failures(Some(uid))
        .unwrap_or(1)
        != 0
    {
        return false;
    }
    let latest_posted = db
        .discovery
        .get_latest_posted_ts(&[uid])
        .ok()
        .and_then(|m| m.get(uid).copied());
    let ttl = adaptive_wall_ttl_secs(latest_posted, user_state.empty_streak, now_secs);
    now_secs - last_checked < ttl
}

// Spread the weekly profile reads across accounts. Wall checkpoints bound the
// cadence without an extra request per tile, a timer, or a schema migration.
fn profile_week(uid: &str, timestamp: i64) -> i64 {
    const WEEK: i64 = 7 * 86_400;
    let offset = uid.parse::<i64>().unwrap_or_default().rem_euclid(WEEK);
    timestamp.saturating_sub(offset).div_euclid(WEEK)
}

fn fetch_screen_name(
    db: &SyncDatabase,
    weibo: &dyn WeiboClientOps,
    uid: &str,
    cached: &str,
) -> Result<String, SyncError> {
    let error = match weibo.get_user_by_uid(uid) {
        Ok(user) if user.id == uid && !user.screen_name.trim().is_empty() => {
            if user.screen_name != cached {
                db.discovery.set_user_screen_name(uid, &user.screen_name)?;
            }
            return Ok(user.screen_name);
        }
        Ok(_) => "response had no matching account and nonempty display name".to_owned(),
        Err(err) if err.is_login_required() && cached.is_empty() => {
            return Err(SyncError::LoginRequired(err.to_string()));
        }
        Err(err) => err.to_string(),
    };
    log_warn(
        "scheduler.rotation",
        None,
        &[("uid", LogFieldValue::Str(uid.to_owned()))],
        &format!("Could not verify profile name for UID {uid}: {error}"),
    );
    Ok(if cached.is_empty() { uid } else { cached }.to_owned())
}

/// Inputs evaluated to decide whether an account may switch to incremental catch-up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompletionCheck {
    pub discovery_completed: bool,
    pub discovery_phase: UidDiscoveryPhase,
    pub pending: i64,
    pub in_flight_posts: usize,
    pub discovery_failures: usize,
    pub failed_total: u64,
    pub max_wall_pages: Option<u64>,
    pub is_stopping: bool,
}

impl CompletionCheck {
    /// Return `true` only when discovery finished cleanly, no pending/in-flight/failed items remain,
    /// and the crawl was not page-capped or interrupted.
    #[must_use]
    pub const fn is_complete(&self) -> bool {
        self.discovery_completed
            && !matches!(
                self.discovery_phase,
                UidDiscoveryPhase::Interrupted | UidDiscoveryPhase::Failed
            )
            && self.pending == 0
            && self.in_flight_posts == 0
            && self.discovery_failures == 0
            && self.failed_total == 0
            && match self.max_wall_pages {
                Some(p) => p == 0,
                None => true,
            }
            && !self.is_stopping
    }
}

fn select_next_album_ranked(
    db: &SyncDatabase,
    albums: &[AlbumRunState],
    ctx: &SyncRunContext,
    skip_in_flight_batches: bool,
) -> Option<(usize, u32)> {
    let mut ranked: Vec<(usize, u32, u8, i64, bool, f64, u32)> = Vec::new();
    for (idx, st) in albums.iter().enumerate() {
        if !st.active || (skip_in_flight_batches && st.in_flight_batches > 0) {
            continue;
        }
        let head = match db.discovery.peek_album_pending_head_filtered(
            st.album_num,
            &[&st.attempted_posts, &st.in_flight_posts],
            ctx.pending_attempts_by_uid.as_ref(),
            Some(&st.uids),
        ) {
            Ok(Some(head)) => head,
            Ok(None) => continue,
            Err(err) => {
                // A DB error is not "no work": record an abort so the run
                // fails instead of finishing Ok with pending photos left.
                ctx.abort.record_fatal_abort(err.into());
                continue;
            }
        };
        let tier = u8::from(st.uploaded_count_cached > 0);
        let window = if head.posted_ts.is_finite() {
            (head.posted_ts / COALESCE_WINDOW_SECS).floor() as i64
        } else {
            i64::MIN
        };
        let warm = ctx.is_album_index_cached(&st.album_name);
        ranked.push((
            idx,
            head.photo_count,
            tier,
            window,
            warm,
            head.posted_ts,
            st.album_num,
        ));
    }

    ranked.sort_by(|a, b| {
        a.2.cmp(&b.2)
            .then_with(|| b.3.cmp(&a.3))
            .then_with(|| b.4.cmp(&a.4))
            .then_with(|| b.5.total_cmp(&a.5))
            .then_with(|| a.6.cmp(&b.6))
    });

    ranked.first().map(|c| (c.0, c.1))
}

/// Select the next eligible active album with `in_flight_batches == 0` and pending posts,
/// returning `(album_idx, head_photo_count)`.
///
/// Ranking order:
/// 1. Bootstrap boost: `uploaded_count_cached == 0` (`tier = 0`) before already-populated (`1`).
/// 2. 14-day coalescing window: `(head.posted_ts / 14d).floor()` DESC.
/// 3. Warm LRU affinity: resident in the 32-slot `AlbumHashIndex` cache first within the window.
/// 4. Exact `head.posted_ts` DESC, then `album_num` ASC.
#[must_use]
pub fn select_next_album_with_head(
    db: &SyncDatabase,
    albums: &[AlbumRunState],
    ctx: &SyncRunContext,
) -> Option<(usize, u32)> {
    select_next_album_ranked(db, albums, ctx, true)
}

/// Select the next eligible active album with unreserved pending posts for decoupled streaming
/// (allowing multiple post chunks of the same album to overlap in `ReadyPool` and upload).
#[must_use]
pub fn select_next_album_streaming(
    db: &SyncDatabase,
    albums: &[AlbumRunState],
    ctx: &SyncRunContext,
) -> Option<(usize, u32)> {
    select_next_album_ranked(db, albums, ctx, false)
}

/// Select the next eligible active album with `in_flight_batches == 0` and pending posts.
#[must_use]
pub fn select_next_album(
    db: &SyncDatabase,
    albums: &[AlbumRunState],
    ctx: &SyncRunContext,
) -> Option<usize> {
    select_next_album_with_head(db, albums, ctx).map(|(idx, _)| idx)
}

/// Emit `uid_done` summary and mark `full_sync_completed` when clean and uncapped.
pub fn finish_uid(
    db: &SyncDatabase,
    track: &mut UidDiscoveryTrack,
    upload_stats: &SyncStats,
    in_flight_posts: usize,
    max_wall_pages: Option<u64>,
    is_stopping: bool,
) {
    track.active = false;
    let mut combined_stats = track.stats.clone();
    combined_stats.merge(upload_stats);

    let user_state_res = db.discovery.get_user_state(&track.uid);
    let pending_res = db
        .discovery
        .count_pending_photos_for_uids(std::slice::from_ref(&track.uid));
    let failures_res = db.discovery.get_discovery_failure_ids(&track.uid);
    // Failed queries must never read as "zero pending / zero failures".
    let queries_ok = user_state_res.is_ok() && pending_res.is_ok() && failures_res.is_ok();
    let user_state = user_state_res.unwrap_or_default();
    let pending = pending_res.unwrap_or(0);
    let discovery_failures = failures_res.map_or(0, |v| v.len());

    let full_sync_marked = CompletionCheck {
        discovery_completed: user_state.discovery_finished(),
        discovery_phase: track.discovery_phase,
        pending,
        in_flight_posts,
        discovery_failures,
        failed_total: combined_stats.failed,
        max_wall_pages,
        is_stopping,
    }
    .is_complete();
    if full_sync_marked
        && queries_ok
        && !user_state.full_sync_completed
        && let Err(err) = db.discovery.mark_full_sync_completed(&track.uid)
    {
        log_warn(
            "scheduler.rotation",
            Some("mark_full_sync_completed_failed"),
            &[("uid", LogFieldValue::Str(track.uid.clone()))],
            &format!(
                "Could not mark uid {} full-sync completed: {err}",
                track.uid
            ),
        );
    }

    let rejected = combined_stats.rejected();
    let mut fields = vec![
        ("uid", LogFieldValue::Str(track.uid.clone())),
        ("screen_name", LogFieldValue::Str(track.screen_name.clone())),
        ("album", LogFieldValue::Str(track.album_name.clone())),
        (
            "checked",
            LogFieldValue::Int(combined_stats.posts_checked as i64),
        ),
        ("matched", LogFieldValue::Int(combined_stats.matched as i64)),
        (
            "uploaded",
            LogFieldValue::Int(combined_stats.uploaded as i64),
        ),
        (
            "duplicates",
            LogFieldValue::Int(combined_stats.duplicates as i64),
        ),
        ("rejected", LogFieldValue::Int(rejected as i64)),
        ("failed", LogFieldValue::Int(combined_stats.failed as i64)),
        ("pending", LogFieldValue::Int(pending)),
        (
            "discovery_failures",
            LogFieldValue::Int(discovery_failures as i64),
        ),
    ];
    if full_sync_marked {
        fields.push(("full_sync", LogFieldValue::Bool(true)));
    }
    log_record(
        LogLevel::Info,
        "scheduler.rotation",
        Some("uid_done"),
        &fields,
        "UID finished",
        true,
    );
}

fn discover_uid_slice(
    ctx: &SyncRunContext,
    env: &DiscoveryEnv<'_>,
    pacer: &mut AdaptivePacer,
    idx: usize,
    max_pages: Option<u64>,
    retry_failures: bool,
) -> bool {
    let (uid, album_name, screen_name) = ctx.with_discovery_tracks(|tracks| {
        let t = &tracks[idx];
        (t.uid.clone(), t.album_name.clone(), t.screen_name.clone())
    });

    let res = with_log_context(
        &[
            ("uid", LogFieldValue::Str(uid.clone())),
            ("album", LogFieldValue::Str(album_name)),
        ],
        || {
            let mut resolved_name = if screen_name.is_empty() {
                fetch_screen_name(&ctx.db, ctx.weibo.as_ref(), &uid, "")?
            } else {
                screen_name.clone()
            };
            let mut uid_stats = SyncStats::default();
            let discovered = discover_uid_with_options(
                env,
                &uid,
                &resolved_name,
                &mut uid_stats,
                Some(pacer),
                max_pages,
                retry_failures,
            )?;
            if !screen_name.is_empty()
                && discovered.is_exhausted()
                && discovered.previous_wall_check.is_some_and(|last| {
                    profile_week(&uid, last)
                        < profile_week(&uid, jiff::Timestamp::now().as_second())
                })
                && !ctx.abort.should_abort()
            {
                pacer.wait("Weibo profile");
                if !ctx.abort.should_abort() {
                    resolved_name =
                        fetch_screen_name(&ctx.db, ctx.weibo.as_ref(), &uid, &screen_name)?;
                }
            }
            Ok::<_, SyncError>((discovered, uid_stats, resolved_name))
        },
    );

    match res {
        Ok((discovered, uid_stats, resolved_name)) => {
            ctx.merge_stats(&uid_stats);
            let finished = ctx.with_discovery_tracks_mut(|tracks| {
                let Some(t) = tracks.get_mut(idx) else {
                    return true;
                };
                t.screen_name = resolved_name;
                t.pages_fetched_this_pass += discovered.total_pages_fetched;
                t.stats.merge(&uid_stats);
                if discovered.is_interrupted() {
                    t.discovery_phase = UidDiscoveryPhase::Interrupted;
                    false
                } else if discovered.is_exhausted()
                    || ctx
                        .max_wall_pages
                        .is_some_and(|limit| t.pages_fetched_this_pass >= limit)
                {
                    t.discovery_phase = UidDiscoveryPhase::Completed;
                    true
                } else {
                    false
                }
            });
            if finished {
                ctx.activity.mark_uid_discovered();
            }
            ctx.notify_work_ready();
            !discovered.is_interrupted()
        }
        Err(err @ SyncError::LoginRequired(_)) => {
            log_error(
                "scheduler.rotation",
                Some("login_required"),
                &[("uid", LogFieldValue::Str(uid))],
                &err.to_string(),
            );
            ctx.abort.record_fatal_abort(err);
            false
        }
        Err(SyncError::Interrupted(_)) => {
            ctx.with_discovery_tracks_mut(|tracks| {
                if let Some(t) = tracks.get_mut(idx) {
                    t.discovery_phase = UidDiscoveryPhase::Interrupted;
                }
            });
            ctx.notify_work_ready();
            false
        }
        Err(err) => {
            log_warn(
                "scheduler.rotation",
                None,
                &[("uid", LogFieldValue::Str(uid))],
                &format!("Discovery failed for UID: {err}"),
            );
            ctx.with_discovery_tracks_mut(|tracks| {
                if let Some(t) = tracks.get_mut(idx) {
                    t.discovery_phase = UidDiscoveryPhase::Failed;
                }
            });
            ctx.activity.mark_uid_discovered();
            ctx.notify_work_ready();
            true
        }
    }
}

fn partition_discovery_tiers(ctx: &SyncRunContext) -> (Vec<usize>, Vec<usize>) {
    let pending: Vec<(usize, String)> = ctx.with_discovery_tracks(|tracks| {
        tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| t.active && t.discovery_phase == UidDiscoveryPhase::Pending)
            .map(|(i, t)| (i, t.uid.clone()))
            .collect()
    });
    let mut completed_tier = Vec::new();
    let mut backfill_tier = Vec::new();
    for (idx, uid) in pending {
        let done = ctx
            .db
            .discovery
            .get_user_state(&uid)
            .is_ok_and(|u| u.discovery_finished());
        if done {
            completed_tier.push(idx);
        } else {
            backfill_tier.push(idx);
        }
    }
    (completed_tier, backfill_tier)
}

fn run_completed_tier_walls(
    ctx: &SyncRunContext,
    env: &DiscoveryEnv<'_>,
    pacer: &mut AdaptivePacer,
    indices: &[usize],
) {
    for &idx in indices {
        if ctx.abort.should_abort() {
            break;
        }
        let uid = ctx.with_discovery_tracks(|tracks| tracks[idx].uid.clone());
        let now_secs = jiff::Timestamp::now().as_second();
        if should_skip_fresh_uid(
            &ctx.db,
            &uid,
            env.sleep_enabled,
            ctx.max_wall_pages,
            now_secs,
        ) {
            ctx.with_discovery_tracks_mut(|tracks| {
                if let Some(t) = tracks.get_mut(idx) {
                    t.discovery_phase = UidDiscoveryPhase::Completed;
                }
            });
            ctx.activity.mark_uid_discovered();
            ctx.notify_work_ready();
            continue;
        }
        if !discover_uid_slice(ctx, env, pacer, idx, ctx.max_wall_pages, true) {
            break;
        }
    }
}

fn map_dirty_indices(
    ctx: &SyncRunContext,
    indices: &[usize],
    dirty_uids: &[String],
) -> (Vec<usize>, HashSet<usize>) {
    let by_uid: HashMap<String, usize> = ctx.with_discovery_tracks(|tracks| {
        indices
            .iter()
            .filter_map(|&idx| tracks.get(idx).map(|t| (t.uid.clone(), idx)))
            .collect()
    });
    let mut ordered = Vec::new();
    let mut seen = HashSet::new();
    for uid in dirty_uids {
        if let Some(&idx) = by_uid.get(uid)
            && seen.insert(idx)
        {
            ordered.push(idx);
        }
    }
    (ordered, seen)
}

fn run_dirty_feed_uids(
    ctx: &SyncRunContext,
    env: &DiscoveryEnv<'_>,
    pacer: &mut AdaptivePacer,
    dirty_indices: &[usize],
) -> bool {
    for &idx in dirty_indices {
        if ctx.abort.should_abort() {
            return false;
        }
        if !discover_uid_slice(ctx, env, pacer, idx, ctx.max_wall_pages, true) {
            return false;
        }
    }
    !ctx.abort.should_abort()
}

fn all_tracks_completed(ctx: &SyncRunContext, indices: &[usize]) -> bool {
    !ctx.abort.should_abort()
        && ctx.with_discovery_tracks(|tracks| {
            indices.iter().all(|&idx| {
                tracks
                    .get(idx)
                    .is_some_and(|t| t.discovery_phase == UidDiscoveryPhase::Completed)
            })
        })
}

fn commit_feed_watermark_if_ready(ctx: &SyncRunContext, outcome: &FeedScanOutcome) {
    if let (Some(gid), Some((wm_id, wm_ts))) = (outcome.group_id_num, outcome.newest_watermark)
        && let Err(err) = ctx.db.discovery.set_feed_watermark(gid, wm_id, wm_ts)
    {
        log_warn(
            "scheduler.rotation",
            Some("feed_watermark_save_failed"),
            &[],
            &format!("Could not persist feed watermark: {err}"),
        );
    }
}

fn mark_tracks_completed_by_feed(ctx: &SyncRunContext, indices: &[usize]) {
    if indices.is_empty() {
        return;
    }
    ctx.with_discovery_tracks_mut(|tracks| {
        for &idx in indices {
            if let Some(t) = tracks.get_mut(idx) {
                t.discovery_phase = UidDiscoveryPhase::Completed;
            }
        }
    });
    for _ in indices {
        ctx.activity.mark_uid_discovered();
    }
    ctx.notify_work_ready();
}

fn handle_completed_feed_gap_free(
    ctx: &SyncRunContext,
    env: &DiscoveryEnv<'_>,
    pacer: &mut AdaptivePacer,
    indices: &[usize],
    outcome: &FeedScanOutcome,
) {
    let (dirty_indices, dirty_set) = map_dirty_indices(ctx, indices, &outcome.dirty_uids);
    let dirty_ok = run_dirty_feed_uids(ctx, env, pacer, &dirty_indices);
    if dirty_ok && all_tracks_completed(ctx, &dirty_indices) {
        commit_feed_watermark_if_ready(ctx, outcome);
    }
    if !dirty_ok || ctx.abort.should_abort() {
        return;
    }

    let mut must_wall = Vec::new();
    let mut reconcile_candidates: Vec<(usize, String)> = Vec::new();
    let remaining_uids: Vec<(usize, String)> = ctx.with_discovery_tracks(|tracks| {
        indices
            .iter()
            .filter(|idx| !dirty_set.contains(idx))
            .filter_map(|&idx| tracks.get(idx).map(|t| (idx, t.uid.clone())))
            .collect()
    });
    for (idx, uid) in remaining_uids {
        let has_failures = ctx
            .db
            .discovery
            .count_discovery_failures(Some(&uid))
            .unwrap_or(1)
            != 0;
        if !outcome.followed_uids.contains(&uid) || has_failures {
            must_wall.push(idx);
        } else {
            reconcile_candidates.push((idx, uid));
        }
    }

    run_completed_tier_walls(ctx, env, pacer, &must_wall);
    if ctx.abort.should_abort() {
        return;
    }

    let now_secs = jiff::Timestamp::now().as_second();
    let due_reconcile = select_reconcile_due_indices(
        &ctx.db,
        &reconcile_candidates,
        ctx.feed_discovery.reconcile_hours,
        FEED_RECONCILE_BUDGET_PER_PASS,
        now_secs,
    );
    let due_set: HashSet<usize> = due_reconcile.iter().copied().collect();
    for idx in due_reconcile {
        if ctx.abort.should_abort()
            || !discover_uid_slice(ctx, env, pacer, idx, ctx.max_wall_pages, true)
        {
            break;
        }
    }
    if ctx.abort.should_abort() {
        return;
    }

    let skipped_by_feed: Vec<usize> = reconcile_candidates
        .into_iter()
        .filter(|(idx, _)| !due_set.contains(idx))
        .map(|(idx, _)| idx)
        .collect();
    mark_tracks_completed_by_feed(ctx, &skipped_by_feed);
}

fn can_commit_fallback_watermark(
    ctx: &SyncRunContext,
    indices: &[usize],
    dirty_indices: &[usize],
) -> bool {
    if ctx.abort.should_abort() || !all_tracks_completed(ctx, dirty_indices) {
        return false;
    }
    ctx.with_discovery_tracks(|tracks| {
        let mut failed = 0_usize;
        for &idx in indices {
            match tracks.get(idx).map(|t| t.discovery_phase) {
                Some(UidDiscoveryPhase::Completed) => {}
                Some(UidDiscoveryPhase::Failed) => failed += 1,
                _ => return false,
            }
        }
        failed * 10 <= indices.len()
    })
}

fn handle_completed_feed_fallback(
    ctx: &SyncRunContext,
    env: &DiscoveryEnv<'_>,
    pacer: &mut AdaptivePacer,
    indices: &[usize],
    outcome: &FeedScanOutcome,
) {
    let (dirty_indices, dirty_set) = map_dirty_indices(ctx, indices, &outcome.dirty_uids);
    if !run_dirty_feed_uids(ctx, env, pacer, &dirty_indices) {
        return;
    }
    let remaining: Vec<usize> = indices
        .iter()
        .copied()
        .filter(|idx| !dirty_set.contains(idx))
        .collect();
    run_completed_tier_walls(ctx, env, pacer, &remaining);
    if can_commit_fallback_watermark(ctx, indices, &dirty_indices) {
        commit_feed_watermark_if_ready(ctx, outcome);
    }
}

/// Execute completed-tier discovery via hybrid fast-feed trigger discovery or per-UID walls.
pub fn run_completed_tier(
    ctx: &SyncRunContext,
    env: &DiscoveryEnv<'_>,
    pacer: &mut AdaptivePacer,
    indices: &[usize],
    feed_cache: &mut FeedSessionCache,
) {
    if indices.is_empty() {
        return;
    }
    let eligible = ctx.feed_discovery.enabled
        && !ctx.scoped_run
        && ctx.max_wall_pages.is_none()
        && ctx.weibo.supports_feed_discovery()
        && indices.len() >= FEED_MIN_COMPLETED_UIDS;
    if !eligible {
        run_completed_tier_walls(ctx, env, pacer, indices);
        return;
    }

    let completed_uid_set: HashSet<String> = ctx.with_discovery_tracks(|tracks| {
        indices
            .iter()
            .filter_map(|&idx| tracks.get(idx).map(|t| t.uid.clone()))
            .collect()
    });
    let mut feed_stats = SyncStats::default();
    let scan_res = scan_latest_feed(
        env,
        &ctx.feed_discovery,
        &completed_uid_set,
        &mut feed_stats,
        Some(pacer),
        feed_cache,
    );
    ctx.merge_stats(&feed_stats);

    match scan_res {
        Ok(Some(outcome)) if outcome.reached_watermark => {
            handle_completed_feed_gap_free(ctx, env, pacer, indices, &outcome);
        }
        Ok(Some(outcome)) => {
            handle_completed_feed_fallback(ctx, env, pacer, indices, &outcome);
        }
        Ok(None) => run_completed_tier_walls(ctx, env, pacer, indices),
        Err(err @ SyncError::LoginRequired(_)) => {
            log_error(
                "scheduler.rotation",
                Some("login_required"),
                &[],
                &err.to_string(),
            );
            ctx.abort.record_fatal_abort(err);
        }
        Err(SyncError::Interrupted(_)) => {}
        Err(err) => {
            log_warn(
                "scheduler.rotation",
                Some("feed_scan_error"),
                &[],
                &format!("Feed discovery failed; falling back to walls: {err}"),
            );
            run_completed_tier_walls(ctx, env, pacer, indices);
        }
    }
}

fn run_backfill_tier_round_robin(
    ctx: &SyncRunContext,
    env: &DiscoveryEnv<'_>,
    pacer: &mut AdaptivePacer,
    mut indices: Vec<usize>,
) {
    while !indices.is_empty() && !ctx.abort.should_abort() {
        for &idx in &indices {
            if ctx.abort.should_abort() {
                break;
            }
            let pages_so_far = ctx.with_discovery_tracks(|t| t[idx].pages_fetched_this_pass);
            let remaining = ctx
                .max_wall_pages
                .map(|limit| limit.saturating_sub(pages_so_far));
            let slice_limit =
                remaining.map_or(BACKFILL_SLICE_PAGES, |r| r.min(BACKFILL_SLICE_PAGES));
            let retry_failures = pages_so_far == 0;
            if !discover_uid_slice(ctx, env, pacer, idx, Some(slice_limit), retry_failures) {
                break;
            }
        }
        ctx.with_discovery_tracks(|tracks| {
            indices.retain(|&idx| {
                tracks
                    .get(idx)
                    .is_some_and(|t| t.active && t.discovery_phase == UidDiscoveryPhase::Pending)
            });
        });
    }
}

/// Run sequential two-tier Weibo discovery (8-page sliced backfill first, then completed catch-up).
pub fn run_discovery_worker(ctx: &SyncRunContext, wall_page_delay: f64) {
    let sleep_enabled = wall_page_delay > 0.0;
    let mut pacer = AdaptivePacer::new(wall_page_delay, Some(ctx.abort.stop_event().clone()));
    let notify_page = |_uid: &str, _new_photos: usize| {
        ctx.notify_work_ready();
    };
    let env = DiscoveryEnv {
        db: &ctx.db,
        weibo: ctx.weibo.as_ref(),
        stop_event: Some(ctx.abort.stop_event()),
        on_page_committed: Some(&notify_page),
        sleep_enabled,
    };

    let mut feed_cache = FeedSessionCache::default();
    let (completed_tier, backfill_tier) = partition_discovery_tiers(ctx);
    let total = completed_tier.len() + backfill_tier.len();
    if total > 0 {
        ctx.activity.start_discovery(total);
        // Backfill new UIDs first: a slow completed tier must not starve newly added albums.
        run_backfill_tier_round_robin(ctx, &env, &mut pacer, backfill_tier);
        if !ctx.abort.should_abort() {
            run_completed_tier(ctx, &env, &mut pacer, &completed_tier, &mut feed_cache);
        }
        ctx.activity.finish_discovery();
    }
    ctx.notify_work_ready();
    log_debug("scheduler.rotation", None, &[], "Discovery worker stopped.");
}
