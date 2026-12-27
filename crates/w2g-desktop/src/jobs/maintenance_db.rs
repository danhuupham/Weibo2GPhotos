use crate::jobs::{DesktopJobError, JobRunner};
use crate::types::{JobPhase, JobProgressDto, JobText};
use std::sync::{Arc, Mutex};
use w2g_db::{ReadOnlyDb, ResetMode, SyncDatabase};

impl JobRunner {
    pub(super) fn run_check_db_job(
        &self,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<JobText, DesktopJobError> {
        self.set_job_progress(
            progress,
            JobPhase::CheckDb,
            "Checking SQLite integrity and consistency...",
        );
        let db = ReadOnlyDb::open(&self.db_path)?;
        let ok = db.check_integrity()?;
        let issues = db.check_consistency()?;
        if ok && issues.is_empty() {
            Ok("Database integrity & consistency OK".into())
        } else {
            let mut msgs = Vec::new();
            if !ok {
                msgs.push("SQLite integrity verification failed".to_owned());
            }
            msgs.extend(issues);
            Err(DesktopJobError::DbIntegrityFailed(msgs.join("; ")))
        }
    }

    pub(super) fn run_vacuum_job(
        &self,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<JobText, DesktopJobError> {
        if !self.db_path.is_file() {
            return Err(DesktopJobError::DbNotFound(self.db_path.clone()));
        }
        self.set_job_progress(progress, JobPhase::Vacuum, "Compacting state.sqlite3...");
        let db = SyncDatabase::open(&self.db_path)?;
        db.vacuum()?;
        Ok("Compacted and optimized state.sqlite3".into())
    }

    pub(super) fn run_reset_account_job(
        &self,
        uid: &str,
        wipe: bool,
        dry_run: bool,
        progress: &Arc<Mutex<JobProgressDto>>,
    ) -> Result<JobText, DesktopJobError> {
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
            JobText::new("Resetting UID {}...", [uid.to_owned()]),
        );
        let outcome = if dry_run {
            ReadOnlyDb::open(&self.db_path)?.preview_reset_account(uid, mode)?
        } else {
            SyncDatabase::open_existing(&self.db_path)?.reset_account(uid, mode, false)?
        };
        let key = match (dry_run, outcome.mode) {
            (true, ResetMode::Discovery) => "[dry-run] Preview reset Discovery for {} ({})",
            (true, ResetMode::Wipe) => "[dry-run] Preview reset Wipe for {} ({})",
            (false, ResetMode::Discovery) => "Reset Discovery for {} ({})",
            (false, ResetMode::Wipe) => "Reset Wipe for {} ({})",
        };
        Ok(JobText::new(
            key,
            [outcome.uid, outcome.summary.screen_name],
        ))
    }
}
