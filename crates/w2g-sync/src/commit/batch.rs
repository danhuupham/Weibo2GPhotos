//! Batch commit to Google Photos, DB persistence, and displacement repair.

mod persist;
mod prepare;
#[cfg(test)]
mod tests;
mod upload;

use std::collections::HashMap;
use std::fmt;

use w2g_core::shutdown::StopEvent;
use w2g_db::core::SyncDatabase;
use w2g_db::records::PostRecord;
use w2g_gphotos::error::RpcError;
use w2g_gphotos::rpc::client::GPhotosClient;
use w2g_gphotos::uploader::{StagedBatch, UploadItem, UploadResult};
use w2g_media::phash_index::{AlbumHashIndex, Reservation};

use super::lifecycle::AlbumGroup;
use crate::error::SyncError;
use crate::models::{CandidateResult, SyncStats};
use crate::post_batch::PostBatchWorker;
use prepare::internal_album_input;
use upload::commit_batch_internal;

pub(crate) use super::attach::{
    DbAlbumStore, can_preattach_album, log_album_attach_pending, log_attach_pending,
};
pub use super::records::record_photo_failure;
pub(crate) use persist::finish_prepared_album_batch;
pub(crate) use prepare::{BatchOwners, prepare_single_album_batch, upload_item};
pub use prepare::{
    CommitAlbumBatchInput, CommitBatchInput, PreparedFullUpload, collect_upload_items,
};
pub(super) use prepare::{exclude_checkpointed_trash, filter_already_trashed_matched};
pub(crate) use upload::run_prepared_album_batch;

/// Shared dependencies for committing a prepared batch.
pub struct BatchCommitter<'a> {
    pub gp_client: &'a GPhotosClient,
    pub db: &'a SyncDatabase,
    pub hash_index: Option<&'a AlbumHashIndex>,
    pub post_batch: Option<&'a PostBatchWorker>,
    pub stop_event: Option<&'a StopEvent>,
    /// Remote retirement capability from the resolved plan, not a saved preference.
    pub trash_displaced_duplicates: bool,
    pub split_threshold: usize,
    pub curate_metadata: bool,
    /// Configured sources for this batch's logical album. `Some(&[])` grants no ownership.
    /// Standalone callers without a run plan retain their binding-run album check.
    pub selected_album_uids: Option<&'a [String]>,
}

impl BatchCommitter<'_> {
    pub(crate) fn owners<'a>(&'a self, album: &'a str) -> BatchOwners<'a> {
        BatchOwners {
            album,
            selected_uids: self.selected_album_uids,
        }
    }
}

impl fmt::Debug for BatchCommitter<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BatchCommitter")
            .field("db_path", &self.db.db_path)
            .field("hash_index", &self.hash_index)
            .field("has_post_batch", &self.post_batch.is_some())
            .field("has_stop_event", &self.stop_event.is_some())
            .finish_non_exhaustive()
    }
}

pub(super) struct InternalBatchInput<'a> {
    pub(super) fallback_uid: &'a str,
    pub(super) album_name: &'a str,
    pub(super) batch_num: usize,
    pub(super) seen_posts: &'a [(String, String)],
    pub(super) results: &'a [CandidateResult],
    pub(super) post_records_by_uid: &'a [(&'a str, &'a [PostRecord])],
    pub(super) threads: usize,
    pub(super) staged: Option<&'a StagedBatch>,
    pub(super) favorite_min_score: Option<f64>,
}

impl InternalBatchInput<'_> {
    pub(super) fn attach_error(
        &self,
        committer: &BatchCommitter<'_>,
        items: &[UploadItem],
        library: &UploadResult,
        err: RpcError,
    ) -> SyncError {
        AlbumGroup::new(self.album_name, self.fallback_uid, self.results)
            .record_attach_failure(committer.db, items, library, committer.stop_event, &err)
            .err()
            .unwrap_or_else(|| SyncError::from_gphotos(err))
    }
}

pub(crate) enum BatchUploadStage<'a> {
    FullUpload,
    Preuploaded(&'a UploadResult),
    Preattached(UploadResult),
    PreattachFailed(SyncError),
}

struct InternalCommitOutput {
    committed_uploaded: usize,
    committed_batches: Vec<(String, i64)>,
    uid_counts: UidUploadFailCounts,
}

/// Upload matched candidates to `album_name`, repair displaced duplicates, and persist atomically.
pub fn commit_batch(
    committer: &BatchCommitter<'_>,
    input: &CommitBatchInput<'_>,
    stats: &mut SyncStats,
    reservations: &mut [Reservation],
) -> Result<(usize, i64), SyncError> {
    let seen_pairs: Vec<(String, String)> = input
        .seen_posts
        .iter()
        .map(|p| (input.uid.to_owned(), p.clone()))
        .collect();
    let post_records_by_uid = [(input.uid, input.post_records)];
    let out = commit_batch_internal(
        committer,
        &InternalBatchInput {
            fallback_uid: input.uid,
            album_name: input.album_name,
            batch_num: input.batch_num,
            seen_posts: &seen_pairs,
            results: input.results,
            post_records_by_uid: &post_records_by_uid,
            threads: input.threads,
            staged: input.staged,
            favorite_min_score: input.favorite_min_score,
        },
        BatchUploadStage::FullUpload,
        stats,
        reservations,
    )?;
    let next_batch = out
        .committed_batches
        .iter()
        .find(|(uid, _)| uid == input.uid)
        .map_or(input.batch_num as i64, |(_, b)| *b);
    Ok((out.committed_uploaded, next_batch))
}

pub(crate) type UidUploadFailCounts = HashMap<String, (u64, u64)>;

pub(crate) fn commit_album_batch_with_stage(
    committer: &BatchCommitter<'_>,
    input: &CommitAlbumBatchInput<'_>,
    stage: BatchUploadStage<'_>,
    stats: &mut SyncStats,
    reservations: &mut [Reservation],
) -> Result<(usize, UidUploadFailCounts), SyncError> {
    let internal = internal_album_input(input);
    let out = commit_batch_internal(committer, &internal, stage, stats, reservations)?;
    Ok((out.committed_uploaded, out.uid_counts))
}

/// Upload matched candidates across one or more UIDs of `album_name` and commit atomically.
pub fn commit_album_batch(
    committer: &BatchCommitter<'_>,
    input: &CommitAlbumBatchInput<'_>,
    stats: &mut SyncStats,
    reservations: &mut [Reservation],
) -> Result<(usize, Vec<(String, i64)>), SyncError> {
    let internal = internal_album_input(input);
    let out = commit_batch_internal(
        committer,
        &internal,
        BatchUploadStage::FullUpload,
        stats,
        reservations,
    )?;
    Ok((out.committed_uploaded, out.committed_batches))
}
