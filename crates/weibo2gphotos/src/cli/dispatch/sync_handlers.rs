#[cfg(windows)]
use super::ipc_control::handle_sync_background;
use super::locks::{with_job_logging_and_signals, with_lock};
use super::{CliIo, CliPaths, SyncRunner, build_load_args};
#[cfg(windows)]
use crate::cli::commands::load_configured_albums_for_settings;
use crate::cli::{Cli, SyncArgs};
use crate::error::AppError;
use serde::Serialize;
use std::sync::Arc;
use w2g_core::config::{load_settings_with_albums, resolve_lock_path_with_root};
use w2g_db::SyncDatabase;
use w2g_desktop::app_ops::download_yunet_model;
use w2g_platform::lock::ProcessLock;
use w2g_sync::models::SyncStats;

#[derive(Serialize)]
struct SyncForegroundJson<'a> {
    ok: bool,
    mode: &'static str,
    dry_run: bool,
    stats: &'a SyncStats,
}

pub(super) fn handle_sync(
    cli: &Cli,
    paths: &CliPaths,
    sync: &SyncArgs,
    io: &mut CliIo<'_>,
    run_sync: SyncRunner,
) -> Result<i32, AppError> {
    let load_args = build_load_args(cli, &paths.config_path, &paths.db_path, false);
    // Deliberately before any job, lock, schema upgrade, desktop IPC or credential lookup.
    if sync.plan {
        let plan = w2g_sync::run_plan::inspect_sync_plan(
            &load_args,
            &paths.app_home,
            w2g_sync::run_plan::PlanOrigin::Cli,
        )?;
        if let Some(format) = io.format {
            format.write(io.out, &plan)?;
        } else {
            write!(io.out, "{}", plan.human_summary())?;
        }
        return Ok(0);
    }

    #[cfg(not(windows))]
    if sync.background {
        io.emit_failure("Desktop background sync requires Windows; run sync without --background");
        return Ok(1);
    }

    #[cfg(windows)]
    if sync.background {
        w2g_desktop::app_ops::upgrade_state_for_startup(&paths.db_path, &paths.app_home)?;
        let configured_albums = load_configured_albums_for_settings(&paths.db_path)?;
        let _settings = load_settings_with_albums(&load_args, &paths.app_home, &configured_albums)?;
        return handle_sync_background(paths, sync, io);
    }

    with_job_logging_and_signals(&paths.app_home, "sync", |shutdown| {
        let lock_path = resolve_lock_path_with_root(&paths.db_path, &paths.app_home);
        with_lock(ProcessLock::new(&lock_path), io, |io| {
            let configured_albums = w2g_desktop::app_ops::load_sync_albums(&paths.db_path)?;
            let settings =
                load_settings_with_albums(&load_args, &paths.app_home, &configured_albums)?;
            let db = Arc::new(SyncDatabase::open(&settings.db_path)?);

            let wall_pages =
                (settings.max_wall_pages > 0).then_some(u64::from(settings.max_wall_pages));
            let res = run_sync(&settings, db, shutdown, wall_pages, download_yunet_model);

            match res {
                Ok(stats) => {
                    if let Some(format) = io.format {
                        format.write(
                            io.out,
                            &SyncForegroundJson {
                                ok: true,
                                mode: "foreground",
                                dry_run: sync.dry_run,
                                stats: &stats,
                            },
                        )?;
                    }
                    Ok(0)
                }
                Err(err) => {
                    io.emit_failure(&format!("Sync failed: {err}"));
                    Ok(1)
                }
            }
        })
    })
}
