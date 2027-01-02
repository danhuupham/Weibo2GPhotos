//! Photo state commits, replacements, trashing/restoring, and cover candidate queries over SQLite.
//!
//! Key items: `PhotosStore`, `PhotoFailureParams`, `PendingUpload`,
//! `UploadCheckpoint`, `RequeueStatusSummary`.

mod checkpoints;
mod cleanup;
mod commits;
mod lookup;
mod requeue;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde::Serialize;
use w2g_core::models::{NormalizedFaceBox, PhotoStatus};

use crate::core::DbHandle;
use crate::records::PhotoRecord;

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

/// Exact cleanup key matches in one read snapshot, before album and archive filters.
/// An uploaded row wins over a trashed alias, which wins over other statuses.
#[derive(Debug, Default)]
pub struct CleanupKeyMatches {
    pub uploaded_notes: HashMap<String, Option<String>>,
    pub local_trashed: HashSet<String>,
    pub other_status: HashSet<String>,
    /// Count of distinct requested keys absent from all three groups.
    pub untracked: usize,
}

/// Classification of distinct Archive deduplication keys in one local read snapshot.
#[derive(Debug, Default)]
pub struct ArchiveKeyMatches {
    /// Eligible uploaded keys and their preferred cleanup provenance note.
    pub uploaded_notes: HashMap<String, Option<String>>,
    /// No local row has this exact deduplication key (which may be missing locally).
    pub skipped_untracked: usize,
    /// A key is known only through non-uploaded, non-trashed rows.
    pub skipped_not_uploaded: usize,
    /// A key has a locally trashed row but no active uploaded row.
    pub skipped_local_trashed: usize,
}

/// Whether a displaced Google Photos library item still has an active reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryItemUse {
    /// No active row references the dedup key or a media-key alias.
    Unreferenced,
    /// A pending upload may still need this library item for reconciliation or attachment.
    Pending,
    /// An uploaded row already uses this library item and must keep it.
    Uploaded,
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

impl PhotosStore {
    pub(crate) const fn new(handle: Arc<DbHandle>) -> Self {
        Self { handle }
    }
}
