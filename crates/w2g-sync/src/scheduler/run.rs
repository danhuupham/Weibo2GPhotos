//! Top-level discovery-first scheduler orchestrating discovery, prefetch, staging, and commit.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use w2g_core::logging::{LogFieldValue, log_info, log_warn};
use w2g_core::shutdown::GracefulShutdown;
use w2g_db::{PendingAttemptsByUid, SyncDatabase};
use w2g_gphotos::rpc::client::GPhotosClient;

use crate::discovery::feed::FeedDiscoveryConfig;
use crate::discovery::watch::build_uid_to_album_map;
use crate::error::SyncError;
use crate::models::{AlbumFilters, AlbumProfileFilters, SyncStats};
use crate::ports::{FaceAnalyzer, MediaDownloader, WeiboClientOps};
use crate::post_batch::{
    GRACEFUL_STOP_METADATA_TIMEOUT, METADATA_JOIN_TIMEOUT, PostBatchWorker, StartupMetadataBacklog,
};
use crate::progress::counters::{BatchProgress, RunActivity};
use crate::scheduler::abort::RunAbort;
use crate::scheduler::ready_pool::ReadyPool;
use crate::scheduler::rotation::{finish_uid, run_discovery_worker};
use crate::scheduler::state::{
    ActiveSyncBridge, AlbumRunState, SyncRunContext, SyncRunContextInit, UidDiscoveryPhase,
    UidDiscoveryTrack,
};
use crate::scheduler::streaming_prefetch::streaming_prefetch_worker;
use crate::scheduler::streaming_upload::{
    StreamingUploadStage, release_non_upload_item, release_ready_item, run_streaming_commit_loop,
    run_streaming_dry_run_loop,
};

/// Album recency order: newest first. Numeric ties (including `-0.0` vs `+0.0`, which
/// `partial_cmp` treats as equal) fall back to config order via `idx`. `NaN` cannot occur
/// (SQLite stores it as NULL) and would tie-break the same way.
fn recency_cmp(a: (usize, f64), b: (usize, f64)) -> Ordering {
    b.1.partial_cmp(&a.1)
        .unwrap_or(Ordering::Equal)
        .then_with(|| a.0.cmp(&b.0))
}

/// Sort albums newest-first by latest indexed post timestamp, putting unseen albums first
/// (`f64::INFINITY`) and preserving config order on ties.
#[must_use]
pub fn sort_albums_by_recency(
    db: &SyncDatabase,
    albums: &[(String, Vec<String>)],
) -> Vec<(String, Vec<String>)> {
    let all_uids: Vec<String> = albums
        .iter()
        .flat_map(|(_, uids)| uids.iter().cloned())
        .collect();
    let latest_by_uid = db
        .discovery
        .get_latest_posted_ts(&all_uids)
        .unwrap_or_default();

    let mut keyed: Vec<_> = albums
        .iter()
        .enumerate()
        .map(|(idx, pair)| {
            let ts = pair
                .1
                .iter()
                .filter_map(|uid| latest_by_uid.get(uid).copied())
                .reduce(f64::max)
                .unwrap_or(f64::INFINITY);
            (idx, ts, pair)
        })
        .collect();
    keyed.sort_by(|a, b| recency_cmp((a.0, a.1), (b.0, b.1)));
    keyed.into_iter().map(|(_, _, p)| p.clone()).collect()
}

/// Build album upload states and rank-major UID discovery tracks from recency-ordered albums.
#[must_use]
pub fn build_initial_album_and_discovery_states(
    db: &SyncDatabase,
    ordered_albums: &[(String, Vec<String>)],
    album_nums: &HashMap<String, u32>,
    default_filters: &AlbumFilters,
    profile_filters: &AlbumProfileFilters,
) -> (Vec<AlbumRunState>, Vec<UidDiscoveryTrack>) {
    let mut seen_uids: HashSet<String> = HashSet::new();
    let mut deduped_albums: Vec<(u32, String, Vec<String>)> = Vec::new();

    for (album_name, uids) in ordered_albums {
        let mut owned_uids = Vec::new();
        for uid in uids {
            if !seen_uids.insert(uid.clone()) {
                log_warn(
                    "scheduler.run",
                    Some("duplicate_uid_skipped"),
                    &[
                        ("uid", LogFieldValue::Str(uid.clone())),
                        ("album", LogFieldValue::Str(album_name.clone())),
                    ],
                    &format!(
                        "UID {uid} appears in multiple albums; skipping duplicate entry in '{album_name}'."
                    ),
                );
                continue;
            }
            owned_uids.push(uid.clone());
        }
        if owned_uids.is_empty() {
            continue;
        }
        let album_num = album_nums
            .get(album_name)
            .copied()
            .or_else(|| db.albums.album_num_for_name(album_name).ok().flatten())
            .unwrap_or(0);
        deduped_albums.push((album_num, album_name.clone(), owned_uids));
    }

    let album_states: Vec<AlbumRunState> = deduped_albums
        .iter()
        .map(|(album_num, album_name, uids)| {
            let filters = profile_filters
                .album_filters
                .get(album_name)
                .cloned()
                .unwrap_or_else(|| default_filters.clone());
            let uploaded_count_cached = db.albums.album_uploaded_count(album_name).unwrap_or(0);
            AlbumRunState {
                album_num: *album_num,
                album_name: album_name.clone(),
                uids: uids.clone(),
                filters,
                in_flight_batches: 0,
                in_flight_posts: HashSet::new(),
                attempted_posts: HashSet::new(),
                uploaded_count_cached,
                batch_num: 0,
                stats: SyncStats::default(),
                per_uid_stats: HashMap::new(),
                active: true,
                hash_index: None,
            }
        })
        .collect();

    let max_ranks = deduped_albums
        .iter()
        .map(|(_, _, u)| u.len())
        .max()
        .unwrap_or(0);
    let mut discovery_tracks = Vec::new();
    for rank in 0..max_ranks {
        for (album_num, album_name, uids) in &deduped_albums {
            let Some(uid) = uids.get(rank) else {
                continue;
            };
            let screen_name = db
                .discovery
                .get_user_state(uid)
                .map_or_default(|s| s.screen_name);
            discovery_tracks.push(UidDiscoveryTrack {
                uid: uid.clone(),
                screen_name,
                album_num: *album_num,
                album_name: album_name.clone(),
                discovery_phase: UidDiscoveryPhase::Pending,
                pages_fetched_this_pass: 0,
                stats: SyncStats::default(),
                active: true,
            });
        }
    }

    (album_states, discovery_tracks)
}

/// Parameters required to execute a discovery-first sync across one or more albums.
pub struct SchedulerConfig {
    pub albums: Vec<(String, Vec<String>)>,
    pub db: Arc<SyncDatabase>,
    pub weibo: Arc<dyn WeiboClientOps>,
    pub gp_client: Arc<GPhotosClient>,
    pub media: Arc<dyn MediaDownloader>,
    pub face_filter: Option<Arc<dyn FaceAnalyzer>>,
    pub default_filters: AlbumFilters,
    pub profile_filters: AlbumProfileFilters,
    pub shutdown: Arc<GracefulShutdown>,
    pub batch_progress: BatchProgress,
    pub activity: RunActivity,
    pub max_wall_pages: Option<u64>,
    pub scoped_run: bool,
    pub feed_discovery: FeedDiscoveryConfig,
    /// Remote retirement capability from the resolved plan, not a saved preference.
    pub trash_displaced_duplicates: bool,
    pub dry_run: bool,
    pub startup_metadata: Option<StartupMetadataBacklog>,
    pub run_id: Option<i64>,
    pub started_at: Instant,
    pub skip_discovery: bool,
    pub pending_attempts_by_uid: Option<PendingAttemptsByUid>,
    pub on_bridge_ready: Option<Arc<dyn Fn(ActiveSyncBridge) + Send + Sync>>,
    /// Destination failures collected while albums are verified on demand.
    pub blocked_destinations: Arc<Mutex<Vec<String>>>,
}

impl fmt::Debug for SchedulerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SchedulerConfig")
            .field("albums_len", &self.albums.len())
            .field("db_path", &self.db.db_path)
            .field("max_wall_pages", &self.max_wall_pages)
            .field(
                "filtered_uids",
                &self.pending_attempts_by_uid.as_ref().map(HashMap::len),
            )
            .field("dry_run", &self.dry_run)
            .field("run_id", &self.run_id)
            .finish_non_exhaustive()
    }
}

fn finalize_uids_on_shutdown(ctx: &SyncRunContext, stopping: bool) {
    let mut uid_upload_stats: HashMap<String, SyncStats> = HashMap::new();
    let mut uid_in_flight: HashMap<String, usize> = HashMap::new();
    ctx.with_album_states_mut(|albums| {
        for alb in albums.iter_mut() {
            alb.active = false;
            for (uid, stats) in &alb.per_uid_stats {
                uid_upload_stats
                    .entry(uid.clone())
                    .or_default()
                    .merge(stats);
            }
            for (uid, _) in &alb.in_flight_posts {
                *uid_in_flight.entry(uid.clone()).or_insert(0) += 1;
            }
        }
    });

    ctx.with_discovery_tracks_mut(|tracks| {
        for track in tracks.iter_mut() {
            let up_stats = uid_upload_stats
                .get(&track.uid)
                .cloned()
                .unwrap_or_default();
            let in_flight = uid_in_flight.get(&track.uid).copied().unwrap_or(0);
            finish_uid(
                &ctx.db,
                track,
                &up_stats,
                in_flight,
                ctx.max_wall_pages,
                stopping,
            );
        }
    });
}

fn shutdown_and_finalize(
    ctx: &SyncRunContext,
    disc_handle: Option<thread::JoinHandle<()>>,
    pref_handle: Option<thread::JoinHandle<()>>,
    ready_pool: &ReadyPool,
    upload_stage: Option<&StreamingUploadStage>,
    post_batch: &PostBatchWorker,
    ordered_albums: &[(String, Vec<String>)],
    mut commit_err: Option<SyncError>,
) -> (SyncStats, Result<(), SyncError>) {
    ctx.close_injection_gate();
    let external_stop = ctx.abort.is_stopping();
    let fatal_abort = ctx.has_abort_error()
        || commit_err
            .as_ref()
            .is_some_and(|e| e.is_google_auth_expired() || matches!(e, SyncError::Io(_)));
    if fatal_abort {
        ctx.abort.signal_stop();
    }
    if fatal_abort || ctx.abort.should_abort() || commit_err.is_some() {
        ready_pool.close_on_abort();
    }

    if let Some(h) = pref_handle {
        let _ = h.join();
    }
    if let Some(stage) = upload_stage {
        stage.drain_and_join(ctx);
    }
    let (leftover_ready, leftover_non_upload) = ready_pool.drain_all_remaining();
    for item in leftover_ready {
        release_ready_item(ctx, item);
    }
    for nu in leftover_non_upload {
        release_non_upload_item(ctx, &nu);
    }
    if let Some(h) = disc_handle {
        let _ = h.join();
    }

    let post_batch_timeout = if ctx.abort.is_force_stopping() {
        Duration::ZERO
    } else if external_stop || fatal_abort {
        GRACEFUL_STOP_METADATA_TIMEOUT
    } else {
        METADATA_JOIN_TIMEOUT
    };
    post_batch.close(post_batch_timeout);
    for message in post_batch.take_blocked_destinations() {
        ctx.record_blocked_destination(message);
    }
    if commit_err.is_none()
        && let Some(err) = post_batch.auth_error()
    {
        commit_err = Some(SyncError::from_gphotos(err));
    }

    // The injection gate is closed and discovery, prefetch, staging, commit,
    // and their scoped attachment workers are done. No active upload can
    // establish a new library reference between the final check and Trash.
    if !ctx.dry_run
        && commit_err.is_none()
        && !ctx.abort.should_abort()
        && let Err(err) = post_batch
            .take_deferred_retirements()
            .drain(ctx, ordered_albums)
    {
        commit_err = Some(err);
    }

    if external_stop
        && commit_err
            .as_ref()
            .is_some_and(|err| !err.is_google_auth_expired())
    {
        commit_err = None;
    }

    if !ctx.dry_run {
        let stopping = ctx.abort.is_stopping() || commit_err.is_some() || ctx.has_abort_error();
        finalize_uids_on_shutdown(ctx, stopping);
    }

    let final_stats = ctx.snapshot_stats();
    if let Some(err) = ctx.take_abort_error() {
        return (final_stats, Err(err));
    }
    if let Some(err) = commit_err {
        return (final_stats, Err(err));
    }

    log_info(
        "scheduler.run",
        Some("scheduler_done"),
        &[
            ("uploaded", LogFieldValue::Int(final_stats.uploaded as i64)),
            ("matched", LogFieldValue::Int(final_stats.matched as i64)),
            ("failed", LogFieldValue::Int(final_stats.failed as i64)),
        ],
        &format!(
            "Sync scheduler finished: {} uploaded, {} matched, {} failed.",
            final_stats.uploaded, final_stats.matched, final_stats.failed
        ),
    );
    (final_stats, Ok(()))
}

struct SpawnedWorkers {
    discovery: Option<thread::JoinHandle<()>>,
    prefetch: Option<thread::JoinHandle<()>>,
    error: Option<SyncError>,
}

fn spawn_pipeline_workers(
    ctx: &Arc<SyncRunContext>,
    ready_pool: &Arc<ReadyPool>,
    wall_page_delay: f64,
    skip_discovery: bool,
) -> SpawnedWorkers {
    let disc_handle = if skip_discovery {
        None
    } else {
        let disc_ctx = Arc::clone(ctx);
        match thread::Builder::new()
            .name("w2g-discovery-all-albums".to_owned())
            .spawn(move || {
                run_discovery_worker(&disc_ctx, wall_page_delay);
            }) {
            Ok(h) => Some(h),
            Err(err) => {
                return SpawnedWorkers {
                    discovery: None,
                    prefetch: None,
                    error: Some(SyncError::Io(err)),
                };
            }
        }
    };

    let pref_ctx = Arc::clone(ctx);
    let pref_pool = Arc::clone(ready_pool);
    match thread::Builder::new()
        .name("w2g-prefetch".to_owned())
        .spawn(move || {
            streaming_prefetch_worker(&pref_ctx, &pref_pool);
        }) {
        Ok(pref_handle) => SpawnedWorkers {
            discovery: disc_handle,
            prefetch: Some(pref_handle),
            error: None,
        },
        Err(err) => SpawnedWorkers {
            discovery: disc_handle,
            prefetch: None,
            error: Some(SyncError::Io(err)),
        },
    }
}

fn attach_active_bridge(
    ctx: &Arc<SyncRunContext>,
    gate: Arc<Mutex<bool>>,
    ordered_albums: &[(String, Vec<String>)],
    on_bridge_ready: Option<&Arc<dyn Fn(ActiveSyncBridge) + Send + Sync>>,
) {
    let Some(cb) = on_bridge_ready else {
        return;
    };
    let wake_ctx = Arc::clone(ctx);
    let bridge = ActiveSyncBridge::new(
        Arc::clone(&ctx.db),
        gate,
        Arc::clone(&ctx.abort),
        Arc::new(build_uid_to_album_map(ordered_albums)),
        Arc::new(move || wake_ctx.notify_work_ready()),
    );
    cb(bridge);
}

fn ensure_album_nums(
    db: &SyncDatabase,
    albums: &[(String, Vec<String>)],
) -> Result<HashMap<String, u32>, SyncError> {
    let mut album_nums = HashMap::with_capacity(albums.len());
    for (album_name, uids) in albums {
        let num = db
            .albums
            .ensure_runtime_album_for_uids(album_name, uids)
            .map_err(SyncError::Db)?;
        album_nums.insert(album_name.clone(), num);
    }
    Ok(album_nums)
}

fn log_pipeline_started(ctx: &SyncRunContext) {
    let pool_mb = ctx.ready_pool_bytes / (1024 * 1024);
    log_info(
        "scheduler.run",
        Some("pipeline_started"),
        &[
            (
                "download_ceiling",
                LogFieldValue::from(ctx.balancer.download_ceiling()),
            ),
            (
                "upload_ceiling",
                LogFieldValue::from(ctx.balancer.upload_ceiling()),
            ),
            ("cpu_threads", LogFieldValue::from(ctx.cpu_threads)),
            ("ready_pool_mb", LogFieldValue::from(pool_mb)),
        ],
        &format!(
            "Streaming pipeline active: download <= {}, upload <= {}, cpu = {}, ready_pool = {pool_mb} MiB.",
            ctx.balancer.download_ceiling(),
            ctx.balancer.upload_ceiling(),
            ctx.cpu_threads,
        ),
    );
}

/// Execute the unified discovery-first, album-coalesced scheduler across all albums.
///
/// Always returns the accumulated [`SyncStats`] alongside any fatal error so callers can
/// persist partial upload counts when a run aborts mid-way.
pub fn sync_all_albums_discovery_first(cfg: SchedulerConfig) -> (SyncStats, Result<(), SyncError>) {
    if cfg.albums.is_empty() {
        return (SyncStats::default(), Ok(()));
    }

    let album_nums = match ensure_album_nums(&cfg.db, &cfg.albums) {
        Ok(nums) => nums,
        Err(err) => return (SyncStats::default(), Err(err)),
    };

    let ordered_albums = sort_albums_by_recency(&cfg.db, &cfg.albums);
    let (initial_albums, mut initial_discovery) = build_initial_album_and_discovery_states(
        &cfg.db,
        &ordered_albums,
        &album_nums,
        &cfg.default_filters,
        &cfg.profile_filters,
    );
    if initial_albums.is_empty() || initial_discovery.is_empty() {
        return (SyncStats::default(), Ok(()));
    }
    if cfg.skip_discovery {
        for track in &mut initial_discovery {
            track.discovery_phase = UidDiscoveryPhase::Completed;
        }
    }

    let pipeline_depth = cfg.default_filters.pipeline_depth.max(1);
    let upload_ceiling = cfg.default_filters.runtime.resolved_upload_ceiling();
    let wall_page_delay = cfg.default_filters.wall_page_delay;

    let abort = Arc::new(RunAbort::new(Arc::clone(&cfg.shutdown)));
    let abort_for_post_batch = Arc::clone(&abort);
    let post_batch = Arc::new(PostBatchWorker::start_for_sync(
        Arc::clone(&cfg.gp_client),
        Arc::clone(&cfg.db),
        Some(abort.stop_event().clone()),
        Some(abort.force_event().clone()),
        upload_ceiling,
        cfg.startup_metadata,
        Arc::new(move |err| {
            abort_for_post_batch.record_fatal_abort(SyncError::from_gphotos(err.clone()));
        }),
    ));

    let mut ctx_raw = SyncRunContext::new(SyncRunContextInit {
        db: Arc::clone(&cfg.db),
        weibo: Arc::clone(&cfg.weibo),
        gp_client: Arc::clone(&cfg.gp_client),
        media: Arc::clone(&cfg.media),
        face_filter: cfg.face_filter.clone(),
        default_filters: cfg.default_filters,
        profile_filters: cfg.profile_filters,
        abort: Arc::clone(&abort),
        post_batch: Arc::clone(&post_batch),
        batch_progress: cfg.batch_progress,
        activity: cfg.activity,
        max_wall_pages: cfg.max_wall_pages,
        scoped_run: cfg.scoped_run,
        feed_discovery: cfg.feed_discovery,
        trash_displaced_duplicates: cfg.trash_displaced_duplicates,
        dry_run: cfg.dry_run,
        pipeline_depth,
        run_id: cfg.run_id,
        started_at: cfg.started_at,
        initial_albums,
        initial_discovery,
    });
    ctx_raw.pending_attempts_by_uid = cfg.pending_attempts_by_uid;
    ctx_raw.set_blocked_destinations(Arc::clone(&cfg.blocked_destinations));
    let bridge_gate =
        (!cfg.dry_run && !cfg.scoped_run && !cfg.skip_discovery && cfg.on_bridge_ready.is_some())
            .then(|| {
                let gate = Arc::new(Mutex::new(true));
                ctx_raw.set_injection_gate(Arc::clone(&gate));
                gate
            });
    let ctx = Arc::new(ctx_raw);
    if let Some(gate) = bridge_gate {
        attach_active_bridge(&ctx, gate, &ordered_albums, cfg.on_bridge_ready.as_ref());
    }

    let ready_pool = Arc::new(ReadyPool::new(ctx.ready_pool_bytes));
    let rp_waker = Arc::clone(&ready_pool);
    abort.register_waker(move || rp_waker.wake_all());
    log_pipeline_started(&ctx);

    let spawned = spawn_pipeline_workers(&ctx, &ready_pool, wall_page_delay, cfg.skip_discovery);
    let (upload_stage, commit_err) = if let Some(err) = spawned.error {
        (None, Some(err))
    } else if cfg.dry_run {
        run_streaming_dry_run_loop(&ctx, &ready_pool);
        (None, None)
    } else {
        match StreamingUploadStage::start(&ctx, &ready_pool) {
            Ok(stage) => {
                let err = run_streaming_commit_loop(
                    &ctx,
                    &ready_pool,
                    &stage,
                    &post_batch,
                    wall_page_delay,
                );
                (Some(stage), err)
            }
            Err(err) => (None, Some(err)),
        }
    };

    shutdown_and_finalize(
        &ctx,
        spawned.discovery,
        spawned.prefetch,
        &ready_pool,
        upload_stage.as_ref(),
        &post_batch,
        &ordered_albums,
        commit_err,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recency_cmp_ties_signed_zero_by_config_order() {
        // -0.0 == +0.0 numerically, so config order (idx) decides in both directions.
        assert_eq!(recency_cmp((0, -0.0), (1, 0.0)), Ordering::Less);
        assert_eq!(recency_cmp((1, 0.0), (0, -0.0)), Ordering::Greater);
        // Newest first still applies for distinct timestamps.
        assert_eq!(recency_cmp((0, 2.0), (1, 1.0)), Ordering::Less);
        assert_eq!(recency_cmp((1, 1.0), (0, 2.0)), Ordering::Greater);
    }
}
