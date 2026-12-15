//! Hybrid Fast-Feed Trigger Discovery (`最新微博` via `friendstimeline` / `groupstimeline`),
//! `followContent` follow-coverage filtering, and slow periodic wall reconciliation.

use std::collections::HashSet;

use w2g_core::config_profiles::DiscoveryConfig;
use w2g_core::constants::{DEFAULT_FEED_RECONCILE_HOURS, DEFAULT_MAX_FEED_PAGES};
use w2g_core::logging::{LogFieldValue, log_debug, log_info, log_warn};
use w2g_core::pacing::{AdaptivePacer, RETRY_WEIBO_WALL, retry_with_sleeper};
use w2g_core::shutdown::StopEvent;
use w2g_db::core::SyncDatabase;
use w2g_db::{DbError, FeedWatermark};
use w2g_weibo::feed::select_latest_weibo_group;
use w2g_weibo::models::{FeedGroup, FeedPostSummary, FeedTimelinePage, WeiboError};

use crate::discovery::{DiscoveryEnv, map_weibo_retry_err, sleep_for_discovery};
use crate::error::SyncError;
use crate::models::SyncStats;
use crate::ports::WeiboClientOps;

/// Page size requested from `friendstimeline` / `groupstimeline`.
pub const FEED_PAGE_SIZE: usize = 25;
/// Minimum completed UIDs required before fast-feed trigger discovery activates.
pub const FEED_MIN_COMPLETED_UIDS: usize = 10;
/// Temporal safety margin (seconds) below the saved watermark timestamp before terminating scan.
pub const WATERMARK_SAFETY_MARGIN_SECS: i64 = 600;
/// Number of consecutive/total non-pinned posts at or below watermark ID needed to confirm closure.
pub const WATERMARK_CONFIRM_POSTS: usize = 2;
/// Maximum number of due UIDs reconciled via `getImageWall` per initial sync pass.
pub const FEED_RECONCILE_BUDGET_PER_PASS: usize = 25;

const SECONDS_PER_HOUR: i64 = 3_600;
const SECONDS_PER_DAY: f64 = 86_400.0;

/// Runtime configuration controlling hybrid fast-feed trigger discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedDiscoveryConfig {
    pub enabled: bool,
    pub group_id: String,
    pub max_feed_pages: u32,
    pub reconcile_hours: u32,
}

impl Default for FeedDiscoveryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            group_id: String::new(),
            max_feed_pages: DEFAULT_MAX_FEED_PAGES,
            reconcile_hours: DEFAULT_FEED_RECONCILE_HOURS,
        }
    }
}

impl FeedDiscoveryConfig {
    /// Construct a [`FeedDiscoveryConfig`] from `[discovery]` settings in `config.toml`.
    #[must_use]
    pub fn from_discovery_config(cfg: &DiscoveryConfig) -> Self {
        Self {
            enabled: cfg.feed_discovery,
            group_id: cfg.feed_group_id.trim().to_owned(),
            max_feed_pages: DEFAULT_MAX_FEED_PAGES,
            reconcile_hours: DEFAULT_FEED_RECONCILE_HOURS,
        }
    }
}

/// Per-run session cache reusing resolved feed group ID and followed UID set.
#[derive(Debug, Default)]
pub struct FeedSessionCache {
    pub resolved_group_id: Option<String>,
    pub followed_uids: Option<HashSet<String>>,
}

/// Result of scanning the chronological Weibo feed up to the persisted watermark or page cap.
#[derive(Debug, Clone)]
pub struct FeedScanOutcome {
    pub group_id: String,
    pub group_id_num: Option<i64>,
    pub pages_fetched: u64,
    pub posts_scanned: usize,
    pub dirty_uids: Vec<String>,
    pub followed_uids: HashSet<String>,
    pub newest_watermark: Option<(i64, i64)>,
    pub reached_watermark: bool,
    pub seeded_only: bool,
}

/// Compute adaptive slow-reconciliation wall TTL (seconds) for an account monitored via fast-feed.
#[must_use]
pub fn reconcile_wall_ttl_secs(
    latest_posted_ts: Option<f64>,
    empty_streak: u32,
    base_hours: u32,
    now_secs: i64,
) -> i64 {
    let base = i64::from(base_hours.max(1)) * SECONDS_PER_HOUR;
    let age_secs = latest_posted_ts.map(|ts| (now_secs as f64) - ts);
    if age_secs.is_some_and(|age| age <= 7.0 * SECONDS_PER_DAY) {
        base
    } else if age_secs.is_some_and(|age| age <= 60.0 * SECONDS_PER_DAY) {
        base * 2
    } else if empty_streak >= 3 {
        base * 7
    } else {
        base * 3
    }
}

/// Select up to `budget` oldest-checked candidate track indices whose reconciliation TTL has expired.
#[must_use]
pub fn select_reconcile_due_indices(
    db: &SyncDatabase,
    candidates: &[(usize, String)],
    base_hours: u32,
    budget: usize,
    now_secs: i64,
) -> Vec<usize> {
    if budget == 0 || candidates.is_empty() {
        return Vec::new();
    }
    let uid_refs: Vec<&str> = candidates.iter().map(|(_, u)| u.as_str()).collect();
    let latest_map = db
        .discovery
        .get_latest_posted_ts(&uid_refs)
        .unwrap_or_default();

    let mut due: Vec<(i64, usize)> = Vec::new();
    for (idx, uid) in candidates {
        let Ok(user_state) = db.discovery.get_user_state(uid) else {
            due.push((i64::MIN, *idx));
            continue;
        };
        let Some(last_checked) = user_state.last_checked_ts else {
            due.push((i64::MIN, *idx));
            continue;
        };
        let ttl = reconcile_wall_ttl_secs(
            latest_map.get(uid).copied(),
            user_state.empty_streak,
            base_hours,
            now_secs,
        );
        if now_secs - last_checked >= ttl {
            due.push((last_checked, *idx));
        }
    }

    due.sort_by_key(|&(checked_ts, idx)| (checked_ts, idx));
    due.truncate(budget);
    due.into_iter().map(|(_, idx)| idx).collect()
}

fn fetch_feed_groups_with_client(
    weibo: &dyn WeiboClientOps,
    stop_event: Option<&StopEvent>,
    sleep_enabled: bool,
) -> Result<Vec<FeedGroup>, SyncError> {
    retry_with_sleeper(
        || weibo.get_feed_groups(),
        RETRY_WEIBO_WALL,
        WeiboError::is_permanent_wall_error,
        "Weibo allGroups",
        stop_event,
        false,
        |delay, stop| sleep_for_discovery(sleep_enabled, delay, stop),
    )
    .map_err(|err| map_weibo_retry_err(err, "Feed groups interrupted"))
}

fn fetch_feed_page_with_client(
    weibo: &dyn WeiboClientOps,
    list_id: &str,
    max_id: Option<&str>,
    stop_event: Option<&StopEvent>,
    sleep_enabled: bool,
) -> Result<FeedTimelinePage, SyncError> {
    let label = format!("Feed timeline list_id={list_id} max_id={max_id:?}");
    retry_with_sleeper(
        || weibo.get_group_timeline(list_id, max_id, FEED_PAGE_SIZE),
        RETRY_WEIBO_WALL,
        WeiboError::is_permanent_wall_error,
        &label,
        stop_event,
        false,
        |delay, stop| sleep_for_discovery(sleep_enabled, delay, stop),
    )
    .map_err(|err| map_weibo_retry_err(err, "Feed timeline interrupted"))
}

pub(crate) fn resolve_latest_group_id(
    weibo: &dyn WeiboClientOps,
    cfg: &FeedDiscoveryConfig,
    cached_group_id: &mut Option<String>,
    stop_event: Option<&StopEvent>,
    sleep_enabled: bool,
    fallback_on_error: bool,
) -> Result<Option<String>, SyncError> {
    if let Some(ref gid) = *cached_group_id {
        return Ok(Some(gid.clone()));
    }
    let explicit = cfg.group_id.trim();
    if !explicit.is_empty() {
        let gid = explicit.to_owned();
        *cached_group_id = Some(gid.clone());
        return Ok(Some(gid));
    }
    let groups = match fetch_feed_groups_with_client(weibo, stop_event, sleep_enabled) {
        Ok(g) => g,
        Err(err @ (SyncError::LoginRequired(_) | SyncError::Interrupted(_))) => return Err(err),
        Err(err) if fallback_on_error => {
            log_warn(
                "discovery.feed",
                Some("feed_groups_failed"),
                &[],
                &format!("Could not fetch Weibo feed groups; falling back to walls: {err}"),
            );
            return Ok(None);
        }
        Err(err) => return Err(err),
    };
    let Some(latest) = select_latest_weibo_group(&groups) else {
        log_warn(
            "discovery.feed",
            Some("feed_group_missing"),
            &[],
            "Could not find '最新微博' group in allGroups.",
        );
        return Ok(None);
    };
    let gid = latest.list_id.clone();
    *cached_group_id = Some(gid.clone());
    Ok(Some(gid))
}

pub(crate) struct FeedTimelineScanRequest<'a> {
    pub weibo: &'a dyn WeiboClientOps,
    pub group_id: &'a str,
    pub max_feed_pages: u32,
    pub target_uids: &'a HashSet<String>,
    pub valid_watermark: Option<FeedWatermark>,
    pub stop_event: Option<&'a StopEvent>,
    pub sleep_enabled: bool,
    pub continue_on_page_error: bool,
    pub pace_first_page: bool,
}

#[derive(Debug, Default)]
pub(crate) struct FeedTimelineScanOutcome {
    pub pages_fetched: u64,
    pub posts_scanned: usize,
    pub newest_watermark: Option<(i64, i64)>,
    pub reached_watermark: bool,
    pub seeded_only: bool,
}

fn scan_timeline_items<K, M>(
    items: &[FeedPostSummary],
    target_uids: &HashSet<String>,
    valid_watermark: Option<FeedWatermark>,
    at_or_before_wm_count: &mut usize,
    outcome: &mut FeedTimelineScanOutcome,
    is_post_known: &mut K,
    on_new_post: &mut M,
) -> Result<(), SyncError>
where
    K: FnMut(&str, &str) -> Result<bool, DbError>,
    M: FnMut(&FeedPostSummary),
{
    for item in items {
        outcome.posts_scanned += 1;
        if !item.is_pinned_or_promoted
            && let (Some(nid), Some(ts)) = (item.numeric_id, item.created_ts)
            && outcome
                .newest_watermark
                .is_none_or(|(prev_id, _)| nid > prev_id)
        {
            outcome.newest_watermark = Some((nid, ts));
        }

        if item.is_original
            && item.has_photos
            && target_uids.contains(&item.uid)
            && !is_post_known(&item.uid, &item.post_id)?
        {
            on_new_post(item);
        }

        if let Some(wm) = valid_watermark
            && !item.is_pinned_or_promoted
        {
            let past_id = item.numeric_id.is_some_and(|nid| nid <= wm.post_id);
            let past_time = item
                .created_ts
                .is_some_and(|ts| ts <= wm.posted_ts - WATERMARK_SAFETY_MARGIN_SECS);
            if past_id || past_time {
                *at_or_before_wm_count += 1;
                if *at_or_before_wm_count >= WATERMARK_CONFIRM_POSTS {
                    outcome.reached_watermark = true;
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn scan_feed_timeline<K, M>(
    req: &FeedTimelineScanRequest<'_>,
    mut pacer: Option<&mut AdaptivePacer>,
    mut is_post_known: K,
    mut on_new_post: M,
) -> Result<FeedTimelineScanOutcome, SyncError>
where
    K: FnMut(&str, &str) -> Result<bool, DbError>,
    M: FnMut(&FeedPostSummary),
{
    let mut outcome = FeedTimelineScanOutcome::default();
    let mut cursor: Option<String> = None;
    let mut at_or_before_wm_count: usize = 0;

    for page_idx in 0..req.max_feed_pages.max(1) {
        if req.stop_event.is_some_and(StopEvent::is_set) {
            return Err(SyncError::Interrupted(
                "Feed discovery interrupted".to_owned(),
            ));
        }
        if (page_idx > 0 || req.pace_first_page)
            && let Some(p) = pacer.as_deref_mut()
        {
            p.wait("Weibo latest feed");
            if req.stop_event.is_some_and(StopEvent::is_set) {
                return Err(SyncError::Interrupted(
                    "Feed discovery interrupted".to_owned(),
                ));
            }
        }

        let page = match fetch_feed_page_with_client(
            req.weibo,
            req.group_id,
            cursor.as_deref(),
            req.stop_event,
            req.sleep_enabled,
        ) {
            Ok(p) => p,
            Err(err @ (SyncError::LoginRequired(_) | SyncError::Interrupted(_))) => {
                return Err(err);
            }
            Err(err) if req.continue_on_page_error => {
                log_warn(
                    "discovery.feed",
                    Some("feed_page_failed"),
                    &[("group_id", LogFieldValue::Str(req.group_id.to_owned()))],
                    &format!("Feed scan failed; falling back to walls: {err}"),
                );
                outcome.reached_watermark = false;
                break;
            }
            Err(err) => return Err(err),
        };

        outcome.pages_fetched += 1;
        scan_timeline_items(
            &page.items,
            req.target_uids,
            req.valid_watermark,
            &mut at_or_before_wm_count,
            &mut outcome,
            &mut is_post_known,
            &mut on_new_post,
        )?;

        if req.valid_watermark.is_none() {
            outcome.seeded_only = true;
            outcome.reached_watermark = false;
            break;
        }
        if outcome.reached_watermark {
            break;
        }
        cursor = page.next_max_id;
        if cursor.is_none() {
            if at_or_before_wm_count >= 1 {
                outcome.reached_watermark = true;
            }
            break;
        }
    }

    Ok(outcome)
}

fn resolve_followed_uids(
    env: &DiscoveryEnv<'_>,
    completed_uid_set: &HashSet<String>,
    cache: &mut FeedSessionCache,
) -> Result<Option<HashSet<String>>, SyncError> {
    if let Some(ref cached) = cache.followed_uids {
        return Ok(Some(cached.clone()));
    }
    let followed = match env
        .weibo
        .fetch_followed_uids(completed_uid_set, env.stop_event)
    {
        Ok(set) => set,
        Err(err) if err.is_login_required() => {
            return Err(SyncError::LoginRequired(err.to_string()));
        }
        Err(err) => {
            log_warn(
                "discovery.feed",
                Some("follow_content_failed"),
                &[],
                &format!("Could not fetch followed UID list; falling back to walls: {err}"),
            );
            return Ok(None);
        }
    };
    if env.stop_event.is_some_and(StopEvent::is_set) {
        return Err(SyncError::Interrupted(
            "Follow list fetch interrupted".to_owned(),
        ));
    }
    if followed.is_empty() {
        log_debug(
            "discovery.feed",
            Some("follow_content_empty"),
            &[],
            "followContent returned no followed UIDs; falling back to walls.",
        );
        return Ok(None);
    }
    cache.followed_uids = Some(followed.clone());
    Ok(Some(followed))
}

fn log_feed_scan_done(outcome: &FeedScanOutcome) {
    let pages_i64 = i64::try_from(outcome.pages_fetched).unwrap_or(i64::MAX);
    let posts_i64 = i64::try_from(outcome.posts_scanned).unwrap_or(i64::MAX);
    let dirty_i64 = i64::try_from(outcome.dirty_uids.len()).unwrap_or(i64::MAX);
    let followed_i64 = i64::try_from(outcome.followed_uids.len()).unwrap_or(i64::MAX);
    log_info(
        "discovery.feed",
        Some("feed_scan_done"),
        &[
            ("group_id", LogFieldValue::Str(outcome.group_id.clone())),
            ("pages", LogFieldValue::Int(pages_i64)),
            ("posts", LogFieldValue::Int(posts_i64)),
            ("dirty_uids", LogFieldValue::Int(dirty_i64)),
            ("followed", LogFieldValue::Int(followed_i64)),
            (
                "reached_watermark",
                LogFieldValue::Bool(outcome.reached_watermark),
            ),
            ("seeded_only", LogFieldValue::Bool(outcome.seeded_only)),
        ],
        &format!(
            "Feed scan finished: {} page(s), {} post(s), {} dirty UID(s) (reached_watermark={}).",
            outcome.pages_fetched,
            outcome.posts_scanned,
            outcome.dirty_uids.len(),
            outcome.reached_watermark,
        ),
    );
}

/// Scan chronological feed pages until hitting the persisted watermark, seeding page 1,
/// or exhausting `cfg.max_feed_pages`.
pub fn scan_latest_feed(
    env: &DiscoveryEnv<'_>,
    cfg: &FeedDiscoveryConfig,
    completed_uid_set: &HashSet<String>,
    stats: &mut SyncStats,
    pacer: Option<&mut AdaptivePacer>,
    cache: &mut FeedSessionCache,
) -> Result<Option<FeedScanOutcome>, SyncError> {
    if env.stop_event.is_some_and(StopEvent::is_set) {
        return Err(SyncError::Interrupted(
            "Feed discovery interrupted".to_owned(),
        ));
    }
    let Some(group_id) = resolve_latest_group_id(
        env.weibo,
        cfg,
        &mut cache.resolved_group_id,
        env.stop_event,
        env.sleep_enabled,
        true,
    )?
    else {
        return Ok(None);
    };
    let Some(followed_uids) = resolve_followed_uids(env, completed_uid_set, cache)? else {
        return Ok(None);
    };
    let group_id_num = group_id.parse::<i64>().ok().filter(|&n| n > 0);
    let valid_watermark = env
        .db
        .discovery
        .get_feed_watermark()?
        .filter(|wm| group_id_num == Some(wm.group_id));

    let mut dirty_uids = Vec::new();
    let mut dirty_set = HashSet::new();
    let scan = scan_feed_timeline(
        &FeedTimelineScanRequest {
            weibo: env.weibo,
            group_id: &group_id,
            max_feed_pages: cfg.max_feed_pages,
            target_uids: completed_uid_set,
            valid_watermark,
            stop_event: env.stop_event,
            sleep_enabled: env.sleep_enabled,
            continue_on_page_error: true,
            pace_first_page: true,
        },
        pacer,
        |uid, post_id| env.db.discovery.is_post_known(uid, post_id),
        |item| {
            if dirty_set.insert(item.uid.clone()) {
                dirty_uids.push(item.uid.clone());
            }
        },
    )?;

    stats.wall_pages += scan.pages_fetched;
    let outcome = FeedScanOutcome {
        group_id,
        group_id_num,
        pages_fetched: scan.pages_fetched,
        posts_scanned: scan.posts_scanned,
        dirty_uids,
        followed_uids,
        newest_watermark: scan.newest_watermark,
        reached_watermark: scan.reached_watermark,
        seeded_only: scan.seeded_only,
    };
    log_feed_scan_done(&outcome);
    Ok(Some(outcome))
}
