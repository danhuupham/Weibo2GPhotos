//! Offline tests for `PostBatchWorker` metadata/trash pools.

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use tempfile::TempDir;
    use w2g_core::models::{FavoritePhotoRow, PhotoStatus};
    use w2g_core::shutdown::{GracefulShutdown, StopEvent};
    use w2g_db::records::{PhotoRecord, PostRecord};
    use w2g_gphotos::error::RpcError;
    use w2g_gphotos::metadata::tasks::MetadataEntry;
    use w2g_gphotos::rpc::client::{GPhotosClient, RpcBackend};
    use w2g_gphotos::rpc::gate::PriorityGuard;
    use w2g_gphotos::rpc::protocol::{CommitItem, LibraryPage, ScottyTicket, UploadQuality};
    use w2g_sync::commit::caption_format::CaptionEntry;
    use w2g_sync::dedup::retire::TrashTarget;
    use w2g_sync::post_batch::{PostBatchWorker, StartupMetadataBacklog};
    use w2g_sync::scheduler::abort::RunAbort;

    use crate::support::{MockMobileBackend, make_uploaded_record, temp_settings_and_db};

    include!("post_batch_worker/startup_backlog.inc.rs");
    include!("post_batch_worker/stop_and_abort.inc.rs");
    include!("post_batch_worker/favorite_coalescing.inc.rs");
}
