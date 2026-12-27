//! Google Photos batch upload orchestration, album deduplication, and dead-id recovery.
//!
//! Key items: `UploadItem`, `stage_batch_upload`, `BatchUploadRequest`, `AlbumStore`.

mod attach;
mod commit;
mod recovery;
mod stage;

use std::collections::{HashMap, HashSet};
use std::fmt;

use w2g_core::shutdown::StopEvent;

use crate::error::RpcError;

pub use attach::{AttachAlbumRequest, attach_uploaded_items_to_album};
pub use commit::{
    LibraryUploadRequest, dedup_keys_for, retry_upload_concurrency, sleep_for_client,
    upload_batch_to_album, upload_batch_to_album_detailed, upload_items_to_library,
};
pub use stage::{StagedBatch, UploadItem, stage_batch_upload, stage_one_upload};

/// Result of a batch upload to Google Photos.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UploadResult {
    pub count: usize,
    pub filenames: HashSet<String>,
    pub media_keys: HashMap<String, String>,
    pub dedup_keys: HashMap<String, String>,
    pub item_errors: HashMap<String, String>,
}

/// Failure of a batch upload that keeps the library commit result when only the album attach failed.
#[derive(Debug, thiserror::Error)]
pub enum BatchUploadError {
    /// The library commit itself failed; no media keys were committed.
    #[error("{0}")]
    Library(#[source] RpcError),
    /// The library commit succeeded but attaching the committed items to the album failed.
    #[error("Attaching committed upload to album failed: {source}")]
    AttachFailed {
        /// Committed library upload result with valid `media_keys` and `dedup_keys`.
        committed: Box<UploadResult>,
        /// Album attach error.
        #[source]
        source: RpcError,
    },
}

/// One stored overflow shard target for routing older photos during batch upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredShardTarget {
    pub start_year: i32,
    pub end_year: i32,
    pub album_id: String,
}

/// Single routing snapshot consumed by attachment. An ordinary sync must match its pinned
/// local number, complete non-conflicting year ranges and Google Photos IDs.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct StoredAlbumRouting {
    pub number: Option<u32>,
    pub primary: Option<String>,
    pub shards: Vec<StoredShardTarget>,
    pub conflicting: bool,
}

impl StoredAlbumRouting {
    pub(crate) fn remote_id(&self, start: Option<i32>) -> Option<&str> {
        match start {
            None => self.primary.as_deref(),
            Some(year) => self
                .shards
                .iter()
                .find(|s| s.start_year == year)
                .map(|s| s.album_id.as_str()),
        }
    }
}

/// Posts sharing a dedup key in one album, including confirmed upload checkpoints.
#[derive(Debug, Default)]
pub struct StoredRepost {
    pub media_keys: Vec<String>,
    pub years: Vec<i32>,
}

/// Persistence interface for reading and updating Google Photos album IDs.
pub trait AlbumStore: Send + Sync {
    fn get_album_id(&self, album_name: &str) -> Result<Option<String>, RpcError>;
    fn set_album_id(&self, album_name: &str, album_id: &str) -> Result<(), RpcError>;
    fn mark_sorted(&self, _album_name: &str) -> Result<(), RpcError> {
        Ok(())
    }
    fn get_album_shards(&self, _album_name: &str) -> Result<Vec<StoredShardTarget>, RpcError> {
        Ok(Vec::new())
    }
    /// Standalone callers need no local number. A planned run requires an atomic inventory,
    /// so stores used by ordinary sync must override this method.
    fn routing_snapshot(&self, name: &str) -> Result<StoredAlbumRouting, RpcError> {
        Ok(StoredAlbumRouting {
            primary: self.get_album_id(name)?,
            shards: self.get_album_shards(name)?,
            ..Default::default()
        })
    }
    fn reposts(
        &self,
        _album_name: &str,
        _media_keys: &[String],
        _dedup_keys: &[&str],
    ) -> Result<HashMap<String, StoredRepost>, RpcError> {
        Ok(HashMap::new())
    }
    /// Return only keys whose previous membership can be removed in this run.
    /// A store without ownership information does not grant removal authority.
    fn authorized_repost_removals(
        &self,
        _album_name: &str,
        _keys: &HashSet<&str>,
    ) -> Result<HashSet<String>, RpcError> {
        Ok(HashSet::new())
    }
    fn set_album_shard_id(
        &self,
        _album_name: &str,
        _start_year: i32,
        _end_year: i32,
        _album_id: &str,
        _sort_synced: bool,
    ) -> Result<(), RpcError> {
        Ok(())
    }
    fn mark_shard_sorted(&self, _album_name: &str, _start_year: i32) -> Result<(), RpcError> {
        Ok(())
    }
    /// Tracked physical item count (and dirty flag) for one collection album id.
    /// `None` means untracked; attach then applies no pause guard for it.
    fn physical_state(&self, _album_id: &str) -> Result<(Option<i64>, bool), RpcError> {
        Ok((None, false))
    }
    /// Adjust a tracked physical count; `mark_dirty` records intent before an add RPC.
    fn bump_physical(
        &self,
        _album_id: &str,
        _delta: i64,
        _mark_dirty: bool,
    ) -> Result<(), RpcError> {
        Ok(())
    }
    /// Set a tracked physical count outright (reconciliation after reading a collection).
    fn set_physical(&self, _album_id: &str, _count: i64, _dirty: bool) -> Result<(), RpcError> {
        Ok(())
    }
}

/// Request parameters for [`upload_batch_to_album`].
#[derive(Clone, Copy)]
pub struct BatchUploadRequest<'a> {
    pub items: &'a [UploadItem],
    pub album_name: &'a str,
    pub db: &'a dyn AlbumStore,
    pub threads: usize,
    pub max_upload_attempts: usize,
    pub batch: usize,
    pub force_upload: bool,
    pub stop_event: Option<&'a StopEvent>,
    pub staged: Option<&'a StagedBatch>,
}

impl fmt::Debug for BatchUploadRequest<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BatchUploadRequest")
            .field("items_len", &self.items.len())
            .field("album_name", &self.album_name)
            .field("threads", &self.threads)
            .field("max_upload_attempts", &self.max_upload_attempts)
            .field("batch", &self.batch)
            .field("force_upload", &self.force_upload)
            .finish_non_exhaustive()
    }
}
