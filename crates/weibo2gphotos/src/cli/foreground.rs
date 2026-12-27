//! CLI job failure reporting and app-lock helpers for resident terminal commands.

use std::sync::mpsc::Receiver;

use w2g_desktop::jobs::JobFailure;

use super::OutputFormat;
use super::dispatch::CliIo;
use crate::error::AppError;

pub(super) use w2g_desktop::foreground::{
    ForegroundMode, ForegroundService, lock_foreground_app, probe_foreground_service,
};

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
