//! High-level Google Photos RPC client: two-stage uploads, library pagination, albums, and metadata.
//!
//! Key items: `Client`, `StagedUpload`, `CommitOutcome`.

mod albums;
mod session;
mod upload;

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};

use crate::error::{RpcError, google_http_status};
use crate::rpc::gate::UploadConcurrencyGate;
use crate::rpc::protocol::{CommitItem, DocumentCluster};
use albums::AlbumBindingRun;
use upload::TRANSIENT_COMMIT_STATUSES;

pub use crate::rpc::backend::RpcBackend;
pub use crate::uploader::UploadItem;
pub use albums::{AlbumBindingGuard, PlannedAlbumBindings, VerifiedAlbumBindings};
pub use session::encode_auth_pairs;
pub use upload::StagedSingleItem;

pub const ALBUM_ITEM_LIMIT: usize = 20_000;
pub const ALBUM_BATCH_SIZE: usize = 500;

/// Physical per-collection count at which attach pauses for that collection
/// (`ALBUM_ITEM_LIMIT - ALBUM_BATCH_SIZE`, one full chunk of headroom).
pub const COLLECTION_PAUSE_LIMIT: i64 = 19_500;
pub const COMMIT_BATCH_SIZE: usize = 50;
pub const FALLBACK_COMMIT_WORKERS: usize = 4;

/// Marks errors for items an ambiguous Stage 2 commit reply (count mismatch, undecodable
/// body, server/gateway error, or lost transport reply) could not resolve by SHA-1 lookup; they are not re-staged
/// in this run.
pub const COMMIT_MISMATCH_ERROR_PREFIX: &str = "commit-count-mismatch:";

/// Result of Stage 1 Scotty uploads waiting for Stage 2 library commit.
#[derive(Debug, Clone, Default)]
pub struct StagedUpload {
    pub uploaded_items: HashMap<String, String>,
    pub staged_commits: Vec<CommitItem>,
    pub item_errors: HashMap<String, String>,
}

/// Detailed Stage 2 commit result mapping succeeded filenames to media keys and failed filenames to reasons.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommitOutcome {
    pub media_keys: HashMap<String, String>,
    pub item_errors: HashMap<String, String>,
}

/// Return `true` when the commit reply is ambiguous (the server may already have
/// committed before an internal/gateway failure, or its reply was lost,
/// undecodable or inconsistent): resolve by SHA-1 instead of re-committing.
#[must_use]
pub fn is_ambiguous_batch_commit_error(err: &RpcError) -> bool {
    matches!(
        err,
        RpcError::WireDecode(_)
            | RpcError::Transport { .. }
            | RpcError::BatchCommitCountMismatch { .. }
    ) || matches!(google_http_status(err), Some(500 | 502..=504))
}

/// Only explicit lock contention and throttling are eligible for ordinary
/// retries. A server/gateway failure may follow an accepted mutation.
#[must_use]
pub fn is_transient_batch_commit_error(err: &RpcError) -> bool {
    google_http_status(err).is_some_and(|status| TRANSIENT_COMMIT_STATUSES.contains(&status))
}

// A catalog entry with no ID represents multiple distinct albums with the exact title.
type AlbumTitleCatalog = HashMap<String, Option<String>>;

/// High-level Google Photos client.
pub struct Client {
    pub auth_data: String,
    pub language: String,
    pub timeout_secs: u64,
    pub api: Arc<dyn RpcBackend>,
    retry_sleeps_enabled: bool,
    upload_gate: UploadConcurrencyGate,
    remote_albums_cache: Mutex<Option<AlbumTitleCatalog>>,
    verified_album_bindings: Mutex<Option<AlbumBindingRun>>,
    album_binding_cv: Condvar,
    cluster_filters_cache: Mutex<Option<HashMap<String, DocumentCluster>>>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("auth_data", &"<redacted>")
            .field("language", &self.language)
            .field("timeout_secs", &self.timeout_secs)
            .finish_non_exhaustive()
    }
}

pub type GPhotosClient = Client;

#[cfg(test)]
mod tests {
    use w2g_core::shutdown::StopEvent;

    use super::session::resolve_auth_data;

    use super::*;

    #[test]
    fn resolve_auth_data_rejects_empty_and_whitespace_values() {
        assert!(matches!(
            resolve_auth_data(""),
            Err(RpcError::InvalidAuthData(_))
        ));
        assert!(matches!(
            resolve_auth_data("   "),
            Err(RpcError::InvalidAuthData(_))
        ));
        assert_eq!(
            resolve_auth_data("Token=explicit").ok(),
            Some("Token=explicit".to_owned())
        );
    }

    #[test]
    fn stop_aware_album_lock_returns_none_when_stop_fires_first() {
        let lock = Mutex::new(());
        let stop = StopEvent::new();
        let held = w2g_core::lock_mutex(&lock);
        stop.set();
        assert!(Client::lock_album_stop_aware(&lock, Some(&stop)).is_none());
        drop(held);
        assert!(Client::lock_album_stop_aware(&lock, Some(&stop)).is_some());
    }
}
