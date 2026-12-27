use super::CliIo;
use crate::error::AppError;
use std::path::Path;
use std::sync::Arc;
use w2g_core::config::resolve_lock_path_with_root;
use w2g_core::logging::{LoggerInitOptions, setup_logging, shutdown_logging};
use w2g_core::shutdown::GracefulShutdown;
use w2g_platform::SINGLETON_LOG_THREADS;
use w2g_platform::lock::{GPHOTOS_MAINT_RESOURCE, ProcessLock, resolve_gphotos_maint_lock_path};
#[cfg(windows)]
use w2g_platform::session::install_session_end_handler;
use w2g_platform::signal::install_signal_handler;

pub(super) fn with_lock(
    mut lock: ProcessLock,
    io: &mut CliIo<'_>,
    action: impl FnOnce(&mut CliIo<'_>) -> Result<i32, AppError>,
) -> Result<i32, AppError> {
    if let Err(err) = lock.acquire() {
        io.emit_failure(&err.to_string());
        return Ok(2);
    }
    let result = action(io);
    lock.release();
    result
}

/// Run `action` holding the DB run lock then the Google Photos maint lock
/// (outer DB, inner maint, via [`with_lock`]); `dry_run` runs it lock-free.
pub(super) fn with_db_and_maint_locks(
    db_path: &Path,
    app_home: &Path,
    io: &mut CliIo<'_>,
    dry_run: bool,
    action: impl FnOnce(&mut CliIo<'_>) -> Result<i32, AppError>,
) -> Result<i32, AppError> {
    if dry_run {
        return action(io);
    }
    let db_lock_path = resolve_lock_path_with_root(db_path, app_home);
    with_lock(ProcessLock::new(&db_lock_path), io, |io| {
        let maint_lock_path = resolve_gphotos_maint_lock_path(app_home);
        with_lock(
            ProcessLock::for_resource(&maint_lock_path, GPHOTOS_MAINT_RESOURCE),
            io,
            action,
        )
    })
}

fn with_job_logging(
    app_home: &Path,
    job_name: &str,
    action: impl FnOnce() -> Result<i32, AppError>,
) -> Result<i32, AppError> {
    let log_dir = app_home.join("logs");
    let _ = setup_logging(&LoggerInitOptions {
        log_dir: Some(&log_dir),
        job: Some(job_name),
        enable_stderr: true,
        singleton_threads: Some(SINGLETON_LOG_THREADS),
    });
    let result = action();
    shutdown_logging();
    result
}

pub(super) fn with_job_logging_and_signals(
    app_home: &Path,
    job_name: &str,
    action: impl FnOnce(Arc<GracefulShutdown>) -> Result<i32, AppError>,
) -> Result<i32, AppError> {
    with_job_logging(app_home, job_name, || {
        let shutdown = Arc::new(GracefulShutdown::new());
        let _signal_guard = install_signal_handler(&shutdown);
        #[cfg(windows)]
        let _session_guard = install_session_end_handler({
            let shutdown = Arc::clone(&shutdown);
            Arc::new(move || shutdown.request_stop_quiet())
        });
        action(shutdown)
    })
}
