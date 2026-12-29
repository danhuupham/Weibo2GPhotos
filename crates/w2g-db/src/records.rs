//! Domain records exchanged between `w2g-db` stores and callers.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
pub use w2g_core::models::{CaptionPhotoRow, FavoritePhotoRow, MissingDedupPhotoRow};
use w2g_core::models::{CaptionStatus, NormalizedFaceBox, PhotoStatus, PostStatus, RunStatus};

use crate::photos::PhotoFailureParams;

/// User synchronization progress and status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserState {
    pub album_num: Option<u32>,
    pub uid_rank: u16,
    pub screen_name: String,
    pub full_sync_completed: bool,
    pub discovery_completed: bool,
    pub discovery_cursor: Option<String>,
    pub batches_synced: i64,
    pub last_checked_ts: Option<i64>,
    pub empty_streak: u32,
    pub full_synced_at: Option<String>,
}

impl UserState {
    /// Only a finished wall walk can be skipped or marked fully synced.
    #[must_use]
    pub const fn discovery_finished(&self) -> bool {
        self.discovery_completed && self.discovery_cursor.is_none()
    }
}

/// Lossless chronological feed watermark stored in `META_TABLE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeedWatermark {
    pub group_id: i64,
    pub post_id: i64,
    pub posted_ts: i64,
}

impl Default for UserState {
    fn default() -> Self {
        Self {
            album_num: None,
            uid_rank: u16::MAX,
            screen_name: String::new(),
            full_sync_completed: false,
            discovery_completed: false,
            discovery_cursor: None,
            batches_synced: 0,
            last_checked_ts: None,
            empty_streak: 0,
            full_synced_at: None,
        }
    }
}

/// Discovered photo waiting to be screened, downloaded, and uploaded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingPhoto {
    pub pid: String,
    pub post_id: String,
    pub taken_at: Option<String>,
    pub pic_idx: i32,
    pub total_pics: i32,
    pub ext: String,
    pub live_video_url: Option<String>,
    pub taken_ts: Option<f64>,
    pub attempts: i32,
}

impl PendingPhoto {
    /// Construct a `PendingPhoto` with `.jpg` default extension and zero attempts.
    #[must_use]
    pub fn new(
        pid: impl Into<String>,
        post_id: impl Into<String>,
        taken_at: Option<String>,
        pic_idx: i32,
        total_pics: i32,
    ) -> Self {
        Self {
            pid: pid.into(),
            post_id: post_id.into(),
            taken_at,
            pic_idx,
            total_pics,
            ext: ".jpg".to_owned(),
            live_video_url: None,
            taken_ts: None,
            attempts: 0,
        }
    }
}

/// One pending post in an album's `IDX_ALBUM_PENDING_POST` queue.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlbumPendingPost {
    pub uid: String,
    pub post_id: String,
    pub posted_ts: f64,
    pub photo_count: u32,
}

/// Per-UID slice committed together in `PhotosStore::record_album_batch_sync`.
#[derive(Debug, Clone, Copy)]
pub struct UidBatchCommit<'a> {
    pub uid: &'a str,
    pub post_ids: &'a [String],
    pub photos: &'a [PhotoRecord],
    pub failures: &'a [PhotoFailureParams<'a>],
    pub posts: &'a [PostRecord],
}

/// Metadata captured for one Weibo post during discovery or scanning.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PostRecord {
    pub post_id: String,
    pub bid: Option<String>,
    pub posted_at: Option<String>,
    pub posted_ts: Option<f64>,
    pub content: Option<String>,
    pub source: Option<String>,
    pub is_original: bool,
    pub is_long_text: bool,
    pub pic_count: i64,
    pub live_count: i64,
    pub status: Option<PostStatus>,
}

impl PostRecord {
    /// Construct a default original post record for `post_id`.
    #[must_use]
    pub fn new(post_id: impl Into<String>) -> Self {
        Self {
            post_id: post_id.into(),
            bid: None,
            posted_at: None,
            posted_ts: None,
            content: None,
            source: None,
            is_original: true,
            is_long_text: false,
            pic_count: 0,
            live_count: 0,
            status: None,
        }
    }
}

/// Photo synchronization result and audit metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PhotoRecord {
    pub pid: String,
    pub post_id: String,
    pub status: PhotoStatus,
    pub media_key: Option<String>,
    pub taken_at: Option<String>,
    pub photo_score: f64,
    pub filename: Option<String>,
    pub ext: String,
    pub pic_idx: i32,
    pub total_pics: i32,
    pub taken_ts: Option<f64>,
    pub live_video_url: Option<String>,
    pub phash: Option<u64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub face_count: Option<i64>,
    pub face_confidence: Option<f64>,
    pub face_box_norm: Option<NormalizedFaceBox>,
    pub live_embedded: bool,
    pub live_bytes: Option<i64>,
    pub final_bytes: Option<i64>,
    pub screen_version: Option<i32>,
    pub mux_version: Option<i32>,
    pub dedup_key: Option<String>,
    pub caption_status: CaptionStatus,
    pub last_error: Option<String>,
}

impl PhotoRecord {
    /// Construct a minimal `PhotoRecord` with standard defaults.
    #[must_use]
    pub fn new(pid: impl Into<String>, post_id: impl Into<String>, status: PhotoStatus) -> Self {
        Self {
            pid: pid.into(),
            post_id: post_id.into(),
            status,
            media_key: None,
            taken_at: None,
            photo_score: 0.0,
            filename: None,
            ext: ".jpg".to_owned(),
            pic_idx: 1,
            total_pics: 1,
            taken_ts: None,
            live_video_url: None,
            phash: None,
            width: None,
            height: None,
            face_count: None,
            face_confidence: None,
            face_box_norm: None,
            live_embedded: false,
            live_bytes: None,
            final_bytes: None,
            screen_version: None,
            mux_version: None,
            dedup_key: None,
            caption_status: CaptionStatus::Pending,
            last_error: None,
        }
    }
}

/// Uploaded album photo row returned by `PhotosStore::find_uploaded_by_media_key`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UploadedMediaRow {
    pub uid: String,
    pub pid: String,
    pub filename: Option<String>,
    pub taken_at: Option<String>,
    pub photo_score: f64,
    pub dedup_key: Option<String>,
}

/// Uploaded album row matching a colliding pHash, used for quality arbitration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UploadedPhotoMatch {
    pub uid: String,
    pub pid: String,
    pub dedup_key: Option<String>,
    pub media_key: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub final_bytes: Option<i64>,
    pub live_embedded: bool,
    pub live_bytes: Option<i64>,
    pub posted_ts: Option<f64>,
    pub pic_idx: i32,
}

/// Caption-relevant post fields returned by `MetadataStore::get_post_metadata`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostMetadataRow {
    pub post_id: String,
    pub content: Option<String>,
    pub posted_at: Option<String>,
    pub source: Option<String>,
    pub bid: Option<String>,
}

/// Uploaded photo eligible to become an album cover.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoverCandidate {
    pub uid: String,
    pub pid: String,
    pub ext: String,
    pub media_key: String,
    pub filename: Option<String>,
    pub photo_score: f64,
    pub taken_at: Option<String>,
    pub taken_ts: Option<f64>,
}

/// Application state of one album cover pick against a Google Photos album target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CoverPickStatus {
    Pending,
    Applied,
    Failed,
}

/// Identity of a cover target shown by Studio, independent of its title.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoverSlotKey {
    pub album_num: u32,
    /// `i32::MIN` for the primary album or the first year of a shard.
    pub start_year: i32,
}

/// The local cover slot and its physical Google Photos destination as opened in the Loupe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverSlotSnapshot {
    pub key: CoverSlotKey,
    /// Empty when no remote destination is saved.
    pub album_id: String,
}

/// One cover pick for a Google Photos album target (primary album or year shard).
///
/// The `(album_num, start_year)` key names the target: `start_year == i32::MIN` is the primary
/// album, any other value is the start year of a year shard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumCoverRecord {
    pub album_num: u32,
    pub start_year: i32,
    pub uid: String,
    pub pid: String,
    pub media_key: String,
    pub dedup_key: Option<String>,
    pub picked_at: String,
    pub updated_at: String,
    pub applied_cover_id: Option<String>,
    pub applied_album_id: Option<String>,
    pub applied_at: Option<String>,
    pub last_error: Option<String>,
}

impl AlbumCoverRecord {
    /// Return the complete, error-free remote receipt (album ID, photo ID) for a cover apply.
    /// A local pick alone is not evidence of the remote cover, and neither is a partial receipt.
    #[must_use]
    pub fn confirmed_cover_receipt(&self) -> Option<(&str, &str)> {
        if self.last_error.is_some()
            || self
                .applied_at
                .as_deref()
                .is_none_or(|at| at.trim().is_empty())
        {
            return None;
        }
        let album_id = self
            .applied_album_id
            .as_deref()
            .filter(|id| !id.trim().is_empty())?;
        let cover_id = self
            .applied_cover_id
            .as_deref()
            .filter(|id| !id.trim().is_empty())?;
        Some((album_id, cover_id))
    }

    /// Return the pick's state for `target_album_id`; a confirmed apply outranks a failure.
    #[must_use]
    pub fn status(&self, target_album_id: &str) -> CoverPickStatus {
        if self.applied_album_id.as_deref() == Some(target_album_id)
            && self.applied_cover_id.is_some()
        {
            CoverPickStatus::Applied
        } else if self.last_error.is_some() {
            CoverPickStatus::Failed
        } else {
            CoverPickStatus::Pending
        }
    }
}

/// Local snapshot to compare against a read-only Google Photos collection observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DestinationProbeSnapshot {
    /// None for the primary destination. A resized shard invalidates an in-flight check.
    pub end_year: Option<i32>,
    /// Remote photo ID previously confirmed as the cover of this exact destination.
    pub applied_cover_id: Option<String>,
}

/// Account progress summary returned by `DiscoveryStore::summarize_account`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSummary {
    pub uid: String,
    pub screen_name: String,
    pub full_sync_completed: bool,
    pub discovery_completed: bool,
    pub discovery_cursor: Option<String>,
    pub batches_synced: i64,
    pub full_synced_at: Option<String>,
    pub posts_count: i64,
    pub photos_count: i64,
    pub uploaded_photos: i64,
    pub pending_photos: i64,
}

/// Counts of deleted rows from `DiscoveryStore::wipe_account`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WipeResult {
    pub posts_deleted: i64,
    pub photos_deleted: i64,
}

/// Summary statistics of the state database (`RunsStore::get_stats`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbStats {
    pub posts_synced: i64,
    pub photos_by_status: BTreeMap<String, i64>,
    pub total_photos: i64,
    pub pending_photos: i64,
    pub pending_posts: i64,
    pub discovery_failures: i64,
    pub uploaded_photos: i64,
    pub live_photos: i64,
    pub live_embedded: i64,
    pub captions_applied: i64,
    pub favorites: i64,
    pub bytes_uploaded: i64,
    pub hashes_count: i64,
    pub albums_count: i64,
    pub users_count: i64,
    pub sync_runs_count: i64,
}

/// Sync-run audit row from `RunsStore::get_recent_runs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncRunRecord {
    pub run_id: i64,
    pub started_at: String,
    pub completed_at: Option<String>,
    pub duration_sec: Option<f64>,
    pub mode: Option<String>,
    pub status: Option<RunStatus>,
    pub batches_synced: i64,
    pub wall_pages: i64,
    pub photos_discovered: i64,
    pub photos_matched: i64,
    pub photos_uploaded: i64,
    pub photos_rejected: i64,
    pub photos_failed: i64,
    pub error_message: Option<String>,
}

/// One finished Studio job appended to `job_runs`.
///
/// `kind`, `outcome` and `phase` are canonical `snake_case` strings owned by the
/// desktop layer; a missing count stays `None` instead of zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewJobRun {
    pub kind: String,
    pub outcome: String,
    pub ok: bool,
    pub interrupted: bool,
    pub dry_run: bool,
    pub started_at: String,
    pub finished_at: String,
    pub summary: String,
    pub error: Option<String>,
    pub scope: Option<String>,
    pub phase: Option<String>,
    pub processed: Option<i64>,
    pub skipped: Option<i64>,
    pub failed: Option<i64>,
    pub matched: Option<i64>,
    pub remaining: Option<i64>,
}

/// Persisted `job_runs` row read back by the History views.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRunRecord {
    pub job_run_id: i64,
    pub kind: String,
    pub outcome: String,
    pub ok: bool,
    pub interrupted: bool,
    pub dry_run: bool,
    pub started_at: String,
    pub finished_at: String,
    pub summary: String,
    pub error: Option<String>,
    pub scope: Option<String>,
    pub phase: Option<String>,
    pub processed: Option<i64>,
    pub skipped: Option<i64>,
    pub failed: Option<i64>,
    pub matched: Option<i64>,
    pub remaining: Option<i64>,
}

/// Failure group returned by `RunsStore::get_top_failures`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopFailure {
    pub last_error: Option<String>,
    pub count: i64,
    pub retrying: i64,
    pub dead: i64,
    pub worst_attempts: i64,
    pub last_seen: Option<String>,
}

/// Periodic progress counters read by the sync progress reporter.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressCounters {
    pub uploaded_since: i64,
    pub queued_photos: i64,
    pub indexed_posts: i64,
}

/// Persisted year-range Google Photos overflow shard of a logical album.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumShardRecord {
    pub start_year: i32,
    pub end_year: i32,
    pub album_id: String,
    pub sort_synced: bool,
}

/// Uploaded photo summary of an album used for year-shard planning and live splits.
#[derive(Debug, Clone, PartialEq)]
pub struct AlbumUploadedItem {
    pub uid: String,
    pub pid: String,
    pub year: i32,
    pub taken_ts: Option<f64>,
    pub media_key: Option<String>,
    pub dedup_key: Option<String>,
}
