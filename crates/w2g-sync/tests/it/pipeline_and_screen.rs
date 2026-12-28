//! Offline unit and integration tests for `w2g_sync::discovery` and `w2g_sync::screen`.

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Mutex;

    use tempfile::TempDir;
    use w2g_core::datetime::{ArchiveTimestamp, parse_offset_datetime};
    use w2g_core::models::{CaptionStatus, PhotoStatus, PostStatus};
    use w2g_core::shutdown::StopEvent;
    use w2g_media::face_filter::FaceVerdict;
    use w2g_media::phash::compute_phash_from_bytes;
    use w2g_media::phash_index::AlbumHashIndex;
    use w2g_sync::SyncError;
    use w2g_sync::discovery::candidates::{
        candidate_from_pending, collect_candidates, pending_from_candidates, post_record_from_post,
    };
    use w2g_sync::discovery::watch::WatchBatch;
    use w2g_sync::discovery::{
        DiscoveryEnv, WALL_KNOWN_STREAK_LIMIT, discover_pages, discover_uid, open_discovery_state,
        retry_discovery_failures,
    };
    use w2g_sync::models::{Candidate, ScreenOutcome, SyncStats};
    use w2g_sync::ports::{FaceAnalyzer, MediaDownloader};
    use w2g_sync::screen::candidate::process_candidate;
    use w2g_sync::screen::live::mux_live_photo;
    use w2g_weibo::cdn::MediaFetchError;
    use w2g_weibo::models::{ImageWallItem, Post, WeiboError};

    use crate::support::{
        MockFaceAnalyzer, MockMedia, MockWeibo, default_screen_filters, make_test_jpeg,
        screening_ctx, temp_settings_and_db,
    };

    fn dt(iso: &str) -> ArchiveTimestamp {
        parse_offset_datetime(iso).expect("valid rfc3339")
    }

    include!("pipeline_and_screen/candidate_screening.inc.rs");
    include!("pipeline_and_screen/discovery_failures.inc.rs");
    include!("pipeline_and_screen/live_media.inc.rs");
    include!("pipeline_and_screen/wall_catchup.inc.rs");
    include!("pipeline_and_screen/early_downloads.inc.rs");
    include!("pipeline_and_screen/watch_fixtures.inc.rs");
    include!("pipeline_and_screen/watch_rechecks.inc.rs");
    include!("pipeline_and_screen/watch_poll_and_bridge.inc.rs");
    include!("pipeline_and_screen/fetch_retries.inc.rs");
    include!("pipeline_and_screen/screen_shortcuts.inc.rs");
}
