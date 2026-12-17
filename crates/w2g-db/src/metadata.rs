//! Google Photos caption, favorite, and dedup-key metadata queries over SQLite.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rusqlite::{Connection, params};
use w2g_core::models::{
    CaptionPhotoRow, CaptionStatus, FavoritePhotoRow, MissingDedupPhotoRow, PhotoStatus,
};

use crate::core::DbHandle;
use crate::error::DbError;
use crate::records::PostMetadataRow;
use crate::rows::{
    PHOTO_COLUMNS, StoredPhoto, get_album_by_num, get_photo, get_post, get_user, photo_from_row,
};
use crate::tx_mutations::{put_photo, unique_ids};
use crate::values::now_utc_sql;
use crate::watch_rechecks::IS_WATCH_ADD_ONLY;

/// Resolve the album name owning `uid` (through `users.album_num`), with a per-call cache.
pub(crate) fn resolve_user_album_name(
    conn: &Connection,
    uid: &str,
    cache: &mut HashMap<String, Option<String>>,
) -> Result<Option<String>, DbError> {
    if let Some(cached) = cache.get(uid) {
        return Ok(cached.clone());
    }
    let alb_name = match get_user(conn, uid)? {
        Some(u) => match u.album_num {
            Some(num) => get_album_by_num(conn, num)?.map(|a| a.name),
            None => None,
        },
        None => None,
    };
    cache.insert(uid.to_owned(), alb_name.clone());
    Ok(alb_name)
}

/// Persistence for Google Photos metadata stored on photos.
#[derive(Debug, Clone)]
pub struct MetadataStore {
    handle: Arc<DbHandle>,
}

fn qualified_photo_columns(prefix: &str) -> String {
    PHOTO_COLUMNS
        .split(", ")
        .map(|c| format!("{prefix}.{c}"))
        .collect::<Vec<_>>()
        .join(", ")
}

impl MetadataStore {
    pub(crate) const fn new(handle: Arc<DbHandle>) -> Self {
        Self { handle }
    }

    /// Return caption-relevant post metadata keyed by `post_id`.
    pub fn get_post_metadata(
        &self,
        uid: &str,
        post_ids: &[impl AsRef<str>],
    ) -> Result<HashMap<String, PostMetadataRow>, DbError> {
        let ids = unique_ids(post_ids);
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        self.handle.with_read(|conn| {
            let mut out = HashMap::with_capacity(ids.len());
            for post_id in ids {
                if let Some(po) = get_post(conn, uid, &post_id)? {
                    out.insert(
                        post_id.clone(),
                        PostMetadataRow {
                            post_id,
                            content: po.content,
                            posted_at: po.posted_at,
                            source: po.source,
                            bid: po.bid,
                        },
                    );
                }
            }
            Ok(out)
        })
    }

    /// Return uploaded photos whose Google Photos caption is not applied yet.
    pub fn get_photos_needing_caption(
        &self,
        limit: usize,
    ) -> Result<Vec<CaptionPhotoRow>, DbError> {
        self.handle.with_read(|conn| {
            let sql = format!(
                "SELECT {}, po.content, po.posted_at, po.source, po.bid, a.name \
                 FROM photos p INDEXED BY idx_photos_caption_pending \
                 LEFT JOIN posts po ON po.uid = p.uid AND po.post_id = p.post_id \
                 LEFT JOIN users u ON u.uid = p.uid \
                 LEFT JOIN albums a ON a.album_num = u.album_num \
                 WHERE p.status = 'uploaded' AND p.dedup_key IS NOT NULL \
                 AND p.caption_status <> 'applied' AND NOT {IS_WATCH_ADD_ONLY} \
                 ORDER BY COALESCE(p.taken_ts, 0.0) DESC, p.uid ASC, p.pid ASC \
                 LIMIT ?1",
                qualified_photo_columns("p")
            );
            let limit_param = if limit == 0 {
                -1
            } else {
                i64::try_from(limit).unwrap_or(i64::MAX)
            };
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query(params![limit_param])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                let ph = photo_from_row(row)?;
                out.push(CaptionPhotoRow {
                    uid: row.get::<_, String>(0)?,
                    pid: row.get::<_, String>(1)?,
                    post_id: ph.post_id,
                    dedup_key: ph.dedup_key.unwrap_or_default(),
                    media_key: ph.media_key,
                    filename: ph.filename,
                    album_name: row.get("name")?,
                    caption_status: ph.caption_status,
                    caption_attempts: ph.caption_attempts,
                    content: row.get("content")?,
                    posted_at: row.get("posted_at")?,
                    source: row.get("source")?,
                    bid: row.get("bid")?,
                });
            }
            Ok(out)
        })
    }

    /// Count uploaded photos whose Google Photos caption is not applied yet.
    pub fn count_photos_needing_caption(&self) -> Result<i64, DbError> {
        self.handle.with_read(|conn| {
            let sql = format!(
                "SELECT COUNT(*) FROM photos p INDEXED BY idx_photos_caption_pending
                 WHERE p.status = 'uploaded' AND p.dedup_key IS NOT NULL
                 AND p.caption_status <> 'applied' AND NOT {IS_WATCH_ADD_ONLY}",
            );
            let count: i64 = conn.query_row(&sql, [], |row| row.get(0))?;
            Ok(count)
        })
    }

    /// Count the given uploaded photos whose Google Photos caption is not applied yet.
    pub fn count_pending_captions(
        &self,
        uid: &str,
        pids: &[impl AsRef<str>],
    ) -> Result<i64, DbError> {
        let ids = unique_ids(pids);
        if ids.is_empty() {
            return Ok(0);
        }
        self.handle.with_read(|conn| {
            let placeholders = vec!["?"; ids.len()].join(", ");
            let sql = format!(
                "SELECT COUNT(*) FROM photos p WHERE p.uid = ? AND p.pid IN ({placeholders})
                 AND p.status = 'uploaded' AND p.dedup_key IS NOT NULL
                 AND p.caption_status <> 'applied' AND NOT {IS_WATCH_ADD_ONLY}"
            );
            let mut values: Vec<rusqlite::types::Value> =
                vec![rusqlite::types::Value::Text(uid.to_owned())];
            values.extend(ids.iter().map(|p| rusqlite::types::Value::Text(p.clone())));
            let count: i64 =
                conn.query_row(&sql, rusqlite::params_from_iter(values.iter()), |row| {
                    row.get(0)
                })?;
            Ok(count)
        })
    }

    fn mutate_photos_tx<T>(
        &self,
        items: &[T],
        key: impl Fn(&T) -> (&str, &str),
        mut mutate: impl FnMut(&T, &mut StoredPhoto),
    ) -> Result<(), DbError> {
        if items.is_empty() {
            return Ok(());
        }
        self.handle.with_write(|conn| {
            let now = now_utc_sql();
            for item in items {
                let (uid, pid) = key(item);
                if let Some(mut ph) = get_photo(conn, uid, pid)? {
                    mutate(item, &mut ph);
                    ph.updated_at.clone_from(&now);
                    put_photo(conn, uid, pid, &ph)?;
                }
            }
            Ok(())
        })
    }

    fn mark_caption_status(
        &self,
        items: &[(String, String)],
        status: CaptionStatus,
    ) -> Result<(), DbError> {
        self.mutate_photos_tx(
            items,
            |(u, p)| (u.as_str(), p.as_str()),
            |_, ph| {
                ph.caption_status = status;
                ph.caption_attempts += 1;
            },
        )
    }

    /// Record that captions were applied for multiple photos in one transaction.
    pub fn mark_captions_applied(&self, items: &[(String, String)]) -> Result<(), DbError> {
        self.mark_caption_status(items, CaptionStatus::Applied)
    }

    /// Record failed caption attempts for multiple photos in one transaction.
    pub fn mark_captions_failed(&self, items: &[(String, String)]) -> Result<(), DbError> {
        self.mark_caption_status(items, CaptionStatus::Failed)
    }

    /// Return uploaded photos whose score qualifies them for favoriting.
    pub fn get_favorite_candidates(
        &self,
        min_score: f64,
        limit: Option<usize>,
        album_min_scores: Option<&HashMap<String, f64>>,
    ) -> Result<Vec<FavoritePhotoRow>, DbError> {
        if let Some(scores) = album_min_scores
            && scores.is_empty()
        {
            return Ok(Vec::new());
        }
        let floor_score = match album_min_scores {
            Some(scores) => scores.values().copied().fold(f64::INFINITY, f64::min),
            None => min_score,
        };

        self.handle.with_read(|conn| {
            let sql = format!(
                "SELECT {}, a.name FROM photos p \
                 LEFT JOIN users u ON u.uid = p.uid \
                 LEFT JOIN albums a ON a.album_num = u.album_num \
                 WHERE p.status = 'uploaded' AND p.dedup_key IS NOT NULL AND p.is_favorite = 0 \
                 AND p.photo_score >= ?1 AND NOT {IS_WATCH_ADD_ONLY} \
                 ORDER BY p.photo_score DESC, COALESCE(p.taken_ts, 0.0) DESC, p.uid ASC, p.pid ASC",
                qualified_photo_columns("p")
            );
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query(params![floor_score])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                let ph = photo_from_row(row)?;
                if ph.photo_score < floor_score {
                    continue;
                }
                let album_name: Option<String> = row.get("name")?;
                if let Some(scores) = album_min_scores {
                    let Some(ref alb) = album_name else {
                        continue;
                    };
                    let Some(&req_score) = scores.get(alb) else {
                        continue;
                    };
                    if ph.photo_score < req_score {
                        continue;
                    }
                }
                let Some(dedup_key) = ph.dedup_key else {
                    continue;
                };
                out.push(FavoritePhotoRow {
                    uid: row.get::<_, String>(0)?,
                    pid: row.get::<_, String>(1)?,
                    post_id: ph.post_id,
                    dedup_key,
                    media_key: ph.media_key,
                    filename: ph.filename,
                    album_name,
                    photo_score: ph.photo_score,
                });
                if let Some(n) = limit
                    && n > 0
                    && out.len() >= n
                {
                    break;
                }
            }
            Ok(out)
        })
    }

    /// Return the subset of `(uid, pid)` pairs that are still `Uploaded` and not yet favorited.
    pub fn filter_favoritable_photos(
        &self,
        items: &[(String, String)],
    ) -> Result<HashSet<(String, String)>, DbError> {
        if items.is_empty() {
            return Ok(HashSet::new());
        }
        self.handle.with_read(|conn| {
            let mut active = HashSet::with_capacity(items.len());
            for (uid, pid) in items {
                if let Some(ph) = get_photo(conn, uid, pid)?
                    && ph.status == PhotoStatus::Uploaded
                    && !ph.is_favorite
                {
                    active.insert((uid.clone(), pid.clone()));
                }
            }
            Ok(active)
        })
    }

    /// Record whether a Google Photos item is marked as favorite.
    pub fn set_photo_favorite(
        &self,
        uid: &str,
        pid: &str,
        is_favorite: bool,
    ) -> Result<(), DbError> {
        self.set_photos_favorite(&[(uid.to_owned(), pid.to_owned())], is_favorite)
    }

    /// Record whether multiple Google Photos items are marked as favorite in one transaction.
    pub fn set_photos_favorite(
        &self,
        items: &[(String, String)],
        is_favorite: bool,
    ) -> Result<(), DbError> {
        self.mutate_photos_tx(
            items,
            |(u, p)| (u.as_str(), p.as_str()),
            |_, ph| {
                ph.is_favorite = is_favorite;
            },
        )
    }

    /// Return uploaded photos missing a `dedup_key`.
    pub fn get_photos_missing_dedup_key(
        &self,
        limit: usize,
    ) -> Result<Vec<MissingDedupPhotoRow>, DbError> {
        self.handle.with_read(|conn| {
            let limit_param = if limit == 0 {
                -1
            } else {
                i64::try_from(limit).unwrap_or(i64::MAX)
            };
            let mut stmt = conn.prepare(
                "SELECT uid, pid, filename FROM photos WHERE status = 'uploaded' \
                 AND dedup_key IS NULL AND filename IS NOT NULL \
                 ORDER BY taken_ts DESC, uid ASC, pid ASC LIMIT ?1",
            )?;
            let out = stmt
                .query_map(params![limit_param], |row| {
                    Ok(MissingDedupPhotoRow {
                        uid: row.get(0)?,
                        pid: row.get(1)?,
                        filename: row.get(2)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(out)
        })
    }

    /// Store Google Photos dedup keys for multiple `(uid, pid, dedup_key)` tuples in one transaction.
    pub fn set_photos_dedup_keys(&self, items: &[(String, String, String)]) -> Result<(), DbError> {
        self.mutate_photos_tx(
            items,
            |(u, p, _)| (u.as_str(), p.as_str()),
            |(_, _, dedup_key), ph| {
                ph.dedup_key = Some(dedup_key.clone());
            },
        )
    }
}
