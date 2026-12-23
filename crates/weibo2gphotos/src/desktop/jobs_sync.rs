//! Sync and live-watch job execution for [`JobRunner`].

use std::sync::Arc;

use w2g_core::config::Settings;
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
use w2g_sync::sync_run::{
    ActiveSyncBridge, ModelDownloader, SyncRunOptions, SyncRunOutcome, build_face_filter,
    run_sync_with_outcome,
};

use crate::app_ops::download_yunet_model;
use crate::desktop::jobs::{
    CachedFaceFilter, DesktopJobError, JobCompletion, JobRunner, JobSlotTarget, ReservedJobSlot,
    SpawnJobMeta, WATCH_MAX_PENDING_ATTEMPTS, WatchSyncStart,
};
use crate::desktop::types::{
    ActionRespDto, BackendError, BackendErrorKind, JobKind, JobOutcomeCounts, JobOutcomeKind,
    JobPhase, JobProgressDto, JobText, SyncStartReq, SyncStopReq,
};
use crate::platform::lock::ProcessLock;

#[derive(Clone, Copy)]
enum SyncMode {
    Live,
    Preview,
    Watch,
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

/// Decide whether a failed sync attempt needs a History row because it never
/// created its `sync_runs` audit row.
fn needs_preflight_history(
    audit_before: Option<i64>,
    audit_after: Option<i64>,
    dry_run: bool,
) -> bool {
    if dry_run {
        return false;
    }
    match audit_after {
        Some(after) => audit_before.is_some_and(|before| after == before),
        // An unreadable audit id means the database is failing; attempt the
        // row, which degrades to a logged warning if the database is gone.
        None => true,
    }
}

/// Record a sync failure that happened before `start_sync_run`.
fn record_unaudited_sync_failure(
    runner: &JobRunner,
    db: &SyncDatabase,
    job_id: u64,
    started_at: &str,
    audit_before: Option<i64>,
    err: &DesktopJobError,
    dry_run: bool,
) {
    let audit_after = db.runs.latest_run_id().ok();
    if needs_preflight_history(audit_before, audit_after, dry_run) {
        runner.persist_preflight_sync_failure(job_id, err, started_at.to_owned());
    }
}

/// Convert a pre-audit sync error, recording it when no `sync_runs` row exists.
fn preflight_sync_result<T>(
    result: Result<T, SyncError>,
    runner: &JobRunner,
    db: &SyncDatabase,
    job_id: u64,
    started_at: &str,
    audit_before: Option<i64>,
    dry_run: bool,
) -> Result<T, DesktopJobError> {
    result.map_err(|err| {
        let job_err: DesktopJobError = err.into();
        record_unaudited_sync_failure(
            runner,
            db,
            job_id,
            started_at,
            audit_before,
            &job_err,
            dry_run,
        );
        job_err
    })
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
    pub(super) fn get_or_build_face_filter(
        &self,
        settings: &Settings,
        download: ModelDownloader,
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
        let built = build_face_filter(settings, download)?;
        *guard = Some(CachedFaceFilter {
            model_path: settings.yunet_model_path.clone(),
            filter: Arc::clone(&built),
        });
        Ok(Some(built))
    }

    // Remember unattempted work even if the worker cannot start or the active sync stops.
    // Once a photo fails, its retry state lives in SQLite and survives a Studio restart.
    fn track_watch_commit(&self, commit: &WatchCommitOutcome) {
        w2g_core::lock_mutex(&self.watch_fresh_posts).extend(commit.fresh_posts.iter().cloned());
    }

    /// Include untouched photos from new Watch posts or durable late-photo markers.
    pub(super) fn watch_pending_attempts(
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
        settings
            .albums
            .retain(|(_, uids)| uids.iter().any(|uid| attempts.contains_key(uid)));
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
        let started_at_history = started_at.clone();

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
                // Read before any preflight work: a failure before
                // `start_sync_run` leaves no audit row and would be lost.
                let audit_before = db.runs.latest_run_id().ok();
                let face_filter_override = preflight_sync_result(
                    runner.get_or_build_face_filter(&scoped_settings, download_yunet_model),
                    runner,
                    &db,
                    job_id,
                    &started_at_history,
                    audit_before,
                    false,
                )?;
                let outcome = preflight_sync_result(
                    run_sync_with_outcome(
                        &scoped_settings,
                        runner.auth.credential_store(),
                        Arc::clone(&db),
                        Arc::clone(&shutdown),
                        None,
                        Some(batch_progress),
                        Some(activity),
                        download_yunet_model,
                        SyncRunOptions {
                            trigger_name: Some("watch"),
                            skip_discovery: true,
                            skip_startup_metadata: true,
                            pending_attempts_by_uid: Some(attempts),
                            on_bridge_ready: None,
                            face_filter_override,
                        },
                    ),
                    runner,
                    &db,
                    job_id,
                    &started_at_history,
                    audit_before,
                    false,
                )?;
                sync_completion(&outcome, SyncMode::Watch)
            },
        )
    }

    /// Reserve a single optional request while holding the normal run lock, but never retain
    /// that lock into the Weibo read or while waiting for the next regular Watch tick.
    pub(super) fn claim_watch_recheck(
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
            .claim_watch_recheck(ticket, chrono::Utc::now().timestamp())?)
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

    /// Callback that publishes the active sync bridge for the running job.
    fn bridge_ready_callback(self: &Arc<Self>) -> Arc<dyn Fn(ActiveSyncBridge) + Send + Sync> {
        let runner = Arc::clone(self);
        Arc::new(move |bridge: ActiveSyncBridge| {
            *w2g_core::lock_mutex(&runner.active_sync_bridge) = Some(bridge);
        })
    }

    pub(super) fn start_sync_checked(
        self: &Arc<Self>,
        req: &SyncStartReq,
        expected_sources: Option<&[String]>,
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
        let started_at_history = started_at.clone();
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
                // Read before preflight: a failure before start_sync_run leaves no audit row.
                let audit_before = db.runs.latest_run_id().ok();
                let face_filter_override = preflight_sync_result(
                    runner.get_or_build_face_filter(&settings, download_yunet_model),
                    runner,
                    &db,
                    job_id,
                    &started_at_history,
                    audit_before,
                    settings.dry_run,
                )?;
                let on_bridge_ready = (!settings.scoped && !settings.dry_run)
                    .then(|| bridge_runner.bridge_ready_callback());
                let outcome = preflight_sync_result(
                    run_sync_with_outcome(
                        &settings,
                        runner.auth.credential_store(),
                        Arc::clone(&db),
                        Arc::clone(&shutdown),
                        (settings.max_wall_pages > 0).then_some(u64::from(settings.max_wall_pages)),
                        Some(batch_progress),
                        Some(activity),
                        download_yunet_model,
                        SyncRunOptions {
                            trigger_name: None,
                            skip_discovery: false,
                            skip_startup_metadata: false,
                            pending_attempts_by_uid: None,
                            on_bridge_ready,
                            face_filter_override,
                        },
                    ),
                    runner,
                    &db,
                    job_id,
                    &started_at_history,
                    audit_before,
                    settings.dry_run,
                )?;
                sync_completion(
                    &outcome,
                    if settings.dry_run {
                        SyncMode::Preview
                    } else {
                        SyncMode::Live
                    },
                )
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

#[cfg(test)]
mod tests {
    use super::needs_preflight_history;

    #[test]
    fn preflight_history_only_covers_syncs_without_an_audit_row() {
        // A run row appeared: sync_runs already owns this failure.
        assert!(!needs_preflight_history(Some(7), Some(8), false));
        // No row appeared: the failure would otherwise be lost.
        assert!(needs_preflight_history(Some(7), Some(7), false));
        // Dry runs never create a row and are recorded by the finish path.
        assert!(!needs_preflight_history(Some(7), Some(7), true));
        // An unreadable before id is the safe direction: do not fabricate.
        assert!(!needs_preflight_history(None, Some(7), false));
        // An unreadable after id attempts the row; a dead DB logs only.
        assert!(needs_preflight_history(Some(7), None, false));
    }
}
