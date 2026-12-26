//! Top-level sync orchestration, startup metadata repair, and filter assembly.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::Write;
use std::sync::{Arc, Mutex};

use w2g_core::config::Settings;
use w2g_core::constants::ALBUM_SPLIT_THRESHOLD;
use w2g_core::credentials::{CredentialStore, default_credential_store};
use w2g_core::logging::{
    LogFieldValue, LogLevel, log_debug, log_error, log_info, log_record, log_warn, set_log_run_id,
};
use w2g_core::models::RunStatus;
use w2g_core::shutdown::{GracefulShutdown, StopEvent};
use w2g_db::{PendingAttemptsByUid, SyncDatabase};
use w2g_gphotos::metadata::MetadataStore as GpMetadataStore;
use w2g_gphotos::metadata::captions::{CAPTION_WORKERS, backfill_selected_dedup_keys};
use w2g_gphotos::metadata::favorites::apply_favorite_rows;
use w2g_gphotos::rpc::client::GPhotosClient;
use w2g_media::face_filter::ClearFaceFilter;
pub use w2g_media::face_filter::FaceFilterError;
use w2g_media::phash_index::AlbumHashIndex;
use w2g_weibo::cdn::ReqwestTransport;
use w2g_weibo::client::WeiboClient;

use crate::album_bindings;
use crate::commit::caption_format::{apply_captions_for_photos, caption_entries_from_rows};
use crate::commit::metadata::DbMetadataStore;
use crate::dedup::retire::{TrashTarget, trash_displaced_targets};
use crate::discovery::feed::FeedDiscoveryConfig;
use crate::error::SyncError;
use crate::execution_scope::ExecutionScope;
use crate::maint::album_split::enqueue_selected_album_repairs;
use crate::models::{AlbumFilters, AlbumProfileFilters, SyncStats};
use crate::ports::{FaceAnalyzer, MediaDownloader, WeiboClientOps};
use crate::post_batch::StartupMetadataBacklog;
use crate::progress::counters::{BatchProgress, RunActivity};
use crate::progress::report::{ProgressReporter, REPORT_INTERVAL_SECONDS};
use crate::run_plan::{PlanOperation, SyncRunPlan};
use crate::scheduler::run::{SchedulerConfig, sync_all_albums_discovery_first};
pub use crate::scheduler::state::ActiveSyncBridge;

/// Default page limit when backfilling missing `dedup_key`s from Google Photos library state.
pub const DEFAULT_BACKFILL_MAX_PAGES: usize = 100;

/// Callback invoked by [`build_face_filter`] when the `YuNet` ONNX model must be fetched from disk-missing URL.
pub type ModelDownloader = fn(&str, &mut dyn Write) -> Result<(), FaceFilterError>;

/// Build the default and per-album filters together so they share one pHash config.
#[must_use]
pub fn build_run_filters(settings: &Settings) -> (AlbumFilters, AlbumProfileFilters) {
    let default = AlbumFilters::from_settings(settings);
    let mut out = AlbumProfileFilters::default();
    for (album_name, _) in &settings.albums {
        out.album_filters.insert(
            album_name.clone(),
            AlbumFilters::for_album(settings, album_name, Arc::clone(&default.phash)),
        );
    }
    (default, out)
}

/// Load the in-memory `AlbumHashIndex` for `album_name` from `state.sqlite3`.
///
/// A DB failure or an invalid pHash threshold is returned so the caller can abort the run
/// instead of silently dropping visual deduplication.
pub fn load_album_index(
    db: &SyncDatabase,
    album_name: &str,
    filters: &AlbumFilters,
) -> Result<Option<AlbumHashIndex>, SyncError> {
    let rows = db.albums.get_album_phashes(album_name)?;
    let initial: Vec<(u64, &str, Option<&str>)> = rows
        .iter()
        .map(|(h, pid, uid)| (*h, pid.as_str(), uid.as_deref()))
        .collect();
    AlbumHashIndex::new(album_name, Arc::clone(&filters.phash), true, Some(&initial))
        .map(Some)
        .map_err(|err| {
            SyncError::Validation(format!(
                "Invalid pHash configuration for album '{album_name}': {err}"
            ))
        })
}

/// Construct the `YuNet` clear-face filter from `settings` using an injected model downloader.
pub fn build_face_filter(
    settings: &Settings,
    download_model: ModelDownloader,
) -> Result<Arc<dyn FaceAnalyzer>, SyncError> {
    let filter = ClearFaceFilter::with_model_path_and_downloader(
        &settings.yunet_model_path,
        settings.screening.face_confidence_threshold as f32,
        settings.screening.min_face_ratio,
        settings.screening.solo_only,
        settings.screening.multi_face_confidence_threshold as f32,
        download_model,
    )?;
    Ok(Arc::new(filter))
}

fn resolve_face_filter(
    settings: &Settings,
    cached: Option<Arc<dyn FaceAnalyzer>>,
    download_model: ModelDownloader,
) -> Result<Option<Arc<dyn FaceAnalyzer>>, SyncError> {
    if !settings.screening.uses_face_screening() {
        return Ok(None);
    }
    match cached {
        Some(cached) => Ok(Some(cached)),
        None => build_face_filter(settings, download_model).map(Some),
    }
}

/// Apply or defer pending captions, favorites, and displaced Trash retries.
/// Full sync also backfills missing `dedup_key`s from the Google Photos library.
///
/// When `defer_backlog` is `true`, caption and favorite candidates are snapshotted once
/// before discovery begins and returned as `Some(StartupMetadataBacklog)` for
/// background draining inside [`crate::post_batch::PostBatchWorker`].
pub fn sync_missing_metadata(
    settings: &Settings,
    db: &SyncDatabase,
    gp_client: &GPhotosClient,
    stop_event: Option<&StopEvent>,
    max_pages: usize,
    defer_backlog: bool,
) -> Result<Option<StartupMetadataBacklog>, SyncError> {
    if settings.dry_run || settings.albums.iter().all(|(_, uids)| uids.is_empty()) {
        return Ok(None);
    }
    let meta_store = DbMetadataStore(db);
    let recovered = if settings.scoped {
        0
    } else {
        let selected: HashSet<_> = settings.albums.iter().flat_map(|(_, uids)| uids).collect();
        let mut rows = db.metadata.get_photos_missing_dedup_key(0)?;
        rows.retain(|row| selected.contains(&row.uid));
        backfill_selected_dedup_keys(gp_client, &meta_store, rows, max_pages)?
    };
    let displaced_trash = if settings.safety.trash_displaced_duplicates {
        db.photos
            .pending_displaced_trash_targets()?
            .into_iter()
            .map(|(uid, pid, dedup_key)| TrashTarget {
                uid,
                pid,
                dedup_key,
            })
            .collect()
    } else {
        Vec::new()
    };

    let mut album_min_scores: HashMap<String, f64> = HashMap::new();
    for (album_name, _) in &settings.albums {
        let favorites = AlbumFilters::favorites_for_album(settings, album_name);
        if favorites.best_photos {
            album_min_scores.insert(album_name.clone(), favorites.min_score);
        }
    }

    let captions = if settings.metadata_mode.curates() {
        let rows = meta_store
            .get_photos_needing_caption(0)
            .map_err(SyncError::from_gphotos)?;
        caption_entries_from_rows(&rows)
    } else {
        Vec::new()
    };
    let favorites = if !settings.metadata_mode.curates() || album_min_scores.is_empty() {
        Vec::new()
    } else {
        db.metadata.get_favorite_candidates(
            settings.favorites.min_score,
            None,
            Some(&album_min_scores),
        )?
    };
    let mut backlog = StartupMetadataBacklog {
        displaced_trash,
        captions,
        favorites,
    };
    restrict_startup_backlog(db, settings, &mut backlog)?;
    if !defer_backlog {
        retry_displaced_trash(gp_client, db, &backlog.displaced_trash, stop_event)?;
        apply_captions_for_photos(
            gp_client,
            &meta_store,
            &backlog.captions,
            stop_event,
            CAPTION_WORKERS,
        )?;
        apply_favorite_rows(gp_client, &meta_store, &backlog.favorites, stop_event)?;
        return Ok(None);
    }
    let backlog = (!backlog.is_empty()).then_some(backlog);
    let trash_len = backlog.as_ref().map_or(0, |b| b.displaced_trash.len());
    let cap_len = backlog.as_ref().map_or(0, |b| b.captions.len());
    let fav_len = backlog.as_ref().map_or(0, |b| b.favorites.len());
    let level = if backlog.is_some() || recovered > 0 {
        LogLevel::Info
    } else {
        LogLevel::Debug
    };
    log_record(
        level,
        "sync_run",
        Some("startup_metadata"),
        &[
            ("displaced_trash", LogFieldValue::Int(trash_len as i64)),
            ("captions", LogFieldValue::Int(cap_len as i64)),
            ("favorites", LogFieldValue::Int(fav_len as i64)),
            ("dedup_recovered", LogFieldValue::Int(recovered as i64)),
        ],
        &format!(
            "Startup Google Photos metadata check: {cap_len} caption(s) queued for background repair, {fav_len} favorite candidate(s), {trash_len} displaced trash retry(s), {recovered} dedup key(s) recovered."
        ),
        true,
    );
    Ok(backlog)
}

fn restrict_startup_backlog(
    db: &SyncDatabase,
    settings: &Settings,
    backlog: &mut StartupMetadataBacklog,
) -> Result<(), SyncError> {
    let selected_albums_by_uid: HashMap<&str, &str> = settings
        .albums
        .iter()
        .flat_map(|(album, uids)| uids.iter().map(|uid| (uid.as_str(), album.as_str())))
        .collect();
    backlog
        .displaced_trash
        .retain(|row| selected_albums_by_uid.contains_key(row.uid.as_str()));
    backlog
        .captions
        .retain(|row| selected_albums_by_uid.contains_key(row.uid.as_str()));
    backlog
        .favorites
        .retain(|row| selected_albums_by_uid.contains_key(row.uid.as_str()));
    let keys: HashSet<&str> = backlog
        .displaced_trash
        .iter()
        .map(|target| target.dedup_key.as_str())
        .chain(
            backlog
                .captions
                .iter()
                .map(|target| target.dedup_key.as_str()),
        )
        .chain(
            backlog
                .favorites
                .iter()
                .map(|target| target.dedup_key.as_str()),
        )
        .collect();
    let owned = db
        .photos
        .dedup_keys_owned_by_scope(&keys, &selected_albums_by_uid)?;
    backlog
        .displaced_trash
        .retain(|row| owned.contains(&row.dedup_key));
    backlog
        .captions
        .retain(|row| owned.contains(&row.dedup_key));
    backlog
        .favorites
        .retain(|row| owned.contains(&row.dedup_key));
    Ok(())
}

fn retry_displaced_trash(
    gp_client: &GPhotosClient,
    db: &SyncDatabase,
    targets: &[TrashTarget],
    stop_event: Option<&StopEvent>,
) -> Result<(), SyncError> {
    trash_displaced_targets(
        gp_client,
        db,
        targets,
        "startup displaced retry",
        "Displaced photo retry",
        stop_event,
    )?;
    Ok(())
}

fn log_screening_summary(stats: &SyncStats) {
    let rejected = stats.rejected();
    let fields = [
        ("posts", LogFieldValue::Int(stats.posts_checked as i64)),
        ("candidates", LogFieldValue::Int(stats.candidates as i64)),
        ("matched", LogFieldValue::Int(stats.matched as i64)),
        ("uploaded", LogFieldValue::Int(stats.uploaded as i64)),
        ("rejected", LogFieldValue::Int(rejected as i64)),
        ("no_face", LogFieldValue::Int(stats.no_face as i64)),
        ("multi_face", LogFieldValue::Int(stats.multi_face as i64)),
        ("duplicates", LogFieldValue::Int(stats.duplicates as i64)),
        (
            "invalid_ratio",
            LogFieldValue::Int(stats.invalid_ratio as i64),
        ),
        ("gif", LogFieldValue::Int(stats.gif as i64)),
        ("failed", LogFieldValue::Int(stats.failed as i64)),
        ("wall_pages", LogFieldValue::Int(stats.wall_pages as i64)),
    ];
    log_record(
        LogLevel::Info,
        "sync_run",
        Some("run_summary"),
        &fields,
        &format!(
            "Run summary: {} uploaded, {} matched, {} rejected, {} failed",
            stats.uploaded, stats.matched, rejected, stats.failed
        ),
        false,
    );
}

fn report_pending_metadata(db: &SyncDatabase) {
    if let Ok(pending_captions) = db.metadata.count_photos_needing_caption()
        && pending_captions > 0
    {
        log_warn(
            "sync_run",
            Some("missing_captions"),
            &[("missing", LogFieldValue::Int(pending_captions))],
            &format!(
                "{pending_captions} uploaded photo(s) still miss their Google Photos caption; an eligible sync will retry them."
            ),
        );
    }
}

/// Dependencies bundle allowing [`run_sync_with_deps`] to execute cleanly under mocks in tests.
pub struct SyncDeps {
    pub db: Arc<SyncDatabase>,
    pub weibo: Arc<dyn WeiboClientOps>,
    pub gp_client: Arc<GPhotosClient>,
    pub media: Arc<dyn MediaDownloader>,
    pub face_filter: Option<Arc<dyn FaceAnalyzer>>,
    pub shutdown: Arc<GracefulShutdown>,
    pub report_interval_secs: Option<f64>,
    pub batch_progress: Option<BatchProgress>,
    pub activity: Option<RunActivity>,
}

impl SyncDeps {
    fn start_progress_reporter(
        &self,
        batch: &BatchProgress,
        activity: &RunActivity,
    ) -> Option<ProgressReporter> {
        self.report_interval_secs.map(|interval| {
            let reporter = ProgressReporter::new(
                &self.db.db_path,
                Some(batch.clone()),
                Some(activity.clone()),
                interval,
            );
            reporter.start();
            reporter
        })
    }
}

impl fmt::Debug for SyncDeps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyncDeps")
            .field("db_path", &self.db.db_path)
            .field("report_interval_secs", &self.report_interval_secs)
            .finish_non_exhaustive()
    }
}

struct LogRunIdGuard;

impl Drop for LogRunIdGuard {
    fn drop(&mut self) {
        set_log_run_id(None);
    }
}

fn finish_recorded_run(
    db: &SyncDatabase,
    run_id: Option<i64>,
    started_at: std::time::Instant,
    run_status: RunStatus,
    stats: &SyncStats,
    error_message: Option<String>,
) -> Result<(), SyncError> {
    let Some(id) = run_id else {
        return Ok(());
    };
    let params = stats.to_finish_params(
        id,
        run_status,
        Some(started_at.elapsed().as_secs_f64()),
        error_message,
    );
    db.runs
        .finish_sync_run(&params)
        .inspect_err(|err| {
            log_warn(
                "sync",
                Some("finish_sync_run_failed"),
                &[
                    ("run_id", LogFieldValue::Int(id)),
                    ("error", LogFieldValue::Str(err.to_string())),
                ],
                &format!("Failed to record sync run {id} completion: {err}"),
            );
        })
        .map_err(Into::into)
}

fn prepare_startup_metadata(
    settings: &Settings,
    deps: &SyncDeps,
    options: &SyncRunOptions,
    plan: &SyncRunPlan,
) -> Result<Option<StartupMetadataBacklog>, SyncError> {
    if settings.dry_run
        || options.skip_startup_metadata
        || ![
            PlanOperation::RecoverDedupKeys,
            PlanOperation::RepairMetadata,
            PlanOperation::TrashDisplaced,
        ]
        .into_iter()
        .any(|op| plan.permits(op))
    {
        return Ok(None);
    }
    match sync_missing_metadata(
        settings,
        &deps.db,
        &deps.gp_client,
        Some(&deps.shutdown.stop_event),
        DEFAULT_BACKFILL_MAX_PAGES,
        true,
    ) {
        Ok(backlog) => Ok(backlog),
        Err(err) if err.is_google_auth_expired() => Err(err),
        Err(err) => {
            log_warn(
                "sync_run",
                None,
                &[],
                &format!("Could not synchronize the missing Google Photos metadata: {err}"),
            );
            Ok(None)
        }
    }
}

/// Optional overrides for watch-triggered drains and active-sync injection.
#[derive(Default)]
pub struct SyncRunOptions {
    pub origin: crate::run_plan::PlanOrigin,
    pub trigger_name: Option<&'static str>,
    pub skip_discovery: bool,
    pub skip_startup_metadata: bool,
    pub pending_attempts_by_uid: Option<PendingAttemptsByUid>,
    pub on_bridge_ready: Option<Arc<dyn Fn(ActiveSyncBridge) + Send + Sync>>,
    pub face_filter_override: Option<Arc<dyn FaceAnalyzer>>,
}

impl fmt::Debug for SyncRunOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyncRunOptions")
            .field("origin", &self.origin)
            .field("trigger_name", &self.trigger_name)
            .field("skip_discovery", &self.skip_discovery)
            .field("skip_startup_metadata", &self.skip_startup_metadata)
            .field(
                "filtered_uids",
                &self.pending_attempts_by_uid.as_ref().map(HashMap::len),
            )
            .field("has_on_bridge_ready", &self.on_bridge_ready.is_some())
            .field(
                "has_face_filter_override",
                &self.face_filter_override.is_some(),
            )
            .finish()
    }
}

/// Execute a complete sync run with injected clients (used both by CLI/Desktop and offline tests).
pub fn run_sync_with_deps(
    settings: &Settings,
    deps: SyncDeps,
    max_wall_pages: Option<u64>,
    force_upload: bool,
) -> Result<SyncStats, SyncError> {
    run_sync_with_deps_options(
        settings,
        deps,
        max_wall_pages,
        force_upload,
        SyncRunOptions::default(),
    )
}

/// Execute a sync run with injected clients and optional discovery/metadata/bridge overrides.
pub fn run_sync_with_deps_options(
    settings: &Settings,
    deps: SyncDeps,
    max_wall_pages: Option<u64>,
    force_upload: bool,
    options: SyncRunOptions,
) -> Result<SyncStats, SyncError> {
    run_sync_with_deps_outcome(settings, deps, max_wall_pages, force_upload, options)
        .map(|outcome| outcome.stats)
}

/// A successful pipeline can have stopped early; the state here is the one recorded in run history.
#[derive(Debug)]
pub struct SyncRunOutcome {
    pub stats: SyncStats,
    pub status: RunStatus,
}

/// Execute with injected clients and return the exact status accompanying the counts.
pub fn run_sync_with_deps_outcome(
    settings: &Settings,
    deps: SyncDeps,
    max_wall_pages: Option<u64>,
    force_upload: bool,
    options: SyncRunOptions,
) -> Result<SyncRunOutcome, SyncError> {
    let started_at = std::time::Instant::now();
    let inventory = deps.db.read_view().sync_plan_inventory(false, None)?;
    let plan = SyncRunPlan::resolve(settings, &inventory, &options, false, max_wall_pages)?;
    if plan.albums.is_empty() {
        return Err(SyncError::InvalidInput(
            "The sync plan selects no source accounts.".into(),
        ));
    }
    let trigger = options.trigger_name.unwrap_or("sync");
    let run_id = if settings.dry_run {
        None
    } else {
        Some(deps.db.runs.start_sync_run(Some(trigger))?)
    };
    if let Some(activity) = &deps.activity {
        activity.set_run_id(run_id);
    }
    set_log_run_id(run_id);
    let _log_run_guard = LogRunIdGuard;
    let ExecutionScope {
        settings: effective,
        binding_guard: _binding_guard,
        mut blocked,
    } = ExecutionScope::admit(settings, &plan, &deps.gp_client, &deps.shutdown.stop_event)
        .inspect_err(|err| {
            // Preserve the original error; a simultaneous receipt failure is logged.
            let _ = finish_recorded_run(
                &deps.db,
                run_id,
                started_at,
                if deps.shutdown.is_stopping() {
                    RunStatus::Interrupted
                } else {
                    RunStatus::Failed
                },
                &SyncStats::default(),
                Some(err.to_string()),
            );
        })?;
    let settings = &effective;
    let blocked_destinations = Arc::new(Mutex::new(Vec::new()));
    let batch_progress = deps.batch_progress.clone().unwrap_or_default();
    let activity = deps.activity.clone().unwrap_or_default();
    let reporter = deps.start_progress_reporter(&batch_progress, &activity);
    let startup_metadata =
        prepare_startup_metadata(settings, &deps, &options, &plan).inspect_err(|err| {
            if let Some(ref rep) = reporter {
                rep.stop();
            }
            let _ = finish_recorded_run(
                &deps.db,
                run_id,
                started_at,
                RunStatus::Failed,
                &SyncStats::default(),
                Some(err.to_string()),
            );
        })?;

    let (default_filters, profile_filters) = build_run_filters(settings);

    // A local binding failure leaves the group roster incomplete. Advancing its
    // global watermark would discard feed entries for the omitted accounts.
    let mut feed_discovery = FeedDiscoveryConfig::from_discovery_config(&settings.discovery);
    feed_discovery.enabled &= blocked.is_empty();
    let (stats, sched_res) = sync_all_albums_discovery_first(SchedulerConfig {
        albums: settings.albums.clone(),
        db: Arc::clone(&deps.db),
        weibo: deps.weibo,
        gp_client: Arc::clone(&deps.gp_client),
        media: deps.media,
        face_filter: deps
            .face_filter
            .filter(|_| settings.screening.uses_face_screening()),
        default_filters,
        profile_filters,
        shutdown: Arc::clone(&deps.shutdown),
        batch_progress,
        activity,
        max_wall_pages: plan.max_wall_pages_per_uid,
        scoped_run: settings.scoped,
        feed_discovery,
        force_upload,
        trash_displaced_duplicates: settings.safety.trash_displaced_duplicates,
        dry_run: settings.dry_run,
        startup_metadata,
        run_id,
        started_at,
        skip_discovery: !plan.permits(PlanOperation::Discover),
        pending_attempts_by_uid: options.pending_attempts_by_uid,
        on_bridge_ready: options.on_bridge_ready,
        blocked_destinations: Arc::clone(&blocked_destinations),
    });

    if let Some(ref rep) = reporter {
        rep.stop();
    }

    blocked.extend(std::mem::take(&mut *w2g_core::lock_mutex(
        &blocked_destinations,
    )));
    blocked.sort();
    blocked.dedup();

    if sched_res.is_ok()
        && plan.permits(PlanOperation::ScanShardDrift)
        && blocked.is_empty()
        && !deps.shutdown.stop_event.is_set()
    {
        rebalance_shards_best_effort(&deps.db, settings, &deps.shutdown.stop_event);
    }

    let sched_res = sched_res.and_then(|()| album_bindings::blocked_destination_result(&blocked));
    let (run_status, err_text) = finalize_run_status(
        &deps.db,
        deps.shutdown.is_stopping(),
        !settings.dry_run && settings.metadata_mode.curates(),
        &stats,
        &sched_res,
    );
    let receipt = finish_recorded_run(&deps.db, run_id, started_at, run_status, &stats, err_text);
    sched_res?; // Preserve the lifecycle failure if both operations failed.
    receipt?;
    Ok(SyncRunOutcome {
        stats,
        status: run_status,
    })
}

fn rebalance_shards_best_effort(db: &SyncDatabase, settings: &Settings, stop_event: &StopEvent) {
    match enqueue_selected_album_repairs(
        db,
        settings.albums.iter().map(|(name, _)| name.as_str()),
        ALBUM_SPLIT_THRESHOLD,
        Some(stop_event),
    ) {
        Ok(enqueued) if !enqueued.is_empty() => log_info(
            "sync_run",
            Some("album_repairs_enqueued"),
            &[(
                "albums",
                LogFieldValue::Int(i64::try_from(enqueued.len()).unwrap_or(0)),
            )],
            &format!(
                "Enqueued shard repairs for {} album(s) after late discoveries.",
                enqueued.len()
            ),
        ),
        Ok(_) => {}
        Err(err) => log_warn(
            "sync_run",
            Some("album_repairs_enqueue_failed"),
            &[("error", LogFieldValue::Str(err.to_string()))],
            &format!("Automatic shard repair enqueue skipped: {err}."),
        ),
    }
}

fn finalize_run_status(
    db: &SyncDatabase,
    is_stopping: bool,
    report_captions: bool,
    stats: &SyncStats,
    sched_res: &Result<(), SyncError>,
) -> (RunStatus, Option<String>) {
    match sched_res {
        Ok(()) => {
            log_screening_summary(stats);
            if report_captions {
                report_pending_metadata(db);
            }
            let terminal = if is_stopping {
                RunStatus::Interrupted
            } else {
                RunStatus::Completed
            };
            (terminal, None)
        }
        Err(err) => {
            log_error(
                "sync_run",
                Some("run_failed"),
                &[],
                &format!("Sync run aborted: {err}"),
            );
            (RunStatus::Failed, Some(err.to_string()))
        }
    }
}

/// Return `true` when uploads should skip remote hash lookups before transferring bytes.
#[must_use]
pub const fn should_force_upload(settings: &Settings) -> bool {
    !settings.safety.check_remote_duplicates
}

/// Construct production dependencies from `settings` and execute [`run_sync_with_deps`].
pub fn run_sync(
    settings: &Settings,
    db: Arc<SyncDatabase>,
    shutdown: Arc<GracefulShutdown>,
    max_wall_pages: Option<u64>,
    download_model: ModelDownloader,
) -> Result<SyncStats, SyncError> {
    run_sync_with_options(
        settings,
        default_credential_store(),
        db,
        shutdown,
        max_wall_pages,
        None,
        None,
        download_model,
        SyncRunOptions::default(),
    )
}

/// Construct production dependencies from `settings` with progress trackers and [`SyncRunOptions`].
pub fn run_sync_with_options(
    settings: &Settings,
    credentials: Arc<dyn CredentialStore>,
    db: Arc<SyncDatabase>,
    shutdown: Arc<GracefulShutdown>,
    max_wall_pages: Option<u64>,
    batch_progress: Option<BatchProgress>,
    activity: Option<RunActivity>,
    download_model: ModelDownloader,
    options: SyncRunOptions,
) -> Result<SyncStats, SyncError> {
    run_sync_with_outcome(
        settings,
        credentials,
        db,
        shutdown,
        max_wall_pages,
        batch_progress,
        activity,
        download_model,
        options,
    )
    .map(|outcome| outcome.stats)
}

/// Run production Sync with progress trackers and return the same final status as run history.
pub fn run_sync_with_outcome(
    settings: &Settings,
    credentials: Arc<dyn CredentialStore>,
    db: Arc<SyncDatabase>,
    shutdown: Arc<GracefulShutdown>,
    max_wall_pages: Option<u64>,
    batch_progress: Option<BatchProgress>,
    activity: Option<RunActivity>,
    download_model: ModelDownloader,
    mut options: SyncRunOptions,
) -> Result<SyncRunOutcome, SyncError> {
    let weibo = Arc::new(
        WeiboClient::builder()
            .app_home(&settings.app_home)
            .credential_store(credentials)
            .resolved_weibo_cookie(settings.weibo_cookie.clone())
            .stop_event(shutdown.stop_event.clone())
            .build()
            .map_err(SyncError::from_weibo)?,
    );
    let gp_auth_data = if settings.dry_run && settings.gp_auth_data.trim().is_empty() {
        "androidId=0&Email=dryrun&Token=dryrun"
    } else {
        settings.gp_auth_data.as_str()
    };
    let gp_client = Arc::new(GPhotosClient::new(gp_auth_data, "", "", None)?);
    let media = Arc::new(ReqwestTransport::new()?);
    let face_filter = resolve_face_filter(
        settings,
        options.face_filter_override.take(),
        download_model,
    )?;

    log_debug(
        "sync_run",
        None,
        &[("albums", LogFieldValue::Int(settings.albums.len() as i64))],
        "Starting discovery-first sync run.",
    );

    run_sync_with_deps_outcome(
        settings,
        SyncDeps {
            db,
            weibo,
            gp_client,
            media,
            face_filter,
            shutdown,
            report_interval_secs: Some(REPORT_INTERVAL_SECONDS),
            batch_progress,
            activity,
        },
        max_wall_pages,
        should_force_upload(settings),
        options,
    )
}

#[cfg(test)]
mod screening_mode_tests {
    use super::*;
    use w2g_core::config_profiles::ScreeningMode;

    #[test]
    fn all_photos_does_not_load_or_download_yunet() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings {
            yunet_model_path: dir.path().join("absent.onnx"),
            ..Settings::default()
        };
        settings.screening.mode = ScreeningMode::AllPhotos;
        let fail_if_called: ModelDownloader = |_, _| {
            Err(FaceFilterError::DownloadFailed(
                "unexpected model download in all-photos mode".to_owned(),
            ))
        };
        assert!(
            resolve_face_filter(&settings, None, fail_if_called)
                .unwrap()
                .is_none()
        );
        assert!(!settings.yunet_model_path.exists());
        settings.screening.mode = ScreeningMode::Portrait;
        assert!(matches!(
            resolve_face_filter(&settings, None, fail_if_called),
            Err(SyncError::FaceFilter(FaceFilterError::DownloadFailed(_)))
        ));
    }
}
