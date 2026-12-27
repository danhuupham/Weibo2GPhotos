use std::fmt;
use std::sync::Arc;
use std::time::Instant;

use w2g_core::shutdown::StopEvent;

use crate::dedup::{calculate_sha1_hash, sha1_bytes_to_dedup_key};
use crate::error::{RpcError, normalize_auth_error, redact_error_urls};
use crate::rpc::client::{Client, StagedSingleItem, StagedUpload};

/// One in-memory media payload ready to upload to Google Photos.
#[derive(Clone)]
pub struct UploadItem {
    pub filename: String,
    pub data: Arc<[u8]>,
    pub timestamp: Option<i64>,
    pub hash_value: Option<Vec<u8>>,
    pub caption: Option<String>,
}

impl UploadItem {
    /// Construct an upload item, converting `data` into a shared `Arc<[u8]>`.
    #[must_use]
    pub fn new(
        filename: impl Into<String>,
        data: impl Into<Arc<[u8]>>,
        timestamp: Option<i64>,
        hash_value: Option<Vec<u8>>,
        caption: Option<String>,
    ) -> Self {
        Self {
            filename: filename.into(),
            data: data.into(),
            timestamp,
            hash_value,
            caption,
        }
    }

    /// Key of the bytes sent to Stage 1, also used for durable commit recovery.
    #[must_use]
    pub fn dedup_key(&self) -> String {
        match self.hash_value.as_deref() {
            Some(bytes) if !bytes.is_empty() => sha1_bytes_to_dedup_key(bytes),
            _ => sha1_bytes_to_dedup_key(&calculate_sha1_hash(&self.data).0),
        }
    }
}

impl fmt::Debug for UploadItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UploadItem")
            .field("filename", &self.filename)
            .field("data_len", &self.data.len())
            .field("timestamp", &self.timestamp)
            .finish_non_exhaustive()
    }
}

/// One batch whose Stage 1 Scotty uploads finished ahead of Stage 2 commit.
#[derive(Debug, Clone)]
pub struct StagedBatch {
    pub staged: StagedUpload,
    pub started_at: Instant,
}

/// Run Stage 1 Scotty upload for a single item, redacting URLs and normalizing auth failures.
pub fn stage_one_upload(
    gp_client: &Client,
    item: &UploadItem,
    max_concurrent: usize,
    force_upload: bool,
    prioritize: bool,
    stop_event: Option<&StopEvent>,
) -> Result<StagedSingleItem, RpcError> {
    gp_client
        .stage_single_item(item, force_upload, max_concurrent, prioritize, stop_event)
        .map_err(|mut err| {
            redact_error_urls(&mut err);
            normalize_auth_error(err)
        })
}

/// Run Stage 1 Scotty uploads for `items_to_upload`, normalizing auth failures.
pub fn stage_batch_upload(
    gp_client: &Client,
    items_to_upload: &[UploadItem],
    threads: usize,
    force_upload: bool,
    stop_event: Option<&StopEvent>,
) -> Result<StagedBatch, RpcError> {
    let started_at = Instant::now();
    let staged = gp_client
        .stage_upload(items_to_upload, threads, force_upload, stop_event)
        .map_err(normalize_auth_error)?;
    Ok(StagedBatch { staged, started_at })
}
