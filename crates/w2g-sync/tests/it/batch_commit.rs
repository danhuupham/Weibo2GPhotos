//! Offline tests for batch commits, caption deferral/re-upload, live run progress, and commit failures.

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use tempfile::TempDir;
    use w2g_core::datetime::{ArchiveTimestamp, parse_offset_datetime};
    use w2g_core::shutdown::GracefulShutdown;
    use w2g_db::records::PostRecord;
    use w2g_sync::commit::batch::{
        CommitAlbumBatchInput, CommitBatchInput, commit_album_batch, commit_batch,
    };
    use w2g_sync::discovery::feed::FeedDiscoveryConfig;
    use w2g_sync::models::{
        AlbumFilters, AlbumProfileFilters, Candidate, CandidateResult, DisplacedPhoto,
        ScreenOutcome, SyncStats,
    };
    use w2g_sync::post_batch::PostBatchWorker;
    use w2g_sync::progress::counters::{BatchProgress, RunActivity};
    use w2g_sync::scheduler::abort::RunAbort;
    use w2g_sync::scheduler::commit_group::commit_prepared_batch;
    use w2g_sync::scheduler::state::{
        AlbumRunState, PreparedBatch, SyncRunContext, SyncRunContextInit,
    };
    use w2g_sync::sync_run::{SyncDeps, run_sync_with_deps};
    use w2g_weibo::models::{ImageWallItem, Post};

    use crate::support::{
        MockFaceAnalyzer, MockMedia, MockMobileBackend, MockWeibo, make_committer,
        make_matched_result, make_patterned_jpeg, make_uploaded_record, temp_settings_and_db,
    };

    include!("batch_commit/upload_and_attach.inc.rs");
    include!("batch_commit/captions_and_progress.inc.rs");
    include!("batch_commit/album_routing.inc.rs");
    include!("batch_commit/attach_recovery.inc.rs");
    include!("batch_commit/split_settlement.inc.rs");
}
