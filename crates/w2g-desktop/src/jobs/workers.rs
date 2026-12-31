use super::JobRunner;
use super::outcome::{DesktopJobError, JobCompletion, JobFailure};
use super::slots::{
    ActiveJobState, JobSlotTarget, ReservedJobSlot, SpawnJobMeta, SpawnReservation,
};
use crate::types::{
    BackendError, JobKind, JobOutcomeCounts, JobOutcomeDetails, JobOutcomeKind, JobPhase,
    JobProgressDto, LastJobOutcomeDto,
};
use jiff::Timestamp;
use std::sync::{Arc, Mutex};
use std::thread;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use w2g_core::datetime::{local_now, local_time_zone};
use w2g_core::logging::{LogFieldValue, log_warn};
use w2g_core::shutdown::GracefulShutdown;
use w2g_db::{NewJobRun, SyncDatabase};
use w2g_platform::cpu::lower_current_thread_priority;
use w2g_platform::lock::ProcessLock;

const FORCE_STOP_ESCALATION_TIMEOUT: Duration = Duration::from_secs(20);
const FORCE_STOP_JOIN_TIMEOUT: Duration = Duration::from_secs(5);
const SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_millis(100);

struct JobFinishGuard {
    runner: Arc<JobRunner>,
    job_id: u64,
    job_kind: JobKind,
    started_at: String,
    lock: Option<ProcessLock>,
    result: Option<Result<JobCompletion, DesktopJobError>>,
}

impl Drop for JobFinishGuard {
    fn drop(&mut self) {
        if let Some(ref mut l) = self.lock {
            l.release();
        }
        let res = self.result.take().unwrap_or_else(|| {
            let msg = if self.job_kind == JobKind::Sync {
                "Sync worker panicked unexpectedly"
            } else {
                "Maintenance job panicked unexpectedly"
            };
            Err(DesktopJobError::Message(msg.to_owned()))
        });
        self.runner
            .finish_job_slot(self.job_id, self.job_kind, self.started_at.clone(), res);
    }
}

/// Join a draining worker up to a shared deadline, detaching it if still stuck.
fn join_worker_bounded(handle: JoinHandle<()>, deadline: Instant, kind: &str) {
    while !handle.is_finished() && Instant::now() < deadline {
        thread::sleep(SHUTDOWN_POLL_INTERVAL);
    }
    if handle.is_finished() {
        let _ = handle.join();
    } else {
        log_warn(
            "desktop.jobs",
            Some("shutdown_worker_detached"),
            &[("kind", LogFieldValue::from(kind))],
            &format!("{kind} worker did not stop within 5s after force stop; detaching it."),
        );
        drop(handle);
    }
}

/// Non-slot work, such as a Watch poll or a pending keyring write, must finish
/// before an update can quit the process. Holding the guard never holds a mutex.
pub(crate) struct InlineWork<'a>(&'a JobRunner);

impl Drop for InlineWork<'_> {
    fn drop(&mut self) {
        w2g_core::lock_mutex(&self.0.state).inline_work -= 1;
    }
}

impl JobRunner {
    pub(crate) fn begin_inline_work(&self) -> Result<InlineWork<'_>, BackendError> {
        let mut state = w2g_core::lock_mutex(&self.state);
        if state.shutting_down || state.update_reserved {
            return Err(BackendError::conflict(
                "Studio is already closing or updating.",
            ));
        }
        state.inline_work += 1;
        Ok(InlineWork(self))
    }

    /// Check idle and close admission under the same mutex used to reserve every job.
    /// In particular a read-only maintenance job need not hold any filesystem lock.
    pub(crate) fn reserve_update_restart(&self) -> Result<(), BackendError> {
        let mut state = w2g_core::lock_mutex(&self.state);
        if state.shutting_down || state.update_reserved {
            return Err(BackendError::conflict(
                "Studio is already closing or updating.",
            ));
        }
        // A worker clears its slot before writing the final History receipt. A spawning
        // slot cannot disappear untracked: its reservation is released only after its
        // JoinHandle is published. Do not truncate either tail during shutdown.
        if state.sync_job.is_some()
            || !state.maint_jobs.is_empty()
            || state.inline_work != 0
            || state.spawning_jobs != 0
            || !w2g_core::lock_mutex(&self.sync_workers)
                .iter()
                .all(JoinHandle::is_finished)
            || !w2g_core::lock_mutex(&self.maint_workers)
                .iter()
                .all(JoinHandle::is_finished)
        {
            return Err(BackendError::conflict(
                "Wait for active jobs to finish before updating.",
            ));
        }
        state.update_reserved = true;
        Ok(())
    }

    pub(crate) fn cancel_update_restart(&self) {
        w2g_core::lock_mutex(&self.state).update_reserved = false;
    }

    pub(crate) fn begin_shutdown(&self) {
        let mut state = w2g_core::lock_mutex(&self.state);
        state.shutting_down = true;
        if let Some(ref mut job) = state.sync_job {
            job.stop_requested = true;
            job.shutdown.request_stop("Desktop Studio exit");
        }
        for job in state.maint_jobs.values_mut() {
            job.stop_requested = true;
            job.shutdown.request_stop("Desktop Studio exit");
        }
        drop(state);
        (self.notify_ui)();
    }

    pub(crate) fn drain_worker_blocking(&self) {
        let state = w2g_core::lock_mutex(&self.state);
        drop(w2g_core::wait_condvar_while(&self.spawn_cv, state, |s| {
            s.spawning_jobs > 0
        }));
        let sync_handles = std::mem::take(&mut *w2g_core::lock_mutex(&self.sync_workers));
        let maint_handles = std::mem::take(&mut *w2g_core::lock_mutex(&self.maint_workers));
        if sync_handles.is_empty() && maint_handles.is_empty() {
            return;
        }
        let all_finished = || {
            sync_handles.iter().all(JoinHandle::is_finished)
                && maint_handles.iter().all(JoinHandle::is_finished)
        };
        let deadline = Instant::now() + FORCE_STOP_ESCALATION_TIMEOUT;
        while !all_finished() && Instant::now() < deadline {
            thread::sleep(SHUTDOWN_POLL_INTERVAL);
        }
        if !all_finished() {
            log_warn(
                "desktop.jobs",
                Some("shutdown_escalated"),
                &[],
                "Active job did not drain within 20s; escalating to force stop.",
            );
            let state = w2g_core::lock_mutex(&self.state);
            if let Some(ref job) = state.sync_job {
                job.shutdown
                    .request_force_stop("Desktop Studio exit timeout");
            }
            for job in state.maint_jobs.values() {
                job.shutdown
                    .request_force_stop("Desktop Studio exit timeout");
            }
        }
        let join_deadline = Instant::now() + FORCE_STOP_JOIN_TIMEOUT;
        for handle in sync_handles {
            join_worker_bounded(handle, join_deadline, "sync");
        }
        for handle in maint_handles {
            join_worker_bounded(handle, join_deadline, "maintenance");
        }
    }

    pub(super) fn reap_finished_workers(&self) {
        let finished_sync: Vec<_> = {
            let mut sync_guard = w2g_core::lock_mutex(&self.sync_workers);
            sync_guard.extract_if(.., |h| h.is_finished()).collect()
        };
        for handle in finished_sync {
            let _ = handle.join();
        }

        let finished: Vec<_> = {
            let mut maint_guard = w2g_core::lock_mutex(&self.maint_workers);
            maint_guard.extract_if(.., |h| h.is_finished()).collect()
        };
        for handle in finished {
            let _ = handle.join();
        }
    }

    pub(super) fn reserve_slot(
        self: &Arc<Self>,
        target: JobSlotTarget,
        dry_run: bool,
    ) -> Result<ReservedJobSlot, BackendError> {
        self.reserve_slot_with_scope(target, dry_run, None)
    }

    pub(super) fn reserve_slot_with_scope(
        self: &Arc<Self>,
        target: JobSlotTarget,
        dry_run: bool,
        scope: Option<String>,
    ) -> Result<ReservedJobSlot, BackendError> {
        self.reap_finished_workers();
        let mut state = w2g_core::lock_mutex(&self.state);
        if state.shutting_down {
            return Err(BackendError::unavailable("Application is shutting down."));
        }
        if state.update_reserved {
            return Err(BackendError::conflict(
                "An application update is in progress.",
            ));
        }
        let (kind, sync_trackers, maint_lane) = match target {
            JobSlotTarget::Sync {
                batch_progress,
                activity,
            } => {
                if state.sync_job.is_some() {
                    return Err(BackendError::conflict("Sync is already running."));
                }
                (JobKind::Sync, Some((batch_progress, activity)), None)
            }
            JobSlotTarget::Maint { lane, kind } => {
                if let Some(active) = state.maint_jobs.get(&lane) {
                    return Err(BackendError::conflict(format!(
                        "Another job ({}) is already using this resource.",
                        active.kind.display_label()
                    )));
                }
                (kind, None, Some(lane))
            }
        };
        let id = state.next_job_id;
        state.next_job_id += 1;
        // One instant for both stamps so display and persistence agree.
        let now = Timestamp::now();
        let started_at = now
            .to_zoned_datetime(local_time_zone())
            .strftime("%Y-%m-%d %H:%M:%S")
            .to_string();
        let started_utc = now.strftime("%Y-%m-%d %H:%M:%S").to_string();
        let shutdown = Arc::new(GracefulShutdown::new());
        let progress = Arc::new(Mutex::new(JobProgressDto {
            phase: JobPhase::Queued,
            ..Default::default()
        }));
        let (batch_progress, activity) =
            sync_trackers.map_or((None, None), |(b, a)| (Some(b), Some(a)));
        let active_job = ActiveJobState {
            id,
            kind,
            started_at: started_at.clone(),
            started_utc,
            stop_requested: false,
            dry_run,
            scope,
            shutdown: Arc::clone(&shutdown),
            progress: Arc::clone(&progress),
            batch_progress,
            activity,
        };
        if let Some(lane) = maint_lane {
            state.maint_jobs.insert(lane, active_job);
        } else {
            state.sync_job = Some(active_job);
        }
        state.spawning_jobs += 1;
        drop(state);
        (self.notify_ui)();
        Ok(ReservedJobSlot {
            id,
            started_at,
            shutdown,
            progress,
            spawn_guard: SpawnReservation::new(Arc::clone(self)),
        })
    }

    fn mark_worker_started(&self, id: u64) {
        let state = w2g_core::lock_mutex(&self.state);
        let progress = state
            .sync_job
            .iter()
            .chain(state.maint_jobs.values())
            .find(|job| job.id == id)
            .map(|job| Arc::clone(&job.progress));
        drop(state);
        if let Some(progress) = progress {
            let mut progress = w2g_core::lock_mutex(&progress);
            if progress.phase == JobPhase::Queued {
                progress.phase = JobPhase::Starting;
            }
        }
        (self.notify_ui)();
    }

    pub(super) fn spawn_job(
        self: &Arc<Self>,
        meta: SpawnJobMeta,
        lock: Option<ProcessLock>,
        work: impl FnOnce(&Self) -> Result<JobCompletion, DesktopJobError> + Send + 'static,
    ) -> Result<(), BackendError> {
        let SpawnJobMeta {
            thread_name,
            err_kind,
            job_id,
            job_kind,
            started_at,
            spawn_guard,
        } = meta;
        let runner = Arc::clone(self);
        let handle = match thread::Builder::new()
            .name(thread_name.to_owned())
            .spawn(move || {
                lower_current_thread_priority();
                let mut finish_guard = JobFinishGuard {
                    runner: Arc::clone(&runner),
                    job_id,
                    job_kind,
                    started_at,
                    lock,
                    result: None,
                };
                runner.mark_worker_started(job_id);
                finish_guard.result = Some(work(&runner));
            }) {
            Ok(handle) => handle,
            Err(source) => {
                let spawn_err = DesktopJobError::ThreadSpawn {
                    kind: err_kind,
                    source,
                };
                let msg = spawn_err.to_string();
                spawn_guard.finish();
                self.finish_job_slot(
                    job_id,
                    job_kind,
                    local_now().strftime("%Y-%m-%d %H:%M:%S").to_string(),
                    Err(spawn_err),
                );
                return Err(BackendError::internal(msg));
            }
        };

        if job_kind == JobKind::Sync {
            w2g_core::lock_mutex(&self.sync_workers).push(handle);
        } else {
            w2g_core::lock_mutex(&self.maint_workers).push(handle);
        }
        spawn_guard.finish();
        Ok(())
    }

    pub(super) fn finish_job_slot(
        &self,
        id: u64,
        kind: JobKind,
        started_at: String,
        res: Result<JobCompletion, DesktopJobError>,
    ) {
        let finished = Timestamp::now();
        let finished_at = finished
            .to_zoned_datetime(local_time_zone())
            .strftime("%Y-%m-%d %H:%M:%S")
            .to_string();
        let (summary, local_summary, error, details, interrupted) = match res {
            Ok(job) => (job.summary, job.local_summary, None, job.details, false),
            Err(err) => {
                let details = err.details();
                let err_msg = err.to_string();
                let outcome_kind = details.map(|value| value.kind);
                let cancelled = outcome_kind == Some(JobOutcomeKind::Cancelled);
                if !cancelled && outcome_kind != Some(JobOutcomeKind::Interrupted) {
                    self.report_job_failure(id, kind, err.foreground_reason());
                }
                let local_summary = match err {
                    DesktopJobError::Outcome { local_summary, .. } => Some(local_summary.0),
                    _ => None,
                };
                let error = (!cancelled).then(|| err_msg.clone());
                // Older readers must not assume an interrupted sync made no changes.
                (err_msg, local_summary, error, details, cancelled)
            }
        };
        let mut outcome = LastJobOutcomeDto {
            id,
            kind,
            ok: error.is_none() && !interrupted,
            interrupted,
            started_at,
            finished_at,
            summary,
            local_summary,
            error,
            details,
            scope: None,
        };
        if kind == JobKind::Sync || outcome.is_failure() {
            self.auth.invalidate();
        }
        let history = {
            let mut history = None;
            let mut state = w2g_core::lock_mutex(&self.state);
            if let Some(job) = state
                .sync_job
                .iter()
                .chain(state.maint_jobs.values())
                .find(|job| job.id == id)
            {
                let phase = job.progress_snapshot(false).phase;
                outcome.scope.clone_from(&job.scope);
                // Scheduled cleanup shares a lane even when only Archive ran.
                if kind == JobKind::SearchAndTrash && phase == JobPhase::ArchiveToTrash {
                    outcome.kind = JobKind::ArchiveToTrash;
                }
                let kind = outcome.outcome_kind();
                outcome
                    .details
                    .get_or_insert(JobOutcomeDetails {
                        kind,
                        counts: JobOutcomeCounts::default(),
                        phase: None,
                    })
                    .phase = Some(phase);
                // A committed sync row already owns this result, including failures.
                if job
                    .activity
                    .as_ref()
                    .and_then(|a| a.snapshot().run_id)
                    .is_none()
                {
                    history = Some((job.dry_run, job.started_utc.clone()));
                }
            }
            if state.sync_job.as_ref().is_some_and(|j| j.id == id) {
                state.sync_job = None;
            }
            state.maint_jobs.retain(|_, j| j.id != id);
            state.last_outcome = Some(outcome.clone());
            history
        };
        if let Some((dry_run, started_utc)) = history {
            self.persist_job_history(&outcome, dry_run, started_utc, finished);
        }
        (self.notify_ui)();
    }

    /// Append the finished job to the bounded History log; never fails the job.
    fn persist_job_history(
        &self,
        outcome: &LastJobOutcomeDto,
        dry_run: bool,
        started_utc: String,
        finished: Timestamp,
    ) {
        if !self.db_path.is_file() {
            return;
        }
        let details = outcome.details;
        let counts = details.map_or(JobOutcomeCounts::default(), |value| value.counts);
        let saturate = |value: u64| i64::try_from(value).unwrap_or(i64::MAX);
        // Search reports are localized receipts even when only some work completed.
        // Keep unclassified provider diagnostics behind History's explicit disclosure.
        let error = outcome.error.as_ref().filter(|error| {
            !(outcome.kind == JobKind::SearchAndTrash
                && outcome
                    .local_summary
                    .as_deref()
                    .is_some_and(|text| text.english() == **error))
        });
        let run = NewJobRun {
            kind: outcome.kind.as_str().to_owned(),
            outcome: outcome.outcome_kind().as_str().to_owned(),
            ok: outcome.ok,
            interrupted: outcome.interrupted,
            dry_run,
            started_at: started_utc,
            finished_at: finished.strftime("%Y-%m-%d %H:%M:%S").to_string(),
            summary: if error.is_some() {
                String::new()
            } else {
                outcome
                    .local_summary
                    .as_ref()
                    .and_then(|text| serde_json::to_string(text).ok())
                    .unwrap_or_else(|| outcome.summary.clone())
            },
            error: error.cloned(),
            scope: outcome.scope.clone(),
            phase: details
                .and_then(|value| value.phase)
                .map(JobPhase::as_str)
                .map(str::to_owned),
            processed: counts.processed.map(saturate),
            skipped: counts.skipped.map(saturate),
            failed: counts.failed.map(saturate),
            matched: counts.matched.map(saturate),
            remaining: counts.remaining.map(saturate),
        };
        let result = SyncDatabase::open_existing(&self.db_path)
            .and_then(|db| db.job_runs.insert(&run).map(|_| ()));
        if let Err(err) = result {
            log_warn(
                "desktop.jobs",
                Some("job_history_write_failed"),
                &[("kind", LogFieldValue::from(run.kind.as_str()))],
                &err.to_string(),
            );
        }
    }

    fn report_job_failure(&self, id: u64, kind: JobKind, reason: &'static str) {
        log_warn(
            "desktop.jobs",
            Some("job_failed"),
            &[
                ("job_id", LogFieldValue::from(id)),
                ("kind", LogFieldValue::from(kind.display_label())),
            ],
            reason,
        );
        if let Some(sender) = w2g_core::lock_mutex(&self.failure_events).as_ref() {
            let _ = sender.send(JobFailure { id, kind, reason });
        }
    }
}
