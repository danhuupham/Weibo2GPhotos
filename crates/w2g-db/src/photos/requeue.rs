use std::collections::{BTreeSet, HashMap, HashSet};

use rusqlite::{Connection, params};
use w2g_core::models::PhotoStatus;

use super::cleanup::is_displaced_duplicate;
use super::{PhotosStore, RequeueStatusSummary};
use crate::albums::album_num_for_name_tx;
use crate::error::DbError;
use crate::rows::get_photo;
use crate::tx_mutations::{put_photo, refresh_post_statuses};
use crate::values::now_utc_sql;

impl PhotosStore {
    /// Retry only the reviewed failure. Preserve any partial upload for reconciliation.
    pub fn retry_failed_photo(&self, failure: &crate::FailureExample) -> Result<(), DbError> {
        self.handle.with_write(|conn| {
            let current = get_photo(conn, &failure.uid, &failure.pid)?;
            if !current.is_some_and(|photo| {
                failure.status == "failed"
                    && photo.status == PhotoStatus::Failed
                    && photo.updated_at == failure.updated_at
                    && photo.attempts == failure.attempts
                    && photo.last_error == failure.last_error
                    && photo.uploaded_at.is_none()
                    && photo.media_key.is_none()
                    && photo.dedup_key.is_none()
            }) {
                return Err(DbError::InvalidInput(
                    "This failure changed or has upload progress. Inspect it before retrying."
                        .into(),
                ));
            }
            let keys = [(failure.uid.clone(), failure.pid.clone())];
            requeue_photo_chunk(conn, &keys, PhotoStatus::Failed, &mut HashSet::new())?;
            Ok(())
        })
    }

    /// Transition rejected or failed photos of `from_status` back to `Pending` in chunked transactions.
    pub fn requeue_photos_by_status(
        &self,
        from_status: PhotoStatus,
        album: Option<&str>,
        uid: Option<&str>,
        dry_run: bool,
    ) -> Result<RequeueStatusSummary, DbError> {
        const CHUNK_SIZE: usize = 5_000;
        if matches!(
            from_status,
            PhotoStatus::Pending | PhotoStatus::Uploaded | PhotoStatus::Trashed
        ) {
            return Err(DbError::InvalidInput(format!(
                "cannot requeue photos with status '{}'",
                from_status.as_str()
            )));
        }
        let keys = self
            .handle
            .with_read(|conn| collect_requeue_keys(conn, from_status, album, uid))?;
        let matched = keys.len();
        let affected_uids = keys
            .iter()
            .map(|(u, _)| u.as_str())
            .collect::<HashSet<_>>()
            .len();
        if dry_run || keys.is_empty() {
            return Ok(RequeueStatusSummary {
                status: from_status,
                matched,
                requeued: 0,
                affected_uids,
                affected_posts: 0,
            });
        }
        let mut requeued = 0usize;
        let mut affected_posts: HashSet<(String, String)> = HashSet::new();
        for chunk in keys.chunks(CHUNK_SIZE) {
            let chunk_requeued = self.handle.with_write(|conn| {
                requeue_photo_chunk(conn, chunk, from_status, &mut affected_posts)
            })?;
            requeued += chunk_requeued;
        }
        Ok(RequeueStatusSummary {
            status: from_status,
            matched,
            requeued,
            affected_uids,
            affected_posts: affected_posts.len(),
        })
    }
}

fn collect_requeue_keys(
    conn: &Connection,
    from_status: PhotoStatus,
    album: Option<&str>,
    uid: Option<&str>,
) -> Result<Vec<(String, String)>, DbError> {
    let album_num = match album {
        Some(name) => Some(
            album_num_for_name_tx(conn, name)?
                .ok_or_else(|| DbError::InvalidInput(format!("Album not found: {name}")))?,
        ),
        None => None,
    };
    let status = from_status.as_str();
    let mut keys: Vec<(String, String)> = Vec::new();
    if let Some(target_uid) = uid {
        if let Some(expected_alb) = album_num
            && crate::rows::get_user(conn, target_uid)?.and_then(|u| u.album_num)
                != Some(expected_alb)
        {
            return Ok(keys);
        }
        let mut stmt = conn.prepare(
            "SELECT pid FROM photos WHERE uid = ?1 AND status = ?2 ORDER BY taken_ts DESC, pid ASC",
        )?;
        keys = stmt
            .query_map(params![target_uid, status], |row| {
                Ok((target_uid.to_owned(), row.get::<_, String>(0)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
    } else if let Some(alb) = album_num {
        let mut stmt = conn.prepare(
            "SELECT p.uid, p.pid FROM photos p JOIN users u ON u.uid = p.uid \
             WHERE u.album_num = ?1 AND p.status = ?2 ORDER BY p.taken_ts DESC, p.uid ASC, p.pid ASC",
        )?;
        keys = stmt
            .query_map(params![i64::from(alb), status], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
    } else {
        let mut stmt = conn.prepare(
            "SELECT uid, pid FROM photos WHERE status = ?1 ORDER BY taken_ts DESC, uid ASC, pid ASC",
        )?;
        keys = stmt
            .query_map(params![status], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
    }
    if from_status == PhotoStatus::Duplicate && !keys.is_empty() {
        let mut filtered = Vec::with_capacity(keys.len());
        for (account_uid, photo_id) in keys {
            let Some(ph) = get_photo(conn, &account_uid, &photo_id)? else {
                continue;
            };
            if ph.status == PhotoStatus::Duplicate && !is_displaced_duplicate(&ph) {
                filtered.push((account_uid, photo_id));
            }
        }
        keys = filtered;
    }
    Ok(keys)
}

fn requeue_photo_chunk(
    conn: &Connection,
    chunk: &[(String, String)],
    from_status: PhotoStatus,
    affected_posts: &mut HashSet<(String, String)>,
) -> Result<usize, DbError> {
    let now = now_utc_sql();
    let mut requeued = 0usize;
    let mut posts_by_uid: HashMap<&str, BTreeSet<String>> = HashMap::new();
    for (uid, pid) in chunk {
        let Some(mut photo) = get_photo(conn, uid, pid)? else {
            continue;
        };
        if photo.status != from_status {
            continue;
        }
        if from_status == PhotoStatus::Duplicate && is_displaced_duplicate(&photo) {
            continue;
        }
        photo.status = PhotoStatus::Pending;
        photo.attempts = 0;
        photo.last_error = None;
        // Stale upload progress must not resurrect an old attach/reconcile.
        photo.media_key = None;
        photo.dedup_key = None;
        photo.processed_at = None;
        photo.face_count = None;
        photo.face_confidence = None;
        photo.face_box_norm = None;
        photo.photo_score = 0.0;
        photo.screen_version = None;
        photo.updated_at.clone_from(&now);
        put_photo(conn, uid, pid, &photo)?;
        requeued += 1;
        affected_posts.insert((uid.clone(), photo.post_id.clone()));
        posts_by_uid
            .entry(uid.as_str())
            .or_default()
            .insert(photo.post_id);
    }
    for (uid, post_ids) in posts_by_uid {
        let ids: Vec<&str> = post_ids.iter().map(String::as_str).collect();
        refresh_post_statuses(conn, uid, &ids)?;
    }
    Ok(requeued)
}
