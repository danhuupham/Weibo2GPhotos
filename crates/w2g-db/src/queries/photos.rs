//! Photo browsing, filtering, cursor/reverse pagination, single-photo detail, and progress counters.
//!
//! All ordering/keyset semantics:
//! Newest = taken DESC NULLS LAST (uid, pid ASC); Oldest (no-search) = taken ASC
//! NULLS LAST with (uid, pid) DESC ties; Uploads/Score are two-phase
//! (indexed phase first, unindexed tail by newest order).
//!
//! Key items: `PhotoFilterParams`, `PhotoCursorKey`, `PhotosPage`, `PhotoDetail`.

mod cursor;
mod detail;
mod list;
mod scope;
#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};
use w2g_core::models::NormalizedFaceBox;

pub(crate) use detail::{
    query_photo_detail, query_photo_ext, query_photo_keys_by_post_id, query_photo_uids_by_pid,
    query_progress_counters,
};
pub(crate) use list::{
    query_photos, query_photos_by_post, query_photos_with_cursor, query_photos_with_total,
};
pub(crate) use scope::{QueryScope, resolve_query_scope};

pub const DEFAULT_PER_PAGE: i64 = 18;
pub const MAX_PER_PAGE: i64 = 200;

/// Sort order supported by `/api/photos` and Desktop Studio `Photos`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PhotoSortOrder {
    #[default]
    Newest,
    Oldest,
    Uploads,
    Score,
}

/// Keyset boundary identifying one item in a sorted photo result stream.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PhotoCursorKey {
    Taken {
        rev_taken: u64,
        uid: String,
        pid: String,
    },
    Uploaded {
        rev_up: u64,
        rev_taken: u64,
        uid: String,
        pid: String,
    },
    Score {
        rev_score: u64,
        rev_taken: u64,
        uid: String,
        pid: String,
    },
}

/// Direction to advance relative to a [`PhotoCursorKey`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PhotoCursorDirection {
    After,
    Before,
}

/// Keyset cursor hint passed to [`crate::ReadOnlyPool::query_photos_with_cursor`].
#[derive(Debug, Clone, Copy)]
pub struct PhotoCursorHint<'a> {
    pub direction: PhotoCursorDirection,
    pub key: &'a PhotoCursorKey,
}

/// First and last keyset boundaries of one non-empty [`PhotosPage`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhotoPageBoundary {
    pub first: PhotoCursorKey,
    pub last: PhotoCursorKey,
}

/// Paginated photo page paired with its optional keyset boundaries for O(log N) Next/Prev seeks.
#[derive(Debug, Clone)]
pub struct PhotosPageWithBoundary {
    pub page: PhotosPage,
    pub boundary: Option<PhotoPageBoundary>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PhotoItem {
    pub uid: String,
    pub pid: String,
    pub post_id: String,
    pub pic_idx: i64,
    pub total_pics: i64,
    pub ext: String,
    pub status: String,
    pub taken_at: Option<String>,
    pub taken_ts: Option<f64>,
    pub uploaded_at: Option<String>,
    pub attempts: i64,
    pub last_error: Option<String>,
    #[serde(skip)]
    pub has_faces: bool,
    pub face_confidence: Option<f64>,
    pub face_box_norm: Option<NormalizedFaceBox>,
    pub photo_score: f64,
    pub live_video_url: Option<String>,
    pub live_embedded: i64,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub final_bytes: Option<i64>,
    pub filename: Option<String>,
    pub caption_status: String,
    pub is_favorite: i64,
    pub album_name: Option<String>,
}

/// Full single-photo record returned by `/api/photo/{uid}/{pid}`.
#[derive(Debug, Clone, Serialize)]
pub struct PhotoDetail {
    #[serde(flatten)]
    pub item: PhotoItem,
    pub discovered_at: String,
    pub processed_at: Option<String>,
    pub phash: Option<String>,
    pub face_count: Option<i64>,
    pub live_bytes: Option<i64>,
    pub screen_version: Option<i32>,
    pub mux_version: Option<i32>,
    pub media_key: Option<String>,
    pub dedup_key: Option<String>,
    pub caption_attempts: i64,
    pub updated_at: String,
    pub post_content: Option<String>,
    pub posted_at: Option<String>,
    pub bid: Option<String>,
    pub post_pic_count: Option<i64>,
    pub post_live_count: Option<i64>,
    pub post_status: Option<String>,
    pub screen_name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PhotosPage {
    pub items: Vec<PhotoItem>,
    pub total: i64,
    pub page: i64,
    pub per_page: i64,
    pub pages: i64,
}

#[derive(Debug, Default)]
pub struct PhotoFilterParams<'a> {
    pub album: Option<&'a str>,
    pub uid: Option<&'a str>,
    pub status: Option<&'a str>,
    pub q: Option<&'a str>,
    pub order: PhotoSortOrder,
    pub page: i64,
    pub per_page: i64,
}
