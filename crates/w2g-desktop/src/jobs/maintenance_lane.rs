use super::maintenance::MaintJobReq;
use crate::jobs::{
    DesktopJobError, JobCompletion, JobRunner, JobSlotTarget, MaintLane, ReservedJobSlot,
    SpawnJobMeta,
};
use crate::types::{ActionRespDto, BackendError, JobKind, JobPhase, JobProgressDto, JobText};
use std::sync::{Arc, Mutex};
use w2g_core::logging::set_thread_log_job;
use w2g_core::shutdown::GracefulShutdown;
use w2g_platform::lock::{GPHOTOS_MAINT_RESOURCE, ProcessLock, resolve_gphotos_maint_lock_path};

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

impl JobRunner {
    pub(super) fn classify_and_lock_maint_job(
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

    pub(super) fn spawn_maint_lane_job<F>(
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

    pub(super) fn load_gp_auth_data(&self) -> Result<String, DesktopJobError> {
        let store = self.auth.credential_store();
        crate::app_ops::load_gp_auth_data_with_store(store.as_ref()).map_err(|e| {
            DesktopJobError::Message(format!("Failed to load GP_AUTH_DATA credential: {e}"))
        })
    }

    pub(super) fn load_gp_auth_if_live(&self, dry_run: bool) -> Result<String, DesktopJobError> {
        if dry_run {
            Ok(String::new())
        } else {
            self.load_gp_auth_data()
        }
    }

    pub(super) fn set_job_progress(
        &self,
        progress: &Arc<Mutex<JobProgressDto>>,
        phase: JobPhase,
        msg: impl Into<JobText>,
    ) {
        let mut p = w2g_core::lock_mutex(progress);
        p.phase = phase;
        p.set_text(msg);
        drop(p);
        (self.notify_ui)();
    }
}
