//! Shared app lock and job failure reporting for resident terminal commands.

use std::path::Path;
use std::sync::mpsc::Receiver;

use super::OutputFormat;
use super::dispatch::CliIo;
use crate::desktop::ipc::app_lock_path_for_db;
use crate::desktop::jobs::JobFailure;
use crate::error::AppError;
use crate::platform::lock::{LockError, ProcessLock};

pub(super) fn lock_foreground_app(db_path: &Path) -> Result<ProcessLock, AppError> {
    let mut lock = ProcessLock::new(app_lock_path_for_db(db_path));
    match lock.acquire() {
        Ok(()) => Ok(lock),
        Err(LockError::Contended(_)) => Err(LockError::Contended(
            "Studio or a foreground service is already running.".to_owned(),
        )
        .into()),
        Err(other) => Err(other.into()),
    }
}

pub(super) fn write_job_failures(
    io: &mut CliIo<'_>,
    failures: &Receiver<JobFailure>,
) -> Result<(), AppError> {
    for failure in failures.try_iter() {
        let record = serde_json::json!({
            "event": "job_failed", "ok": false, "job_id": failure.id,
            "kind": failure.kind, "error": failure.reason
        });
        match io.format {
            Some(OutputFormat::Json) => writeln!(io.out, "{record}")?,
            Some(OutputFormat::Toon) => OutputFormat::Toon.write(io.out, &record)?,
            None => {
                writeln!(
                    io.err,
                    "Job {} ({}) failed: {}",
                    failure.id,
                    failure.kind.display_label(),
                    failure.reason
                )?;
                io.err.flush()?;
            }
        }
        io.out.flush()?;
    }
    Ok(())
}
