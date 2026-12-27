use std::collections::{HashMap, HashSet};

use rusqlite::params;
use w2g_core::models::PhotoStatus;

use super::{PendingUpload, PhotosStore, UploadCheckpoint};
use crate::albums::ensure_runtime_album_for_uids_tx;
use crate::error::DbError;
use crate::rows::query_one;
use crate::tx_mutations::{checkpoint_photo_tx, ensure_posts, refresh_post_statuses};
use crate::values::{now_local_rfc3339, now_utc_sql};

impl PhotosStore {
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
