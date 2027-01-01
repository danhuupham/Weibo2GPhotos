use super::JobRunner;
use super::maintenance_lane::log_name_for_job;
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
use w2g_core::logging::{
    LogFieldValue, LogLevel, log_info, log_record, log_warn, set_thread_log_job, with_log_context,
    with_thread_log_job,
};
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
    started: Instant,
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
        let elapsed_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        with_log_context(&[("elapsed_ms", elapsed_ms.into())], || {
            self.runner
                .finish_job_slot(self.job_id, self.job_kind, self.started_at.clone(), res);
        });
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
                // This dedicated thread dies with the job. Keep the maintenance
                // label through JobFinishGuard, not just through the work closure.
                if job_kind != JobKind::Sync {
                    set_thread_log_job(Some(log_name_for_job(job_kind)));
                }
                with_log_context(
                    &[
                        ("job_id", job_id.into()),
                        ("process_id", u64::from(std::process::id()).into()),
                    ],
                    || {
                        let mut finish_guard = JobFinishGuard {
                            runner: Arc::clone(&runner),
                            job_id,
                            job_kind,
                            started_at,
                            started: Instant::now(),
                            lock,
                            result: None,
                        };
                        log_info(
                            "desktop.jobs",
                            Some("job_started"),
                            &[("kind", job_kind.as_str().into())],
                            &format!("Started {}.", job_kind.display_label()),
                        );
                        runner.mark_worker_started(job_id);
                        finish_guard.result = Some(work(&runner));
                    },
                );
            }) {
            Ok(handle) => handle,
            Err(source) => {
                let spawn_err = DesktopJobError::ThreadSpawn {
                    kind: err_kind,
                    source,
                };
                let msg = spawn_err.to_string();
                spawn_guard.finish();
                self.finish_unstarted_job(job_id, job_kind, spawn_err);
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

    // Spawn failures terminate on the caller thread, not a worker. Give
    // that terminal record its own job identity without a fake start or
    // elapsed time, and never borrow another active sync's run label.
    fn finish_unstarted_job(&self, id: u64, kind: JobKind, error: DesktopJobError) {
        with_thread_log_job(log_name_for_job(kind), || {
            with_log_context(
                &[
                    ("job_id", id.into()),
                    ("process_id", u64::from(std::process::id()).into()),
                ],
                || {
                    self.finish_job_slot(
                        id,
                        kind,
                        local_now().strftime("%Y-%m-%d %H:%M:%S").to_string(),
                        Err(error),
                    )
                },
            );
        });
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
        let (history, sync_run_id, dry_run) = {
            let mut history = None;
            let mut sync_run_id = None;
            let mut dry_run = None;
            let mut state = w2g_core::lock_mutex(&self.state);
            if let Some(job) = state
                .sync_job
                .iter()
                .chain(state.maint_jobs.values())
                .find(|job| job.id == id)
            {
                let phase = job.progress_snapshot(false).phase;
                dry_run = Some(job.dry_run);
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
                sync_run_id = job.activity.as_ref().and_then(|a| a.snapshot().run_id);
                if sync_run_id.is_none() {
                    history = Some((job.dry_run, job.started_utc.clone()));
                }
            }
            if state.sync_job.as_ref().is_some_and(|j| j.id == id) {
                state.sync_job = None;
            }
            state.maint_jobs.retain(|_, j| j.id != id);
            state.last_outcome = Some(outcome.clone());
            (history, sync_run_id, dry_run)
        };
        let history_id = history.and_then(|(dry_run, started_utc)| {
            self.persist_job_history(&outcome, dry_run, started_utc, finished)
        });
        log_job_finished(&outcome, sync_run_id, history_id, dry_run);
        (self.notify_ui)();
    }

    /// A skipped occurrence has no worker slot and must not displace the job blocking it.
    pub(super) fn record_skipped_cleanup(&self, kind: JobKind, text: crate::types::JobText) {
        let Ok(_work) = self.begin_inline_work() else {
            return;
        };
        let now = Timestamp::now();
        let local = now
            .to_zoned_datetime(local_time_zone())
            .strftime("%Y-%m-%d %H:%M:%S")
            .to_string();
        let mut state = w2g_core::lock_mutex(&self.state);
        let outcome = LastJobOutcomeDto {
            id: state.next_job_id,
            kind,
            ok: false,
            interrupted: true,
            started_at: local.clone(),
            finished_at: local,
            summary: text.english(),
            local_summary: Some(Box::new(text)),
            error: None,
            details: Some(JobOutcomeDetails {
                kind: JobOutcomeKind::Cancelled,
                phase: Some(JobPhase::Queued),
                counts: JobOutcomeCounts::default(),
            }),
            scope: None,
        };
        state.next_job_id += 1;
        state.last_outcome = Some(outcome.clone());
        drop(state);
        self.persist_job_history(
            &outcome,
            false,
            now.strftime("%Y-%m-%d %H:%M:%S").to_string(),
            now,
        );
        (self.notify_ui)();
    }

    /// Append the finished job to the bounded History log; never fails the job.
    fn persist_job_history(
        &self,
        outcome: &LastJobOutcomeDto,
        dry_run: bool,
        started_utc: String,
        finished: Timestamp,
    ) -> Option<i64> {
        if !self.db_path.is_file() {
            return None;
        }
        let details = outcome.details;
        let counts = details.map_or(JobOutcomeCounts::default(), |value| value.counts);
        let saturate = |value: u64| i64::try_from(value).unwrap_or(i64::MAX);
        // Cleanup reports are localized receipts even when only some work completed.
        // Keep unclassified provider diagnostics behind History's explicit disclosure.
        let error = outcome.error.as_ref().filter(|error| {
            !(matches!(
                outcome.kind,
                JobKind::SearchAndTrash | JobKind::SearchAndArchive | JobKind::ArchiveToTrash
            ) && outcome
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
        match SyncDatabase::open_existing(&self.db_path).and_then(|db| db.job_runs.insert(&run)) {
            Ok(id) => Some(id),
            Err(err) => {
                log_warn(
                    "desktop.jobs",
                    Some("job_history_write_failed"),
                    &[("kind", LogFieldValue::from(run.kind.as_str()))],
                    &err.to_string(),
                );
                None
            }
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

// Do not duplicate arbitrary provider errors or localized receipt text in
// the terminal event. The outcome, counts, phase and persisted IDs are enough
// to correlate the detailed records with History.
fn log_job_finished(
    outcome: &LastJobOutcomeDto,
    sync_run_id: Option<i64>,
    history_id: Option<i64>,
    dry_run: Option<bool>,
) {
    let mut fields = vec![
        ("job_id", LogFieldValue::from(outcome.id)),
        ("process_id", u64::from(std::process::id()).into()),
        ("kind", outcome.kind.as_str().into()),
        ("outcome", outcome.outcome_kind().as_str().into()),
        ("ok", outcome.ok.into()),
        ("interrupted", outcome.interrupted.into()),
    ];
    if let Some(id) = sync_run_id {
        fields.push(("sync_run_id", id.into()));
    }
    if let Some(id) = history_id {
        fields.push(("job_run_id", id.into()));
    }
    if let Some(dry_run) = dry_run {
        fields.push(("dry_run", dry_run.into()));
    }
    if let Some(details) = outcome.details {
        if let Some(phase) = details.phase {
            fields.push(("phase", phase.as_str().into()));
        }
        for (key, value) in [
            ("processed", details.counts.processed),
            ("skipped", details.counts.skipped),
            ("failed", details.counts.failed),
            ("matched", details.counts.matched),
            ("remaining", details.counts.remaining),
        ] {
            if let Some(value) = value {
                fields.push((key, value.into()));
            }
        }
    }
    log_record(
        if outcome.is_failure() {
            LogLevel::Warning
        } else {
            LogLevel::Info
        },
        "desktop.jobs",
        Some("job_finished"),
        &fields,
        &format!(
            "Finished {}: {}.",
            outcome.kind.display_label(),
            outcome.outcome_kind().as_str()
        ),
        false,
    );
}

#[cfg(test)]
mod tests {
    use super::super::slots::MaintLane;
    use super::super::tests::{make_test_runner, start_held_fixture};
    use super::*;
    use w2g_core::logging::{format_structured_line, parse_log_line};

    #[test]
    fn maintenance_worker_keeps_its_log_identity() {
        let dir = tempfile::tempdir().unwrap();
        let runner = make_test_runner(dir.path());
        let kind = JobKind::SearchAndTrash;
        let slot = runner
            .reserve_slot(
                JobSlotTarget::Maint {
                    lane: MaintLane::SearchDryRun,
                    kind,
                },
                true,
            )
            .unwrap();
        let job_id = slot.id.to_string();
        let (send, receive) = std::sync::mpsc::channel();
        let release =
            start_held_fixture(&runner, slot, kind, JobPhase::SearchAndTrash, move || {
                send.send(format_structured_line(
                    "2027-01-01 22:00:00",
                    LogLevel::Info,
                    "fixture",
                    Some("source_result"),
                    &[],
                    "Finished a source",
                    false,
                ))
                .unwrap();
                Ok("Synthetic result".to_owned().into())
            });
        release.send(()).unwrap();
        let line = receive.recv_timeout(Duration::from_secs(5)).unwrap();
        runner.drain_worker_blocking();
        let parsed = parse_log_line(&line);
        assert_eq!(parsed.field("job"), Some("search-and-trash"));
        assert_eq!(parsed.field("job_id"), Some(job_id.as_str()));
        assert_eq!(
            parsed.field("process_id"),
            Some(std::process::id().to_string().as_str())
        );
        assert_eq!(parsed.field("event"), Some("source_result"));
        assert_eq!(parsed.message, "Finished a source");
    }

    #[test]
    fn sync_and_history_log_receipts_link() {
        use w2g_core::logging::{
            LoggerInitOptions, read_parsed_log_entries, set_log_run_id, setup_logging,
            shutdown_logging,
        };
        use w2g_sync::progress::counters::{BatchProgress, RunActivity};

        // The log sink and sync run ID are intentionally process-global.
        // Run this one test in an isolated test process rather than changing
        // them while the rest of the desktop suite is running.
        const MARKER: &str = "W2G_TEST_ISOLATED_LOG_RECEIPTS";
        if std::env::var_os(MARKER).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "jobs::workers::tests::sync_and_history_log_receipts_link",
                    "--nocapture",
                ])
                .env(MARKER, "1")
                .env("W2G_LOG_LEVEL", "INFO")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let log_dir = dir.path().join("logs");
        let path = setup_logging(&LoggerInitOptions {
            log_dir: Some(&log_dir),
            job: Some("desktop"),
            enable_stderr: false,
            singleton_threads: None,
        })
        .unwrap();
        let runner = make_test_runner(dir.path());
        let db = SyncDatabase::open(&runner.db_path).unwrap();
        let activity = RunActivity::new();
        let slot = runner
            .reserve_slot(
                JobSlotTarget::Sync {
                    batch_progress: BatchProgress::new(),
                    activity: activity.clone(),
                },
                false,
            )
            .unwrap();
        let sync_job_id = slot.id.to_string();
        let run_id = db.runs.start_sync_run(Some("fixture")).unwrap();
        let release = start_held_fixture(
            &runner,
            slot,
            JobKind::Sync,
            JobPhase::Uploading,
            move || {
                // Model the real sync entry point: the audit row is created
                // before its global run context is installed.
                activity.set_run_id(Some(run_id));
                set_log_run_id(Some(run_id));
                log_info("fixture", Some("sync_work"), &[], "Synthetic sync work");
                thread::scope(|scope| {
                    scope
                        .spawn(|| {
                            log_info(
                                "fixture",
                                Some("sync_child_work"),
                                &[],
                                "Synthetic upload worker",
                            );
                        })
                        .join()
                        .unwrap();
                });
                set_log_run_id(None);
                Ok("Synthetic sync result".to_owned().into())
            },
        );
        release.send(()).unwrap();
        runner.drain_worker_blocking();
        // An audited sync must not receive a second maintenance History row.
        assert!(db.job_runs.recent(10).unwrap().is_empty());

        let kind = JobKind::CheckDb;
        let slot = runner
            .reserve_slot(
                JobSlotTarget::Maint {
                    lane: MaintLane::CheckDb,
                    kind,
                },
                false,
            )
            .unwrap();
        let maint_job_id = slot.id.to_string();
        let release = start_held_fixture(&runner, slot, kind, JobPhase::CheckDb, || {
            log_info("fixture", Some("maint_work"), &[], "Synthetic maintenance");
            Ok("Synthetic maintenance receipt".to_owned().into())
        });
        release.send(()).unwrap();
        runner.drain_worker_blocking();
        let history = db.job_runs.recent(10).unwrap();
        assert_eq!(history.len(), 1);
        let history_id = history[0].job_run_id.to_string();

        // Inject the actual failed-spawn finish path rather than trying to
        // exhaust OS threads. It runs on a caller which can have a different
        // active global sync and its own log label/context.
        let unrelated_run = 98765;
        set_log_run_id(Some(unrelated_run));
        let mut unstarted = Vec::new();
        for caller_label in [None, Some("fixture-caller")] {
            set_thread_log_job(caller_label);
            let slot = runner
                .reserve_slot(
                    JobSlotTarget::Maint {
                        lane: MaintLane::CheckDb,
                        kind,
                    },
                    false,
                )
                .unwrap();
            let id = slot.id;
            slot.spawn_guard.finish();
            with_log_context(&[("job_id", "caller-marker".into())], || {
                runner.finish_unstarted_job(
                    id,
                    kind,
                    DesktopJobError::ThreadSpawn {
                        kind: "fixture",
                        source: std::io::Error::other("synthetic spawn failure"),
                    },
                );
                log_info(
                    "fixture",
                    Some(if caller_label.is_some() {
                        "caller_label_restored"
                    } else {
                        "caller_run_restored"
                    }),
                    &[],
                    "Caller continued after spawn failure",
                );
            });
            let receipt = db.job_runs.recent(1).unwrap().pop().unwrap();
            unstarted.push((id.to_string(), receipt.job_run_id.to_string()));
        }
        set_thread_log_job(None);
        set_log_run_id(None);

        shutdown_logging();
        let parsed = read_parsed_log_entries(&path, 100, None);
        let by_event = |name: &str| {
            parsed
                .entries
                .iter()
                .find(|entry| entry.field("event") == Some(name))
                .unwrap()
        };
        let by_job = |event: &str, job_id: &str| {
            parsed
                .entries
                .iter()
                .find(|entry| {
                    entry.field("event") == Some(event) && entry.field("job_id") == Some(job_id)
                })
                .unwrap()
        };
        let run_id = run_id.to_string();
        let process_id = std::process::id().to_string();
        let sync_started = by_job("job_started", &sync_job_id);
        let sync_work = by_event("sync_work");
        let sync_child = by_event("sync_child_work");
        let sync_finished = by_job("job_finished", &sync_job_id);
        assert_eq!(sync_started.field("process_id"), Some(process_id.as_str()));
        assert_eq!(sync_work.field("process_id"), Some(process_id.as_str()));
        assert_eq!(sync_work.field("job_id"), Some(sync_job_id.as_str()));
        assert_eq!(sync_work.field("run"), Some(run_id.as_str()));
        assert_eq!(sync_child.field("run"), Some(run_id.as_str()));
        assert_eq!(sync_finished.field("sync_run_id"), Some(run_id.as_str()));
        assert_eq!(sync_finished.field("job_run_id"), None);
        assert_eq!(sync_finished.field("process_id"), Some(process_id.as_str()));
        assert_eq!(sync_finished.field("phase"), Some("uploading"));
        assert!(
            sync_finished
                .field("elapsed_ms")
                .unwrap()
                .parse::<u64>()
                .is_ok()
        );

        let maint_finished = by_job("job_finished", &maint_job_id);
        assert_eq!(
            maint_finished.field("job_run_id"),
            Some(history_id.as_str())
        );
        assert_eq!(maint_finished.field("sync_run_id"), None);
        assert_eq!(maint_finished.field("job"), Some("check-db"));
        assert_eq!(
            maint_finished.field("process_id"),
            Some(process_id.as_str())
        );
        assert_eq!(maint_finished.field("phase"), Some("check_db"));
        assert_eq!(maint_finished.field("outcome"), Some("completed"));

        for (id, history_id) in unstarted {
            let failed = by_job("job_finished", &id);
            assert_eq!(failed.field("job"), Some("check-db"));
            assert_eq!(failed.field("process_id"), Some(process_id.as_str()));
            assert_eq!(failed.field("job_run_id"), Some(history_id.as_str()));
            assert_eq!(failed.field("run"), None);
            assert_eq!(failed.field("elapsed_ms"), None);
            assert!(
                !parsed
                    .entries
                    .iter()
                    .any(|entry| entry.field("event") == Some("job_started")
                        && entry.field("job_id") == Some(id.as_str()))
            );
        }
        let caller_run = by_event("caller_run_restored");
        assert_eq!(
            caller_run.field("run"),
            Some(unrelated_run.to_string().as_str())
        );
        assert_eq!(caller_run.field("job_id"), Some("caller-marker"));
        let caller_label = by_event("caller_label_restored");
        assert_eq!(caller_label.field("job"), Some("fixture-caller"));
        assert_eq!(caller_label.field("run"), None);
        assert_eq!(caller_label.field("job_id"), Some("caller-marker"));
    }
}
