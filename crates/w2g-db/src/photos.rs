//! Photo state commits, replacements, trashing/restoring, and cover candidate queries over SQLite.
//!
//! Key items: `PhotosStore`, `PhotoFailureParams`, `PendingUpload`,
//! `UploadCheckpoint`, `RequeueStatusSummary`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use rusqlite::{Connection, params};
use serde::Serialize;
use w2g_core::cleanup_notes::{is_archive_note, is_structured_cleanup_note};
use w2g_core::models::{CaptionStatus, NormalizedFaceBox, PhotoStatus};

use crate::album_covers::PRIMARY_START_YEAR;
use crate::album_shards::get_album_shards_by_num_tx;
use crate::albums::{album_num_for_name_tx, ensure_runtime_album_for_uids_tx};
use crate::core::DbHandle;
use crate::error::DbError;
use crate::queries;
use crate::records::{CoverCandidate, PhotoRecord, PostRecord, UidBatchCommit, UploadedMediaRow};
use crate::rows::{StoredPhoto, get_photo, insert_user, query_one, valid_face_box};
use crate::tx_mutations::{
    checkpoint_photo_tx, clear_stale_album_covers, ensure_posts, ensure_user, move_photo_status,
    put_photo, refresh_post_statuses, stage_post_metadata, unique_ids, upsert_photos,
};
use crate::values::{normalize_ext, now_local_rfc3339, now_utc_sql, resolve_ts, truncate_error};

/// Note prefix persisted on displaced `duplicate` rows until Google Photos trash settles.
pub const DISPLACED_TRASH_PENDING_PREFIX: &str = "trash-pending:";

/// Outcome of [`PhotosStore::requeue_photos_by_status`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RequeueStatusSummary {
    pub status: PhotoStatus,
    pub matched: usize,
    pub requeued: usize,
    pub affected_uids: usize,
    pub affected_posts: usize,
}

/// Parameters for [`PhotosStore::record_photo_failure`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhotoFailureParams<'a> {
    pub uid: &'a str,
    pub pid: &'a str,
    pub post_id: &'a str,
    pub error: &'a str,
    pub pic_idx: i32,
    pub total_pics: i32,
    pub ext: &'a str,
    pub taken_at: Option<&'a str>,
    pub taken_ts: Option<f64>,
    pub live_video_url: Option<&'a str>,
}

/// Stored upload progress of one `pending` photo row.
///
/// A nonempty media key means the item already reached the Google Photos
/// library and only the album attach remains; a dedup key without a media key
/// means the hash was computed but no commit is known yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingUpload {
    /// Only a dedup hash is stored: reconcile against the library by that hash.
    Reconcile {
        /// Nonempty SHA-1 dedup key computed before any library commit.
        dedup_key: String,
    },
    /// A committed media key is stored: attach it to the album, do not re-upload.
    Attach {
        /// Nonempty Google Photos media key of the already-committed item.
        media_key: String,
        /// Stored dedup key, when the commit recorded one.
        dedup_key: Option<String>,
    },
}

/// One upload-progress checkpoint for [`PhotosStore::checkpoint_uploads`].
#[derive(Debug, Clone)]
pub struct UploadCheckpoint<'a> {
    /// Logical album owning `uid`; missing album/user/post stubs are created.
    pub album_name: &'a str,
    /// Weibo account UID owning the photo.
    pub uid: &'a str,
    /// Photo metadata and upload keys to store (`Pending` or `Trashed`).
    pub photo: PhotoRecord,
}

/// Persistence for completed and failed photo processing results.
#[derive(Debug, Clone)]
pub struct PhotosStore {
    handle: Arc<DbHandle>,
}

/// A detected crop for one previously screened photo.
#[derive(Debug, PartialEq)]
pub struct PhotoFaceBox {
    pub uid: String,
    pub pid: String,
    pub bounds: NormalizedFaceBox,
}

fn stored_cleanup_note(note: &str) -> String {
    if is_structured_cleanup_note(note) {
        note.to_owned()
    } else {
        truncate_error(note)
    }
}

impl PhotosStore {
    pub(crate) const fn new(handle: Arc<DbHandle>) -> Self {
        Self { handle }
    }

    /// Fill missing crops only. A concurrent requeue or fresh detection wins.
    pub fn backfill_face_boxes(
        &self,
        boxes: Vec<PhotoFaceBox>,
    ) -> Result<Vec<PhotoFaceBox>, DbError> {
        if boxes.is_empty() {
            return Ok(boxes);
        }
        self.handle.with_write(|conn| {
            let mut update = conn.prepare_cached(
                "UPDATE photos SET face_x = ?, face_y = ?, face_w = ?, face_h = ? \
                 WHERE uid = ? AND pid = ? AND face_count > 0 AND face_x IS NULL \
                 AND face_y IS NULL AND face_w IS NULL AND face_h IS NULL",
            )?;
            let mut saved = Vec::new();
            for face in boxes {
                let (x, y, w, h) = face.bounds;
                if valid_face_box(&face.bounds)
                    && update.execute(params![x, y, w, h, face.uid, face.pid])? == 1
                {
                    saved.push(face);
                }
            }
            Ok(saved)
        })
    }

    /// Atomically persist one batch of processed photos and post metadata.
    pub fn record_batch_sync(
        &self,
        uid: &str,
        batch: i64,
        post_ids: &[impl AsRef<str>],
        photos: &[PhotoRecord],
        album_name: Option<&str>,
        posts: &[PostRecord],
    ) -> Result<(), DbError> {
        self.record_batch_sync_with_failures(uid, batch, post_ids, photos, &[], album_name, posts)
    }

    /// Atomically persist processed batch records alongside any retryable photo failures in one commit.
    pub fn record_batch_sync_with_failures(
        &self,
        uid: &str,
        batch: i64,
        post_ids: &[impl AsRef<str>],
        photos: &[PhotoRecord],
        failures: &[PhotoFailureParams<'_>],
        album_name: Option<&str>,
        posts: &[PostRecord],
    ) -> Result<(), DbError> {
        let owned_post_ids: Vec<String> = post_ids.iter().map(|s| s.as_ref().to_owned()).collect();
        let commits = [UidBatchCommit {
            uid,
            post_ids: &owned_post_ids,
            photos,
            failures,
            posts,
        }];
        let _ = self.record_commits_internal(album_name, &commits, Some(batch))?;
        Ok(())
    }

    /// Atomically commit multiple UIDs' processed batches for `album_name` in one transaction.
    ///
    /// Returns `(uid, new_batches_synced)` pairs in input order.
    pub fn record_album_batch_sync(
        &self,
        album_name: &str,
        commits: &[UidBatchCommit<'_>],
    ) -> Result<Vec<(String, i64)>, DbError> {
        self.record_commits_internal(Some(album_name), commits, None)
    }

    fn record_commits_internal(
        &self,
        album_name: Option<&str>,
        commits: &[UidBatchCommit<'_>],
        batch_override: Option<i64>,
    ) -> Result<Vec<(String, i64)>, DbError> {
        if commits.is_empty() {
            return Ok(Vec::new());
        }
        for commit in commits {
            if let Some(mismatched) = commit.failures.iter().find(|f| f.uid != commit.uid) {
                return Err(DbError::InvalidInput(format!(
                    "PhotoFailureParams.uid '{}' does not match batch uid '{}'",
                    mismatched.uid, commit.uid
                )));
            }
        }

        self.handle.with_write(|conn| {
            let now = now_utc_sql();
            if let Some(alb) = album_name.map(str::trim).filter(|s| !s.is_empty()) {
                let uids: Vec<String> = commits.iter().map(|c| c.uid.to_owned()).collect();
                let _ = ensure_runtime_album_for_uids_tx(conn, alb, &uids)?;
            }

            let mut out = Vec::with_capacity(commits.len());
            for commit in commits {
                ensure_user(conn, commit.uid)?;
                let mut combined_posts: Vec<String> = commit.post_ids.to_vec();
                combined_posts.extend(commit.failures.iter().map(|f| f.post_id.to_owned()));
                let unique_post_ids = unique_ids(&combined_posts);

                let all_post_ids = stage_post_metadata(
                    conn,
                    commit.uid,
                    &unique_post_ids,
                    commit.photos.iter().map(|p| p.post_id.as_str()),
                    commit.posts,
                )?;
                for failure in commit.failures {
                    Self::record_photo_failure_tx(conn, failure, &now)?;
                }
                if !commit.photos.is_empty() {
                    upsert_photos(conn, commit.uid, commit.photos)?;
                }
                refresh_post_statuses(conn, commit.uid, &all_post_ids)?;

                let batches = if let Some(mut u) = crate::rows::get_user(conn, commit.uid)? {
                    u.batches_synced = batch_override.unwrap_or(u.batches_synced + 1);
                    u.updated_at.clone_from(&now);
                    insert_user(conn, commit.uid, &u)?;
                    u.batches_synced
                } else {
                    0
                };
                out.push((commit.uid.to_owned(), batches));
            }
            Ok(out)
        })
    }

    /// Look up an existing screening/upload verdict for `pid` across all UIDs belonging to `album_num`.
    pub fn find_same_album_pid_verdict(
        &self,
        album_num: u32,
        pid: &str,
        screen_version: i32,
    ) -> Result<Option<PhotoStatus>, DbError> {
        self.handle.with_read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT p.status, p.screen_version FROM photos p \
                 JOIN users u ON u.uid = p.uid \
                 WHERE p.pid = ?1 AND u.album_num = ?2 ORDER BY p.uid ASC",
            )?;
            let mut rows = stmt.query(params![pid, i64::from(album_num)])?;
            let mut fallback: Option<PhotoStatus> = None;
            while let Some(row) = rows.next()? {
                let status_text: String = row.get(0)?;
                let status: PhotoStatus = status_text
                    .parse()
                    .map_err(|e| DbError::Corrupt(format!("bad photo status: {e}")))?;
                let version: Option<i64> = row.get(1)?;
                if status != PhotoStatus::Pending
                    && status != PhotoStatus::Failed
                    && version.is_some_and(|v| v >= i64::from(screen_version))
                {
                    if status == PhotoStatus::Uploaded {
                        return Ok(Some(PhotoStatus::Uploaded));
                    }
                    if fallback.is_none() {
                        fallback = Some(status);
                    }
                }
            }
            Ok(fallback)
        })
    }

    /// Count a failed album attach for each (UID, PID, media key) still awaiting that key.
    /// Keep the library checkpoint and ignore rows settled concurrently by search-and-trash.
    pub fn record_attach_failures(&self, keys: &[(&str, &str, &str)]) -> Result<(), DbError> {
        if keys.is_empty() {
            return Ok(());
        }
        self.handle.with_write(|conn| {
            let now = now_utc_sql();
            let mut stmt = conn.prepare_cached(
                "UPDATE photos SET attempts = attempts + 1, updated_at = ?1 \
                 WHERE uid = ?2 AND pid = ?3 AND media_key = ?4 AND status = 'pending'",
            )?;
            for &(uid, pid, media_key) in keys {
                if stmt.execute(params![now, uid, pid, media_key])? > 0 {
                    crate::watch_rechecks::forget_first_attempt(conn, uid, pid)?;
                }
            }
            Ok(())
        })
    }

    fn record_photo_failure_tx(
        conn: &Connection,
        params: &PhotoFailureParams<'_>,
        now: &str,
    ) -> Result<(), DbError> {
        let ext = normalize_ext(Some(params.ext));
        let resolved_ts = resolve_ts(params.taken_ts, params.taken_at);
        let err_text = Some(truncate_error(params.error));

        let next = if let Some(mut prev) = get_photo(conn, params.uid, params.pid)? {
            prev.pic_idx = i64::from(params.pic_idx);
            prev.total_pics = i64::from(params.total_pics);
            prev.ext = ext;
            if prev.taken_at.is_none() {
                prev.taken_at = params.taken_at.map(ToOwned::to_owned);
            }
            if prev.taken_ts.is_none() {
                prev.taken_ts = resolved_ts;
            }
            if prev.live_video_url.is_none() {
                prev.live_video_url = params.live_video_url.map(ToOwned::to_owned);
            }
            prev.attempts += 1;
            prev.last_error = err_text;
            prev.updated_at.clone_from(&now.to_owned());
            prev
        } else {
            StoredPhoto {
                post_id: params.post_id.to_owned(),
                pic_idx: i64::from(params.pic_idx),
                total_pics: i64::from(params.total_pics),
                ext,
                status: PhotoStatus::Pending,
                taken_at: params.taken_at.map(ToOwned::to_owned),
                taken_ts: resolved_ts,
                discovered_at: now.to_owned(),
                processed_at: None,
                uploaded_at: None,
                attempts: 1,
                last_error: err_text,
                phash: None,
                width: None,
                height: None,
                face_count: None,
                face_confidence: None,
                face_box_norm: None,
                photo_score: 0.0,
                live_video_url: params.live_video_url.map(ToOwned::to_owned),
                live_embedded: false,
                live_bytes: None,
                final_bytes: None,
                screen_version: None,
                mux_version: None,
                media_key: None,
                filename: None,
                dedup_key: None,
                caption_status: CaptionStatus::Pending,
                caption_attempts: 0,
                is_favorite: false,
                updated_at: now.to_owned(),
            }
        };
        put_photo(conn, params.uid, params.pid, &next)
    }

    /// Record a failed attempt while keeping the photo in the pending queue.
    pub fn record_photo_failure(&self, params: &PhotoFailureParams<'_>) -> Result<(), DbError> {
        self.handle.with_write(|conn| {
            ensure_user(conn, params.uid)?;
            ensure_posts(conn, params.uid, &[params.post_id])?;
            let now = now_utc_sql();
            Self::record_photo_failure_tx(conn, params, &now)?;
            refresh_post_statuses(conn, params.uid, &[params.post_id])
        })
    }

    /// Return the stored upload progress of a `pending` photo, if any.
    ///
    /// A nonempty media key yields [`PendingUpload::Attach`] regardless of
    /// `last_error` (a later retryable failure does not erase the commit);
    /// otherwise a nonempty dedup key yields [`PendingUpload::Reconcile`].
    /// Missing rows, non-`pending` rows, and keyless pending rows return `None`.
    pub fn pending_upload(&self, uid: &str, pid: &str) -> Result<Option<PendingUpload>, DbError> {
        self.handle.with_read(|conn| {
            let row = query_one(
                conn,
                "SELECT media_key, dedup_key FROM photos \
                 WHERE uid = ?1 AND pid = ?2 AND status = 'pending'",
                params![uid, pid],
                |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                    ))
                },
            )?;
            Ok(match row {
                Some((Some(media_key), dedup_key)) if !media_key.is_empty() => {
                    Some(PendingUpload::Attach {
                        media_key,
                        dedup_key: dedup_key.filter(|k| !k.is_empty()),
                    })
                }
                Some((_, Some(dedup_key))) if !dedup_key.is_empty() => {
                    Some(PendingUpload::Reconcile { dedup_key })
                }
                _ => None,
            })
        })
    }

    /// Persist upload progress (metadata and keys) for a batch in one transaction.
    ///
    /// Missing album, user, post, and photo rows are created as stubs so direct
    /// commit callers need no prior discovery write, but `batches_synced` is
    /// never advanced. Only `Pending` and `Trashed` records are accepted
    /// (`Trashed` requires a media key and refreshes its post); a `Pending`
    /// checkpoint explicitly replaces both upload keys, so `None`/`None`
    /// clears a dead key, while a checkpoint that would undo a stored
    /// `uploaded`/`trashed` row is rejected and rolls back the whole batch.
    pub fn checkpoint_uploads(&self, rows: &[UploadCheckpoint<'_>]) -> Result<(), DbError> {
        if rows.is_empty() {
            return Ok(());
        }
        validate_upload_checkpoints(rows)?;
        self.handle.with_write(|conn| {
            // `normalize_uids` does not dedupe, so collect each album's UIDs
            // in a set first: one user lookup per UID, not one per photo.
            let mut uids_by_album: HashMap<&str, HashSet<&str>> = HashMap::new();
            for row in rows {
                uids_by_album
                    .entry(row.album_name)
                    .or_default()
                    .insert(row.uid);
            }
            for (album_name, uids) in &uids_by_album {
                let owned: Vec<String> = uids.iter().map(|u| (*u).to_owned()).collect();
                let _ = ensure_runtime_album_for_uids_tx(conn, album_name, &owned)?;
            }
            let mut posts_by_uid: HashMap<&str, Vec<&str>> = HashMap::new();
            for row in rows {
                posts_by_uid
                    .entry(row.uid)
                    .or_default()
                    .push(row.photo.post_id.as_str());
            }
            for (uid, post_ids) in &posts_by_uid {
                ensure_posts(conn, uid, post_ids)?;
            }
            let now_utc = now_utc_sql();
            let now_local = now_local_rfc3339();
            let mut trashed_posts_by_uid: HashMap<&str, Vec<&str>> = HashMap::new();
            for row in rows {
                if checkpoint_photo_tx(conn, row.uid, &row.photo, &now_utc, &now_local)? {
                    trashed_posts_by_uid
                        .entry(row.uid)
                        .or_default()
                        .push(row.photo.post_id.as_str());
                }
            }
            for (uid, post_ids) in &trashed_posts_by_uid {
                refresh_post_statuses(conn, uid, post_ids)?;
            }
            Ok(())
        })
    }

    /// Record that a better copy displaced this uploaded photo.
    pub fn mark_replaced(&self, uid: &str, pid: &str, note: &str) -> Result<bool, DbError> {
        Ok(self.mark_replaced_batch(&[(uid, pid)], note)? > 0)
    }

    /// Record multiple displaced uploaded photos in a single write transaction.
    pub fn mark_replaced_batch(
        &self,
        items: &[(&str, &str)],
        note: &str,
    ) -> Result<usize, DbError> {
        if items.is_empty() {
            return Ok(0);
        }
        let truncated = truncate_error(note);
        self.handle.with_write(|conn| {
            let mut moved_count = 0_usize;
            for &(uid, pid) in items {
                if move_photo_status(
                    conn,
                    uid,
                    pid,
                    PhotoStatus::Uploaded,
                    PhotoStatus::Duplicate,
                    Some(&truncated),
                )? {
                    moved_count += 1;
                }
            }
            if moved_count > 0 {
                clear_stale_album_covers(conn)?;
            }
            Ok(moved_count)
        })
    }

    /// Move uploaded rows (and any sibling `attach-pending` rows) trashed in Google Photos to `trashed`.
    pub fn mark_trashed_by_dedup_keys(
        &self,
        notes: &HashMap<String, String>,
    ) -> Result<usize, DbError> {
        let keys: Vec<String> = unique_ids(
            &notes
                .keys()
                .filter(|k| !k.is_empty())
                .cloned()
                .collect::<Vec<_>>(),
        );
        if keys.is_empty() {
            return Ok(0);
        }
        self.handle.with_write(|conn| {
            let now = now_utc_sql();
            let uploaded_updated = Self::mutate_by_dedup_keys_tx(
                conn,
                &keys,
                PhotoStatus::Uploaded,
                &now,
                |dk, ph| {
                    let Some(raw_note) = notes.get(dk) else {
                        return false;
                    };
                    ph.status = PhotoStatus::Trashed;
                    ph.last_error = Some(stored_cleanup_note(raw_note));
                    true
                },
            )?;
            let mut affected_posts_by_uid: HashMap<String, Vec<String>> = HashMap::new();
            let pending_updated = Self::mutate_pending_attach_trashed_tx(
                conn,
                &keys,
                notes,
                &now,
                &mut affected_posts_by_uid,
            )?;
            for (uid, post_ids) in &affected_posts_by_uid {
                refresh_post_statuses(conn, uid, post_ids)?;
            }
            let total = uploaded_updated + pending_updated;
            if total > 0 {
                clear_stale_album_covers(conn)?;
            }
            Ok(total)
        })
    }

    fn mutate_pending_attach_trashed_tx(
        conn: &Connection,
        keys: &[String],
        notes: &HashMap<String, String>,
        now: &str,
        affected_posts_by_uid: &mut HashMap<String, Vec<String>>,
    ) -> Result<usize, DbError> {
        let mut updated = 0_usize;
        for dk in keys {
            let Some(raw_note) = notes.get(dk) else {
                continue;
            };
            let targets = dedup_targets(conn, dk, PhotoStatus::Pending)?;
            for (uid, pid) in targets {
                // Only siblings holding a committed media key settle as trashed;
                // intent-only (dedup-only) pending rows stay queued.
                if let Some(mut ph) = get_photo(conn, &uid, &pid)?
                    && ph.status == PhotoStatus::Pending
                    && ph.media_key.as_deref().is_some_and(|k| !k.is_empty())
                {
                    ph.status = PhotoStatus::Trashed;
                    ph.last_error = Some(stored_cleanup_note(raw_note));
                    ph.updated_at.clone_from(&now.to_owned());
                    let post_id = ph.post_id.clone();
                    put_photo(conn, &uid, &pid, &ph)?;
                    affected_posts_by_uid.entry(uid).or_default().push(post_id);
                    updated += 1;
                }
            }
        }
        Ok(updated)
    }

    /// Record `archive:<source>` notes on uploaded rows moved to Google Photos Archive.
    pub fn mark_archived_notes_by_dedup_keys(
        &self,
        notes_by_dedup_key: &HashMap<String, String>,
    ) -> Result<usize, DbError> {
        let keys: Vec<String> = notes_by_dedup_key
            .keys()
            .filter(|k| !k.is_empty())
            .cloned()
            .collect();
        self.mutate_by_dedup_keys(&keys, PhotoStatus::Uploaded, false, |dk, ph| {
            let Some(raw_note) = notes_by_dedup_key.get(dk) else {
                return false;
            };
            ph.last_error = Some(stored_cleanup_note(raw_note));
            true
        })
    }

    /// Read distinct non-empty library keys and their notes for trashed rows.
    pub fn trashed_key_notes(&self) -> Result<Vec<(String, String)>, DbError> {
        self.handle.with_read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT dedup_key, last_error FROM photos WHERE status = 'trashed' \
                 AND dedup_key IS NOT NULL AND dedup_key <> '' AND last_error IS NOT NULL",
            )?;
            let notes = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(notes)
        })
    }

    /// Return distinct non-empty dedup keys of trashed rows matching `note` exactly.
    pub fn trashed_dedup_keys_with_note(&self, note: &str) -> Result<Vec<String>, DbError> {
        let expected = stored_cleanup_note(note);
        self.handle.with_read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT dedup_key FROM photos WHERE status = 'trashed' \
                 AND last_error = ?1 AND dedup_key IS NOT NULL AND dedup_key <> '' \
                 ORDER BY dedup_key ASC",
            )?;
            let out = stmt
                .query_map(params![expected], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(out)
        })
    }

    /// Move restored rows back from `trashed` to `uploaded` when `last_error` matches `expected_note`.
    pub fn restore_trashed_by_dedup_keys(
        &self,
        dedup_keys: &[impl AsRef<str>],
        expected_note: &str,
    ) -> Result<usize, DbError> {
        let expected = stored_cleanup_note(expected_note);
        self.mutate_by_dedup_keys(dedup_keys, PhotoStatus::Trashed, false, |_, ph| {
            if ph.last_error.as_deref() == Some(expected.as_str()) {
                ph.status = PhotoStatus::Uploaded;
                ph.last_error = None;
                true
            } else {
                false
            }
        })
    }

    /// Clear `archive:*` notes on active `uploaded` rows matching `dedup_keys`.
    pub fn clear_archived_notes_by_dedup_keys(
        &self,
        dedup_keys: &[impl AsRef<str>],
    ) -> Result<usize, DbError> {
        self.mutate_by_dedup_keys(dedup_keys, PhotoStatus::Uploaded, false, |_, ph| {
            if ph.last_error.as_deref().is_some_and(is_archive_note) {
                ph.last_error = None;
                true
            } else {
                false
            }
        })
    }

    /// Move any `trashed` rows matching `dedup_keys` back to `uploaded` and clear `last_error`.
    pub fn restore_trashed_by_dedup_keys_any_note(
        &self,
        dedup_keys: &[impl AsRef<str>],
    ) -> Result<usize, DbError> {
        self.mutate_by_dedup_keys(dedup_keys, PhotoStatus::Trashed, false, |_, ph| {
            ph.status = PhotoStatus::Uploaded;
            ph.last_error = None;
            true
        })
    }

    /// Return `(uid, pid, dedup_key)` pairs for displaced `duplicate` rows still awaiting remote trash.
    pub fn pending_displaced_trash_targets(
        &self,
    ) -> Result<Vec<(String, String, String)>, DbError> {
        self.handle.with_read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT uid, pid, dedup_key FROM photos WHERE status = 'duplicate' \
                 AND substr(last_error, 1, 14) = 'trash-pending:' \
                 AND dedup_key IS NOT NULL AND dedup_key <> '' \
                 ORDER BY taken_ts DESC, uid ASC, pid ASC",
            )?;
            let out = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(out)
        })
    }

    /// Return keys whose tracked photo rows all belong to an eligible UID and logical album.
    /// A Google Photos dedup key names a library item, not an album-specific copy.
    pub fn dedup_keys_owned_by_scope(
        &self,
        keys: &HashSet<&str>,
        selected_albums_by_uid: &HashMap<&str, &str>,
    ) -> Result<HashSet<String>, DbError> {
        self.filter_dedup_keys_by_owner(keys, |uid, album| {
            selected_albums_by_uid
                .get(uid)
                .is_some_and(|name| Some(*name) == album)
        })
    }

    /// Return keys with all tracked owners in one of the included albums and none excluded.
    pub fn dedup_keys_owned_by_albums(
        &self,
        keys: &HashSet<&str>,
        included: Option<&[String]>,
        excluded: &[String],
    ) -> Result<HashSet<String>, DbError> {
        self.filter_dedup_keys_by_owner(keys, |_, album| {
            album.is_some_and(|name| {
                included.is_none_or(|names| names.iter().any(|n| n == name))
                    && !excluded.iter().any(|n| n == name)
            })
        })
    }

    /// Restrict live library writes to items whose tracked owners all belong to this album.
    pub fn dedup_keys_owned_by_album(
        &self,
        keys: &HashSet<&str>,
        album: &str,
    ) -> Result<HashSet<String>, DbError> {
        self.filter_dedup_keys_by_owner(keys, |_, name| name == Some(album))
    }

    /// Return every album that tracks one of `keys` or a media-key alias of it.
    pub fn dedup_key_owner_albums(&self, keys: &HashSet<&str>) -> Result<HashSet<String>, DbError> {
        if keys.is_empty() {
            return Ok(HashSet::new());
        }
        self.handle.with_read(|conn| {
            let mut albums = HashSet::new();
            let mut media_keys = HashSet::new();
            let mut stmt = conn.prepare(
                "SELECT a.name, p.media_key FROM photos p \
                 LEFT JOIN users u ON u.uid = p.uid LEFT JOIN albums a ON a.album_num = u.album_num \
                 WHERE p.dedup_key = ?1",
            )?;
            for key in keys {
                let mut rows = stmt.query(params![key])?;
                while let Some(row) = rows.next()? {
                    if let Some(name) = row.get::<_, Option<String>>(0)? {
                        albums.insert(name);
                    }
                    if let Some(media_key) = row.get::<_, Option<String>>(1)?
                        && !media_key.is_empty()
                    {
                        media_keys.insert(media_key);
                    }
                }
            }
            if media_keys.is_empty() {
                return Ok(albums);
            }
            let mut stmt = conn.prepare(
                "SELECT DISTINCT a.name FROM photos p \
                 LEFT JOIN users u ON u.uid = p.uid LEFT JOIN albums a ON a.album_num = u.album_num \
                 WHERE p.media_key = ?1",
            )?;
            for media_key in media_keys {
                let mut rows = stmt.query(params![media_key])?;
                while let Some(row) = rows.next()? {
                    if let Some(name) = row.get::<_, Option<String>>(0)? {
                        albums.insert(name);
                    }
                }
            }
            Ok(albums)
        })
    }

    fn filter_dedup_keys_by_owner(
        &self,
        keys: &HashSet<&str>,
        is_selected: impl Fn(&str, Option<&str>) -> bool,
    ) -> Result<HashSet<String>, DbError> {
        if keys.is_empty() {
            return Ok(HashSet::new());
        }
        self.handle.with_read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT p.uid, a.name, p.media_key FROM photos p \
                 LEFT JOIN users u ON u.uid = p.uid LEFT JOIN albums a ON a.album_num = u.album_num \
                 WHERE p.dedup_key = ?1",
            )?;
            let mut owned = HashSet::new();
            let mut keys_by_media: HashMap<String, Vec<&str>> = HashMap::new();
            'keys: for &key in keys {
                let mut rows = stmt.query(params![key])?;
                let mut found = false;
                let mut media_keys = Vec::new();
                while let Some(row) = rows.next()? {
                    let uid: String = row.get(0)?;
                    let album: Option<String> = row.get(1)?;
                    if !is_selected(&uid, album.as_deref()) {
                        continue 'keys;
                    }
                    if let Some(media_key) = row.get::<_, Option<String>>(2)?
                        && !media_key.is_empty()
                    {
                        media_keys.push(media_key);
                    }
                    found = true;
                }
                if found {
                    owned.insert(key.to_owned());
                    for media_key in media_keys {
                        keys_by_media.entry(media_key).or_default().push(key);
                    }
                }
            }
            if keys_by_media.is_empty() {
                return Ok(owned);
            }
            // Indexed lookups also catch aliases with no dedup key, without scanning
            // the entire photo library for every live metadata batch.
            let mut stmt = conn.prepare(
                "SELECT DISTINCT p.uid, a.name FROM photos p \
                 LEFT JOIN users u ON u.uid = p.uid LEFT JOIN albums a ON a.album_num = u.album_num \
                 WHERE p.media_key = ?1",
            )?;
            for (media_key, keys) in keys_by_media {
                let mut rows = stmt.query(params![media_key])?;
                while let Some(row) = rows.next()? {
                    let uid: String = row.get(0)?;
                    let album: Option<String> = row.get(1)?;
                    if !is_selected(&uid, album.as_deref()) {
                        for key in &keys {
                            owned.remove(*key);
                        }
                        break;
                    }
                }
            }
            Ok(owned)
        })
    }

    /// Settle displaced `duplicate` rows and mark any concurrently-uploaded matching rows `trashed`.
    pub fn finalize_displaced_trash(
        &self,
        trashed_notes: &HashMap<String, String>,
        settled_duplicate_keys: &[String],
    ) -> Result<usize, DbError> {
        let settled_keys = unique_ids(settled_duplicate_keys);
        let trashed_keys: Vec<String> = trashed_notes
            .keys()
            .filter(|k| !k.is_empty())
            .cloned()
            .collect();
        if settled_keys.is_empty() && trashed_keys.is_empty() {
            return Ok(0);
        }
        self.handle.with_write(|conn| {
            let now = now_utc_sql();
            let dup_updated = Self::mutate_by_dedup_keys_tx(
                conn,
                &settled_keys,
                PhotoStatus::Duplicate,
                &now,
                |_, ph| {
                    let Some(rest) = ph
                        .last_error
                        .as_deref()
                        .and_then(|s| s.strip_prefix(DISPLACED_TRASH_PENDING_PREFIX))
                    else {
                        return false;
                    };
                    ph.last_error = (!rest.is_empty()).then(|| rest.to_owned());
                    true
                },
            )?;
            let trashed_uploaded = Self::mutate_by_dedup_keys_tx(
                conn,
                &trashed_keys,
                PhotoStatus::Uploaded,
                &now,
                |dk, ph| {
                    let Some(raw_note) = trashed_notes.get(dk) else {
                        return false;
                    };
                    ph.status = PhotoStatus::Trashed;
                    ph.last_error = Some(truncate_error(raw_note));
                    true
                },
            )?;
            if trashed_uploaded > 0 {
                clear_stale_album_covers(conn)?;
            }
            Ok(dup_updated + trashed_uploaded)
        })
    }

    fn mutate_by_dedup_keys(
        &self,
        dedup_keys: &[impl AsRef<str>],
        expected_status: PhotoStatus,
        clear_stale_covers: bool,
        mut apply: impl FnMut(&str, &mut StoredPhoto) -> bool,
    ) -> Result<usize, DbError> {
        let keys = unique_ids(dedup_keys);
        if keys.is_empty() {
            return Ok(0);
        }
        self.handle.with_write(|conn| {
            let now = now_utc_sql();
            let updated =
                Self::mutate_by_dedup_keys_tx(conn, &keys, expected_status, &now, &mut apply)?;
            if clear_stale_covers && updated > 0 {
                clear_stale_album_covers(conn)?;
            }
            Ok(updated)
        })
    }

    fn mutate_by_dedup_keys_tx(
        conn: &Connection,
        keys: &[String],
        expected_status: PhotoStatus,
        now: &str,
        mut apply: impl FnMut(&str, &mut StoredPhoto) -> bool,
    ) -> Result<usize, DbError> {
        let mut updated = 0_usize;
        for dk in keys {
            let targets = dedup_targets(conn, dk, expected_status)?;
            for (uid, pid) in targets {
                if let Some(mut ph) = get_photo(conn, &uid, &pid)?
                    && ph.status == expected_status
                    && apply(dk, &mut ph)
                {
                    ph.updated_at.clone_from(&now.to_owned());
                    put_photo(conn, &uid, &pid, &ph)?;
                    updated += 1;
                }
            }
        }
        Ok(updated)
    }

    /// Return sorted unique UIDs that own `pid`.
    pub fn find_uids_by_pid(&self, pid: &str) -> Result<Vec<String>, DbError> {
        self.handle
            .with_read(|conn| queries::photos::query_photo_uids_by_pid(conn, pid))
    }

    /// Return sorted unique `(uid, pid)` pairs belonging to `post_id` (optionally scoped to `uid`).
    pub fn find_keys_by_post_id(
        &self,
        uid: Option<&str>,
        post_id: &str,
    ) -> Result<Vec<(String, String)>, DbError> {
        self.handle
            .with_read(|conn| queries::photos::query_photo_keys_by_post_id(conn, uid, post_id))
    }

    /// Return the Google Photos dedup keys of active uploaded photos in the named albums.
    pub fn dedup_keys_for_albums(
        &self,
        album_names: &[impl AsRef<str>],
    ) -> Result<HashSet<String>, DbError> {
        let names = unique_ids(album_names);
        if names.is_empty() {
            return Ok(HashSet::new());
        }
        self.handle.with_read(|conn| {
            let mut album_nums: Vec<i64> = Vec::new();
            for name in &names {
                if let Some(num) = album_num_for_name_tx(conn, name)? {
                    album_nums.push(i64::from(num));
                }
            }
            if album_nums.is_empty() {
                return Ok(HashSet::new());
            }
            let placeholders = vec!["?"; album_nums.len()].join(", ");
            let sql = format!(
                "SELECT DISTINCT p.dedup_key FROM photos p JOIN users u ON u.uid = p.uid \
                 WHERE u.album_num IN ({placeholders}) AND p.status = 'uploaded' \
                 AND p.dedup_key IS NOT NULL"
            );
            let values: Vec<rusqlite::types::Value> = album_nums
                .iter()
                .map(|n| rusqlite::types::Value::Integer(*n))
                .collect();
            let mut stmt = conn.prepare(&sql)?;
            let out = stmt
                .query_map(rusqlite::params_from_iter(values.iter()), |row| {
                    row.get::<_, String>(0)
                })?
                .collect::<Result<HashSet<_>, _>>()?;
            Ok(out)
        })
    }

    /// Displaced Trash is library-wide, including uploaded aliases without a dedup key.
    pub fn has_uploaded_library_item(&self, dedup_key: &str) -> Result<bool, DbError> {
        self.handle.with_read(|conn| {
            Ok(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM photos WHERE dedup_key = ?1 AND status = 'uploaded') \
                 OR EXISTS(SELECT 1 FROM photos owner JOIN photos active \
                 ON active.media_key = owner.media_key AND active.status = 'uploaded' \
                 WHERE owner.dedup_key = ?1 AND owner.media_key <> '')",
                params![dedup_key],
                |row| row.get(0),
            )?)
        })
    }

    /// Return true when any currently uploaded photo still references `dedup_key`.
    pub fn has_uploaded_dedup_key(&self, dedup_key: &str) -> Result<bool, DbError> {
        if dedup_key.is_empty() {
            return Ok(false);
        }
        self.handle.with_read(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM photos WHERE dedup_key = ?1 AND status = 'uploaded'",
                params![dedup_key],
                |row| row.get(0),
            )?;
            Ok(count > 0)
        })
    }

    /// Return existing `last_error` notes keyed by `dedup_key` for active `uploaded` rows.
    pub fn uploaded_notes_for_dedup_keys(
        &self,
        dedup_keys: &[impl AsRef<str>],
    ) -> Result<HashMap<String, Option<String>>, DbError> {
        let keys = unique_ids(dedup_keys);
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        self.handle.with_read(|conn| {
            let mut found: HashMap<String, Option<String>> = HashMap::new();
            for dk in &keys {
                let mut stmt = conn.prepare(
                    "SELECT last_error FROM photos WHERE dedup_key = ?1 AND status = 'uploaded' \
                     ORDER BY uid ASC, pid ASC",
                )?;
                let mut rows = stmt.query(params![dk])?;
                while let Some(row) = rows.next()? {
                    let note: Option<String> = row.get(0)?;
                    let entry = found.entry(dk.clone()).or_insert_with(|| note.clone());
                    let prefer_new = note.as_deref().is_some_and(is_archive_note)
                        && !entry.as_deref().is_some_and(is_archive_note);
                    if prefer_new {
                        *entry = note;
                    }
                }
            }
            Ok(found)
        })
    }

    /// Return existing `last_error` notes keyed by `dedup_key` for items whose library copy is
    /// currently `trashed` (no active `uploaded` row references the same `dedup_key`).
    pub fn trashed_notes_for_dedup_keys(
        &self,
        dedup_keys: &[impl AsRef<str>],
    ) -> Result<HashMap<String, Option<String>>, DbError> {
        let keys = unique_ids(dedup_keys);
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        self.handle.with_read(|conn| {
            let mut found: HashMap<String, Option<String>> = HashMap::new();
            for dk in &keys {
                let has_uploaded: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM photos WHERE dedup_key = ?1 AND status = 'uploaded'",
                    params![dk],
                    |row| row.get(0),
                )?;
                if has_uploaded > 0 {
                    continue;
                }
                let mut stmt = conn.prepare(
                    "SELECT last_error FROM photos WHERE dedup_key = ?1 AND status = 'trashed' \
                     ORDER BY uid ASC, pid ASC",
                )?;
                let mut rows = stmt.query(params![dk])?;
                let mut best_note: Option<String> = None;
                let mut any = false;
                while let Some(row) = rows.next()? {
                    any = true;
                    let note: Option<String> = row.get(0)?;
                    if best_note.as_deref().is_none_or(str::is_empty)
                        && note.as_deref().is_some_and(|n| !n.is_empty())
                    {
                        best_note = note;
                    }
                }
                if any {
                    found.insert(dk.clone(), best_note);
                }
            }
            Ok(found)
        })
    }

    /// Return uploaded rows of one album carrying `media_key`.
    pub fn find_uploaded_by_media_key(
        &self,
        album_name: &str,
        media_key: &str,
    ) -> Result<Vec<UploadedMediaRow>, DbError> {
        self.handle.with_read(|conn| {
            let Some(album_num) = album_num_for_name_tx(conn, album_name)? else {
                return Ok(Vec::new());
            };
            let mut stmt = conn.prepare(
                "SELECT p.uid, p.pid, p.filename, p.taken_at, p.photo_score, p.dedup_key \
                 FROM photos p JOIN users u ON u.uid = p.uid \
                 WHERE u.album_num = ?1 AND p.status = 'uploaded' AND p.media_key = ?2 \
                 ORDER BY p.pid ASC",
            )?;
            let out = stmt
                .query_map(params![i64::from(album_num), media_key], |row| {
                    Ok(UploadedMediaRow {
                        uid: row.get(0)?,
                        pid: row.get(1)?,
                        filename: row.get(2)?,
                        taken_at: row.get(3)?,
                        photo_score: row.get(4)?,
                        dedup_key: row.get(5)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(out)
        })
    }

    /// Return album names holding at least one uploaded photo, sorted by name.
    pub fn list_albums_with_uploaded_photos(&self) -> Result<Vec<String>, DbError> {
        self.handle.with_read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT a.name FROM albums a WHERE a.name <> '' AND EXISTS (\
                     SELECT 1 FROM photos p JOIN users u ON u.uid = p.uid \
                     WHERE u.album_num = a.album_num AND p.status = 'uploaded') \
                 ORDER BY a.name ASC",
            )?;
            let out = stmt
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(out)
        })
    }

    /// Return cover candidate photos of `album_name` ordered best-first.
    ///
    /// Photos archived into year shards are left out. Their covers belong to the shard albums.
    pub fn get_cover_candidates(
        &self,
        album_name: &str,
        limit: Option<usize>,
        since: Option<f64>,
    ) -> Result<Vec<CoverCandidate>, DbError> {
        self.cover_candidates_query(album_name, None, limit, since)
    }

    /// Return cover candidates of `album_name` taken in one year-shard range.
    pub fn get_cover_candidates_in_years(
        &self,
        album_name: &str,
        start_year: i32,
        end_year: i32,
        limit: Option<usize>,
        since: Option<f64>,
    ) -> Result<Vec<CoverCandidate>, DbError> {
        self.cover_candidates_query(album_name, Some((start_year, end_year)), limit, since)
    }

    fn cover_candidates_query(
        &self,
        album_name: &str,
        only_years: Option<(i32, i32)>,
        limit: Option<usize>,
        since: Option<f64>,
    ) -> Result<Vec<CoverCandidate>, DbError> {
        self.handle.with_read(|conn| {
            let Some(album_num) = album_num_for_name_tx(conn, album_name)? else {
                return Ok(Vec::new());
            };
            let (years, key) = if let Some(range) = only_years {
                (vec![range], range.0)
            } else {
                let years = get_album_shards_by_num_tx(conn, album_num)?
                    .into_iter()
                    .map(|s| (s.start_year, s.end_year))
                    .collect();
                (years, PRIMARY_START_YEAR)
            };
            let mut lists =
                queries::covers::ranked_candidates(conn, album_num, &years, limit, since)?;
            Ok(lists.remove(&key).unwrap_or_default())
        })
    }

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

fn validate_upload_checkpoints(rows: &[UploadCheckpoint<'_>]) -> Result<(), DbError> {
    for row in rows {
        let photo = &row.photo;
        if row.uid.trim().is_empty()
            || row.album_name.trim().is_empty()
            || photo.pid.trim().is_empty()
            || photo.post_id.trim().is_empty()
        {
            return Err(DbError::InvalidInput(
                "upload checkpoint requires non-empty album, uid, pid and post_id".to_owned(),
            ));
        }
        match photo.status {
            PhotoStatus::Pending => {}
            PhotoStatus::Trashed if photo.media_key.as_deref().is_some_and(|k| !k.is_empty()) => {}
            PhotoStatus::Trashed => {
                return Err(DbError::InvalidInput(format!(
                    "trashed upload checkpoint for {}/{} requires a media_key",
                    row.uid, photo.pid
                )));
            }
            other => {
                return Err(DbError::InvalidInput(format!(
                    "upload checkpoint status '{}' is not allowed; use pending or trashed",
                    other.as_str()
                )));
            }
        }
    }
    Ok(())
}

fn dedup_targets(
    conn: &Connection,
    dedup_key: &str,
    status: PhotoStatus,
) -> Result<Vec<(String, String)>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT uid, pid FROM photos WHERE dedup_key = ?1 AND status = ?2 ORDER BY uid ASC, pid ASC",
    )?;
    let out = stmt
        .query_map(params![dedup_key, status.as_str()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(out)
}

fn is_displaced_duplicate(photo: &StoredPhoto) -> bool {
    photo.uploaded_at.is_some()
        || photo.media_key.is_some()
        || photo.dedup_key.is_some()
        || photo
            .last_error
            .as_deref()
            .is_some_and(|e| e.starts_with(DISPLACED_TRASH_PENDING_PREFIX))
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
