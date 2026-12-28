//! Offline tests for album-scoped batching, smart album selection, 32-slot LRU, sliced backfill, and adaptive TTL.

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use tempfile::TempDir;
    use w2g_core::datetime::{ArchiveTimestamp, parse_offset_datetime};
    use w2g_core::logging::{
        LogFieldValue, LoggerInitOptions, setup_logging, shutdown_logging, with_log_context,
    };
    use w2g_core::shutdown::GracefulShutdown;
    use w2g_core::shutdown::StopEvent;
    use w2g_db::FeedWatermark;
    use w2g_db::records::{PendingPhoto, PostRecord};
    use w2g_sync::discovery::feed::{FEED_RECONCILE_BUDGET_PER_PASS, FeedDiscoveryConfig};
    use w2g_sync::models::{AlbumFilters, AlbumProfileFilters, SyncStats};
    use w2g_sync::ports::WeiboClientOps;
    use w2g_sync::post_batch::PostBatchWorker;
    use w2g_sync::progress::counters::{BatchProgress, RunActivity};
    use w2g_sync::scheduler::abort::RunAbort;
    use w2g_sync::scheduler::queue::next_album_pending_chunk;
    use w2g_sync::scheduler::rotation::{
        BACKFILL_SLICE_PAGES, CompletionCheck, adaptive_wall_ttl_secs, run_discovery_worker,
        select_next_album, should_skip_fresh_uid,
    };
    use w2g_sync::scheduler::run::build_initial_album_and_discovery_states;
    use w2g_sync::scheduler::state::{
        ALBUM_INDEX_LRU_CAP, AlbumRunState, SyncRunContext, SyncRunContextInit, UidDiscoveryPhase,
    };
    use w2g_sync::sync_run::{
        SyncDeps, build_run_filters, run_sync_with_deps, should_force_upload,
    };
    use w2g_weibo::models::{
        FeedGroup, FeedPostSummary, FeedTimelinePage, ImageWallItem, ImageWallPage, Post, User,
        WeiboError,
    };

    use crate::support::{
        MockFaceAnalyzer, MockMedia, MockMobileBackend, MockWeibo, make_matched_result,
        make_patterned_jpeg, temp_settings_and_db,
    };

    fn capture_group_log<T>(dir: &Path, run: impl FnOnce() -> T) -> (T, String) {
        let log_dir = dir.join("logs");
        let log_file = setup_logging(&LoggerInitOptions {
            log_dir: Some(&log_dir),
            ..Default::default()
        })
        .unwrap();
        let out = with_log_context(
            &[(
                "regression",
                LogFieldValue::Str("group_attach_pending".to_owned()),
            )],
            run,
        );
        shutdown_logging();
        (out, std::fs::read_to_string(&log_file).unwrap())
    }

    fn assert_grouped_attach_pending_warnings(ctx: &SyncRunContext, log_contents: &str) {
        let lines: Vec<&str> = log_contents
            .lines()
            .filter(|line| {
                line.contains("event=album_attach_pending")
                    && line.contains("regression=group_attach_pending")
            })
            .collect();
        assert_eq!(lines.len(), 4);
        for i in 0..4 {
            let uid = format!("u{i}");
            let mut expected = Vec::new();
            for j in 0..3 {
                let pid = format!("pid_{i}_{j}");
                let detail = ctx
                    .db
                    .query_photo_detail(&uid, &pid)
                    .unwrap()
                    .unwrap_or_else(|| panic!("{pid} must be persisted"));
                assert_eq!(detail.item.status, "pending", "{pid}");
                assert_eq!(
                    detail.item.last_error.as_deref(),
                    Some("attach-pending"),
                    "{pid}"
                );
                let media_key = detail.media_key.unwrap();
                assert!(
                    !media_key.is_empty(),
                    "{pid} must carry its committed media key"
                );
                expected.push(media_key);
            }
            expected.sort();
            let album_tok = format!("album=Alb{i}");
            let keys_tok = format!("media_keys={}", expected.join(","));
            let line = lines
                .iter()
                .find(|line| line.split_whitespace().any(|tok| tok == album_tok))
                .expect("album warning");
            assert!(line.split_whitespace().any(|tok| tok == keys_tok), "Alb{i}");
            assert!(
                line.split_whitespace().any(|tok| tok == "committed=3"),
                "Alb{i}"
            );
        }
    }

    include!("scheduler_rotation/selection_and_run.inc.rs");
    include!("scheduler_rotation/backfill_rotation.inc.rs");
    include!("scheduler_rotation/feed_bootstrap.inc.rs");
    include!("scheduler_rotation/feed_fallback.inc.rs");
    include!("scheduler_rotation/group_commit_fixtures.inc.rs");
    include!("scheduler_rotation/group_checkpoints.inc.rs");
    include!("scheduler_rotation/group_failures.inc.rs");
    include!("scheduler_rotation/parallel_attach.inc.rs");
}
