//! CLI command dispatch, process-lock wrappers, and Desktop Studio IPC launching.
//!
//! Key items: `dispatch_with_io`, `CliIo`, `ipc_control::ensure_desktop_app_running`.

mod auth_handlers;
mod ipc_control;
mod library_handlers;
mod locks;
mod maintenance_handlers;
mod sync_handlers;

use crate::cli::maintenance::{cmd_check_db, cmd_stats, cmd_status};
use crate::cli::{Cli, Commands, OutputFormat, WorkflowCommand, headless, schedule};
use crate::error::AppError;
use auth_handlers::dispatch_auth_command;
use ipc_control::{handle_quit, handle_stop, launch_desktop_studio};
use library_handlers::{
    dispatch_album_command, dispatch_photo_command, handle_find_uid, handle_sino_vietnamese,
    handle_weibo_follow,
};
use maintenance_handlers::{
    SearchArchiveOp, dispatch_archive_to_trash, dispatch_restore_trash,
    dispatch_search_archive_command, handle_rebuild_indexes, handle_reset_account,
    handle_set_covers, handle_set_sort_order, handle_vacuum,
};
use serde::Serialize;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use sync_handlers::handle_sync;
use w2g_core::config::{LoadSettingsArgs, Settings};
use w2g_core::paths::{
    DEFAULT_CONFIG_FILENAME, DEFAULT_DB_FILENAME, resolve_app_home, resolve_path,
    resolve_path_from_root,
};
use w2g_core::shutdown::GracefulShutdown;
use w2g_db::SyncDatabase;
use w2g_platform::workflow;
use w2g_sync::models::SyncStats;
use w2g_sync::sync_run::ModelDownloader;

/// Injectable stdout/stderr streams passed through CLI handlers.
pub(crate) struct CliIo<'a> {
    pub(crate) format: Option<OutputFormat>,
    pub(crate) out: &'a mut dyn Write,
    pub(crate) err: &'a mut dyn Write,
}

#[derive(Serialize)]
struct JsonErrorEnvelope<'a> {
    ok: bool,
    error: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<&'static str>,
}

impl CliIo<'_> {
    fn emit_error(&mut self, msg: &str) {
        if self.format.is_some() {
            self.emit_failure(msg);
        } else {
            let _ = writeln!(self.err, "Error: {msg}");
        }
    }

    pub(crate) fn emit_failure(&mut self, msg: &str) {
        self.emit_failure_with_code(msg, None);
    }

    fn emit_failure_with_code(&mut self, msg: &str, code: Option<&'static str>) {
        if let Some(format) = self.format {
            let _ = format.write(
                self.out,
                &JsonErrorEnvelope {
                    ok: false,
                    error: msg,
                    code,
                },
            );
        } else {
            let _ = writeln!(self.err, "{msg}");
        }
    }
}

fn resolve_cli_paths(cli: &Cli) -> (PathBuf, PathBuf, PathBuf) {
    let app_home = resolve_path(&resolve_app_home(cli.home.as_deref()));
    let resolve_explicit_or_default = |explicit: Option<&Path>, default_name: &str| match explicit {
        Some(p) if p.is_absolute() || cli.home.is_some() => resolve_path_from_root(&app_home, p),
        Some(p) => resolve_path(p),
        None => resolve_path_from_root(&app_home, Path::new(default_name)),
    };
    let config_path = resolve_explicit_or_default(cli.config.as_deref(), DEFAULT_CONFIG_FILENAME);
    let db_path = resolve_explicit_or_default(cli.db.as_deref(), DEFAULT_DB_FILENAME);
    (app_home, config_path, db_path)
}

fn show_workflow(home: &Path, dir: Option<&Path>, io: &mut CliIo<'_>) -> Result<i32, AppError> {
    let markdown = if let Some(dir) = dir {
        workflow::load_directory(dir)
    } else {
        workflow::load_current(home)
    }
    .map_err(|error| AppError::InvalidInput(error.to_string()))?
    .ok_or_else(|| {
        AppError::InvalidInput(
            "No agent instructions saved for this app home. Run workflow setup.".into(),
        )
    })?;
    if let Some(format) = io.format {
        format.write(
            io.out,
            &serde_json::json!({"ok": true, "markdown": markdown}),
        )?;
    } else {
        io.out.write_all(markdown.as_bytes())?;
    }
    Ok(0)
}

fn setup_workflow(
    paths: &CliPaths,
    dir: Option<&Path>,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let exe = std::env::current_exe()?;
    let default_dir = workflow::directory(&paths.app_home);
    let directory = dir.unwrap_or(&default_dir);
    let created = workflow::setup(
        &paths.app_home,
        directory,
        &exe,
        &paths.config_path,
        &paths.db_path,
    )
    .map_err(|error| AppError::InvalidInput(error.to_string()))?;
    let file = directory.join("AGENTS.md");
    if let Some(format) = io.format {
        format.write(
            io.out,
            &serde_json::json!({
                "ok": true, "created": created, "directory": directory, "instructions": file,
            }),
        )?;
    } else {
        writeln!(
            io.out,
            "{} {}",
            if created {
                "Created:"
            } else {
                "Already set up:"
            },
            file.display()
        )?;
        writeln!(
            io.out,
            "Open your trusted terminal agent in: {}",
            directory.display()
        )?;
        writeln!(
            io.out,
            "Edit AGENTS.md directly. The legacy note, if present, is unchanged."
        )?;
    }
    Ok(0)
}

fn load_gp_auth_data() -> Result<String, AppError> {
    w2g_desktop::app_ops::load_gp_auth_data().map_err(AppError::from)
}

fn build_load_args(
    cli: &Cli,
    config_path: &Path,
    db_path: &Path,
    maintenance: bool,
) -> LoadSettingsArgs {
    match &cli.command {
        Some(Commands::Sync(sync)) => LoadSettingsArgs {
            config: config_path.to_path_buf(),
            db: db_path.to_path_buf(),
            album: (!sync.album.is_empty()).then(|| sync.album.join(",")),
            uids: sync.uids.clone(),
            wall_pages: sync.wall_pages,
            dry_run: sync.dry_run,
            maintenance,
        },
        Some(Commands::SearchAndTrash(dry) | Commands::SearchAndArchive(dry)) => LoadSettingsArgs {
            config: config_path.to_path_buf(),
            db: db_path.to_path_buf(),
            dry_run: dry.dry_run,
            maintenance: true,
            ..LoadSettingsArgs::default()
        },
        _ => LoadSettingsArgs {
            config: config_path.to_path_buf(),
            db: db_path.to_path_buf(),
            maintenance,
            ..LoadSettingsArgs::default()
        },
    }
}

pub(super) type SyncRunner = fn(
    &Settings,
    Arc<SyncDatabase>,
    Arc<GracefulShutdown>,
    Option<u64>,
    ModelDownloader,
) -> Result<SyncStats, w2g_sync::SyncError>;

struct CliPaths {
    app_home: PathBuf,
    config_path: PathBuf,
    db_path: PathBuf,
}

/// Dispatch a parsed [`Cli`] command with injectable stdout/stderr streams and return its exit code.
pub(super) fn dispatch_with_io(
    cli: &Cli,
    out: &mut dyn Write,
    err: &mut dyn Write,
    run_sync: SyncRunner,
) -> i32 {
    #[cfg(windows)]
    if cli.licenses {
        if cli.command.is_some() {
            let _ = writeln!(err, "--licenses cannot be combined with a command");
            return 2;
        }
        if let Err(error) = out.write_all(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/windows-notices.txt"
        ))) {
            let _ = writeln!(err, "Could not write license notices: {error}");
            return 1;
        }
        return 0;
    }
    let (app_home, config_path, db_path) = resolve_cli_paths(cli);
    let paths = CliPaths {
        app_home,
        config_path,
        db_path,
    };

    let Some(ref command) = cli.command else {
        return launch_desktop_studio(&paths, cli.minimized, false, err);
    };

    let mut io = CliIo {
        out,
        err,
        format: command.output_format(),
    };

    // Never source instructions from a working directory selected by automatic
    // config/database discovery. Agents may start in an unrelated checkout.
    if matches!(command, Commands::Workflow(_))
        && !cli.home.as_deref().map_or_else(
            || std::env::var("W2G_HOME").is_ok_and(|value| Path::new(value.trim()).is_absolute()),
            Path::is_absolute,
        )
    {
        io.emit_error("workflow setup and show require an absolute --home or W2G_HOME.");
        return 1;
    }

    let res: Result<i32, AppError> = match command {
        Commands::Skills(args) => super::agent_skills::run(args, io.out),
        Commands::Workflow(WorkflowCommand::Show(args)) => {
            show_workflow(&paths.app_home, args.directory.as_deref(), &mut io)
        }
        Commands::Workflow(WorkflowCommand::Setup(args)) => {
            setup_workflow(&paths, args.directory.as_deref(), &mut io)
        }
        Commands::Watch(args) => headless::watch(
            &paths.app_home,
            &paths.config_path,
            &paths.db_path,
            args,
            &mut io,
        ),
        Commands::Schedule(args) => schedule::schedule(
            &paths.app_home,
            &paths.config_path,
            &paths.db_path,
            args,
            &mut io,
        ),
        Commands::Inference(args) => args.run(&mut io),
        Commands::Config(args) => args.run(&paths.config_path, &mut io),
        Commands::Startup(args) => schedule::startup(
            &paths.app_home,
            cli.config.is_some() || cli.db.is_some(),
            args,
            &mut io,
        ),
        Commands::Dashboard(args) => headless::dashboard(&paths.db_path, args, &mut io),
        Commands::Issues(_) => headless::issues(&paths.db_path, &mut io),
        Commands::App(args) => {
            return launch_desktop_studio(
                &paths,
                args.minimized || cli.minimized,
                args.gui_host,
                io.err,
            );
        }
        Commands::Stop(stop) => return handle_stop(&paths.db_path, stop.force, &mut io),
        Commands::Quit(_) => return handle_quit(&paths.db_path, &mut io),
        Commands::Status(_) => cmd_status(&paths.db_path, &paths.app_home, io.format, io.out),
        Commands::Stats(_) => cmd_stats(&paths.db_path, io.format, io.out),
        Commands::CheckDb(_) => cmd_check_db(&paths.db_path, io.format, io.out, io.err),
        Commands::Vacuum(_) => handle_vacuum(&paths, &mut io),
        Commands::RebuildIndexes(_) => handle_rebuild_indexes(&paths, &mut io),
        Commands::ResetAccount(args) => handle_reset_account(&paths, args, &mut io),
        Commands::Sync(sync) => handle_sync(cli, &paths, sync, &mut io, run_sync),
        Commands::FindUid(args) => Ok(handle_find_uid(&paths, args, &mut io)),
        Commands::WeiboFollow(args) => handle_weibo_follow(&paths, args, &mut io),
        Commands::SinoVietnamese(args) => handle_sino_vietnamese(args, &mut io),
        Commands::SetCovers(args) => handle_set_covers(&paths, args, &mut io),
        Commands::SetSortOrder(args) => handle_set_sort_order(&paths, args, &mut io),
        Commands::SearchAndTrash(args) => {
            dispatch_search_archive_command(cli, SearchArchiveOp::Trash, &paths, args, &mut io)
        }
        Commands::SearchAndArchive(args) => {
            dispatch_search_archive_command(cli, SearchArchiveOp::Archive, &paths, args, &mut io)
        }
        Commands::ArchiveToTrash(args) => {
            dispatch_archive_to_trash(&paths.app_home, &paths.db_path, args, &mut io)
        }
        Commands::RestoreTrash(args) => {
            dispatch_restore_trash(&paths.app_home, &paths.db_path, args, &mut io)
        }
        Commands::Album(album_cmd) => dispatch_album_command(
            &paths.app_home,
            &paths.config_path,
            &paths.db_path,
            album_cmd,
            &mut io,
        ),
        Commands::Auth(auth_cmd) => dispatch_auth_command(&paths, auth_cmd, &mut io),
        Commands::Photo(photo_cmd) => {
            dispatch_photo_command(&paths.app_home, &paths.db_path, photo_cmd, &mut io)
        }
    };

    match res {
        Ok(code) => code,
        Err(app_err) => {
            let code = app_err.agent_code();
            if io.format.is_some() {
                io.emit_failure_with_code(&app_err.to_string(), code);
            } else {
                io.emit_error(&app_err.to_string());
            }
            1
        }
    }
}

#[cfg(test)]
mod tests;
