use crate::jobs::{DesktopJobError, JobCompletion, JobRunner};
use crate::types::{
    ActionRespDto, BackendError, JobKind, JobOutcomeCounts, JobOutcomeKind, JobPhase,
    JobProgressDto, JobText,
};
use std::sync::{Arc, Mutex};
use w2g_core::shutdown::GracefulShutdown;
use w2g_db::SyncDatabase;
use w2g_gphotos::rpc::client::GPhotosClient;
use w2g_sync::maint::album_split::{AlbumRepairSummary, run_pending_repairs};

impl JobRunner {
    /// Whether any album repair job is currently due (scheduled drain check).
    pub(crate) fn has_due_repairs(&self) -> bool {
        if !self.db_path.is_file() {
            return false;
        }
        match SyncDatabase::open_existing(&self.db_path) {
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

    pub(super) fn repair_job_result(
        summary: &AlbumRepairSummary,
    ) -> Result<JobCompletion, DesktopJobError> {
        let failed = summary.failed.len();
        let counts = JobOutcomeCounts {
            processed: Some(summary.processed as u64),
            failed: Some(failed as u64),
            ..Default::default()
        };
        if summary.stopped && failed == 0 {
            return Err(DesktopJobError::outcome(
                JobText::new(
                    "Album repair stopped before claiming more work ({} completed).",
                    [summary.completed.to_string()],
                ),
                JobOutcomeKind::Interrupted,
                counts,
            ));
        }
        if failed == 0 {
            Ok(JobCompletion::with_text(
                JobText::new(
                    "Repaired {} album(s) ({} processed)",
                    [summary.completed.to_string(), summary.processed.to_string()],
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
            let key = if summary.stopped {
                "Album repair stopped with {} failure(s): {}"
            } else {
                "Album repair finished with {} failure(s): {}"
            };
            Err(DesktopJobError::outcome(
                JobText::new(key, [failed.to_string(), errors]),
                JobOutcomeKind::ApplyIncomplete,
                counts,
            ))
        }
    }
}
