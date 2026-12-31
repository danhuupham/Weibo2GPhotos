//! Sync and live-watch job execution for `JobRunner`.

use std::sync::Arc;

use w2g_core::config::Settings;
use w2g_core::config_profiles::InferenceDevice;
use w2g_core::logging::set_log_job;
use w2g_core::models::RunStatus;
use w2g_db::watch_rechecks::WatchRecheck;
use w2g_db::{DbError, PendingAttempts, PendingAttemptsByUid, ReadOnlyDb, SyncDatabase};
use w2g_sync::SyncError;
use w2g_sync::discovery::watch::{
    WatchBatch, WatchCommitOutcome, build_uid_to_album_map, commit_watch_batch,
};
use w2g_sync::models::SyncStats;
use w2g_sync::ports::FaceAnalyzer;
use w2g_sync::progress::counters::{BatchProgress, RunActivity};
use w2g_sync::run_plan::PlanOrigin;
use w2g_sync::sync_run::{
    ActiveSyncBridge, ModelDownloader, SyncRunOptions, SyncRunOutcome, build_face_filter,
    run_sync_with_outcome,
};

use crate::app_ops::download_yunet_model;
use crate::jobs::{
    CachedFaceFilter, DesktopJobError, JobCompletion, JobRunner, JobSlotTarget, ReservedJobSlot,
    SpawnJobMeta, WATCH_MAX_PENDING_ATTEMPTS, WatchSyncStart,
};
use crate::types::{
    ActionRespDto, BackendError, BackendErrorKind, JobKind, JobOutcomeCounts, JobOutcomeKind,
    JobPhase, JobProgressDto, JobText, SyncStartReq, SyncStopReq,
};
use w2g_platform::lock::ProcessLock;

/// The test journey replaces only the provider ports, not the job lifecycle.
#[cfg(all(feature = "test-support", debug_assertions))]
#[derive(Clone)]
pub struct FixtureSyncPorts {
    pub weibo: Arc<dyn w2g_sync::ports::WeiboClientOps>,
    pub media: Arc<dyn w2g_sync::ports::MediaDownloader>,
    pub gphotos: Arc<dyn w2g_gphotos::rpc::client::RpcBackend>,
}

#[cfg(all(feature = "test-support", debug_assertions))]
impl std::fmt::Debug for FixtureSyncPorts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FixtureSyncPorts").finish_non_exhaustive()
    }
}

#[cfg(all(feature = "test-support", debug_assertions))]
impl FixtureSyncPorts {
    fn run(
        self,
        settings: &Settings,
        db: Arc<SyncDatabase>,
        shutdown: Arc<w2g_core::shutdown::GracefulShutdown>,
        wall_pages: Option<u64>,
        batch_progress: BatchProgress,
        activity: RunActivity,
        options: SyncRunOptions,
    ) -> Result<SyncRunOutcome, SyncError> {
        use w2g_gphotos::rpc::client::GPhotosClient;
        use w2g_sync::progress::report::REPORT_INTERVAL_SECONDS;
        use w2g_sync::sync_run::{SyncDeps, run_sync_with_deps_outcome};

        let gp_client = Arc::new(
            GPhotosClient::with_backend(&settings.gp_auth_data, self.gphotos)
                .with_retry_sleeps(false),
        );
        run_sync_with_deps_outcome(
            settings,
            SyncDeps {
                db,
                weibo: self.weibo,
                gp_client,
                media: self.media,
                face_filter: None,
                shutdown,
                report_interval_secs: Some(REPORT_INTERVAL_SECONDS),
                batch_progress: Some(batch_progress),
                activity: Some(activity),
            },
            wall_pages,
            options,
        )
    }
}

#[derive(Clone, Copy)]
enum SyncMode {
    Live,
    Preview,
    Watch,
}

fn desktop_sync_options(
    settings: &Settings,
    origin: PlanOrigin,
    bridge_runner: &Arc<JobRunner>,
    face_filter_override: Option<Arc<dyn FaceAnalyzer>>,
) -> SyncRunOptions {
    let on_bridge_ready = (!settings.scoped && !settings.dry_run).then(|| {
        let br = Arc::clone(bridge_runner);
        let cb: Arc<dyn Fn(ActiveSyncBridge) + Send + Sync> =
            Arc::new(move |bridge: ActiveSyncBridge| {
                *w2g_core::lock_mutex(&br.active_sync_bridge) = Some(bridge);
            });
        cb
    });
    SyncRunOptions {
        origin,
        trigger_name: None,
        skip_discovery: false,
        skip_startup_metadata: false,
        pending_attempts_by_uid: None,
        on_bridge_ready,
        face_filter_override,
    }
}

fn sync_summary(stats: &SyncStats, mode: SyncMode) -> JobText {
    let key = match mode {
        SyncMode::Preview => "Preview: {} would upload, {} matched, {} failed. No photos uploaded.",
        SyncMode::Watch => "Watch synced: {} uploaded, {} matched, {} failed",
        SyncMode::Live => "Synced: {} uploaded, {} matched, {} failed",
    };
    JobText::new(
        key,
        [
            stats.uploaded.to_string(),
            stats.matched.to_string(),
            stats.failed.to_string(),
        ],
    )
}

fn sync_completion(
    outcome: &SyncRunOutcome,
    mode: SyncMode,
) -> Result<JobCompletion, DesktopJobError> {
    let dry_run = matches!(mode, SyncMode::Preview);
    let stats = &outcome.stats;
    let counts = JobOutcomeCounts {
        processed: (!dry_run).then_some(stats.uploaded),
        skipped: Some(stats.rejected()),
        failed: Some(stats.failed),
        matched: Some(stats.matched),
        remaining: None,
    };
    if outcome.status == RunStatus::Interrupted {
        let text = if dry_run {
            JobText::from("Sync preview interrupted.")
        } else {
            JobText::new(
                "Sync interrupted: {} uploads confirmed, {} matched, {} failed. Earlier changes may have applied.",
                [
                    stats.uploaded.to_string(),
                    stats.matched.to_string(),
                    stats.failed.to_string(),
                ],
            )
        };
        return Err(DesktopJobError::outcome(
            text,
            JobOutcomeKind::Interrupted,
            counts,
        ));
    }
    let kind = if stats.failed > 0 {
        JobOutcomeKind::CompletedWithPhotoFailures
    } else {
        JobOutcomeKind::Completed
    };
    Ok(JobCompletion::with_text(
        sync_summary(stats, mode),
        kind,
        counts,
    ))
}

struct SyncLogJobGuard;

impl SyncLogJobGuard {
    fn enter() -> Self {
        set_log_job(Some("sync"));
        Self
    }
}

impl Drop for SyncLogJobGuard {
    fn drop(&mut self) {
        set_log_job(Some("desktop"));
    }
}

struct BridgeSlotGuard<'a>(&'a JobRunner);

impl Drop for BridgeSlotGuard<'_> {
    fn drop(&mut self) {
        let bridge = w2g_core::lock_mutex(&self.0.active_sync_bridge).take();
        if let Some(bridge) = bridge {
            bridge.close();
        }
    }
}

impl JobRunner {
    pub(crate) fn cached_inference_device(&self) -> Option<String> {
        // Do not transfer detector ownership onto the UI thread: a concurrent
        // cache invalidation could otherwise make this read drop the last ORT session.
        self.cached_face_filter
            .try_lock()
            .ok()?
            .as_ref()?
            .filter
            .session_device()
    }

    pub(crate) fn get_or_build_face_filter(
        &self,
        settings: &Settings,
        download: ModelDownloader,
    ) -> Result<Option<Arc<dyn FaceAnalyzer>>, SyncError> {
        self.face_filter_with_builder(settings, || build_face_filter(settings, download))
    }

    pub(super) fn face_filter_with_builder(
        &self,
        settings: &Settings,
        build: impl FnOnce() -> Result<Arc<dyn FaceAnalyzer>, SyncError>,
    ) -> Result<Option<Arc<dyn FaceAnalyzer>>, SyncError> {
        if !settings.screening.uses_face_screening() {
            return Ok(None);
        }
        // A cold sync and the Photos worker can request the same GPU session together.
        let mut guard = w2g_core::lock_mutex(&self.cached_face_filter);
        if let Some(ref cached) = *guard
            && cached.matches(settings)
        {
            return Ok(Some(Arc::clone(&cached.filter)));
        }
        let built = build()?;
        *guard = Some(CachedFaceFilter {
            model_path: settings.yunet_model_path.clone(),
            device: settings.runtime.inference_device.clone(),
            filter: Arc::clone(&built),
        });
        Ok(Some(built))
    }

    pub(crate) fn discover_face_inference_adapters(
        &self,
        refresh_detector: bool,
        discover: impl FnOnce() -> Result<Vec<(String, String)>, String>,
    ) -> Result<Vec<(String, String)>, String> {
        let adapters = discover()?;
        if refresh_detector {
            // A successful explicit rescan may reveal a reconnected GPU or repaired
            // driver. A cached detector may have silently recovered to CPU since
            // creation. Keep existing jobs' Arcs alive; the next job can try the
            // requested Auto/GPU preference again. CPU-only never needs a GPU retry.
            let mut guard = w2g_core::lock_mutex(&self.cached_face_filter);
            if guard
                .as_ref()
                .is_some_and(|cached| cached.device != InferenceDevice::Cpu)
            {
                let retired = guard.take();
                drop(guard);
                drop(retired);
            }
        }
        Ok(adapters)
    }

    // Remember unattempted work even if the worker cannot start or the active sync stops.
    // Once a photo fails, its retry state lives in SQLite and survives a Studio restart.
    fn track_watch_commit(&self, commit: &WatchCommitOutcome) {
        w2g_core::lock_mutex(&self.watch_fresh_posts).extend(commit.fresh_posts.iter().cloned());
    }

    /// Include untouched photos from new Watch posts or durable late-photo markers.
    pub(crate) fn watch_pending_attempts(
        &self,
        db: &ReadOnlyDb,
        configured: impl Fn(&str) -> bool,
    ) -> Result<PendingAttemptsByUid, DbError> {
        let mut attempts: PendingAttemptsByUid = db
            .pending_watch_uids(WATCH_MAX_PENDING_ATTEMPTS)?
            .into_iter()
            .filter(|uid| configured(uid))
            .map(|uid| (uid, PendingAttempts::retries(WATCH_MAX_PENDING_ATTEMPTS)))
            .collect();

        let fresh = w2g_core::lock_mutex(&self.watch_fresh_posts).clone();
        for (uid, post_id) in fresh {
            if configured(&uid) && db.has_unattempted_post_photos(&uid, &post_id)? {
                attempts
                    .entry(uid)
                    .or_insert_with(|| PendingAttempts::retries(WATCH_MAX_PENDING_ATTEMPTS))
                    .fresh_posts
                    .insert(post_id);
            } else {
                w2g_core::lock_mutex(&self.watch_fresh_posts).remove(&(uid, post_id));
            }
        }
        Ok(attempts)
    }

    pub(crate) fn try_inject_watch_posts(
        &self,
        batch: WatchBatch<'_>,
    ) -> Result<Option<WatchCommitOutcome>, SyncError> {
        let Some(bridge) = w2g_core::lock_mutex(&self.active_sync_bridge).clone() else {
            return Ok(None);
        };
        let commit = bridge.try_inject(batch)?;
        if let Some(outcome) = &commit {
            self.track_watch_commit(outcome);
        }
        Ok(commit)
    }

    pub(super) fn prepare_watch_sync_commit(
        &self,
        settings: &mut Settings,
        batch: WatchBatch<'_>,
        watermark: Option<(i64, i64, i64)>,
    ) -> Result<(Arc<SyncDatabase>, WatchCommitOutcome, PendingAttemptsByUid), BackendError> {
        let db =
            Arc::new(SyncDatabase::open(&settings.db_path).map_err(|e| {
                BackendError::internal(format!("Failed to open state.sqlite3: {e}"))
            })?);
        let uid_to_album = build_uid_to_album_map(&settings.albums);
        let commit = commit_watch_batch(&db, batch, &uid_to_album, watermark)
            .map_err(|e| BackendError::internal(format!("Failed to commit watch posts: {e}")))?;
        self.track_watch_commit(&commit);
        // Recheck under the run lock. A regular sync or an album edit may have won the race.
        let attempts = self
            .watch_pending_attempts(&db.read_view(), |uid| uid_to_album.contains_key(uid))
            .map_err(|e| BackendError::internal(format!("Failed to read watch queue: {e}")))?;
        // A Watch drain owns only eligible accounts, not every sibling in their album.
        // Keep the per-post attempt filter too: most untouched history is not Watch work.
        settings.scoped = true;
        settings.albums.retain_mut(|(_, uids)| {
            uids.retain(|uid| attempts.contains_key(uid));
            !uids.is_empty()
        });
        Ok((db, commit, attempts))
    }

    fn spawn_watch_drain_job(
        self: &Arc<Self>,
        mut lock: ProcessLock,
        db: Arc<SyncDatabase>,
        scoped_settings: Settings,
        attempts: PendingAttemptsByUid,
    ) -> Result<(), BackendError> {
        let batch_progress = BatchProgress::with_notifier(Arc::clone(&self.notify_progress));
        let activity = RunActivity::with_notifier(Arc::clone(&self.notify_progress));
        let ReservedJobSlot {
            id: job_id,
            started_at,
            shutdown,
            spawn_guard,
            ..
        } = match self.reserve_slot(
            JobSlotTarget::Sync {
                batch_progress: batch_progress.clone(),
                activity: activity.clone(),
            },
            false,
        ) {
            Ok(slot) => slot,
            Err(err) => {
                drop(db);
                lock.release();
                return Err(err);
            }
        };

        self.spawn_job(
            SpawnJobMeta {
                thread_name: "w2g-desktop-sync",
                err_kind: "sync",
                job_id,
                job_kind: JobKind::Sync,
                started_at,
                spawn_guard,
            },
            Some(lock),
            move |runner| {
                let _job_log = SyncLogJobGuard::enter();
                let face_filter_override =
                    runner.get_or_build_face_filter(&scoped_settings, download_yunet_model)?;
                let outcome = run_sync_with_outcome(
                    &scoped_settings,
                    runner.auth.credential_store(),
                    db,
                    Arc::clone(&shutdown),
                    None,
                    Some(batch_progress),
                    Some(activity),
                    download_yunet_model,
                    SyncRunOptions {
                        origin: PlanOrigin::Watch,
                        trigger_name: Some("watch"),
                        skip_discovery: true,
                        skip_startup_metadata: true,
                        pending_attempts_by_uid: Some(attempts),
                        on_bridge_ready: None,
                        face_filter_override,
                    },
                )?;
                sync_completion(&outcome, SyncMode::Watch)
            },
        )
    }

    /// Reserve a single optional request while holding the normal run lock, but never retain
    /// that lock into the Weibo read or while waiting for the next regular Watch tick.
    pub(crate) fn claim_watch_recheck(
        &self,
        ticket: &WatchRecheck,
    ) -> Result<Option<WatchRecheck>, SyncError> {
        let _lock = match self.config.acquire_run_lock() {
            Ok(lock) => lock,
            Err(err) if err.kind == BackendErrorKind::Conflict => return Ok(None),
            Err(err) => return Err(SyncError::Other(err.message)),
        };
        let db = SyncDatabase::open(&self.db_path)?;
        Ok(db
            .discovery
            .claim_watch_recheck(ticket, jiff::Timestamp::now().as_second())?)
    }

    pub(crate) fn start_watch_sync(
        self: &Arc<Self>,
        batch: WatchBatch<'_>,
        watermark: Option<(i64, i64, i64)>,
    ) -> Result<WatchSyncStart, BackendError> {
        let lock = self.config.acquire_run_lock()?;
        let mut settings = self
            .config
            .load_runtime_settings(None, None, None, false, false)?;
        let (db, commit, attempts) =
            self.prepare_watch_sync_commit(&mut settings, batch, watermark)?;
        if attempts.is_empty() {
            return Ok(WatchSyncStart::NoNewPhotos(commit));
        }
        self.spawn_watch_drain_job(lock, db, settings, attempts)?;
        Ok(WatchSyncStart::Started(commit))
    }

    pub(crate) fn start_sync(
        self: &Arc<Self>,
        req: &SyncStartReq,
    ) -> Result<ActionRespDto, BackendError> {
        self.start_sync_checked(req, None)
    }

    pub(crate) fn start_sync_checked(
        self: &Arc<Self>,
        req: &SyncStartReq,
        expected_sources: Option<&[String]>,
    ) -> Result<ActionRespDto, BackendError> {
        self.start_sync_from(req, expected_sources, PlanOrigin::Studio)
    }

    pub(crate) fn start_sync_from(
        self: &Arc<Self>,
        req: &SyncStartReq,
        expected_sources: Option<&[String]>,
        origin: PlanOrigin,
    ) -> Result<ActionRespDto, BackendError> {
        self.config.require_live()?;
        let mut lock = self.config.acquire_run_lock()?;
        let settings = self.config.load_runtime_settings(
            req.album.clone(),
            req.uids.clone(),
            req.wall_pages,
            req.dry_run,
            false,
        )?;
        // A second process may have edited the profile while Studio was showing the review.
        if let Some(expected) = expected_sources
            && !matches!(settings.albums.as_slice(), [(name, sources)]
                if req.album.as_ref() == Some(name) && !expected.is_empty() && sources == expected)
        {
            return Err(BackendError::conflict(
                "The saved sources changed. Refresh the album and review it again.",
            ));
        }

        let scope = match (req.album.as_deref(), req.uids.as_deref()) {
            (Some(album), Some(uids)) => Some(format!("{album} ({uids})")),
            (Some(scope), None) | (None, Some(scope)) => Some(scope.to_owned()),
            (None, None) => None,
        };
        let batch_progress = BatchProgress::with_notifier(Arc::clone(&self.notify_progress));
        let activity = RunActivity::with_notifier(Arc::clone(&self.notify_progress));
        let ReservedJobSlot {
            id: job_id,
            started_at,
            shutdown,
            spawn_guard,
            ..
        } = match self.reserve_slot_with_scope(
            JobSlotTarget::Sync {
                batch_progress: batch_progress.clone(),
                activity: activity.clone(),
            },
            req.dry_run,
            scope,
        ) {
            Ok(slot) => slot,
            Err(err) => {
                lock.release();
                return Err(err);
            }
        };

        let bridge_runner = Arc::clone(self);
        self.spawn_job(
            SpawnJobMeta {
                thread_name: "w2g-desktop-sync",
                err_kind: "sync",
                job_id,
                job_kind: JobKind::Sync,
                started_at,
                spawn_guard,
            },
            Some(lock),
            move |runner| {
                let _job_log = SyncLogJobGuard::enter();
                let _bridge_guard = BridgeSlotGuard(runner);
                let db = Arc::new(SyncDatabase::open(&settings.db_path)?);
                let wall_pages =
                    (settings.max_wall_pages > 0).then_some(u64::from(settings.max_wall_pages));
                #[cfg(all(feature = "test-support", debug_assertions))]
                let fixture = w2g_core::lock_mutex(&runner.fixture_sync).clone();
                #[cfg(all(feature = "test-support", debug_assertions))]
                if fixture.is_some() && settings.screening.uses_face_screening() {
                    return Err(DesktopJobError::Message(
                        "The offline sync fixture requires all-photos screening.".to_owned(),
                    ));
                }
                let face_filter_override =
                    runner.get_or_build_face_filter(&settings, download_yunet_model)?;
                let options =
                    desktop_sync_options(&settings, origin, &bridge_runner, face_filter_override);
                let mode = if settings.dry_run {
                    SyncMode::Preview
                } else {
                    SyncMode::Live
                };
                #[cfg(all(feature = "test-support", debug_assertions))]
                if let Some(fixture) = fixture {
                    let outcome = fixture.run(
                        &settings,
                        db,
                        shutdown,
                        wall_pages,
                        batch_progress,
                        activity,
                        options,
                    )?;
                    return sync_completion(&outcome, mode);
                }
                let outcome = run_sync_with_outcome(
                    &settings,
                    runner.auth.credential_store(),
                    Arc::clone(&db),
                    Arc::clone(&shutdown),
                    wall_pages,
                    Some(batch_progress),
                    Some(activity),
                    download_yunet_model,
                    options,
                )?;
                sync_completion(&outcome, mode)
            },
        )?;

        Ok(ActionRespDto {
            ok: true,
            message: if req.dry_run {
                "Dry-run sync started".to_owned()
            } else {
                "Sync started".to_owned()
            },
        })
    }

    pub(crate) fn stop_sync(&self, req: &SyncStopReq) -> Result<ActionRespDto, BackendError> {
        let mut state = w2g_core::lock_mutex(&self.state);
        let target = if let Some(target_id) = req.job_id {
            let sync_match = state.sync_job.as_mut().filter(|j| j.id == target_id);
            let job = if let Some(s) = sync_match {
                Some(s)
            } else {
                state.maint_jobs.values_mut().find(|j| j.id == target_id)
            };
            let Some(job) = job else {
                return Err(BackendError::conflict(format!(
                    "Job #{target_id} is no longer active."
                )));
            };
            job
        } else {
            let job = if state.sync_job.is_some() {
                state.sync_job.as_mut()
            } else {
                state.maint_jobs.values_mut().max_by_key(|j| j.id)
            };
            let Some(job) = job else {
                return Err(BackendError::conflict("No active job is running."));
            };
            job
        };
        let is_sync = target.kind == JobKind::Sync;
        target.stop_requested = true;
        if req.force {
            target.shutdown.request_force_stop("Desktop UI/IPC");
        } else {
            target.shutdown.request_stop("Desktop UI/IPC");
        }
        drop(state);
        (self.notify_ui)();
        Ok(ActionRespDto {
            ok: true,
            message: if req.force {
                "Force stop requested".to_owned()
            } else if is_sync {
                "Graceful stop requested (completing in-flight batch)".to_owned()
            } else {
                "Stop requested for maintenance job".to_owned()
            },
        })
    }
}

pub(super) fn sync_progress_from_trackers(
    progress: &mut JobProgressDto,
    batch: Option<&BatchProgress>,
    activity: Option<&RunActivity>,
    stop_requested: bool,
) {
    let was_starting = progress.phase == JobPhase::Starting;
    if stop_requested {
        progress.phase = JobPhase::Stopping;
    }
    let act = activity.map(RunActivity::snapshot);
    if let Some(ref act) = act {
        progress.photos_rejected = act.photos_rejected;
        progress.photos_failed = act.photos_failed;
    }
    if let Some(b) = batch.and_then(BatchProgress::snapshot) {
        if !stop_requested {
            progress.phase = JobPhase::Uploading;
        }
        progress.album = Some(b.album.clone());
        progress.set_text(JobText::new(
            "{} — batch #{} ({} photo(s))",
            [b.album, b.number.to_string(), b.total.to_string()],
        ));
        return;
    }
    if let Some(act) = act {
        if act.discovering {
            if !stop_requested {
                progress.phase = JobPhase::Discovering;
            }
            progress.album = None;
            progress.set_text(JobText::new(
                "Discovering Weibo walls ({} / {} account(s))",
                [act.done_uids.to_string(), act.total_uids.to_string()],
            ));
        } else if act.total_uids > 0 && was_starting {
            progress.album = None;
            if stop_requested {
                progress.set_text("Stopping sync...");
            } else {
                progress.phase = JobPhase::Uploading;
                progress.set_text("Preparing and staging next batch...");
            }
        }
    }
}

#[test]
fn stopped_sync_keeps_confirmed_counts_and_does_not_report_success() {
    let stats = SyncStats {
        uploaded: 2,
        failed: 1,
        ..SyncStats::default()
    };
    let outcome = SyncRunOutcome {
        status: RunStatus::Interrupted,
        stats,
    };
    let result = sync_completion(&outcome, SyncMode::Live);
    let Err(DesktopJobError::Outcome {
        summary, details, ..
    }) = result
    else {
        panic!("the stopped sync must not report successful completion");
    };
    assert_eq!(details.kind, JobOutcomeKind::Interrupted);
    assert_eq!(details.counts.processed, Some(2));
    assert_eq!(details.counts.failed, Some(1));
    assert!(summary.contains("Earlier changes may have applied"));
}

#[test]
fn preview_summary_distinguishes_candidates_from_actual_uploads() {
    let stats = SyncStats {
        uploaded: 2,
        matched: 3,
        failed: 1,
        ..Default::default()
    };
    let preview = sync_summary(&stats, SyncMode::Preview);
    let live = sync_summary(&stats, SyncMode::Live);
    assert_eq!(
        preview.english(),
        "Preview: 2 would upload, 3 matched, 1 failed. No photos uploaded."
    );
    assert_eq!(live.english(), "Synced: 2 uploaded, 3 matched, 1 failed");
}

#[test]
fn sync_progress_keeps_user_values_literal_and_wire_messages_in_english() {
    let batch = BatchProgress::new();
    let activity = RunActivity::new();
    let mut progress = JobProgressDto::default();
    activity.start_discovery(4);
    activity.mark_uid_discovered();
    sync_progress_from_trackers(&mut progress, None, Some(&activity), false);
    assert_eq!(
        progress.message,
        "Discovering Weibo walls (1 / 4 account(s))"
    );
    let album = "{} Synthetic / {sample}";
    batch.begin(album, 3, 7);
    sync_progress_from_trackers(&mut progress, Some(&batch), Some(&activity), false);
    let local = progress
        .local_text
        .as_ref()
        .expect("local expression from active batch");
    assert_eq!(
        local.render(|_| "{} — lô số {} ({} ảnh)"),
        "{} Synthetic / {sample} — lô số 3 (7 ảnh)"
    );
    let wire = serde_json::to_value(&progress).expect("progress IPC");
    assert_eq!(
        wire["message"],
        "{} Synthetic / {sample} — batch #3 (7 photo(s))"
    );
    assert!(wire.get("local_text").is_none());
    let decoded: JobProgressDto = serde_json::from_value(wire).expect("read ordinary IPC");
    assert!(decoded.local_text.is_none());
    assert_eq!(decoded.message, progress.message);
}
