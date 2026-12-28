//! Offline tests for pHash collision arbitration, displaced retirement, and identical-item rollback.

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use tempfile::TempDir;
    use w2g_core::models::PhotoStatus;
    use w2g_core::shutdown::GracefulShutdown;
    use w2g_db::DISPLACED_TRASH_PENDING_PREFIX;
    use w2g_db::records::{PendingPhoto, PostRecord};
    use w2g_media::phash::compute_phash_from_bytes;
    use w2g_media::phash_index::AlbumHashIndex;
    use w2g_sync::commit::batch::{CommitBatchInput, commit_batch};
    use w2g_sync::dedup::retire::{TrashTarget, retire_displaced_items, trash_displaced_targets};
    use w2g_sync::models::{DisplacedPhoto, SyncStats};
    use w2g_sync::post_batch::PostBatchWorker;
    use w2g_sync::sync_run::{
        SyncDeps, SyncRunOptions, run_sync_with_deps, run_sync_with_deps_options,
        sync_missing_metadata,
    };

    use crate::support::{
        MockFaceAnalyzer, MockMedia, MockMobileBackend, MockWeibo, make_committer,
        make_matched_result, make_patterned_jpeg, make_uploaded_record, temp_settings_and_db,
    };

    fn scaled_duplicate_bytes() -> (Vec<u8>, Vec<u8>) {
        let pattern = image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(320, 320, |x, y| {
            let bx = x / 64;
            let by = y / 64;
            let luma = (((bx * 3 + by * 5 + (bx ^ by)) % 5) * 55 + 20) as u8;
            image::Rgb([luma, luma.wrapping_add(30), 255 - luma])
        }));
        let big = crate::support::encode_resized_jpeg(&pattern, 320);
        let small = crate::support::encode_resized_jpeg(&pattern, 160);
        (big, small)
    }

    include!("dedup_rollback/winner_selection.inc.rs");
    include!("dedup_rollback/replacement_recovery.inc.rs");
    include!("dedup_rollback/retirement_scope.inc.rs");
    include!("dedup_rollback/retirement_ownership.inc.rs");
    include!("dedup_rollback/parallel_reupload.inc.rs");
}
