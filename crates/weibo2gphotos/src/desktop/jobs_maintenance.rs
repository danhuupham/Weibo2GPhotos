//! Maintenance job lanes, resource locking, and execution handlers for [`JobRunner`].

use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};

use crate::desktop::types::{
    ActionRespDto, BackendError, JobKind, JobOutcomeCounts, JobOutcomeKind, JobPhase,
    JobProgressDto, JobStartReq, SyncStartReq,
};
use w2g_core::config_profiles::ScheduledCleanup;
use w2g_core::logging::set_thread_log_job;
use w2g_core::shutdown::GracefulShutdown;
use w2g_db::{ReadOnlyDb, ResetMode, SyncDatabase};
use w2g_gphotos::rpc::client::GPhotosClient;
use w2g_sync::maint::album_split::{AlbumRepairSummary, run_pending_repairs};
use w2g_sync::maint::search_trash::{
    ArchiveTrashSummary, AutoTrashSummary, SearchArchiveSummary, SearchScanStatus,
    SearchTrashSummary, archive_to_trash_pass, auto_trash_pass, restore_trash_pass,
    search_and_archive_pass, search_and_trash_pass,
};
use w2g_sync::maint::set_covers::{
    ExactCoverScope, SetCoversSummary, set_covers_with_stop_and_progress,
    set_exact_covers_with_client_and_progress,
};
use w2g_sync::maint::set_sort_order::{SetSortOrderSummary, set_sort_order_with_stop};

use crate::desktop::jobs::{
    DesktopJobError, JobCompletion, JobRunner, JobSlotTarget, MaintLane, ReservedJobSlot,
    SpawnJobMeta,
};
use crate::platform::lock::{GPHOTOS_MAINT_RESOURCE, ProcessLock, resolve_gphotos_maint_lock_path};

struct MaintLogJobGuard;

impl MaintLogJobGuard {
    fn enter(job: &str) -> Self {
        set_thread_log_job(Some(job));
        Self
    }
}

impl Drop for MaintLogJobGuard {
    fn drop(&mut self) {
        set_thread_log_job(None);
    }
}

pub(super) struct JobFinishGuard {
    pub(super) runner: Arc<JobRunner>,
    pub(super) job_id: u64,
    pub(super) job_kind: JobKind,
    pub(super) started_at: String,
    pub(super) lock: Option<ProcessLock>,
    pub(super) result: Option<Result<JobCompletion, DesktopJobError>>,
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

const fn log_name_for_job(kind: JobKind) -> &'static str {
    match kind {
        JobKind::Sync => "sync",
        JobKind::SetCovers => "set-covers",
        JobKind::SetSortOrder => "set-sort-order",
        JobKind::SearchAndTrash => "search-and-trash",
        JobKind::SearchAndArchive => "search-and-archive",
        JobKind::ArchiveToTrash => "archive-to-trash",
        JobKind::RestoreTrash => "restore-trash",
        JobKind::CheckDb => "check-db",
        JobKind::Vacuum => "vacuum",
        JobKind::ResetAccount => "reset-account",
        JobKind::AlbumRepair => "album-repair",
    }
}

fn format_dry_or_live(
    dry_run: bool,
    dry_body: impl FnOnce() -> String,
    live: impl FnOnce() -> String,
) -> String {
    if dry_run {
        format!("[dry-run] {}", dry_body())
    } else {
        live()
    }
}

fn search_apply_stopped_message(
    action: &str,
    applied: usize,
    failed: usize,
    not_completed: NonZeroUsize,
) -> String {
    format!(
        "Search apply stopped: {applied} {action}, {failed} failed, {not_completed} not completed."
    )
}

fn archive_apply_stopped_message(sum: &ArchiveTrashSummary) -> Option<String> {
    let not_completed = sum.not_completed?;
    Some(format!(
        "Archive apply stopped: {} of {} trashed, {} failed, {not_completed} not completed.",
        sum.trashed, sum.matched_uploaded, sum.failed
    ))
}

enum CoverJobScope {
    Legacy(Option<String>),
    Exact(ExactCoverScope),
}

enum MaintJobReq {
    SetCovers {
        scope: CoverJobScope,
        dry_run: bool,
        force: bool,
    },
    SetSortOrder {
        album: Option<String>,
        dry_run: bool,
    },
    SearchAndTrash {
        dry_run: bool,
    },
    SearchAndArchive {
        dry_run: bool,
    },
    ArchiveToTrash {
        dry_run: bool,
    },
    RestoreTrash {
        keyword: String,
        dry_run: bool,
    },
    CheckDb,
    Vacuum,
    ResetAccount {
        uid: String,
        wipe: bool,
        dry_run: bool,
    },
}

fn cleanup_result(
    message: String,
    kind: JobOutcomeKind,
    counts: JobOutcomeCounts,
) -> Result<JobCompletion, DesktopJobError> {
    match kind {
        JobOutcomeKind::Completed
        | JobOutcomeKind::NoMatches
        | JobOutcomeKind::NoEligibleSource => Ok(JobCompletion::with_counts(message, kind, counts)),
        _ => Err(DesktopJobError::outcome(message, kind, counts)),
    }
}

fn cleanup_counts(
    applied_live: bool,
    applied: usize,
    matched: usize,
    skipped: Option<usize>,
    failed: usize,
    remaining: Option<NonZeroUsize>,
) -> JobOutcomeCounts {
    JobOutcomeCounts {
        processed: applied_live.then_some(applied as u64),
        skipped: skipped.map(|count| count as u64),
        failed: applied_live.then_some(failed as u64),
        matched: Some(matched as u64),
        remaining: remaining.map(|count| count.get() as u64),
    }
}

const fn search_outcome_kind(
    status: SearchScanStatus,
    sources_checked: usize,
    matched: usize,
    failed: usize,
    remaining: Option<NonZeroUsize>,
) -> JobOutcomeKind {
    match status {
        SearchScanStatus::Stopped => JobOutcomeKind::Cancelled,
        SearchScanStatus::Deferred | SearchScanStatus::Partial => JobOutcomeKind::RateLimited,
        SearchScanStatus::Unavailable => JobOutcomeKind::MissingSource,
        SearchScanStatus::Stalled => JobOutcomeKind::ScanIncomplete,
        SearchScanStatus::Complete if failed > 0 || remaining.is_some() => {
            JobOutcomeKind::ApplyIncomplete
        }
        SearchScanStatus::Complete if matched > 0 => JobOutcomeKind::Completed,
        SearchScanStatus::Complete if sources_checked == 0 => JobOutcomeKind::NoEligibleSource,
        SearchScanStatus::Complete => JobOutcomeKind::NoMatches,
    }
}

const fn search_trash_kind(sum: &SearchTrashSummary) -> JobOutcomeKind {
    search_outcome_kind(
        sum.status,
        sum.sources_checked,
        sum.matched,
        sum.failed,
        sum.not_completed,
    )
}

const fn archive_trash_kind(sum: &ArchiveTrashSummary) -> JobOutcomeKind {
    if sum.scan_stopped {
        JobOutcomeKind::Cancelled
    } else if sum.has_failures() {
        JobOutcomeKind::ApplyIncomplete
    } else if sum.matched_uploaded == 0 {
        JobOutcomeKind::NoMatches
    } else {
        JobOutcomeKind::Completed
    }
}

const fn scheduled_both_kind(
    search: JobOutcomeKind,
    archive: JobOutcomeKind,
    applied: bool,
) -> JobOutcomeKind {
    use JobOutcomeKind::{ApplyIncomplete, Cancelled, Completed, NoEligibleSource, NoMatches};
    match (search, archive) {
        (ApplyIncomplete, _) | (_, ApplyIncomplete) => ApplyIncomplete,
        (Completed, Completed | NoMatches) | (NoMatches, Completed) => Completed,
        (NoMatches, NoMatches) => NoMatches,
        (NoEligibleSource, NoMatches) => NoEligibleSource,
        _ if applied => ApplyIncomplete,
        (Cancelled | NoMatches | NoEligibleSource, Cancelled) => Cancelled,
        (Completed, Cancelled) | (Cancelled, Completed | NoMatches) => {
            JobOutcomeKind::ScanIncomplete
        }
        _ => search,
    }
}

fn search_trash_summary(sum: &SearchTrashSummary, dry_run: bool) -> String {
    if !sum.status.is_complete() {
        return sum
            .status
            .no_mutation_message(sum.matched, &sum.unavailable_collections);
    }
    if let Some(not_completed) = sum.not_completed {
        return search_apply_stopped_message("trashed", sum.trashed, sum.failed, not_completed);
    }
    if sum.has_failures() {
        return format!(
            "Search-and-trash completed with failures: {} trashed, {} failed (of {} matched)",
            sum.trashed, sum.failed, sum.matched
        );
    }
    if sum.sources_checked == 0 && sum.matched == 0 {
        return "No eligible search source was checked.".to_owned();
    }
    format_dry_or_live(
        dry_run,
        || {
            format!(
                "Matched {} item(s) across {} source(s)",
                sum.matched, sum.sources_checked
            )
        },
        || format!("Trashed {} of {} matched item(s)", sum.trashed, sum.matched),
    )
}

fn search_archive_summary(sum: &SearchArchiveSummary, dry_run: bool) -> String {
    if !sum.status.is_complete() {
        return sum
            .status
            .no_mutation_message(sum.matched, &sum.unavailable_collections);
    }
    if let Some(not_completed) = sum.not_completed {
        return search_apply_stopped_message("archived", sum.archived, sum.failed, not_completed);
    }
    if sum.has_failures() {
        return format!(
            "Search-and-archive completed with failures: {} archived, {} failed (of {} matched)",
            sum.archived, sum.failed, sum.matched
        );
    }
    if sum.sources_checked == 0 && sum.matched == 0 {
        return "No eligible search source was checked.".to_owned();
    }
    format_dry_or_live(
        dry_run,
        || {
            format!(
                "Matched {} unarchived item(s) across {} source(s)",
                sum.matched, sum.sources_checked
            )
        },
        || {
            format!(
                "Archived {} of {} matched item(s)",
                sum.archived, sum.matched
            )
        },
    )
}

fn archive_trash_summary(sum: &ArchiveTrashSummary, dry_run: bool) -> String {
    if sum.scan_stopped {
        return ArchiveTrashSummary::SCAN_STOPPED_MESSAGE.to_owned();
    }
    if let Some(message) = archive_apply_stopped_message(sum) {
        return message;
    }
    if sum.has_failures() {
        return format!(
            "Archive-to-trash completed with failures: {} trashed, {} failed (of {} uploaded Archive items)",
            sum.trashed, sum.failed, sum.matched_uploaded
        );
    }
    format_dry_or_live(
        dry_run,
        || {
            format!(
                "Would trash {} uploaded item(s) from {} Archive item(s)",
                sum.matched_uploaded, sum.archived_remote
            )
        },
        || {
            format!(
                "Trashed {} of {} uploaded Archive item(s) ({} total remote)",
                sum.trashed, sum.matched_uploaded, sum.archived_remote
            )
        },
    )
}

impl JobRunner {
    fn classify_and_lock_maint_job(
        &self,
        req: &MaintJobReq,
        job_kind: JobKind,
    ) -> Result<(MaintLane, Option<ProcessLock>), BackendError> {
        if matches!(job_kind, JobKind::Vacuum | JobKind::ResetAccount) && !self.db_path.is_file() {
            return Err(BackendError::not_found(format!(
                "Database not found at {}",
                self.db_path.display()
            )));
        }

        let (lane, maybe_lock) = match req {
            MaintJobReq::Vacuum
            | MaintJobReq::ResetAccount {
                wipe: true,
                dry_run: false,
                ..
            } => (
                MaintLane::ExclusiveDb,
                Some(ProcessLock::new(self.config.lock_path_default())),
            ),
            MaintJobReq::ResetAccount { wipe: false, .. }
            | MaintJobReq::ResetAccount {
                wipe: true,
                dry_run: true,
                ..
            } => (MaintLane::ResetDiscovery, None),
            MaintJobReq::SearchAndTrash { dry_run: false }
            | MaintJobReq::SearchAndArchive { dry_run: false } => (
                MaintLane::GphotosSearch,
                Some(ProcessLock::for_resource(
                    resolve_gphotos_maint_lock_path(&self.app_home),
                    GPHOTOS_MAINT_RESOURCE,
                )),
            ),
            MaintJobReq::SearchAndTrash { dry_run: true }
            | MaintJobReq::SearchAndArchive { dry_run: true } => (MaintLane::SearchDryRun, None),
            MaintJobReq::ArchiveToTrash { dry_run: false }
            | MaintJobReq::RestoreTrash { dry_run: false, .. }
            | MaintJobReq::SetCovers { dry_run: false, .. }
            | MaintJobReq::SetSortOrder { dry_run: false, .. } => {
                let lane = match req {
                    MaintJobReq::ArchiveToTrash { .. } => MaintLane::ArchiveTrash,
                    MaintJobReq::RestoreTrash { .. } => MaintLane::RestoreTrash,
                    MaintJobReq::SetCovers { .. } => MaintLane::SetCovers,
                    _ => MaintLane::SetSortOrder,
                };
                (
                    lane,
                    Some(ProcessLock::for_resource(
                        resolve_gphotos_maint_lock_path(&self.app_home),
                        GPHOTOS_MAINT_RESOURCE,
                    )),
                )
            }
            MaintJobReq::ArchiveToTrash { dry_run: true } => (MaintLane::ArchiveTrash, None),
            MaintJobReq::RestoreTrash { dry_run: true, .. } => (MaintLane::RestoreTrash, None),
            MaintJobReq::SetCovers { dry_run: true, .. } => (MaintLane::SetCovers, None),
            MaintJobReq::SetSortOrder { dry_run: true, .. } => (MaintLane::SetSortOrder, None),
            MaintJobReq::CheckDb => (MaintLane::CheckDb, None),
        };

        if let Some(mut lock) = maybe_lock {
            lock.acquire()
                .map_err(|e| BackendError::conflict(e.to_string()))?;
            Ok((lane, Some(lock)))
        } else {
            Ok((lane, None))
        }
    }

    fn spawn_maint_lane_job<F>(
        self: &Arc<Self>,
        lane: MaintLane,
        job_kind: JobKind,
        dry_run: bool,
        mut maybe_lock: Option<ProcessLock>,
        album: Option<String>,
        work: F,
    ) -> Result<ActionRespDto, BackendError>
    where
        F: FnOnce(
                &Self,
                &Arc<GracefulShutdown>,
                &Arc<Mutex<JobProgressDto>>,
            ) -> Result<JobCompletion, DesktopJobError>
            + Send
            + 'static,
    {
        let ReservedJobSlot {
            id: job_id,
            started_at,
            shutdown,
            progress,
            spawn_guard,
        } = match self.reserve_slot_with_scope(
            JobSlotTarget::Maint {
                lane,
                kind: job_kind,
            },
            dry_run,
            album,
        ) {
            Ok(slot) => slot,
            Err(err) => {
                if let Some(ref mut l) = maybe_lock {
                    l.release();
                }
                return Err(err);
            }
        };

        self.spawn_job(
            SpawnJobMeta {
                thread_name: "w2g-desktop-job",
                err_kind: "job",
                job_id,
                job_kind,
                started_at,
                spawn_guard,
            },
            maybe_lock,
            move |runner| {
                let _job_log = MaintLogJobGuard::enter(log_name_for_job(job_kind));
                work(runner, &shutdown, &progress)
            },
        )?;

        Ok(ActionRespDto {
            ok: true,
            message: format!("Started {}", job_kind.display_label()),
        })
    }

    pub(crate) fn start_job(
        self: &Arc<Self>,
        req: JobStartReq,
    ) -> Result<ActionRespDto, BackendError> {
        let job_kind = req.kind();
        let dry_run = req.is_dry_run();
        let maint_req = match req {
            JobStartReq::Sync { album, dry_run } => {
                return self.start_sync(&SyncStartReq {
                    album,
                    uids: None,
                    wall_pages: None,
                    dry_run,
                });
            }
            JobStartReq::SetCovers {
                album,
                dry_run,
                force,
            } => MaintJobReq::SetCovers {
                scope: CoverJobScope::Legacy(album),
                dry_run,
                force,
            },
            JobStartReq::SetSortOrder { album, dry_run } => {
                MaintJobReq::SetSortOrder { album, dry_run }
            }
            JobStartReq::SearchAndTrash { dry_run } => MaintJobReq::SearchAndTrash { dry_run },
            JobStartReq::SearchAndArchive { dry_run } => MaintJobReq::SearchAndArchive { dry_run },
            JobStartReq::ArchiveToTrash { dry_run } => MaintJobReq::ArchiveToTrash { dry_run },
            JobStartReq::RestoreTrash { keyword, dry_run } => {
                MaintJobReq::RestoreTrash { keyword, dry_run }
            }
            JobStartReq::CheckDb => MaintJobReq::CheckDb,
            JobStartReq::Vacuum => MaintJobReq::Vacuum,
            JobStartReq::ResetAccount { uid, wipe, dry_run } => {
                MaintJobReq::ResetAccount { uid, wipe, dry_run }
            }
        };

        self.start_maintenance_job(maint_req, job_kind, dry_run)
    }

    pub(crate) fn start_exact_cover_job(
        self: &Arc<Self>,
        scope: ExactCoverScope,
        dry_run: bool,
        force: bool,
    ) -> Result<ActionRespDto, BackendError> {
        self.start_maintenance_job(
            MaintJobReq::SetCovers {
                scope: CoverJobScope::Exact(scope),
                dry_run,
                force,
            },
            JobKind::SetCovers,
            dry_run,
        )
    }

    fn start_maintenance_job(
        self: &Arc<Self>,
        maint_req: MaintJobReq,
        job_kind: JobKind,
        dry_run: bool,
    ) -> Result<ActionRespDto, BackendError> {
        // Keep Sync/Watch from changing tracked ownership between the scope check and the RPC.
        // Acquire the DB lock before the maintenance lock, as for scheduled cleanup.
        let db_run = matches!(
            maint_req,
            MaintJobReq::SearchAndTrash { dry_run: false }
                | MaintJobReq::SearchAndArchive { dry_run: false }
                | MaintJobReq::SetCovers {
                    scope: CoverJobScope::Exact(_),
                    dry_run: false,
                    ..
                }
        )
        .then(|| self.config.acquire_run_lock())
        .transpose()?;
        let (lane, maybe_lock) = self.classify_and_lock_maint_job(&maint_req, job_kind)?;
        let album = match &maint_req {
            MaintJobReq::SetCovers {
                scope: CoverJobScope::Exact(scope),
                ..
            } => Some(match scope {
                ExactCoverScope::LogicalAlbum { name, .. }
                | ExactCoverScope::Pinned { title: name, .. } => name.clone(),
                ExactCoverScope::Collection {
                    name, start_year, ..
                } => format!("{name} ({start_year})"),
            }),
            MaintJobReq::SetCovers {
                scope: CoverJobScope::Legacy(album),
                ..
            }
            | MaintJobReq::SetSortOrder { album, .. } => album.clone(),
            _ => None,
        };
        self.spawn_maint_lane_job(
            lane,
            job_kind,
            dry_run,
            maybe_lock,
            album,
            move |runner, shutdown, progress| {
                let _db_run = db_run;
                runner.execute_maintenance_job(&maint_req, shutdown, progress)
            },
        )
    }

    pub(crate) fn start_auto_trash(self: &Arc<Self>) -> Result<ActionRespDto, BackendError> {
        self.start_guarded_gphotos_job(JobKind::SearchAndTrash, Self::run_auto_trash_job)
    }

    pub(super) fn start_guarded_gphotos_job(
        self: &Arc<Self>,
        kind: JobKind,
        work: impl FnOnce(
            &Self,
            &Arc<GracefulShutdown>,
            &Arc<Mutex<JobProgressDto>>,
        ) -> Result<JobCompletion, DesktopJobError>
        + Send
        + 'static,
    ) -> Result<ActionRespDto, BackendError> {
        // Match the CLI's DB-then-maintenance order. Sync/Watch hold the same DB lock
        // from preparing the destination through attach, so repair cannot re-route an item.
        let db_run = self.config.acquire_run_lock()?;
        let mut lock = ProcessLock::for_resource(
            resolve_gphotos_maint_lock_path(&self.app_home),
            GPHOTOS_MAINT_RESOURCE,
        );
        lock.acquire()
            .map_err(|e| BackendError::conflict(e.to_string()))?;
        self.spawn_maint_lane_job(
            MaintLane::GphotosSearch,
            kind,
            false,
            Some(lock),
            None,
            move |runner, shutdown, progress| {
                let _db_run = db_run;
                work(runner, shutdown, progress)
            },
        )
    }

    fn run_auto_trash_job(
        &self,
        shutdown: &Arc<GracefulShutdown>,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<JobCompletion, DesktopJobError> {
        let settings = self
            .config
            .load_runtime_settings(None, None, None, false, true)
            .map_err(|e| DesktopJobError::Settings(e.message))?;
        let Some(mode) = settings.search_trash.effective_scheduled_cleanup() else {
            return Ok(JobCompletion::with_counts(
                "Scheduled cleanup skipped: no authorized scope.".to_owned(),
                JobOutcomeKind::NoEligibleSource,
                JobOutcomeCounts::default(),
            ));
        };
        let phase = if mode.includes_search() {
            JobPhase::SearchAndTrash
        } else {
            JobPhase::ArchiveToTrash
        };
        self.set_job_progress(progress, phase, "Running authorized scheduled cleanup...");
        let sum = auto_trash_pass(&settings, &self.db_path, None, Some(&shutdown.stop_event))?;
        Self::auto_trash_job_result(&sum, mode)
    }

    pub(super) fn auto_trash_job_result(
        sum: &AutoTrashSummary,
        mode: ScheduledCleanup,
    ) -> Result<JobCompletion, DesktopJobError> {
        let search = &sum.search;
        let archive = &sum.archive;
        match mode {
            ScheduledCleanup::SearchAndTrash => Self::search_trash_job_result(search, false),
            ScheduledCleanup::ArchiveToTrash => Self::archive_trash_job_result(archive, false),
            ScheduledCleanup::Both => {
                let search_kind = search_trash_kind(search);
                let archive_kind = archive_trash_kind(archive);
                let kind = scheduled_both_kind(
                    search_kind,
                    archive_kind,
                    search.trashed > 0 || archive.trashed > 0,
                );
                let message = format!(
                    "Search: {}; Archive: {}",
                    search_trash_summary(search, false),
                    archive_trash_summary(archive, false)
                );
                // Passes may intersect and an incomplete scan has no reliable denominator.
                cleanup_result(message, kind, JobOutcomeCounts::default())
            }
        }
    }

    /// Whether any album repair job is currently due (scheduled drain check).
    pub(crate) fn has_due_repairs(&self) -> bool {
        if !self.db_path.is_file() {
            return false;
        }
        match SyncDatabase::open(&self.db_path) {
            Ok(db) => db.repair_jobs.list_due(1).is_ok_and(|due| !due.is_empty()),
            Err(_) => false,
        }
    }

    pub(crate) fn start_repair_job(self: &Arc<Self>) -> Result<ActionRespDto, BackendError> {
        self.start_guarded_gphotos_job(JobKind::AlbumRepair, Self::run_repair_job)
    }

    fn run_repair_job(
        &self,
        shutdown: &Arc<GracefulShutdown>,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<JobCompletion, DesktopJobError> {
        self.set_job_progress(progress, JobPhase::AlbumRepair, "Repairing album shards...");
        let gp_auth_data = self.load_gp_auth_data()?;
        let db = SyncDatabase::open(&self.db_path)?;
        let gp_client = GPhotosClient::new(&gp_auth_data, "", "", None)
            .map_err(w2g_sync::maint::MaintError::from)?;
        let owner = format!("desktop-repair-{}", std::process::id());
        let summary = run_pending_repairs(
            &gp_client,
            &db,
            &owner,
            Some(&shutdown.stop_event),
            8,
            w2g_core::constants::ALBUM_SPLIT_THRESHOLD,
        )?;
        Self::repair_job_result(&summary)
    }

    fn repair_job_result(summary: &AlbumRepairSummary) -> Result<JobCompletion, DesktopJobError> {
        let failed = summary.failed.len();
        let counts = JobOutcomeCounts {
            processed: Some(summary.processed as u64),
            failed: Some(failed as u64),
            ..Default::default()
        };
        if summary.stopped && failed == 0 {
            return Err(DesktopJobError::outcome(
                format!(
                    "Album repair stopped before claiming more work ({} completed).",
                    summary.completed
                ),
                JobOutcomeKind::Interrupted,
                counts,
            ));
        }
        if failed == 0 {
            Ok(JobCompletion::with_counts(
                format!(
                    "Repaired {} album(s) ({} processed)",
                    summary.completed, summary.processed
                ),
                JobOutcomeKind::Completed,
                counts,
            ))
        } else {
            let errors = summary
                .failed
                .iter()
                .map(|(name, err)| format!("{name}: {err}"))
                .collect::<Vec<_>>()
                .join("; ");
            let status = if summary.stopped {
                "stopped"
            } else {
                "finished"
            };
            Err(DesktopJobError::outcome(
                format!("Album repair {status} with {failed} failure(s): {errors}"),
                JobOutcomeKind::ApplyIncomplete,
                counts,
            ))
        }
    }

    fn load_gp_auth_data(&self) -> Result<String, DesktopJobError> {
        let store = self.auth.credential_store();
        crate::app_ops::load_gp_auth_data_with_store(store.as_ref()).map_err(|e| {
            DesktopJobError::Message(format!("Failed to load GP_AUTH_DATA credential: {e}"))
        })
    }

    fn load_gp_auth_if_live(&self, dry_run: bool) -> Result<String, DesktopJobError> {
        if dry_run {
            Ok(String::new())
        } else {
            self.load_gp_auth_data()
        }
    }

    fn set_job_progress(&self, progress: &Arc<Mutex<JobProgressDto>>, phase: JobPhase, msg: &str) {
        let mut p = w2g_core::lock_mutex(progress);
        p.phase = phase;
        msg.clone_into(&mut p.message);
        drop(p);
        (self.notify_ui)();
    }

    fn run_set_covers_job(
        &self,
        scope: &CoverJobScope,
        dry_run: bool,
        force: bool,
        shutdown: &Arc<GracefulShutdown>,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<JobCompletion, DesktopJobError> {
        self.set_job_progress(
            progress,
            JobPhase::SetCovers,
            "Applying selected album covers...",
        );
        let gp_auth_data = self.load_gp_auth_if_live(dry_run)?;
        let progress_report = {
            let progress = Arc::clone(progress);
            let notify_ui = Arc::clone(&self.notify_ui);
            move |done: usize, total: usize, album_title: &str| {
                let mut dto = w2g_core::lock_mutex(&progress);
                dto.phase = JobPhase::SetCovers;
                dto.message = format!("Applying covers ({done}/{total}): {album_title}");
                drop(dto);
                notify_ui();
            }
        };
        let summary = match scope {
            CoverJobScope::Legacy(album) => set_covers_with_stop_and_progress(
                &gp_auth_data,
                &self.db_path,
                album.as_slice(),
                dry_run,
                Some(&shutdown.stop_event),
                force,
                Some(&progress_report),
            ),
            CoverJobScope::Exact(scope) => set_exact_covers_with_client_and_progress(
                &self.db_path,
                scope,
                dry_run,
                None,
                &gp_auth_data,
                true,
                Some(&shutdown.stop_event),
                force,
                Some(&progress_report),
            ),
        }?;
        Self::cover_job_result(&summary, dry_run)
    }

    pub(super) fn cover_job_result(
        summary: &SetCoversSummary,
        dry_run: bool,
    ) -> Result<JobCompletion, DesktopJobError> {
        let failed = summary.failed.len() + summary.unresolved.len();
        let counts = JobOutcomeCounts {
            processed: (!dry_run).then_some(summary.applied.len() as u64),
            skipped: Some(summary.skipped.len() as u64),
            failed: (!summary.no_matching_albums).then_some(failed as u64),
            ..Default::default()
        };
        let kind = if summary.no_matching_albums {
            JobOutcomeKind::MissingSource
        } else if summary.has_failures() && dry_run {
            JobOutcomeKind::ScanIncomplete
        } else if summary.has_failures() {
            JobOutcomeKind::ApplyIncomplete
        } else {
            JobOutcomeKind::Completed
        };
        let message = if summary.no_matching_albums {
            "No matching albums were available for the cover update.".to_owned()
        } else {
            format_dry_or_live(
                dry_run,
                || {
                    format!(
                        "Validated {} album cover(s); {failed} not resolved.",
                        summary.planned.len()
                    )
                },
                || {
                    format!(
                        "Applied {} album cover(s); {} skipped, {failed} failed or unresolved.",
                        summary.applied.len(),
                        summary.skipped.len()
                    )
                },
            )
        };
        cleanup_result(message, kind, counts)
    }

    fn run_set_sort_order_job(
        &self,
        album: Option<&String>,
        dry_run: bool,
        shutdown: &Arc<GracefulShutdown>,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<JobCompletion, DesktopJobError> {
        self.set_job_progress(
            progress,
            JobPhase::SetSortOrder,
            "Setting albums to Newest first...",
        );
        let gp_auth_data = self.load_gp_auth_if_live(dry_run)?;
        let albums: Vec<String> = album.cloned().into_iter().collect();
        let summary = set_sort_order_with_stop(
            &gp_auth_data,
            &self.db_path,
            &albums,
            dry_run,
            Some(&shutdown.stop_event),
        )?;
        Self::sort_order_job_result(&summary, dry_run)
    }

    pub(super) fn sort_order_job_result(
        summary: &SetSortOrderSummary,
        dry_run: bool,
    ) -> Result<JobCompletion, DesktopJobError> {
        let failed = summary.failed.len() + summary.missing_album_ids.len();
        let counts = JobOutcomeCounts {
            processed: (!dry_run).then_some(summary.updated.len() as u64),
            failed: Some(failed as u64),
            ..Default::default()
        };
        let kind = if summary.targets.is_empty() && !summary.missing_album_ids.is_empty() {
            JobOutcomeKind::MissingSource
        } else if summary.has_failures() && dry_run {
            JobOutcomeKind::ScanIncomplete
        } else if summary.has_failures() {
            JobOutcomeKind::ApplyIncomplete
        } else {
            JobOutcomeKind::Completed
        };
        let message = format_dry_or_live(
            dry_run,
            || {
                format!(
                    "Validated sort order for {} album(s)",
                    summary.targets.len()
                )
            },
            || {
                format!(
                    "Updated sort order for {} of {} album(s)",
                    summary.updated.len(),
                    summary.targets.len()
                )
            },
        );
        let message = if failed == 0 {
            message
        } else {
            format!("{message}; {failed} missing or failed.")
        };
        cleanup_result(message, kind, counts)
    }

    fn run_search_and_trash_job(
        &self,
        dry_run: bool,
        shutdown: &Arc<GracefulShutdown>,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<JobCompletion, DesktopJobError> {
        self.set_job_progress(
            progress,
            JobPhase::SearchAndTrash,
            "Searching Google Photos matches...",
        );
        let settings = self
            .config
            .load_runtime_settings(None, None, None, dry_run, true)
            .map_err(|e| DesktopJobError::Settings(e.message))?;
        let sum = search_and_trash_pass(
            &settings,
            &self.db_path,
            None,
            dry_run,
            Some(&shutdown.stop_event),
        )?;
        Self::search_trash_job_result(&sum, dry_run)
    }

    pub(super) fn search_trash_job_result(
        sum: &SearchTrashSummary,
        dry_run: bool,
    ) -> Result<JobCompletion, DesktopJobError> {
        cleanup_result(
            search_trash_summary(sum, dry_run),
            search_trash_kind(sum),
            cleanup_counts(
                sum.status.is_complete() && !dry_run,
                sum.trashed,
                sum.matched,
                Some(sum.skipped_excluded),
                sum.failed,
                sum.not_completed,
            ),
        )
    }

    fn run_search_and_archive_job(
        &self,
        dry_run: bool,
        shutdown: &Arc<GracefulShutdown>,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<JobCompletion, DesktopJobError> {
        self.set_job_progress(
            progress,
            JobPhase::SearchAndArchive,
            "Searching Google Photos matches to archive...",
        );
        let settings = self
            .config
            .load_runtime_settings(None, None, None, dry_run, true)
            .map_err(|e| DesktopJobError::Settings(e.message))?;
        let sum = search_and_archive_pass(
            &settings,
            &self.db_path,
            None,
            dry_run,
            Some(&shutdown.stop_event),
        )?;
        Self::search_archive_job_result(&sum, dry_run)
    }

    pub(super) fn search_archive_job_result(
        sum: &SearchArchiveSummary,
        dry_run: bool,
    ) -> Result<JobCompletion, DesktopJobError> {
        cleanup_result(
            search_archive_summary(sum, dry_run),
            search_outcome_kind(
                sum.status,
                sum.sources_checked,
                sum.matched,
                sum.failed,
                sum.not_completed,
            ),
            cleanup_counts(
                sum.status.is_complete() && !dry_run,
                sum.archived,
                sum.matched,
                Some(sum.skipped_excluded),
                sum.failed,
                sum.not_completed,
            ),
        )
    }

    fn run_archive_to_trash_job(
        &self,
        dry_run: bool,
        shutdown: &Arc<GracefulShutdown>,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<JobCompletion, DesktopJobError> {
        self.set_job_progress(
            progress,
            JobPhase::ArchiveToTrash,
            "Listing Google Photos Archive items to trash...",
        );
        let gp_auth_data = self.load_gp_auth_data()?;
        let sum = archive_to_trash_pass(
            &gp_auth_data,
            &self.db_path,
            None,
            dry_run,
            Some(&shutdown.stop_event),
        )?;
        Self::archive_trash_job_result(&sum, dry_run)
    }

    pub(super) fn archive_trash_job_result(
        sum: &ArchiveTrashSummary,
        dry_run: bool,
    ) -> Result<JobCompletion, DesktopJobError> {
        let counts = if sum.scan_stopped {
            JobOutcomeCounts::default()
        } else {
            cleanup_counts(
                !dry_run,
                sum.trashed,
                sum.matched_uploaded,
                None,
                sum.failed,
                sum.not_completed,
            )
        };
        cleanup_result(
            archive_trash_summary(sum, dry_run),
            archive_trash_kind(sum),
            counts,
        )
    }

    fn run_restore_trash_job(
        &self,
        keyword: &str,
        dry_run: bool,
        shutdown: &Arc<GracefulShutdown>,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<JobCompletion, DesktopJobError> {
        let keyword = keyword.trim();
        if keyword.is_empty() {
            return Err(DesktopJobError::MissingArg(
                "Keyword is required for restore_trash",
            ));
        }
        self.set_job_progress(
            progress,
            JobPhase::RestoreTrash,
            &format!("Restoring items for '{keyword}'..."),
        );
        let gp_auth_data = self.load_gp_auth_if_live(dry_run)?;
        let restored = restore_trash_pass(
            &gp_auth_data,
            &self.db_path,
            None,
            keyword,
            dry_run,
            Some(&shutdown.stop_event),
        )?;
        let kind = if restored == 0 {
            JobOutcomeKind::NoMatches
        } else {
            JobOutcomeKind::Completed
        };
        let counts = JobOutcomeCounts {
            processed: (!dry_run).then_some(restored as u64),
            matched: dry_run.then_some(restored as u64),
            failed: Some(0),
            ..Default::default()
        };
        Ok(JobCompletion::with_counts(
            format_dry_or_live(
                dry_run,
                || format!("Would restore {restored} photo(s) for '{keyword}'"),
                || format!("Restored {restored} photo(s) for '{keyword}'"),
            ),
            kind,
            counts,
        ))
    }

    fn run_check_db_job(
        &self,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<String, DesktopJobError> {
        self.set_job_progress(
            progress,
            JobPhase::CheckDb,
            "Checking SQLite integrity and consistency...",
        );
        let db = ReadOnlyDb::open(&self.db_path)?;
        let ok = db.check_integrity()?;
        let issues = db.check_consistency()?;
        if ok && issues.is_empty() {
            Ok("Database integrity & consistency OK".to_owned())
        } else {
            let mut msgs = Vec::new();
            if !ok {
                msgs.push("SQLite integrity verification failed".to_owned());
            }
            msgs.extend(issues);
            Err(DesktopJobError::DbIntegrityFailed(msgs.join("; ")))
        }
    }

    fn run_vacuum_job(
        &self,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<String, DesktopJobError> {
        if !self.db_path.is_file() {
            return Err(DesktopJobError::DbNotFound(self.db_path.clone()));
        }
        self.set_job_progress(progress, JobPhase::Vacuum, "Compacting state.sqlite3...");
        let db = SyncDatabase::open(&self.db_path)?;
        db.vacuum()?;
        Ok("Compacted and optimized state.sqlite3".to_owned())
    }

    fn run_reset_account_job(
        &self,
        uid: &str,
        wipe: bool,
        dry_run: bool,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<String, DesktopJobError> {
        if !self.db_path.is_file() {
            return Err(DesktopJobError::DbNotFound(self.db_path.clone()));
        }
        let uid = uid.trim();
        if uid.is_empty() {
            return Err(DesktopJobError::MissingArg(
                "UID is required for reset_account",
            ));
        }
        let mode = if wipe {
            ResetMode::Wipe
        } else {
            ResetMode::Discovery
        };
        self.set_job_progress(
            progress,
            JobPhase::ResetAccount,
            &format!("Resetting UID {uid}..."),
        );
        let outcome = if dry_run {
            ReadOnlyDb::open(&self.db_path)?.preview_reset_account(uid, mode)?
        } else {
            SyncDatabase::open_existing(&self.db_path)?.reset_account(uid, mode, false)?
        };
        Ok(format_dry_or_live(
            dry_run,
            || {
                format!(
                    "Preview reset {:?} for {} ({})",
                    outcome.mode, outcome.uid, outcome.summary.screen_name
                )
            },
            || {
                format!(
                    "Reset {:?} for {} ({})",
                    outcome.mode, outcome.uid, outcome.summary.screen_name
                )
            },
        ))
    }

    fn execute_maintenance_job(
        &self,
        req: &MaintJobReq,
        shutdown: &Arc<GracefulShutdown>,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<JobCompletion, DesktopJobError> {
        match req {
            MaintJobReq::SetCovers {
                scope,
                dry_run,
                force,
            } => self.run_set_covers_job(scope, *dry_run, *force, shutdown, progress),
            MaintJobReq::SetSortOrder { album, dry_run } => {
                self.run_set_sort_order_job(album.as_ref(), *dry_run, shutdown, progress)
            }
            MaintJobReq::SearchAndTrash { dry_run } => {
                self.run_search_and_trash_job(*dry_run, shutdown, progress)
            }
            MaintJobReq::SearchAndArchive { dry_run } => {
                self.run_search_and_archive_job(*dry_run, shutdown, progress)
            }
            MaintJobReq::ArchiveToTrash { dry_run } => {
                self.run_archive_to_trash_job(*dry_run, shutdown, progress)
            }
            MaintJobReq::RestoreTrash { keyword, dry_run } => {
                self.run_restore_trash_job(keyword, *dry_run, shutdown, progress)
            }
            MaintJobReq::CheckDb => self.run_check_db_job(progress).map(JobCompletion::from),
            MaintJobReq::Vacuum => self.run_vacuum_job(progress).map(JobCompletion::from),
            MaintJobReq::ResetAccount { uid, wipe, dry_run } => self
                .run_reset_account_job(uid, *wipe, *dry_run, progress)
                .map(JobCompletion::from),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AlbumRepairSummary, DesktopJobError, JobOutcomeKind, JobRunner};

    #[test]
    fn repair_stop_does_not_hide_a_persisted_failure() {
        let mut summary = AlbumRepairSummary {
            stopped: true,
            processed: 2,
            completed: 1,
            failed: vec![(
                "fixture album".to_owned(),
                "invalid destination binding".to_owned(),
            )],
            ..AlbumRepairSummary::default()
        };
        let Err(DesktopJobError::Outcome {
            summary: message,
            details,
        }) = JobRunner::repair_job_result(&summary)
        else {
            panic!("a failed repair must not be reported as completed");
        };
        assert_eq!(details.kind, JobOutcomeKind::ApplyIncomplete);
        assert_eq!(
            (details.counts.processed, details.counts.failed),
            (Some(2), Some(1))
        );
        assert!(message.contains("stopped with 1 failure(s)"));
        assert!(message.contains("invalid destination binding"));

        summary.failed.clear();
        summary.processed = 1;
        let Err(DesktopJobError::Outcome { details, .. }) = JobRunner::repair_job_result(&summary)
        else {
            panic!("a clean repair stop must not be reported as completed");
        };
        assert_eq!(details.kind, JobOutcomeKind::Interrupted);
        assert_eq!(
            (details.counts.processed, details.counts.failed),
            (Some(1), Some(0))
        );
    }
}
