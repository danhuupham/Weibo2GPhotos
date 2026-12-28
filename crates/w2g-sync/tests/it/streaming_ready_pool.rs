//! End-to-end offline tests for the decoupled `ReadyPool` + `AutoBalancer` streaming pipeline.

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    use tempfile::TempDir;
    use w2g_core::models::PhotoStatus;
    use w2g_core::shutdown::{GracefulShutdown, StopEvent};
    use w2g_db::records::{PendingPhoto, PostRecord};
    use w2g_gphotos::error::RpcError;
    use w2g_gphotos::rpc::client::{GPhotosClient, RpcBackend};
    use w2g_gphotos::rpc::protocol::{CommitItem, LibraryPage, ScottyTicket, UploadQuality};
    use w2g_media::face_filter::FaceVerdict;
    use w2g_sync::ports::MediaDownloader;
    use w2g_sync::sync_run::{SyncDeps, SyncRunOptions, run_sync_with_deps_options};
    use w2g_weibo::cdn::MediaFetchError;

    use crate::support::{
        MockFaceAnalyzer, MockMedia, MockMobileBackend, MockWeibo, make_patterned_jpeg,
        make_test_jpeg, temp_settings_and_db,
    };

    include!("streaming_ready_pool/uid_scope_and_packing.inc.rs");
    include!("streaming_ready_pool/arbitration_and_stop.inc.rs");
    include!("streaming_ready_pool/attach_pending.inc.rs");
}
