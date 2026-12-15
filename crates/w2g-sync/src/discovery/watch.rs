//! Lightweight Live Feed Watch polling, direct post-detail hydration, and non-cursor queue commits.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use w2g_core::logging::{LogFieldValue, log_debug, log_warn};
use w2g_core::models::PostStatus;
use w2g_core::pacing::AdaptivePacer;
use w2g_core::shutdown::StopEvent;
use w2g_db::core::SyncDatabase;
use w2g_db::records::{PendingPhoto, PostRecord};
use w2g_db::{DbError, FeedWatermark};

use crate::discovery::feed::{
    FeedDiscoveryConfig, FeedTimelineScanRequest, resolve_latest_group_id, scan_feed_timeline,
};
use crate::discovery::{
    fetch_post_detail_with_client, pending_from_post, post_fetch_jitter, post_record_from_post,
};
use crate::error::SyncError;
use crate::ports::WeiboClientOps;

/// Minimal reference to an unseen photo post discovered in the chronological Weibo feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchPollPost {
    pub uid: String,
    pub post_id: String,
}

/// Inputs required to poll the chronological Weibo feed without touching `followContent` or `SyncDatabase`.
pub struct WatchPollRequest<'a> {
    pub weibo: &'a dyn WeiboClientOps,
    pub cfg: &'a FeedDiscoveryConfig,
    pub configured_uids: &'a HashSet<String>,
    pub watermark: Option<FeedWatermark>,
    pub stop_event: Option<&'a StopEvent>,
    pub sleep_enabled: bool,
    pub wall_page_delay: f64,
}

impl std::fmt::Debug for WatchPollRequest<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WatchPollRequest")
            .field("cfg", &self.cfg)
            .field("configured_uids_len", &self.configured_uids.len())
            .field("watermark", &self.watermark)
            .field("has_stop_event", &self.stop_event.is_some())
            .field("sleep_enabled", &self.sleep_enabled)
            .field("wall_page_delay", &self.wall_page_delay)
            .finish_non_exhaustive()
    }
}

/// Result of one lightweight chronological feed poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchPollOutcome {
    pub group_id: String,
    pub group_id_num: Option<i64>,
    pub pages_fetched: u64,
    pub posts_scanned: usize,
    pub new_posts: Vec<WatchPollPost>,
    pub newest_watermark: Option<(i64, i64)>,
    pub reached_watermark: bool,
    pub seeded_only: bool,
}

/// Fully hydrated post record and pending photos ready to enqueue into `state.sqlite3`.
#[derive(Debug, Clone)]
pub struct HydratedWatchPost {
    pub uid: String,
    pub post_id: String,
    pub record: PostRecord,
    pub photos: Vec<PendingPhoto>,
}

/// Result of hydrating newly detected feed posts via `get_post_detail`.
#[derive(Debug, Clone, Default)]
pub struct WatchFetchOutcome {
    pub posts: Vec<HydratedWatchPost>,
    pub had_transient_failure: bool,
}

/// Summary of committing hydrated watch posts into `state.sqlite3`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WatchCommitOutcome {
    /// (UID, post ID) pairs for which the commit added pending photos.
    pub fresh_posts: Vec<(String, String)>,
    pub posts_committed: usize,
    pub photos_inserted: usize,
}

fn check_stopped(stop_event: Option<&StopEvent>, msg: &str) -> Result<(), SyncError> {
    if stop_event.is_some_and(StopEvent::is_set) {
        return Err(SyncError::Interrupted(msg.to_owned()));
    }
    Ok(())
}

/// Poll the chronological Weibo feed (`friendstimeline` / `groupstimeline`) up to the persisted watermark.
///
/// Unlike full discovery, this skips `followContent` and never advances or clears `discovery_cursor`.
pub fn poll_watch_feed<F>(
    req: &WatchPollRequest<'_>,
    resolved_group_id: &mut Option<String>,
    is_post_known: F,
) -> Result<Option<WatchPollOutcome>, SyncError>
where
    F: FnMut(&str, &str) -> Result<bool, DbError>,
{
    check_stopped(req.stop_event, "Watch poll interrupted")?;
    if !req.weibo.supports_feed_discovery() {
        return Err(SyncError::LoginRequired(
            "Live feed watch requires a personal WEIBO_COOKIE in the OS keyring or environment."
                .to_owned(),
        ));
    }
    let Some(group_id) = resolve_latest_group_id(
        req.weibo,
        req.cfg,
        resolved_group_id,
        req.stop_event,
        req.sleep_enabled,
        false,
    )?
    else {
        return Ok(None);
    };

    let group_id_num = group_id.parse::<i64>().ok().filter(|&n| n > 0);
    let valid_watermark = req.watermark.filter(|wm| group_id_num == Some(wm.group_id));
    let mut seen_posts = HashSet::new();
    let mut new_posts = Vec::new();
    let mut pacer = (req.sleep_enabled && req.wall_page_delay > 0.0)
        .then(|| AdaptivePacer::new(req.wall_page_delay, req.stop_event.cloned()));

    let scan = scan_feed_timeline(
        &FeedTimelineScanRequest {
            weibo: req.weibo,
            group_id: &group_id,
            max_feed_pages: req.cfg.max_feed_pages,
            target_uids: req.configured_uids,
            valid_watermark,
            stop_event: req.stop_event,
            sleep_enabled: req.sleep_enabled,
            continue_on_page_error: false,
            pace_first_page: false,
        },
        pacer.as_mut(),
        is_post_known,
        |item| {
            let key = (item.uid.clone(), item.post_id.clone());
            if seen_posts.insert(key) {
                new_posts.push(WatchPollPost {
                    uid: item.uid.clone(),
                    post_id: item.post_id.clone(),
                });
            }
        },
    )?;

    Ok(Some(WatchPollOutcome {
        group_id,
        group_id_num,
        pages_fetched: scan.pages_fetched,
        posts_scanned: scan.posts_scanned,
        new_posts,
        newest_watermark: scan.newest_watermark,
        reached_watermark: scan.reached_watermark,
        seeded_only: scan.seeded_only,
    }))
}

/// Hydrate unseen feed posts directly through `get_post_detail` without holding any database lock.
pub fn fetch_watch_posts_details(
    weibo: &dyn WeiboClientOps,
    posts: &[WatchPollPost],
    stop_event: Option<&StopEvent>,
    sleep_enabled: bool,
) -> Result<WatchFetchOutcome, SyncError> {
    let mut out = WatchFetchOutcome::default();
    let mut seen = HashSet::with_capacity(posts.len());

    for (idx, item) in posts.iter().enumerate() {
        check_stopped(stop_event, "Watch detail fetch interrupted")?;
        if !seen.insert((item.uid.clone(), item.post_id.clone())) {
            continue;
        }
        if idx > 0 && sleep_enabled && !post_fetch_jitter(stop_event) {
            return Err(SyncError::Interrupted(
                "Watch detail fetch interrupted".to_owned(),
            ));
        }

        match fetch_post_detail_with_client(weibo, &item.post_id, stop_event, sleep_enabled) {
            Ok(post) => {
                if !post.is_original {
                    continue;
                }
                let resolved_uid = if post.user_id.trim().is_empty() {
                    item.uid.clone()
                } else {
                    post.user_id.clone()
                };
                if resolved_uid != item.uid {
                    continue;
                }
                let record = post_record_from_post(&post, PostStatus::Pending);
                let photos = pending_from_post(&post);
                let post_id = if post.id.trim().is_empty() {
                    item.post_id.clone()
                } else {
                    post.id
                };
                out.posts.push(HydratedWatchPost {
                    uid: item.uid.clone(),
                    post_id,
                    record,
                    photos,
                });
            }
            Err(err @ (SyncError::LoginRequired(_) | SyncError::Interrupted(_))) => {
                return Err(err);
            }
            Err(SyncError::Weibo(err)) if err.is_permanent_post_error() => {
                log_debug(
                    "discovery.watch",
                    Some("watch_post_unavailable"),
                    &[
                        ("uid", LogFieldValue::Str(item.uid.clone())),
                        ("post", LogFieldValue::Str(item.post_id.clone())),
                    ],
                    &format!("Skipping unavailable watch post {}: {err}", item.post_id),
                );
            }
            Err(err) => {
                out.had_transient_failure = true;
                log_warn(
                    "discovery.watch",
                    Some("watch_post_detail_failed"),
                    &[
                        ("uid", LogFieldValue::Str(item.uid.clone())),
                        ("post", LogFieldValue::Str(item.post_id.clone())),
                    ],
                    &format!("Watch post detail fetch failed for {}: {err}", item.post_id),
                );
            }
        }
    }

    Ok(out)
}

/// UID → shared `(album name, album UIDs)` entry: one `Arc` per album, so a
/// multi-UID album's UID list is stored once, not cloned per UID.
pub type UidAlbumMap = HashMap<String, Arc<(String, Vec<String>)>>;

/// Build a [`UidAlbumMap`] from ordered `(album name, UIDs)` pairs; the first
/// album listing a UID wins.
#[must_use]
pub fn build_uid_to_album_map(albums: &[(String, Vec<String>)]) -> UidAlbumMap {
    let mut map = HashMap::new();
    for (album_name, uids) in albums {
        let entry = Arc::new((album_name.clone(), uids.clone()));
        for uid in uids {
            map.entry(uid.clone()).or_insert_with(|| Arc::clone(&entry));
        }
    }
    map
}

/// Commit hydrated watch posts into `state.sqlite3` without altering `discovery_cursor` or `discovery_completed`.
pub fn commit_watch_posts(
    db: &SyncDatabase,
    posts: &[HydratedWatchPost],
    uid_to_album: &UidAlbumMap,
    watermark: Option<(i64, i64, i64)>,
) -> Result<WatchCommitOutcome, SyncError> {
    let mut outcome = WatchCommitOutcome::default();
    let mut ensured_albums: HashSet<&str> = HashSet::new();

    for post in posts {
        let Some(entry) = uid_to_album.get(&post.uid) else {
            continue;
        };
        let (album_name, album_uids) = (&entry.0, &entry.1);
        if ensured_albums.insert(album_name.as_str()) {
            db.albums
                .ensure_runtime_album_for_uids(album_name, album_uids)?;
        }
        if db.discovery.is_post_known(&post.uid, &post.post_id)? {
            continue;
        }

        let mut seen_pids = HashSet::with_capacity(post.photos.len());
        let mut unseen = Vec::with_capacity(post.photos.len());
        for photo in &post.photos {
            if seen_pids.insert(photo.pid.as_str())
                && !db.discovery.is_pid_known(&post.uid, &photo.pid)?
            {
                unseen.push(photo.clone());
            }
        }

        let inserted = db.discovery.add_pending(
            &post.uid,
            &[post.post_id.as_str()],
            &unseen,
            std::slice::from_ref(&post.record),
        )?;
        outcome.posts_committed += 1;
        outcome.photos_inserted += inserted;
        if inserted > 0 {
            outcome
                .fresh_posts
                .push((post.uid.clone(), post.post_id.clone()));
        }
    }

    if let Some((gid, wm_id, wm_ts)) = watermark {
        db.discovery.set_feed_watermark(gid, wm_id, wm_ts)?;
    }

    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn build_uid_to_album_map_shares_entry_per_album_first_wins() {
        let map = build_uid_to_album_map(&[
            ("Album A".to_owned(), vec!["u1".to_owned(), "u2".to_owned()]),
            ("Album B".to_owned(), vec!["u2".to_owned(), "u3".to_owned()]),
        ]);
        assert!(Arc::ptr_eq(&map["u1"], &map["u2"]));
        assert_eq!(map["u2"].0, "Album A");
        assert_eq!(map["u3"].0, "Album B");
        assert!(!Arc::ptr_eq(&map["u1"], &map["u3"]));
    }
}
