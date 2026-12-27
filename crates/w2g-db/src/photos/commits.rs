use rusqlite::{Connection, params};
use w2g_core::models::{CaptionStatus, PhotoStatus};

use super::{PhotoFaceBox, PhotoFailureParams, PhotosStore};
use crate::albums::ensure_runtime_album_for_uids_tx;
use crate::error::DbError;
use crate::records::{PhotoRecord, PostRecord, UidBatchCommit};
use crate::rows::{StoredPhoto, get_photo, insert_user, valid_face_box};
use crate::tx_mutations::{
    ensure_posts, ensure_user, put_photo, refresh_post_statuses, stage_post_metadata, unique_ids,
    upsert_photos,
};
use crate::values::{normalize_ext, now_utc_sql, resolve_ts, truncate_error};

impl PhotosStore {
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
}
