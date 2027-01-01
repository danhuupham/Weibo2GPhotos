use super::{JobAppStateSnapshot, JobRunner};
use crate::jobs::sync::sync_progress_from_trackers;
use crate::scheduler::{ActiveSlots, LaneOccupancy};
use crate::types::{ActiveJobDto, JobKind, JobPhase, JobProgressDto, LastJobOutcomeDto};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use w2g_core::shutdown::GracefulShutdown;
use w2g_platform::lock::{GPHOTOS_MAINT_RESOURCE, ProcessLock, resolve_gphotos_maint_lock_path};
use w2g_sync::progress::counters::{BatchProgress, RunActivity};

pub(super) struct SpawnReservation {
    runner: Option<Arc<JobRunner>>,
}

impl SpawnReservation {
    pub(super) fn new(runner: Arc<JobRunner>) -> Self {
        Self {
            runner: Some(runner),
        }
    }

    pub(super) fn finish(mut self) {
        if let Some(runner) = self.runner.take() {
            let mut state = w2g_core::lock_mutex(&runner.state);
            state.spawning_jobs = state.spawning_jobs.saturating_sub(1);
            if state.spawning_jobs == 0 {
                runner.spawn_cv.notify_all();
            }
        }
    }
}

impl Drop for SpawnReservation {
    fn drop(&mut self) {
        if let Some(runner) = self.runner.take()
            && let Ok(mut state) = runner.state.lock()
        {
            state.spawning_jobs = state.spawning_jobs.saturating_sub(1);
            if state.spawning_jobs == 0 {
                runner.spawn_cv.notify_all();
            }
        }
    }
}

pub(super) struct ReservedJobSlot {
    pub(super) id: u64,
    pub(super) started_at: String,
    pub(super) shutdown: Arc<GracefulShutdown>,
    pub(super) progress: Arc<Mutex<JobProgressDto>>,
    pub(super) spawn_guard: SpawnReservation,
}

pub(super) enum JobSlotTarget {
    Sync {
        batch_progress: BatchProgress,
        activity: RunActivity,
    },
    Maint {
        lane: MaintLane,
        kind: JobKind,
    },
}

pub(super) struct SpawnJobMeta {
    pub(super) thread_name: &'static str,
    pub(super) err_kind: &'static str,
    pub(super) job_id: u64,
    pub(super) job_kind: JobKind,
    pub(super) started_at: String,
    pub(super) spawn_guard: SpawnReservation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum MaintLane {
    ExclusiveDb,
    GphotosSearch,
    ArchiveTrash,
    RestoreTrash,
    SetCovers,
    SetSortOrder,
    SearchDryRun,
    ResetDiscovery,
    CheckDb,
}

pub(super) struct ActiveJobState {
    pub(super) id: u64,
    pub(super) kind: JobKind,
    pub(super) started_at: String,
    pub(super) started_utc: String,
    pub(super) stop_requested: bool,
    pub(super) dry_run: bool,
    pub(super) scope: Option<String>,
    pub(super) shutdown: Arc<GracefulShutdown>,
    pub(super) progress: Arc<Mutex<JobProgressDto>>,
    pub(super) batch_progress: Option<BatchProgress>,
    pub(super) activity: Option<RunActivity>,
}

impl ActiveJobState {
    pub(super) fn progress_snapshot(&self, stop_requested: bool) -> JobProgressDto {
        let mut progress = w2g_core::lock_mutex(&self.progress).clone();
        if self.kind == JobKind::Sync {
            sync_progress_from_trackers(
                &mut progress,
                self.batch_progress.as_ref(),
                self.activity.as_ref(),
                stop_requested,
            );
        } else if stop_requested {
            progress.phase = JobPhase::Stopping;
        }
        progress
    }

    fn to_dto(&self) -> ActiveJobDto {
        ActiveJobDto {
            id: self.id,
            run_id: self.activity.as_ref().and_then(|a| a.snapshot().run_id),
            kind: self.kind,
            started_at: self.started_at.clone(),
            stop_requested: self.stop_requested,
            dry_run: self.dry_run,
            scope: self.scope.clone(),
            progress: self.progress_snapshot(self.stop_requested),
        }
    }
}

pub(super) struct JobState {
    pub(super) sync_job: Option<ActiveJobState>,
    pub(super) maint_jobs: BTreeMap<MaintLane, ActiveJobState>,
    pub(super) last_outcome: Option<LastJobOutcomeDto>,
    pub(super) next_job_id: u64,
    pub(super) spawning_jobs: usize,
    pub(super) shutting_down: bool,
    pub(super) update_reserved: bool,
    pub(super) inline_work: usize,
    pub(super) run_at_login: bool,
}

impl JobState {
    pub(super) fn blocks_sync_start(&self) -> bool {
        self.shutting_down || self.update_reserved || self.holds_process_lock()
    }

    fn holds_process_lock(&self) -> bool {
        self.sync_job.is_some() || self.maintenance_blocks_sync()
    }

    fn maintenance_blocks_sync(&self) -> bool {
        self.maint_jobs.contains_key(&MaintLane::ExclusiveDb)
            || self
                .maint_jobs
                .values()
                .any(|job| job.kind.requires_guarded_run_lock(job.dry_run))
    }
}

impl JobRunner {
    pub(crate) fn snapshot_for_app_state(&self) -> JobAppStateSnapshot {
        let state = w2g_core::lock_mutex(&self.state);
        let run_at_login = state.run_at_login;
        let mut active_jobs = state
            .sync_job
            .iter()
            .chain(state.maint_jobs.values())
            .map(ActiveJobState::to_dto)
            .collect::<Vec<_>>();
        active_jobs.sort_unstable_by_key(|job| job.id);
        let maintenance_job = active_jobs
            .iter()
            .rfind(|job| job.kind != JobKind::Sync)
            .cloned();
        let active_job = active_jobs
            .iter()
            .find(|job| job.kind == JobKind::Sync)
            .cloned()
            .or_else(|| maintenance_job.clone());
        let last_outcome = state.last_outcome.clone();
        let holds_process_lock = state.holds_process_lock();
        let sync_start_blocked = state.blocks_sync_start();
        drop(state);
        JobAppStateSnapshot {
            active_job,
            maintenance_job,
            active_jobs,
            last_outcome,
            holds_process_lock,
            sync_start_blocked,
            run_at_login,
        }
    }

    pub(crate) fn scheduler_slots(&self) -> ActiveSlots {
        let state = w2g_core::lock_mutex(&self.state);
        if state.update_reserved {
            return ActiveSlots {
                sync: LaneOccupancy::BlockedOther,
                trash: LaneOccupancy::BlockedOther,
            };
        }
        let sync_active = state.sync_job.is_some();
        let in_app_sync_blocked = state.maintenance_blocks_sync();
        let trash_running = state
            .maint_jobs
            .get(&MaintLane::GphotosSearch)
            .is_some_and(|j| j.kind == JobKind::SearchAndTrash);
        let in_app_gphotos_busy = state.maint_jobs.contains_key(&MaintLane::GphotosSearch);
        drop(state);

        let sync = if sync_active {
            LaneOccupancy::RunningSame
        } else if in_app_sync_blocked || ProcessLock::new(self.config.lock_path_default()).probe() {
            LaneOccupancy::BlockedOther
        } else {
            LaneOccupancy::Idle
        };

        let trash = if trash_running {
            LaneOccupancy::RunningSame
        } else if in_app_gphotos_busy
            || ProcessLock::for_resource(
                resolve_gphotos_maint_lock_path(&self.app_home),
                GPHOTOS_MAINT_RESOURCE,
            )
            .probe()
        {
            LaneOccupancy::BlockedOther
        } else {
            LaneOccupancy::Idle
        };

        ActiveSlots { sync, trash }
    }

    pub(crate) fn sync_start_blocked(&self) -> bool {
        let blocked = w2g_core::lock_mutex(&self.state).blocks_sync_start();
        blocked || ProcessLock::new(self.config.lock_path_default()).probe()
    }

    pub(crate) fn is_sync_active(&self) -> bool {
        w2g_core::lock_mutex(&self.state).sync_job.is_some()
    }
}
