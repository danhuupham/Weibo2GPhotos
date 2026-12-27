//! Google Photos captions and favorites RPC orchestration.

pub mod captions;
pub mod favorites;
pub mod parallel;
pub mod tasks;

use std::collections::{HashMap, HashSet};

pub use w2g_core::models::{CaptionPhotoRow, FavoritePhotoRow, MissingDedupPhotoRow};

use crate::error::RpcError;

/// Store abstraction decoupling metadata persistence from the database layer.
pub trait MetadataStore: Send + Sync {
    fn mark_captions_applied(&self, items: &[(String, String)]) -> Result<(), RpcError>;
    fn mark_captions_failed(&self, items: &[(String, String)]) -> Result<(), RpcError>;
    fn get_photos_needing_caption(&self, limit: usize) -> Result<Vec<CaptionPhotoRow>, RpcError>;
    fn get_photos_missing_dedup_key(
        &self,
        limit: usize,
    ) -> Result<Vec<MissingDedupPhotoRow>, RpcError>;
    fn set_photos_dedup_keys(&self, items: &[(String, String, String)]) -> Result<(), RpcError>;
    fn set_photo_favorite(&self, uid: &str, pid: &str, is_favorite: bool) -> Result<(), RpcError>;
    fn set_photos_favorite(
        &self,
        items: &[(String, String)],
        is_favorite: bool,
    ) -> Result<(), RpcError>;
    fn get_favorite_candidates(
        &self,
        min_score: f64,
        limit: Option<usize>,
        album_min_scores: Option<&HashMap<String, f64>>,
    ) -> Result<Vec<FavoritePhotoRow>, RpcError>;

    /// Return the subset of `(uid, pid)` pairs still eligible for favoriting (`Uploaded` and not
    /// already marked favorite). Defaults to treating all items as eligible for lightweight mocks.
    fn filter_favoritable_photos(
        &self,
        items: &[(String, String)],
    ) -> Result<HashSet<(String, String)>, RpcError> {
        Ok(items.iter().cloned().collect())
    }
}
