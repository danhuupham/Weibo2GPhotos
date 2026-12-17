//! User progress, wall-page indexing, and the durable pending queue over SQLite.

use std::collections::{HashMap, HashSet};
use std::ops::RangeInclusive;
use std::sync::Arc;

use rusqlite::{Connection, params};
use w2g_core::datetime::{display_year_from_unix_secs, parse_offset_datetime};
use w2g_core::logging::{LogFieldValue, log_warn};
use w2g_core::models::PostStatus;

use crate::core::DbHandle;
use crate::error::DbError;
use crate::records::{
    AccountSummary, AlbumPendingPost, FeedWatermark, PendingPhoto, PostRecord, UserState,
    WipeResult,
};
use crate::rows::{StoredUser, get_photo, get_post, get_user, insert_user};
use crate::schema::{META_FEED_WATERMARK_GID, META_FEED_WATERMARK_ID, META_FEED_WATERMARK_TS};
use crate::tx_mutations::{
    clear_stale_album_covers, ensure_photos, ensure_user, get_meta_i64, post_has_pending_photo,
    put_post, refresh_post_statuses, set_meta_i64, stage_post_metadata, unique_ids,
};
use crate::values::{normalize_cursor, now_utc_sql, truncate_error};
use crate::watch_rechecks::{IS_WATCH_ADD_ONLY, Rechecks, WatchRecheck, watch_route_eligible_sql};

/// A filtered drain skips unlisted UIDs and only takes untouched photos from submitted posts.
pub type PendingAttemptsByUid = HashMap<String, PendingAttempts>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingAttempts {
    pub max_attempts: i32,
    pub fresh_posts: HashSet<String>,
}

impl PendingAttempts {
    #[must_use]
    pub fn retries(max_attempts: i32) -> Self {
        Self {
            max_attempts,
            fresh_posts: HashSet::new(),
        }
    }

    #[must_use]
    pub fn for_post(&self, post_id: &str) -> RangeInclusive<i32> {
        i32::from(!self.fresh_posts.contains(post_id))..=self.max_attempts
    }
}

/// Album pending posts newest-first, streamed lazily by peek/collect so the
/// budget break stops the scan instead of aggregating the whole album.
const PENDING_POSTS_SQL: &str = "SELECT po.uid, po.post_id, po.posted_ts \
    FROM posts po JOIN users u ON u.uid = po.uid \
    WHERE u.album_num = ?1 AND (?2 IS NULL OR po.uid IN (SELECT value FROM json_each(?2))) \
    AND EXISTS (\
        SELECT 1 FROM photos ph \
        WHERE ph.uid = po.uid AND ph.post_id = po.post_id AND ph.status = 'pending') \
    ORDER BY po.posted_ts DESC, po.uid ASC, po.post_id ASC";

fn read_user_state_opt(conn: &Connection, uid: &str) -> Result<Option<UserState>, DbError> {
    let Some(u) = get_user(conn, uid)? else {
        return Ok(None);
    };
    Ok(Some(UserState {
        album_num: u.album_num,
        uid_rank: u.uid_rank,
        screen_name: u.screen_name.unwrap_or_default(),
        full_sync_completed: u.full_sync_completed,
        discovery_completed: u.discovery_completed,
        discovery_cursor: u.discovery_cursor,
        batches_synced: u.batches_synced,
        last_checked_ts: u.last_checked_ts,
        empty_streak: u.empty_streak,
        full_synced_at: u.full_synced_at,
    }))
}

fn in_placeholders(count: usize) -> String {
    vec!["?"; count].join(", ")
}

fn insert_late_watch_photos(
    conn: &Connection,
    ticket: &WatchRecheck,
    photos: &mut Vec<PendingPhoto>,
) -> Result<usize, DbError> {
    // Use the same parsed capture timestamp and display year as candidate_from_pending + uploader.
    let mut unbound = 0_i64;
    let mut safe = Vec::with_capacity(photos.len());
    for photo in std::mem::take(photos) {
        let year = photo
            .taken_at
            .as_deref()
            .and_then(parse_offset_datetime)
            .and_then(|date| display_year_from_unix_secs(date.timestamp()));
        if ticket.mark_add_only(conn, &photo.pid, year)? {
            safe.push(photo);
        } else {
            unbound += 1;
        }
    }
    if unbound > 0 {
        log_warn(
            "discovery.watch",
            Some("watch_late_photo_route_unavailable"),
            &[("photos", LogFieldValue::Int(unbound))],
            "Skipped late photos without one existing, verified year-shard destination.",
        );
    }
    *photos = safe;
    if photos.is_empty() {
        return Ok(0);
    }
    let last_slot: i32 = conn.query_row(
        "SELECT COALESCE(MAX(pic_idx), 0) FROM photos WHERE uid = ?1 AND post_id = ?2",
        params![ticket.uid, ticket.post_id],
        |row| row.get(0),
    )?;
    let count = i32::try_from(photos.len()).ok();
    let last_new_slot = count
        .and_then(|n| last_slot.max(0).checked_add(n))
        .ok_or_else(|| {
            DbError::InvalidInput("No free local photo slot for the watched post".to_owned())
        })?;
    for (photo, slot) in photos
        .iter_mut()
        .zip(last_slot.max(0).saturating_add(1)..=last_new_slot)
    {
        photo.pic_idx = slot;
        photo.total_pics = last_new_slot;
    }
    DiscoveryStore::insert_discovery_tx(conn, &ticket.uid, &[&ticket.post_id], photos, &[])
}

/// Persistence for user progress, discovery pages, failures, and pending work.
#[derive(Debug, Clone)]
pub struct DiscoveryStore {
    handle: Arc<DbHandle>,
}

impl DiscoveryStore {
    pub(crate) const fn new(handle: Arc<DbHandle>) -> Self {
        Self { handle }
    }

    /// Return the stored progress of one account, or an empty default when unknown.
    pub fn get_user_state(&self, uid: &str) -> Result<UserState, DbError> {
        self.handle
            .with_read(|conn| Ok(read_user_state_opt(conn, uid)?.unwrap_or_default()))
    }

    /// Read the persisted chronological feed watermark (`group_id`, `post_id`, `posted_ts`), if valid.
    pub fn get_feed_watermark(&self) -> Result<Option<FeedWatermark>, DbError> {
        self.handle.with_read(|conn| {
            let group_id = get_meta_i64(conn, META_FEED_WATERMARK_GID)?;
            let post_id = get_meta_i64(conn, META_FEED_WATERMARK_ID)?;
            let posted_ts = get_meta_i64(conn, META_FEED_WATERMARK_TS)?;
            match (group_id, post_id, posted_ts) {
                (Some(group_id), Some(post_id), Some(posted_ts)) if group_id > 0 && post_id > 0 => {
                    Ok(Some(FeedWatermark {
                        group_id,
                        post_id,
                        posted_ts,
                    }))
                }
                _ => Ok(None),
            }
        })
    }

    /// Advance the persisted feed watermark monotonically for `group_id`, or replace it when `group_id` changes.
    pub fn set_feed_watermark(
        &self,
        group_id: i64,
        post_id: i64,
        posted_ts: i64,
    ) -> Result<(), DbError> {
        if group_id <= 0 || post_id <= 0 {
            return Ok(());
        }
        self.handle.with_write(|conn| {
            let stored_group_id = get_meta_i64(conn, META_FEED_WATERMARK_GID)?;
            let stored_post_id = get_meta_i64(conn, META_FEED_WATERMARK_ID)?;
            if stored_group_id == Some(group_id)
                && stored_post_id.is_some_and(|prev| prev >= post_id)
            {
                return Ok(());
            }
            set_meta_i64(conn, META_FEED_WATERMARK_GID, group_id)?;
            set_meta_i64(conn, META_FEED_WATERMARK_ID, post_id)?;
            set_meta_i64(conn, META_FEED_WATERMARK_TS, posted_ts)?;
            Ok(())
        })
    }

    /// Store the display name of one account.
    pub fn set_user_screen_name(&self, uid: &str, screen_name: &str) -> Result<(), DbError> {
        self.handle.with_write(|conn| {
            let now = now_utc_sql();
            let mut user = get_user(conn, uid)?.unwrap_or_else(|| StoredUser::new_with_now(&now));
            user.screen_name = Some(screen_name.to_owned());
            user.updated_at = now;
            insert_user(conn, uid, &user)
        })
    }

    /// Return `true` when `(uid, post_id)` is known and not in `Failed` status.
    pub fn is_post_known(&self, uid: &str, post_id: &str) -> Result<bool, DbError> {
        self.handle.with_read(|conn| {
            let Some(post) = get_post(conn, uid, post_id)? else {
                return Ok(false);
            };
            Ok(post.status != PostStatus::Failed)
        })
    }

    /// Return `true` when `(uid, pid)` already exists in `photos`.
    pub fn is_pid_known(&self, uid: &str, pid: &str) -> Result<bool, DbError> {
        self.handle.with_read(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM photos WHERE uid = ?1 AND pid = ?2",
                params![uid, pid],
                |row| row.get(0),
            )?;
            Ok(count > 0)
        })
    }

    /// Record a wall-check timestamp and update the consecutive empty-check streak for `uid`.
    pub fn record_uid_wall_checked(
        &self,
        uid: &str,
        checked_ts: i64,
        found_new_posts: bool,
    ) -> Result<(), DbError> {
        self.handle.with_write(|conn| {
            let now = now_utc_sql();
            let mut user = get_user(conn, uid)?.unwrap_or_else(|| StoredUser::new_with_now(&now));
            user.last_checked_ts = Some(checked_ts);
            user.empty_streak = if found_new_posts {
                0
            } else {
                user.empty_streak.saturating_add(1)
            };
            user.updated_at = now;
            insert_user(conn, uid, &user)
        })
    }

    /// Peek the newest post with at least one pending photo eligible for this drain.
    /// A supplied UID scope further limits the drain; an empty scope matches nothing.
    pub fn peek_album_pending_head_filtered(
        &self,
        album_num: u32,
        skip_posts: &[&HashSet<(String, String)>],
        attempts_by_uid: Option<&PendingAttemptsByUid>,
        allowed_uids: Option<&[String]>,
    ) -> Result<Option<AlbumPendingPost>, DbError> {
        let uid_filter = allowed_uids.map(|uids| serde_json::json!(uids).to_string());
        self.handle.with_read(|conn| {
            // CROSS JOIN keeps the album's UIDs first so we can probe the UID/status
            // index and skip the post history of drained albums in the same snapshot.
            let album = i64::from(album_num);
            let has_pending: bool = conn
                .prepare_cached(
                    "SELECT EXISTS(SELECT 1 FROM users u CROSS JOIN photos ph ON ph.uid = u.uid \
                     WHERE u.album_num = ?1 AND ph.status = 'pending' \
                     AND (?2 IS NULL OR u.uid IN (SELECT value FROM json_each(?2))))",
                )?
                .query_row(params![album, uid_filter], |row| row.get(0))?;
            if !has_pending {
                return Ok(None);
            }
            let mut stmt = conn.prepare_cached(PENDING_POSTS_SQL)?;
            let mut rows = stmt.query(params![album, uid_filter])?;
            while let Some(row) = rows.next()? {
                let uid: String = row.get(0)?;
                let post_id: String = row.get(1)?;
                if skip_posts
                    .iter()
                    .any(|skip| skip.contains(&(uid.clone(), post_id.clone())))
                {
                    continue;
                }
                let route_eligible = watch_route_eligible_sql();
                let photo_count: i64 = if let Some(filter) = attempts_by_uid {
                        let Some(attempts) = filter.get(&uid) else {
                            continue;
                        };
                        let range = attempts.for_post(&post_id);
                        let sql = format!(
                            "SELECT COUNT(*) FROM photos p WHERE p.uid = ?1 AND p.post_id = ?2
                             AND p.status = 'pending' AND {route_eligible} AND (p.attempts BETWEEN ?3 AND ?4
                                OR (p.attempts = 0 AND ?4 >= 0 AND {IS_WATCH_ADD_ONLY}))",
                        );
                        conn.prepare_cached(&sql)?
                            .query_row(params![uid, post_id, range.start(), range.end()], |row| {
                                row.get(0)
                            })?
                } else {
                        let sql = format!(
                            "SELECT COUNT(*) FROM photos p WHERE p.uid = ?1 AND p.post_id = ?2
                             AND p.status = 'pending' AND {route_eligible}",
                        );
                        conn.prepare_cached(&sql)?.query_row(params![uid, post_id], |row| row.get(0))?
                };
                if photo_count == 0 {
                    continue;
                }
                let posted_ts: Option<f64> = row.get(2)?;
                return Ok(Some(AlbumPendingPost {
                    uid,
                    post_id,
                    posted_ts: posted_ts.unwrap_or(0.0),
                    photo_count: u32::try_from(photo_count).unwrap_or(u32::MAX),
                }));
            }
            Ok(None)
        })
    }

    /// Collect the next coherent chunk of pending posts (and their pending photos) for `album_num`
    /// fitting inside `photo_budget` (oversized single posts stay whole).
    pub fn collect_album_pending_chunk(
        &self,
        album_num: u32,
        photo_budget: usize,
        skip_posts: &[&HashSet<(String, String)>],
    ) -> Result<Vec<(AlbumPendingPost, Vec<PendingPhoto>)>, DbError> {
        self.collect_album_pending_chunk_filtered(album_num, photo_budget, skip_posts, None, None)
    }

    /// Collect the next coherent chunk of pending posts and eligible pending photos
    /// for `album_num` fitting inside `photo_budget` (oversized single posts stay whole).
    /// A supplied UID scope further limits the drain; an empty scope matches nothing.
    pub fn collect_album_pending_chunk_filtered(
        &self,
        album_num: u32,
        photo_budget: usize,
        skip_posts: &[&HashSet<(String, String)>],
        attempts_by_uid: Option<&PendingAttemptsByUid>,
        allowed_uids: Option<&[String]>,
    ) -> Result<Vec<(AlbumPendingPost, Vec<PendingPhoto>)>, DbError> {
        let uid_filter = allowed_uids.map(|uids| serde_json::json!(uids).to_string());
        let budget = photo_budget.max(1);
        self.handle.with_read(|conn| {
            let mut stmt = conn.prepare(PENDING_POSTS_SQL)?;
            let mut rows = stmt.query(params![i64::from(album_num), uid_filter])?;
            let mut out: Vec<(AlbumPendingPost, Vec<PendingPhoto>)> = Vec::new();
            let mut collected_photos = 0_usize;
            while let Some(row) = rows.next()? {
                if !out.is_empty() && collected_photos >= budget {
                    break;
                }
                let uid: String = row.get(0)?;
                let post_id: String = row.get(1)?;
                if skip_posts
                    .iter()
                    .any(|skip| skip.contains(&(uid.clone(), post_id.clone())))
                {
                    continue;
                }
                let range = attempts_by_uid
                    .and_then(|filter| filter.get(&uid))
                    .map(|attempts| attempts.for_post(&post_id));
                if attempts_by_uid.is_some() && range.is_none() {
                    continue;
                }
                let posted_ts: Option<f64> = row.get(2)?;

                let route_eligible = watch_route_eligible_sql();
                let sql = format!(
                    "SELECT p.pid, p.post_id, p.taken_at, p.pic_idx, p.total_pics, p.ext,
                     p.live_video_url, p.taken_ts, p.attempts, {IS_WATCH_ADD_ONLY} FROM photos p
                     WHERE p.uid = ?1 AND p.post_id = ?2 AND p.status = 'pending' AND {route_eligible}
                     ORDER BY p.pic_idx ASC, p.pid ASC",
                );
                let mut p_stmt = conn.prepare_cached(&sql)?;
                let mut post_photos = Vec::new();
                {
                    let mut prows = p_stmt.query(params![uid, post_id])?;
                    while let Some(prow) = prows.next()? {
                        let attempts: i32 = prow.get(8)?;
                        let watch_add_only = prow.get(9)?;
                        if range.as_ref().is_some_and(|allowed| {
                            !(allowed.contains(&attempts)
                                || (attempts == 0 && watch_add_only && *allowed.end() >= 0))
                        }) {
                            continue;
                        }
                        post_photos.push(PendingPhoto {
                            pid: prow.get(0)?,
                            post_id: prow.get(1)?,
                            taken_at: prow.get(2)?,
                            pic_idx: prow.get(3)?,
                            total_pics: prow.get(4)?,
                            ext: prow.get(5)?,
                            live_video_url: prow.get(6)?,
                            taken_ts: prow.get(7)?,
                            attempts,
                            watch_add_only,
                        });
                    }
                }
                if post_photos.is_empty() {
                    continue;
                }
                if !out.is_empty() && collected_photos + post_photos.len() > budget {
                    break;
                }
                collected_photos += post_photos.len();
                // Fetched list length equals the pending (or eligible) count:
                // unfiltered fetches every pending photo, filtered fetches eligible ones.
                let photo_count = u32::try_from(post_photos.len()).unwrap_or(u32::MAX);
                out.push((
                    AlbumPendingPost {
                        uid,
                        post_id,
                        posted_ts: posted_ts.unwrap_or(0.0),
                        photo_count,
                    },
                    post_photos,
                ));
            }
            Ok(out)
        })
    }

    /// Return every non-failed post ID ever indexed for `uid`.
    pub fn get_known_post_ids(&self, uid: &str) -> Result<HashSet<String>, DbError> {
        self.handle.with_read(|conn| {
            let mut stmt =
                conn.prepare("SELECT post_id FROM posts WHERE uid = ?1 AND status <> 'failed'")?;
            let out = stmt
                .query_map(params![uid], |row| row.get::<_, String>(0))?
                .collect::<Result<HashSet<_>, _>>()?;
            Ok(out)
        })
    }

    /// Return every photo ID ever indexed for `uid`.
    pub fn get_known_pids(&self, uid: &str) -> Result<HashSet<String>, DbError> {
        self.handle.with_read(|conn| {
            let mut stmt = conn.prepare("SELECT DISTINCT pid FROM photos WHERE uid = ?1")?;
            let out = stmt
                .query_map(params![uid], |row| row.get::<_, String>(0))?
                .collect::<Result<HashSet<_>, _>>()?;
            Ok(out)
        })
    }

    fn insert_discovery_tx(
        conn: &Connection,
        uid: &str,
        post_ids: &[impl AsRef<str>],
        photos: &[PendingPhoto],
        posts: &[PostRecord],
    ) -> Result<usize, DbError> {
        let all_post_ids = stage_post_metadata(
            conn,
            uid,
            post_ids,
            photos.iter().map(|p| p.post_id.as_str()),
            posts,
        )?;
        let inserted = ensure_photos(conn, uid, photos)?;
        refresh_post_statuses(conn, uid, &all_post_ids)?;

        if inserted > 0
            && let Some(mut u) = get_user(conn, uid)?
        {
            u.full_sync_completed = false;
            u.updated_at = now_utc_sql();
            insert_user(conn, uid, &u)?;
        }
        Ok(inserted)
    }

    /// Store discovered posts/photos without changing the discovery cursor.
    pub fn add_pending(
        &self,
        uid: &str,
        post_ids: &[impl AsRef<str>],
        photos: &[PendingPhoto],
        posts: &[PostRecord],
    ) -> Result<usize, DbError> {
        self.handle.with_write(|conn| {
            ensure_user(conn, uid)?;
            Self::insert_discovery_tx(conn, uid, post_ids, photos, posts)
        })
    }

    /// Store a new Live Watch post and arm its optional recent-photo recheck in the same transaction.
    pub fn add_watch_discovery(
        &self,
        uid: &str,
        post: &PostRecord,
        photos: &[PendingPhoto],
        now: i64,
    ) -> Result<Option<usize>, DbError> {
        self.handle.with_write(|conn| {
            let prior = get_post(conn, uid, &post.post_id)?;
            if prior
                .as_ref()
                .is_some_and(|known| known.status != PostStatus::Failed)
            {
                return Ok(None);
            }
            ensure_user(conn, uid)?;
            let inserted = Self::insert_discovery_tx(
                conn,
                uid,
                &[&post.post_id],
                photos,
                std::slice::from_ref(post),
            )?;
            if inserted > 0 && prior.is_none() {
                let mut rechecks = Rechecks::load(conn)?;
                if rechecks.schedule(conn, uid, &post.post_id, post.posted_ts, now)? {
                    rechecks.save(conn)?;
                }
            }
            Ok(Some(inserted))
        })
    }

    pub(crate) fn due_watch_rechecks(
        &self,
        configured_uids: &HashSet<String>,
        now: i64,
        limit: usize,
    ) -> Result<Vec<WatchRecheck>, DbError> {
        self.handle
            .with_read(|conn| Rechecks::load(conn)?.due(conn, configured_uids, now, limit))
    }

    /// Claim one exact due generation in a transaction before network activity.
    pub fn claim_watch_recheck(
        &self,
        ticket: &WatchRecheck,
        now: i64,
    ) -> Result<Option<WatchRecheck>, DbError> {
        self.handle.with_write(|conn| {
            if !ticket.route_is_current(conn)?
                || get_post(conn, &ticket.uid, &ticket.post_id)?.is_none()
            {
                return Ok(None);
            }
            let mut rechecks = Rechecks::load(conn)?;
            let claim = rechecks.claim(ticket, now);
            if claim.is_some() {
                rechecks.save(conn)?;
            }
            Ok(claim)
        })
    }

    /// Consume or defer one exact ticket. A successful fetch adds only unseen PIDs, without
    /// changing existing post text, photos or the chronological feed watermark.
    pub fn commit_watch_recheck(
        &self,
        ticket: &WatchRecheck,
        photos: &[PendingPhoto],
        now: i64,
        retry_delay: Option<i64>,
    ) -> Result<usize, DbError> {
        self.handle.with_write(|conn| {
            let mut rechecks = Rechecks::load(conn)?;
            if !ticket.route_is_current(conn)? || !rechecks.apply(ticket, now, retry_delay) {
                return Ok(0);
            }
            let inserted = if retry_delay.is_some()
                || photos.is_empty()
                || get_post(conn, &ticket.uid, &ticket.post_id)?.is_none()
            {
                0
            } else {
                let mut unseen = Vec::new();
                let mut seen = HashSet::new();
                for photo in photos {
                    if photo.post_id == ticket.post_id
                        && !photo.pid.is_empty()
                        && seen.insert(photo.pid.as_str())
                        && get_photo(conn, &ticket.uid, &photo.pid)?.is_none()
                    {
                        unseen.push(photo.clone());
                    }
                }
                if unseen.is_empty() {
                    0
                } else {
                    insert_late_watch_photos(conn, ticket, &mut unseen)?
                }
            };
            rechecks.save(conn)?;
            Ok(inserted)
        })
    }

    /// Atomically store one indexed wall page and advance the discovery cursor.
    ///
    /// Elides the write transaction altogether when the page brings no new posts,
    /// photos, or failures and the stored `(discovery_cursor, discovery_completed)` state for
    /// `uid` already matches.
    pub fn record_discovery_page(
        &self,
        uid: &str,
        post_ids: &[impl AsRef<str>],
        photos: &[PendingPhoto],
        next_cursor: Option<&str>,
        completed: bool,
        posts: &[PostRecord],
    ) -> Result<usize, DbError> {
        self.record_discovery_page_with_failures(
            uid,
            post_ids,
            photos,
            &[],
            next_cursor,
            completed,
            posts,
        )
    }

    /// Atomically store one indexed wall page, any unresolved post failures, and the next cursor.
    pub fn record_discovery_page_with_failures(
        &self,
        uid: &str,
        post_ids: &[impl AsRef<str>],
        photos: &[PendingPhoto],
        failures: &[(&str, &str)],
        next_cursor: Option<&str>,
        completed: bool,
        posts: &[PostRecord],
    ) -> Result<usize, DbError> {
        let cursor = if completed {
            None
        } else {
            normalize_cursor(next_cursor)
        };

        if post_ids.is_empty() && photos.is_empty() && posts.is_empty() && failures.is_empty() {
            let unchanged = self.handle.with_read(|conn| {
                let Some(u) = get_user(conn, uid)? else {
                    return Ok(false);
                };
                Ok(u.discovery_cursor == cursor && u.discovery_completed == completed)
            })?;
            if unchanged {
                return Ok(0);
            }
        }

        self.handle.with_write(|conn| {
            ensure_user(conn, uid)?;
            let now = now_utc_sql();
            let inserted = Self::insert_discovery_tx(conn, uid, post_ids, photos, posts)?;
            for &(post_id, error) in failures {
                Self::record_discovery_failure_tx(conn, uid, post_id, error, &now)?;
            }
            if let Some(mut u) = get_user(conn, uid)? {
                u.discovery_cursor = cursor;
                u.discovery_completed = completed;
                u.updated_at = now;
                insert_user(conn, uid, &u)?;
            }
            Ok(inserted)
        })
    }

    /// Count queued photos, optionally scoped to one account.
    pub fn count_pending_photos(&self, uid: Option<&str>) -> Result<i64, DbError> {
        self.handle.with_read(|conn| {
            if let Some(u) = uid {
                let count: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM photos WHERE status = 'pending' AND uid = ?1",
                    params![u],
                    |row| row.get(0),
                )?;
                Ok(count)
            } else {
                let count: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM photos WHERE status = 'pending'",
                    [],
                    |row| row.get(0),
                )?;
                Ok(count)
            }
        })
    }

    /// Count queued pending photos across all given UIDs.
    pub fn count_pending_photos_for_uids(&self, uids: &[impl AsRef<str>]) -> Result<i64, DbError> {
        let unique = unique_ids(uids);
        if unique.is_empty() {
            return Ok(0);
        }
        self.handle.with_read(|conn| {
            let sql = format!(
                "SELECT COUNT(*) FROM photos WHERE status = 'pending' AND uid IN ({})",
                in_placeholders(unique.len())
            );
            let values: Vec<rusqlite::types::Value> = unique
                .iter()
                .map(|u| rusqlite::types::Value::Text(u.clone()))
                .collect();
            let count: i64 =
                conn.query_row(&sql, rusqlite::params_from_iter(values.iter()), |row| {
                    row.get(0)
                })?;
            Ok(count)
        })
    }

    /// Count queued pending photos across `uids`, optionally capped at `attempts <= max_attempts`
    /// and early-exiting once `cap` eligible photos have been found.
    pub fn count_pending_photos_for_uids_filtered(
        &self,
        uids: &[impl AsRef<str>],
        max_attempts: Option<i32>,
        cap: Option<i64>,
    ) -> Result<i64, DbError> {
        if cap.is_some_and(|c| c <= 0) {
            return Ok(0);
        }
        let Some(max_att) = max_attempts else {
            let total = self.count_pending_photos_for_uids(uids)?;
            return Ok(cap.map_or(total, |c| total.min(c)));
        };
        let unique = unique_ids(uids);
        if unique.is_empty() {
            return Ok(0);
        }
        self.handle.with_read(|conn| {
            let names = in_placeholders(unique.len());
            let (sql, extra) = match cap {
                Some(c) => (
                    format!(
                        "SELECT COUNT(*) FROM (SELECT 1 FROM photos WHERE status = 'pending' \
                         AND attempts <= ? AND uid IN ({names}) LIMIT ?)"
                    ),
                    Some(c),
                ),
                None => (
                    format!(
                        "SELECT COUNT(*) FROM photos WHERE status = 'pending' \
                         AND attempts <= ? AND uid IN ({names})"
                    ),
                    None,
                ),
            };
            let mut values: Vec<rusqlite::types::Value> =
                vec![rusqlite::types::Value::Integer(i64::from(max_att))];
            values.extend(
                unique
                    .iter()
                    .map(|u| rusqlite::types::Value::Text(u.clone())),
            );
            if let Some(c) = extra {
                values.push(rusqlite::types::Value::Integer(c));
            }
            let count: i64 =
                conn.query_row(&sql, rusqlite::params_from_iter(values.iter()), |row| {
                    row.get(0)
                })?;
            Ok(count)
        })
    }

    /// Return the newest indexed post time of each UID.
    pub fn get_latest_posted_ts(
        &self,
        uids: &[impl AsRef<str>],
    ) -> Result<HashMap<String, f64>, DbError> {
        let unique = unique_ids(uids);
        if unique.is_empty() {
            return Ok(HashMap::new());
        }
        self.handle.with_read(|conn| {
            let sql = format!(
                "SELECT uid, MAX(posted_ts) FROM posts WHERE uid IN ({}) \
                 AND posted_ts IS NOT NULL GROUP BY uid",
                in_placeholders(unique.len())
            );
            let values: Vec<rusqlite::types::Value> = unique
                .iter()
                .map(|u| rusqlite::types::Value::Text(u.clone()))
                .collect();
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query(rusqlite::params_from_iter(values.iter()))?;
            let mut out = HashMap::new();
            while let Some(row) = rows.next()? {
                let uid: String = row.get(0)?;
                let ts: Option<f64> = row.get(1)?;
                if let Some(ts) = ts {
                    out.insert(uid, ts);
                }
            }
            Ok(out)
        })
    }

    fn record_discovery_failure_tx(
        conn: &Connection,
        uid: &str,
        post_id: &str,
        error: &str,
        now: &str,
    ) -> Result<(), DbError> {
        let err_text = Some(truncate_error(error));
        let existing = get_post(conn, uid, post_id)?;
        let next = if let Some(mut prev) = existing {
            let has_pending = post_has_pending_photo(conn, uid, post_id)?;
            prev.status = if has_pending {
                PostStatus::Pending
            } else {
                PostStatus::Failed
            };
            prev.attempts += 1;
            prev.last_error = err_text;
            prev.updated_at.clone_from(&now.to_owned());
            prev
        } else {
            let mut post = crate::rows::StoredPost::new_pending(now);
            post.status = PostStatus::Failed;
            post.attempts = 1;
            post.last_error = err_text;
            post
        };
        put_post(conn, uid, post_id, &next)
    }

    /// Record multiple unresolved posts of `uid` in a single write transaction.
    pub fn record_discovery_failures(
        &self,
        uid: &str,
        failures: &[(&str, &str)],
    ) -> Result<(), DbError> {
        if failures.is_empty() {
            return Ok(());
        }
        self.handle.with_write(|conn| {
            ensure_user(conn, uid)?;
            let now = now_utc_sql();
            for &(post_id, error) in failures {
                Self::record_discovery_failure_tx(conn, uid, post_id, error, &now)?;
            }
            Ok(())
        })
    }

    /// Return IDs of posts whose discovery failed, oldest first.
    pub fn get_discovery_failure_ids(&self, uid: &str) -> Result<Vec<String>, DbError> {
        self.handle.with_read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT post_id FROM posts WHERE uid = ?1 AND status = 'failed' \
                 ORDER BY updated_at ASC, post_id ASC",
            )?;
            let out = stmt
                .query_map(params![uid], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(out)
        })
    }

    /// Clear recorded discovery errors for multiple posts in one write transaction.
    pub fn clear_discovery_failures(
        &self,
        uid: &str,
        post_ids: &[impl AsRef<str>],
    ) -> Result<(), DbError> {
        if post_ids.is_empty() {
            return Ok(());
        }
        self.handle
            .with_write(|conn| refresh_post_statuses(conn, uid, post_ids))
    }

    /// Count posts whose discovery failed, optionally scoped to one account.
    pub fn count_discovery_failures(&self, uid: Option<&str>) -> Result<i64, DbError> {
        self.handle.with_read(|conn| {
            if let Some(u) = uid {
                let count: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM posts WHERE status = 'failed' AND uid = ?1",
                    params![u],
                    |row| row.get(0),
                )?;
                Ok(count)
            } else {
                let count: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM posts WHERE status = 'failed'",
                    [],
                    |row| row.get(0),
                )?;
                Ok(count)
            }
        })
    }

    /// Record that the full sync of one account finished and reset its cursor.
    pub fn mark_full_sync_completed(&self, uid: &str) -> Result<(), DbError> {
        self.handle.with_write(|conn| {
            let now = now_utc_sql();
            let mut user = get_user(conn, uid)?.unwrap_or_else(|| StoredUser::new_with_now(&now));
            user.full_sync_completed = true;
            user.discovery_completed = true;
            user.discovery_cursor = None;
            user.batches_synced = 0;
            user.updated_at.clone_from(&now);
            user.full_synced_at = Some(now);
            insert_user(conn, uid, &user)
        })
    }

    /// Return stored progress and row counts for one account, or `None` when unknown.
    pub fn summarize_account(&self, uid: &str) -> Result<Option<AccountSummary>, DbError> {
        self.handle.with_read(|conn| {
            let Some(state) = read_user_state_opt(conn, uid)? else {
                return Ok(None);
            };
            let posts_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM posts WHERE uid = ?1",
                params![uid],
                |row| row.get(0),
            )?;
            let photos_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM photos WHERE uid = ?1",
                params![uid],
                |row| row.get(0),
            )?;
            let uploaded_photos: i64 = conn.query_row(
                "SELECT COUNT(*) FROM photos WHERE uid = ?1 AND status = 'uploaded'",
                params![uid],
                |row| row.get(0),
            )?;
            let pending_photos: i64 = conn.query_row(
                "SELECT COUNT(*) FROM photos WHERE uid = ?1 AND status = 'pending'",
                params![uid],
                |row| row.get(0),
            )?;
            Ok(Some(AccountSummary {
                uid: uid.to_owned(),
                screen_name: state.screen_name,
                full_sync_completed: state.full_sync_completed,
                discovery_completed: state.discovery_completed,
                discovery_cursor: state.discovery_cursor,
                batches_synced: state.batches_synced,
                full_synced_at: state.full_synced_at,
                posts_count,
                photos_count,
                uploaded_photos,
                pending_photos,
            }))
        })
    }

    /// Reset discovery cursor and completion flags for one account, keeping posts and photos.
    pub fn reset_account_discovery(&self, uid: &str) -> Result<bool, DbError> {
        self.handle
            .with_write(|conn| reset_account_discovery_tx(conn, uid))
    }

    /// Delete one account and cascade-delete its posts and photos while preserving `albums`.
    pub fn wipe_account(&self, uid: &str) -> Result<Option<WipeResult>, DbError> {
        self.handle.with_write(|conn| wipe_account_tx(conn, uid))
    }
}

pub(crate) fn reset_account_discovery_tx(conn: &Connection, uid: &str) -> Result<bool, DbError> {
    let Some(mut u) = get_user(conn, uid)? else {
        return Ok(false);
    };
    u.full_sync_completed = false;
    u.discovery_completed = false;
    u.discovery_cursor = None;
    u.batches_synced = 0;
    u.updated_at = now_utc_sql();
    insert_user(conn, uid, &u)?;
    Ok(true)
}

pub(crate) fn wipe_account_tx(conn: &Connection, uid: &str) -> Result<Option<WipeResult>, DbError> {
    if get_user(conn, uid)?.is_none() {
        return Ok(None);
    }
    let photos_deleted =
        i64::try_from(conn.execute("DELETE FROM photos WHERE uid = ?1", params![uid])?)
            .unwrap_or(i64::MAX);
    let posts_deleted =
        i64::try_from(conn.execute("DELETE FROM posts WHERE uid = ?1", params![uid])?)
            .unwrap_or(i64::MAX);
    conn.execute("DELETE FROM users WHERE uid = ?1", params![uid])?;
    crate::watch_rechecks::purge_watch_state(conn, uid)?;
    clear_stale_album_covers(conn)?;
    Ok(Some(WipeResult {
        posts_deleted,
        photos_deleted,
    }))
}
