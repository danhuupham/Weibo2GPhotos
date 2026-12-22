//! Maintenance job lanes, resource locking, and execution handlers for [`JobRunner`].

use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};

use crate::desktop::types::{
    ActionRespDto, BackendError, JobKind, JobPhase, JobProgressDto, JobStartReq, SyncStartReq,
};
use w2g_core::config_profiles::ScheduledCleanup;
use w2g_core::logging::set_thread_log_job;
use w2g_core::shutdown::GracefulShutdown;
use w2g_db::{ReadOnlyDb, ResetMode, SyncDatabase};
use w2g_gphotos::rpc::client::GPhotosClient;
use w2g_sync::maint::album_split::run_pending_repairs;
use w2g_sync::maint::search_trash::{
    ArchiveTrashSummary, AutoTrashSummary, SearchArchiveSummary, SearchTrashSummary,
    archive_to_trash_pass, auto_trash_pass, restore_trash_pass, search_and_archive_pass,
    search_and_trash_pass,
};
use w2g_sync::maint::set_covers::{
    ExactCoverScope, set_covers_with_stop_and_progress, set_exact_covers_with_client_and_progress,
};
use w2g_sync::maint::set_sort_order::set_sort_order_with_stop;

use crate::desktop::jobs::{
    DesktopJobError, JobRunner, JobSlotTarget, MaintLane, ReservedJobSlot, SpawnJobMeta,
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
    pub(super) result: Option<Result<String, DesktopJobError>>,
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
        work: F,
    ) -> Result<ActionRespDto, BackendError>
    where
        F: FnOnce(
                &Self,
                &Arc<GracefulShutdown>,
                &Arc<Mutex<JobProgressDto>>,
            ) -> Result<String, DesktopJobError>
            + Send
            + 'static,
    {
        let ReservedJobSlot {
            id: job_id,
            started_at,
            shutdown,
            progress,
            spawn_guard,
        } = match self.reserve_slot(
            JobSlotTarget::Maint {
                lane,
                kind: job_kind,
            },
            dry_run,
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
        self.spawn_maint_lane_job(
            lane,
            job_kind,
            dry_run,
            maybe_lock,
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
        ) -> Result<String, DesktopJobError>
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
    ) -> Result<String, DesktopJobError> {
        let settings = self
            .config
            .load_runtime_settings(None, None, None, false, true)
            .map_err(|e| DesktopJobError::Settings(e.message))?;
        let Some(mode) = settings.search_trash.effective_scheduled_cleanup() else {
            return Ok("Scheduled cleanup skipped: no authorized scope.".to_owned());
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
    ) -> Result<String, DesktopJobError> {
        let mut results = Vec::new();
        if mode.includes_search() {
            let search = &sum.search;
            results.push(if let Some(not_completed) = search.not_completed {
                search_apply_stopped_message(
                    "trashed",
                    search.trashed,
                    search.failed,
                    not_completed,
                )
            } else if search.status.is_complete() {
                format!(
                    "Search: {}/{} trashed ({} failed)",
                    search.trashed, search.matched, search.failed
                )
            } else {
                format!(
                    "Search: {}",
                    search
                        .status
                        .no_mutation_message(search.matched, &search.unavailable_collections)
                )
            });
        }
        if mode.includes_archive() {
            let archive = &sum.archive;
            if archive.scan_stopped {
                if !mode.includes_search() {
                    return Err(DesktopJobError::CleanupScanStopped(
                        ArchiveTrashSummary::SCAN_STOPPED_MESSAGE,
                    ));
                }
                results.push(ArchiveTrashSummary::SCAN_STOPPED_MESSAGE.to_owned());
            } else if let Some(message) = archive_apply_stopped_message(archive) {
                results.push(message);
            } else {
                results.push(format!(
                    "Archive: {}/{} trashed ({} failed)",
                    archive.trashed, archive.matched_uploaded, archive.failed
                ));
            }
        }
        let message = results.join("; ");
        if sum.has_failures() {
            return Err(DesktopJobError::Message(format!(
                "Scheduled cleanup did not finish successfully: {message}"
            )));
        }
        Ok(message)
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
    ) -> Result<String, DesktopJobError> {
        self.set_job_progress(progress, JobPhase::AlbumRepair, "Repairing album shards...");
        let gp_auth_data = self.load_gp_auth_data()?;
        let db = SyncDatabase::open(&self.db_path)?;
        let gp_client = GPhotosClient::new(&gp_auth_data, "", "", None)
            .map_err(|err| DesktopJobError::Message(err.to_string()))?;
        let owner = format!("desktop-repair-{}", std::process::id());
        let summary = run_pending_repairs(
            &gp_client,
            &db,
            &owner,
            Some(&shutdown.stop_event),
            8,
            w2g_core::constants::ALBUM_SPLIT_THRESHOLD,
        )?;
        if summary.failed.is_empty() {
            Ok(format!(
                "Repaired {} album(s) ({} processed)",
                summary.completed, summary.processed
            ))
        } else {
            Err(DesktopJobError::Message(format!(
                "Album repair finished with {} failure(s): {}",
                summary.failed.len(),
                summary
                    .failed
                    .iter()
                    .map(|(name, err)| format!("{name}: {err}"))
                    .collect::<Vec<_>>()
                    .join("; ")
            )))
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
    ) -> Result<String, DesktopJobError> {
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
        if summary.has_failures() {
            Err(DesktopJobError::SetCoversFailed)
        } else {
            Ok(format_dry_or_live(
                dry_run,
                || format!("Validated {} album cover(s)", summary.planned.len()),
                || {
                    format!(
                        "Applied {} / Skipped {} / Failed {} of {} album cover(s)",
                        summary.applied.len(),
                        summary.skipped.len(),
                        summary.failed.len(),
                        summary.planned.len()
                    )
                },
            ))
        }
    }

    fn run_set_sort_order_job(
        &self,
        album: Option<&String>,
        dry_run: bool,
        shutdown: &Arc<GracefulShutdown>,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<String, DesktopJobError> {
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
        if summary.has_failures() {
            Err(DesktopJobError::SetSortOrderFailed)
        } else {
            Ok(format_dry_or_live(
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
            ))
        }
    }

    fn run_search_and_trash_job(
        &self,
        dry_run: bool,
        shutdown: &Arc<GracefulShutdown>,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<String, DesktopJobError> {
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
    ) -> Result<String, DesktopJobError> {
        if !sum.status.is_complete() {
            return Err(DesktopJobError::Message(
                sum.status
                    .no_mutation_message(sum.matched, &sum.unavailable_collections),
            ));
        }
        if let Some(not_completed) = sum.not_completed {
            return Err(DesktopJobError::Message(search_apply_stopped_message(
                "trashed",
                sum.trashed,
                sum.failed,
                not_completed,
            )));
        }
        if sum.has_failures() {
            return Err(DesktopJobError::Message(format!(
                "Search-and-trash completed with failures: {} trashed, {} failed (of {} matched)",
                sum.trashed, sum.failed, sum.matched
            )));
        }
        Ok(format_dry_or_live(
            dry_run,
            || {
                format!(
                    "Matched {} item(s) across {} source(s)",
                    sum.matched, sum.sources_checked
                )
            },
            || format!("Trashed {} of {} matched item(s)", sum.trashed, sum.matched),
        ))
    }

    fn run_search_and_archive_job(
        &self,
        dry_run: bool,
        shutdown: &Arc<GracefulShutdown>,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<String, DesktopJobError> {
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
    ) -> Result<String, DesktopJobError> {
        if !sum.status.is_complete() {
            return Err(DesktopJobError::Message(
                sum.status
                    .no_mutation_message(sum.matched, &sum.unavailable_collections),
            ));
        }
        if let Some(not_completed) = sum.not_completed {
            return Err(DesktopJobError::Message(search_apply_stopped_message(
                "archived",
                sum.archived,
                sum.failed,
                not_completed,
            )));
        }
        if sum.has_failures() {
            return Err(DesktopJobError::Message(format!(
                "Search-and-archive completed with failures: {} archived, {} failed (of {} matched)",
                sum.archived, sum.failed, sum.matched
            )));
        }
        Ok(format_dry_or_live(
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
        ))
    }

    fn run_archive_to_trash_job(
        &self,
        dry_run: bool,
        shutdown: &Arc<GracefulShutdown>,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<String, DesktopJobError> {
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
    ) -> Result<String, DesktopJobError> {
        if sum.scan_stopped {
            return Err(DesktopJobError::CleanupScanStopped(
                ArchiveTrashSummary::SCAN_STOPPED_MESSAGE,
            ));
        }
        if let Some(message) = archive_apply_stopped_message(sum) {
            return Err(DesktopJobError::Message(message));
        }
        if sum.has_failures() {
            return Err(DesktopJobError::Message(format!(
                "Archive-to-trash completed with failures: {} trashed, {} failed (of {} uploaded Archive items)",
                sum.trashed, sum.failed, sum.matched_uploaded
            )));
        }
        Ok(format_dry_or_live(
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
        ))
    }

    fn run_restore_trash_job(
        &self,
        keyword: &str,
        dry_run: bool,
        shutdown: &Arc<GracefulShutdown>,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<String, DesktopJobError> {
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
        Ok(format_dry_or_live(
            dry_run,
            || format!("Would restore {restored} photo(s) for '{keyword}'"),
            || format!("Restored {restored} photo(s) for '{keyword}'"),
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
            SyncDatabase::open(&self.db_path)?.reset_account(uid, mode, false)?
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
    ) -> Result<String, DesktopJobError> {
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
            MaintJobReq::CheckDb => self.run_check_db_job(progress),
            MaintJobReq::Vacuum => self.run_vacuum_job(progress),
            MaintJobReq::ResetAccount { uid, wipe, dry_run } => {
                self.run_reset_account_job(uid, *wipe, *dry_run, progress)
            }
        }
    }
}
