//! CLI command dispatch, process-lock wrappers, and Desktop Studio IPC launching.
//!
//! Key items: `dispatch_with_io`, `CliIo`, `ensure_desktop_app_running`.

use std::io::Write;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::desktop::types::JobKind;
#[cfg(windows)]
use crate::desktop::types::SyncStartReq;
use serde::Serialize;
use w2g_core::config::{
    LoadSettingsArgs, Settings, apply_search_trash_cli_albums, load_settings_with_albums,
    resolve_lock_path_with_root,
};
use w2g_core::logging::{LoggerInitOptions, setup_logging, shutdown_logging};
use w2g_core::paths::{
    DEFAULT_CONFIG_FILENAME, DEFAULT_DB_FILENAME, resolve_app_home, resolve_path,
    resolve_path_from_root,
};
use w2g_core::shutdown::GracefulShutdown;
use w2g_db::{ResetMode, SyncDatabase};
use w2g_sync::maint::photo_actions::PhotoActionKind;
use w2g_sync::maint::search_trash::{
    ArchiveTrashSummary, SearchArchiveSummary, SearchTrashSummary, archive_to_trash_pass,
    restore_trash_sources_pass, search_and_archive_pass, search_and_trash_pass,
};
use w2g_sync::models::SyncStats;
use w2g_sync::sync_run::ModelDownloader;

use crate::app_ops::download_yunet_model;
use crate::cli::album_binding::bind_album;
use crate::cli::album_shards::{
    cmd_album_prune_shells, cmd_album_remove_items, cmd_album_repair_shards, cmd_album_shards,
    cmd_album_split,
};
use crate::cli::auth::{
    cmd_auth_clear, cmd_auth_google_login_with_reader, cmd_auth_qr_login, cmd_auth_set_with_reader,
    cmd_auth_status,
};
use crate::cli::commands::{
    AlbumSetParams, SetCoversParams, cmd_album_list, cmd_album_remove, cmd_album_set, cmd_find_uid,
    cmd_set_covers, cmd_set_sort_order, cmd_sino_vietnamese, cmd_weibo_follow,
    load_configured_albums_for_settings,
};
use crate::cli::maintenance::{
    cmd_check_db, cmd_rebuild_indexes, cmd_reset_account, cmd_stats, cmd_status, cmd_vacuum,
};
use crate::cli::photo::{
    PhotoActionParams, cmd_photo_action_with_reader, cmd_photo_list, cmd_photo_preview,
    cmd_photo_requeue, cmd_photo_set_cover, cmd_photo_show,
};
use crate::cli::weibo::{FindUidCliOptions, WeiboFollowCliOptions};
use crate::cli::{
    AlbumPruneShellsArgs, AlbumRemoveItemsArgs, AlbumSubcommand, AuthSubcommand, Cli, Commands,
    DryRunArgs, FindUidArgs, OutputFormat, PhotoSubcommand, ResetAccountArgs, RestoreTrashArgs,
    SearchTrashArgs, SetCoversArgs, SetSortOrderArgs, SinoVietnameseArgs, SyncArgs,
    WeiboFollowArgs,
};
use crate::cli::{foreground, headless, schedule};
#[cfg(windows)]
use crate::desktop::ipc::{
    AppEndpoint, allow_foreground_window, probe_or_wait_starting_app, send_app_show,
    send_app_sync_start,
};
use crate::desktop::ipc::{
    IpcError, app_lock_path_for_db, fetch_app_state, probe_running_app, send_app_quit,
    send_app_stop,
};
use crate::error::AppError;
use crate::platform::SINGLETON_LOG_THREADS;
use crate::platform::lock::{GPHOTOS_MAINT_RESOURCE, ProcessLock, resolve_gphotos_maint_lock_path};
#[cfg(windows)]
use crate::platform::session::install_session_end_handler;
use crate::platform::signal::install_signal_handler;

#[cfg(windows)]
const BACKGROUND_WAIT_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(windows)]
const BACKGROUND_POLL_INTERVAL: Duration = Duration::from_millis(150);
const STOP_WAIT_TIMEOUT: Duration = Duration::from_secs(180);
const STOP_POLL_INTERVAL: Duration = Duration::from_millis(250);
const QUIT_WAIT_TIMEOUT: Duration = Duration::from_secs(15);
const QUIT_POLL_INTERVAL: Duration = Duration::from_millis(200);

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
}

#[derive(Serialize)]
struct StopJson<'a> {
    ok: bool,
    force: bool,
    message: &'a str,
    stopped: bool,
}

#[derive(Serialize)]
struct QuitJson<'a> {
    ok: bool,
    message: &'a str,
    exited: bool,
}

#[derive(Serialize)]
#[cfg(windows)]
struct SyncBackgroundJson<'a> {
    ok: bool,
    mode: &'static str,
    dry_run: bool,
    pid: u32,
    message: &'a str,
}

#[derive(Serialize)]
struct SyncForegroundJson<'a> {
    ok: bool,
    mode: &'static str,
    dry_run: bool,
    stats: &'a SyncStats,
}

#[derive(Serialize)]
struct SearchTrashJson<'a> {
    ok: bool,
    dry_run: bool,
    #[serde(flatten)]
    summary: &'a SearchTrashSummary,
}

#[derive(Serialize)]
struct SearchArchiveJson<'a> {
    ok: bool,
    dry_run: bool,
    #[serde(flatten)]
    summary: &'a SearchArchiveSummary,
}

#[derive(Serialize)]
struct ArchiveTrashJson<'a> {
    ok: bool,
    dry_run: bool,
    #[serde(flatten)]
    summary: &'a ArchiveTrashSummary,
}

#[derive(Serialize)]
struct RestoreTrashJson<'a> {
    ok: bool,
    dry_run: bool,
    keywords: &'a [String],
    restored: usize,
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
        if let Some(format) = self.format {
            let _ = format.write(
                self.out,
                &JsonErrorEnvelope {
                    ok: false,
                    error: msg,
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

fn load_gp_auth_data() -> Result<String, AppError> {
    crate::app_ops::load_gp_auth_data().map_err(AppError::from)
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

#[cfg(windows)]
fn apply_no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
}

fn with_lock(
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
fn with_db_and_maint_locks(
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

fn with_job_logging_and_signals(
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

fn emit_ipc_failure(io: &mut CliIo<'_>, msg: &str) -> i32 {
    io.emit_failure(msg);
    1
}

fn poll_ipc_until_deadline(
    timeout: Duration,
    poll_interval: Duration,
    timeout_msg: &str,
    io: &mut CliIo<'_>,
    mut is_done: impl FnMut() -> bool,
    on_done: impl FnOnce(&mut CliIo<'_>),
) -> i32 {
    let deadline = Instant::now() + timeout;
    loop {
        if is_done() {
            on_done(io);
            return 0;
        }
        if Instant::now() >= deadline {
            return emit_ipc_failure(io, timeout_msg);
        }
        std::thread::sleep(poll_interval);
    }
}

fn is_desktop_job_stopped(app_lock_path: &Path) -> bool {
    match probe_running_app(app_lock_path) {
        None => true,
        Some(ep) => match fetch_app_state(&ep) {
            Ok(state)
                if state
                    .active_job
                    .as_ref()
                    .is_none_or(|j| j.kind != JobKind::Sync)
                    && state
                        .maintenance_job
                        .as_ref()
                        .is_none_or(|j| !j.stop_requested) =>
            {
                true
            }
            Err(_) if probe_running_app(app_lock_path).is_none() => true,
            Ok(_) | Err(_) => false,
        },
    }
}

fn handle_stop(db_path: &Path, force: bool, io: &mut CliIo<'_>) -> i32 {
    let app_lock_path = app_lock_path_for_db(db_path);
    let resp = match send_app_stop(&app_lock_path, force) {
        Ok(resp) => resp,
        Err(IpcError::NoActiveApp) => {
            let message = foreground::probe_foreground_service(&app_lock_path).map_or_else(
                || IpcError::NoActiveApp.to_string(),
                |service| format!(
                    "{} is running (PID {}). Use Ctrl+C in its terminal, SIGTERM on Linux, or your service manager to stop it.",
                    service.mode.label(),
                    service.pid
                ),
            );
            return emit_ipc_failure(io, &message);
        }
        Err(err) => return emit_ipc_failure(io, &err.to_string()),
    };
    if io.format.is_none() {
        let _ = writeln!(io.out, "{}", resp.message);
    }

    poll_ipc_until_deadline(
        STOP_WAIT_TIMEOUT,
        STOP_POLL_INTERVAL,
        "Timed out waiting for Desktop Studio job to stop.",
        io,
        || is_desktop_job_stopped(&app_lock_path),
        |io| {
            if let Some(format) = io.format {
                let _ = format.write(
                    io.out,
                    &StopJson {
                        ok: true,
                        force,
                        message: &resp.message,
                        stopped: true,
                    },
                );
            }
        },
    )
}

fn handle_quit(db_path: &Path, io: &mut CliIo<'_>) -> i32 {
    let app_lock_path = app_lock_path_for_db(db_path);
    let resp = match send_app_quit(&app_lock_path) {
        Ok(resp) => resp,
        Err(err) => return emit_ipc_failure(io, &err.to_string()),
    };

    poll_ipc_until_deadline(
        QUIT_WAIT_TIMEOUT,
        QUIT_POLL_INTERVAL,
        "Timed out waiting for Desktop Studio to exit.",
        io,
        || probe_running_app(&app_lock_path).is_none(),
        |io| {
            if let Some(format) = io.format {
                let _ = format.write(
                    io.out,
                    &QuitJson {
                        ok: true,
                        message: &resp.message,
                        exited: true,
                    },
                );
            } else {
                let _ = writeln!(io.out, "{}", resp.message);
            }
        },
    )
}

/// Ensure a Desktop Studio instance is running for `(app_home, config_path, db_path)`.
#[cfg(windows)]
pub(crate) fn ensure_desktop_app_running(
    app_home: &Path,
    config_path: &Path,
    db_path: &Path,
    minimized: bool,
) -> Result<AppEndpoint, IpcError> {
    let app_lock_path = app_lock_path_for_db(db_path);
    if let Some(ep) = probe_or_wait_starting_app(&app_lock_path) {
        let show_failed = !minimized && send_app_show(&ep).is_err();
        if !show_failed || probe_running_app(&app_lock_path).is_some() {
            return Ok(ep);
        }
        // A stale endpoint: fall through and spawn a fresh Desktop App.
    }

    let resolved_home = resolve_path(app_home);
    let exe = std::env::current_exe().map_err(IpcError::LocateExecutable)?;
    let mut cmd = Command::new(exe);
    cmd.arg("--home")
        .arg(&resolved_home)
        .arg("--config")
        .arg(config_path)
        .arg("--db")
        .arg(db_path)
        .arg("app")
        .arg("--gui-host");
    if minimized {
        cmd.arg("--minimized");
    }
    if resolved_home.is_dir() {
        cmd.current_dir(&resolved_home);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    apply_no_window(&mut cmd);
    let mut child = cmd.spawn().map_err(IpcError::LaunchApp)?;
    if !minimized {
        allow_foreground_window(child.id());
    }

    let deadline = Instant::now() + BACKGROUND_WAIT_TIMEOUT;
    loop {
        if let Some(ep) = probe_running_app(&app_lock_path) {
            return Ok(ep);
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(IpcError::ExitedEarly(status));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(IpcError::ReadyTimeout(app_lock_path));
        }
        std::thread::sleep(BACKGROUND_POLL_INTERVAL);
    }
}

#[cfg(windows)]
fn handle_sync_background(
    paths: &CliPaths,
    sync: &SyncArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let sync_req = SyncStartReq {
        album: (!sync.album.is_empty()).then(|| sync.album.join(",")),
        uids: sync.uids.clone(),
        wall_pages: sync
            .wall_pages
            .map(|w| u32::try_from(w.max(0)).unwrap_or(u32::MAX)),
        dry_run: sync.dry_run,
    };

    let endpoint =
        ensure_desktop_app_running(&paths.app_home, &paths.config_path, &paths.db_path, true)?;
    match send_app_sync_start(&endpoint, &sync_req) {
        Ok(resp) => {
            if let Some(format) = io.format {
                format.write(
                    io.out,
                    &SyncBackgroundJson {
                        ok: true,
                        mode: "background",
                        dry_run: sync.dry_run,
                        pid: endpoint.pid,
                        message: &resp.message,
                    },
                )?;
            } else {
                writeln!(
                    io.out,
                    "{} (Desktop App pid={})",
                    resp.message, endpoint.pid
                )?;
            }
            Ok(0)
        }
        Err(err) => {
            io.emit_error(&err.to_string());
            Ok(1)
        }
    }
}

pub(super) type SyncRunner = fn(
    &Settings,
    Arc<SyncDatabase>,
    Arc<GracefulShutdown>,
    Option<u64>,
    ModelDownloader,
) -> Result<SyncStats, w2g_sync::SyncError>;

fn handle_sync(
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
        crate::app_ops::upgrade_state_for_startup(&paths.db_path, &paths.app_home)?;
        let configured_albums = load_configured_albums_for_settings(&paths.db_path)?;
        let _settings = load_settings_with_albums(&load_args, &paths.app_home, &configured_albums)?;
        return handle_sync_background(paths, sync, io);
    }

    with_job_logging_and_signals(&paths.app_home, "sync", |shutdown| {
        let lock_path = resolve_lock_path_with_root(&paths.db_path, &paths.app_home);
        with_lock(ProcessLock::new(&lock_path), io, |io| {
            let configured_albums = crate::app_ops::load_sync_albums(&paths.db_path)?;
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

#[cfg(windows)]
fn launch_desktop_studio(
    paths: &CliPaths,
    minimized: bool,
    gui_host: bool,
    err_out: &mut dyn Write,
) -> i32 {
    if gui_host {
        crate::desktop::shell::window::run_desktop_app(
            &paths.app_home,
            &paths.config_path,
            &paths.db_path,
            minimized,
        )
    } else {
        match ensure_desktop_app_running(
            &paths.app_home,
            &paths.config_path,
            &paths.db_path,
            minimized,
        ) {
            Ok(_) => 0,
            Err(err) => {
                let _ = writeln!(err_out, "Error: {err}");
                1
            }
        }
    }
}

#[cfg(all(feature = "gpui-studio", target_os = "linux"))]
fn launch_desktop_studio(
    paths: &CliPaths,
    minimized: bool,
    _gui_host: bool,
    err_out: &mut dyn Write,
) -> i32 {
    if minimized {
        let _ = writeln!(
            err_out,
            "Error: Linux Studio has no tray. Run app without --minimized."
        );
        return 1;
    }
    #[cfg(target_os = "linux")]
    if !["DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET"]
        .into_iter()
        .any(|var| std::env::var_os(var).is_some_and(|value| !value.is_empty()))
    {
        let _ = writeln!(
            err_out,
            "Error: Linux Studio needs a graphical X11 or Wayland session. Use the CLI on headless hosts."
        );
        return 1;
    }
    crate::desktop::shell::window::run_desktop_app(
        &paths.app_home,
        &paths.config_path,
        &paths.db_path,
        false,
    )
}

#[cfg(not(any(windows, all(feature = "gpui-studio", target_os = "linux"))))]
fn launch_desktop_studio(
    _paths: &CliPaths,
    _minimized: bool,
    _gui_host: bool,
    err_out: &mut dyn Write,
) -> i32 {
    let message = if cfg!(target_os = "linux") {
        "Error: this Linux build does not include Studio. Build with --features gpui-studio or use the headless CLI."
    } else {
        "Error: Desktop Studio is unavailable on this platform. Use the headless CLI."
    };
    let _ = writeln!(err_out, "{message}");
    1
}

/// Which search-based Google Photos pass the shared search handler runs.
#[derive(Clone, Copy)]
enum SearchArchiveOp {
    Trash,
    Archive,
}

impl SearchArchiveOp {
    const fn job_name(self) -> &'static str {
        match self {
            Self::Trash => "search-and-trash",
            Self::Archive => "search-and-archive",
        }
    }
}

fn handle_vacuum(paths: &CliPaths, io: &mut CliIo<'_>) -> Result<i32, AppError> {
    if paths.db_path.is_file() {
        let lock_path = resolve_lock_path_with_root(&paths.db_path, &paths.app_home);
        with_lock(ProcessLock::new(&lock_path), io, |io| {
            cmd_vacuum(&paths.db_path, io.format, io.out)
        })
    } else {
        cmd_vacuum(&paths.db_path, io.format, io.out)
    }
}

fn handle_rebuild_indexes(paths: &CliPaths, io: &mut CliIo<'_>) -> Result<i32, AppError> {
    if paths.db_path.is_file() {
        let lock_path = resolve_lock_path_with_root(&paths.db_path, &paths.app_home);
        with_lock(ProcessLock::new(&lock_path), io, |io| {
            cmd_rebuild_indexes(&paths.db_path, io.format, io.out)
        })
    } else {
        cmd_rebuild_indexes(&paths.db_path, io.format, io.out)
    }
}

fn handle_reset_account(
    paths: &CliPaths,
    args: &ResetAccountArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let mode: ResetMode = args.mode.into();
    if args.dry_run || !paths.db_path.is_file() || mode == ResetMode::Discovery {
        cmd_reset_account(
            &paths.db_path,
            &args.uid,
            mode,
            args.dry_run,
            io.format,
            io.out,
        )
    } else {
        let lock_path = resolve_lock_path_with_root(&paths.db_path, &paths.app_home);
        with_lock(ProcessLock::new(&lock_path), io, |io| {
            cmd_reset_account(
                &paths.db_path,
                &args.uid,
                mode,
                args.dry_run,
                io.format,
                io.out,
            )
        })
    }
}

fn handle_find_uid(paths: &CliPaths, args: &FindUidArgs, io: &mut CliIo<'_>) -> i32 {
    cmd_find_uid(
        &paths.app_home,
        &paths.db_path,
        FindUidCliOptions {
            queries: args.queries.clone(),
            uids: args.uid.clone(),
            limit: args.limit,
            org_only: args.org,
            post_keywords: args.search_posts.clone(),
            post_limit: crate::cli::weibo::resolve_post_limit(args.post_limit),
            format: io.format,
        },
        io,
    )
}

fn handle_weibo_follow(
    paths: &CliPaths,
    args: &WeiboFollowArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let opts = WeiboFollowCliOptions {
        uids: args.uid.clone(),
        albums: args.album.clone(),
        follow: args.follow,
        limit: args.limit,
        format: io.format,
    };
    cmd_weibo_follow(&paths.app_home, &paths.db_path, &opts, io)
}

fn handle_sino_vietnamese(args: &SinoVietnameseArgs, io: &mut CliIo<'_>) -> Result<i32, AppError> {
    cmd_sino_vietnamese(
        &args.text,
        args.reverse,
        args.han_mode.into(),
        io.format,
        io.out,
    )
}

fn handle_set_covers(
    paths: &CliPaths,
    args: &SetCoversArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let app_home = &paths.app_home;
    let db_path = &paths.db_path;
    if args.dry_run {
        cmd_set_covers(
            SetCoversParams {
                gp_auth_data: "",
                db_path,
                album_filters: args.album.as_slice(),
                dry_run: true,
                force: args.force,
                stop_event: None,
            },
            io,
        )
    } else {
        with_db_and_maint_locks(db_path, app_home, io, false, |io| {
            let gp_auth_data = load_gp_auth_data()?;
            with_job_logging_and_signals(app_home, "set-covers", |shutdown| {
                cmd_set_covers(
                    SetCoversParams {
                        gp_auth_data: &gp_auth_data,
                        db_path,
                        album_filters: args.album.as_slice(),
                        dry_run: false,
                        force: args.force,
                        stop_event: Some(&shutdown.stop_event),
                    },
                    io,
                )
            })
        })
    }
}

fn handle_set_sort_order(
    paths: &CliPaths,
    args: &SetSortOrderArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let app_home = &paths.app_home;
    let db_path = &paths.db_path;
    if args.dry_run {
        cmd_set_sort_order("", db_path, &args.album, true, io, None)
    } else {
        with_db_and_maint_locks(db_path, app_home, io, false, |io| {
            let gp_auth_data = load_gp_auth_data()?;
            with_job_logging_and_signals(app_home, "set-sort-order", |shutdown| {
                cmd_set_sort_order(
                    &gp_auth_data,
                    db_path,
                    &args.album,
                    false,
                    io,
                    Some(&shutdown.stop_event),
                )
            })
        })
    }
}

struct CliPaths {
    app_home: PathBuf,
    config_path: PathBuf,
    db_path: PathBuf,
}

fn dispatch_album_command(
    app_home: &Path,
    config_path: &Path,
    db_path: &Path,
    album_cmd: &crate::cli::AlbumCmdArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    match &album_cmd.action {
        AlbumSubcommand::CoverCandidates(args) => headless::cover_candidates(db_path, args, io),
        AlbumSubcommand::List(flags) => cmd_album_list(
            db_path,
            io.format,
            flags.filter.as_deref(),
            flags.limit,
            io.out,
        ),
        AlbumSubcommand::Set(set) => {
            let gp_auth_data = load_gp_auth_data()
                .ok()
                .filter(|value| !value.trim().is_empty());
            cmd_album_set(
                AlbumSetParams {
                    app_home,
                    config_path,
                    db_path,
                    rename_from: set.rename_from.as_deref(),
                    name: &set.name,
                    han: set.han.as_deref(),
                    uids: set.uids.as_slice(),
                    gp_auth_data: gp_auth_data.as_deref(),
                },
                io,
            )
        }
        AlbumSubcommand::Bind(args) => {
            if args.apply && args.id.is_none() && !args.create {
                return Err(AppError::InvalidInput(
                    "--apply requires either --id or --create.".to_owned(),
                ));
            }
            let run = |io: &mut CliIo<'_>| {
                let auth = load_gp_auth_data()?;
                let client = w2g_gphotos::rpc::client::GPhotosClient::new(&auth, "", "", None)
                    .map_err(w2g_sync::SyncError::from_gphotos)?;
                bind_album(db_path, args, &client, io)
            };
            if args.apply {
                with_db_and_maint_locks(db_path, app_home, io, false, run)
            } else {
                run(io)
            }
        }
        AlbumSubcommand::Remove(rem) => {
            cmd_album_remove(app_home, config_path, db_path, &rem.name, io)
        }
        AlbumSubcommand::Shards(shards_args) => cmd_album_shards(db_path, shards_args, io.out),
        AlbumSubcommand::RepairShards(args) => {
            if args.apply {
                with_db_and_maint_locks(db_path, app_home, io, false, |io| {
                    let auth = load_gp_auth_data()?;
                    with_job_logging_and_signals(app_home, "album-repair-shards", |shutdown| {
                        cmd_album_repair_shards(
                            &auth,
                            db_path,
                            args,
                            Some(&shutdown.stop_event),
                            io.out,
                        )
                    })
                })
            } else {
                cmd_album_repair_shards(&load_gp_auth_data()?, db_path, args, None, io.out)
            }
        }
        AlbumSubcommand::Split(split_args) => {
            if split_args.dry_run {
                cmd_album_split("", db_path, split_args, None, io.out)
            } else {
                let lock_path = resolve_lock_path_with_root(db_path, app_home);
                with_lock(ProcessLock::new(&lock_path), io, |io| {
                    let gp_auth_data = load_gp_auth_data()?;
                    with_job_logging_and_signals(app_home, "album-split", |shutdown| {
                        cmd_album_split(
                            &gp_auth_data,
                            db_path,
                            split_args,
                            Some(&shutdown.stop_event),
                            io.out,
                        )
                    })
                })
            }
        }
        AlbumSubcommand::PruneShells(prune_args) => {
            dispatch_prune_shells(app_home, db_path, prune_args, io)
        }
        AlbumSubcommand::RemoveItems(remove_args) => {
            dispatch_remove_items(app_home, db_path, remove_args, io)
        }
    }
}

fn dispatch_remove_items(
    app_home: &Path,
    db_path: &Path,
    args: &AlbumRemoveItemsArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    if !args.apply {
        let gp_auth_data = load_gp_auth_data()?;
        return cmd_album_remove_items(&gp_auth_data, db_path, args, None, io.out);
    }
    // Hold the database run lock: a concurrent sync/split may rewrite album membership
    // while pages are read and items are removed.
    with_db_and_maint_locks(db_path, app_home, io, false, |io| {
        let gp_auth_data = load_gp_auth_data()?;
        with_job_logging_and_signals(app_home, "album-remove-items", |shutdown| {
            cmd_album_remove_items(
                &gp_auth_data,
                db_path,
                args,
                Some(&shutdown.stop_event),
                io.out,
            )
        })
    })
}

fn dispatch_prune_shells(
    app_home: &Path,
    db_path: &Path,
    args: &AlbumPruneShellsArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    if !args.apply {
        let gp_auth_data = load_gp_auth_data()?;
        return cmd_album_prune_shells(&gp_auth_data, db_path, args, None, io.out);
    }
    // Hold the database run lock too: a concurrent sync or split may rewrite album ids while
    // this pass lists and deletes, and a stale id snapshot would then mark the live albums stale.
    with_db_and_maint_locks(db_path, app_home, io, false, |io| {
        let gp_auth_data = load_gp_auth_data()?;
        with_job_logging_and_signals(app_home, "album-prune-shells", |shutdown| {
            cmd_album_prune_shells(
                &gp_auth_data,
                db_path,
                args,
                Some(&shutdown.stop_event),
                io.out,
            )
        })
    })
}

fn dispatch_photo_command(
    app_home: &Path,
    db_path: &Path,
    photo_cmd: &crate::cli::PhotoCmdArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    match &photo_cmd.action {
        PhotoSubcommand::List(args) => cmd_photo_list(db_path, args, io.out),
        PhotoSubcommand::Show(args) => cmd_photo_show(db_path, args, io.out),
        PhotoSubcommand::Preview(args) => cmd_photo_preview(db_path, args, io.out),
        PhotoSubcommand::SetCover(args) => cmd_photo_set_cover(db_path, args, io.out),
        PhotoSubcommand::Trash(args) => dispatch_photo_action(
            app_home,
            db_path,
            PhotoActionKind::Trash,
            &args.targets,
            args.note.as_deref(),
            io,
        ),
        PhotoSubcommand::Archive(args) => dispatch_photo_action(
            app_home,
            db_path,
            PhotoActionKind::Archive,
            &args.targets,
            args.note.as_deref(),
            io,
        ),
        PhotoSubcommand::Unarchive(args) => dispatch_photo_action(
            app_home,
            db_path,
            PhotoActionKind::Unarchive,
            args,
            None,
            io,
        ),
        PhotoSubcommand::Restore(args) => {
            dispatch_photo_action(app_home, db_path, PhotoActionKind::Restore, args, None, io)
        }
        PhotoSubcommand::Requeue(args) => cmd_photo_requeue(db_path, args, io.out),
    }
}

fn dispatch_photo_action(
    app_home: &Path,
    db_path: &Path,
    action: PhotoActionKind,
    args: &crate::cli::PhotoTargetArgs,
    note: Option<&str>,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let run_with_auth = |gp_auth_data: &str,
                         stop_event: Option<&w2g_core::shutdown::StopEvent>,
                         out: &mut dyn Write| {
        if args.stdin {
            let stdin = std::io::stdin();
            let mut locked = stdin.lock();
            cmd_photo_action_with_reader(
                PhotoActionParams {
                    gp_auth_data,
                    db_path,
                    action,
                    args,
                    note,
                    stop_event,
                },
                Some(&mut locked),
                out,
            )
        } else {
            cmd_photo_action_with_reader(
                PhotoActionParams {
                    gp_auth_data,
                    db_path,
                    action,
                    args,
                    note,
                    stop_event,
                },
                None,
                out,
            )
        }
    };

    if args.dry_run {
        run_with_auth("", None, io.out)
    } else {
        // Live Google Photos mutations serialize with sync (DB run lock) and
        // other maintenance jobs (maint lock), acquired in db->maint order.
        with_db_and_maint_locks(db_path, app_home, io, false, |io| {
            let gp_auth_data = load_gp_auth_data()?;
            let job_name = format!("photo-{}", action.as_str());
            with_job_logging_and_signals(app_home, &job_name, |shutdown| {
                run_with_auth(&gp_auth_data, Some(&shutdown.stop_event), io.out)
            })
        })
    }
}

fn dispatch_search_archive_command(
    cli: &Cli,
    op: SearchArchiveOp,
    paths: &CliPaths,
    args: &SearchTrashArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let CliPaths {
        app_home,
        config_path,
        db_path,
    } = paths;
    let dry_run = args.dry_run;
    let job_name = op.job_name();
    let run_pass = |io: &mut CliIo<'_>| {
        let load_args = build_load_args(cli, config_path, db_path, true);
        let configured_albums = load_configured_albums_for_settings(db_path)?;
        let mut settings = load_settings_with_albums(&load_args, app_home, &configured_albums)?;
        apply_search_trash_cli_albums(
            &mut settings.search_trash,
            &settings.albums,
            &args.album,
            &args.exclude_album,
        )?;
        with_job_logging_and_signals(app_home, job_name, |shutdown| {
            let failed = match op {
                SearchArchiveOp::Trash => {
                    let sum = search_and_trash_pass(
                        &settings,
                        &settings.db_path,
                        None,
                        dry_run,
                        Some(&shutdown.stop_event),
                    )?;
                    if let Some(format) = io.format {
                        format.write(
                            io.out,
                            &SearchTrashJson {
                                ok: sum.is_successful(),
                                dry_run,
                                summary: &sum,
                            },
                        )?;
                    }
                    !sum.is_successful()
                }
                SearchArchiveOp::Archive => {
                    let sum = search_and_archive_pass(
                        &settings,
                        &settings.db_path,
                        None,
                        dry_run,
                        Some(&shutdown.stop_event),
                    )?;
                    if let Some(format) = io.format {
                        format.write(
                            io.out,
                            &SearchArchiveJson {
                                ok: sum.is_successful(),
                                dry_run,
                                summary: &sum,
                            },
                        )?;
                    }
                    !sum.is_successful()
                }
            };
            Ok(i32::from(failed))
        })
    };
    with_db_and_maint_locks(db_path, app_home, io, dry_run, run_pass)
}

fn dispatch_archive_to_trash(
    app_home: &Path,
    db_path: &Path,
    dry: &DryRunArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    with_db_and_maint_locks(db_path, app_home, io, dry.dry_run, |io| {
        let gp_auth_data = load_gp_auth_data()?;
        with_job_logging_and_signals(app_home, "archive-to-trash", |shutdown| {
            let sum = archive_to_trash_pass(
                &gp_auth_data,
                db_path,
                None,
                dry.dry_run,
                Some(&shutdown.stop_event),
            )?;
            if let Some(format) = io.format {
                format.write(
                    io.out,
                    &ArchiveTrashJson {
                        ok: !sum.has_failures(),
                        dry_run: dry.dry_run,
                        summary: &sum,
                    },
                )?;
            }
            Ok(i32::from(sum.has_failures()))
        })
    })
}

fn dispatch_restore_trash(
    app_home: &Path,
    db_path: &Path,
    args: &RestoreTrashArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    if !args.keyword.iter().any(|k| !k.trim().is_empty()) {
        return Err(AppError::Sync(w2g_sync::SyncError::InvalidInput(
            "At least one non-empty --keyword is required for restore-trash.".to_owned(),
        )));
    }
    with_db_and_maint_locks(db_path, app_home, io, args.dry_run, |io| {
        let gp_auth_data = if args.dry_run {
            String::new()
        } else {
            load_gp_auth_data()?
        };
        with_job_logging_and_signals(app_home, "restore-trash", |shutdown| {
            let restored = restore_trash_sources_pass(
                &gp_auth_data,
                db_path,
                None,
                &args.keyword,
                args.dry_run,
                Some(&shutdown.stop_event),
            )?;
            if let Some(format) = io.format {
                format.write(
                    io.out,
                    &RestoreTrashJson {
                        ok: true,
                        dry_run: args.dry_run,
                        keywords: &args.keyword,
                        restored,
                    },
                )?;
            }
            Ok(0)
        })
    })
}

fn dispatch_auth_command(
    paths: &CliPaths,
    auth_cmd: &crate::cli::AuthCmdArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let store = w2g_core::credentials::default_credential_store();
    match &auth_cmd.action {
        AuthSubcommand::Status(_) => cmd_auth_status(&paths.app_home, store, io.format, io.out),
        AuthSubcommand::Set(args) => {
            let stdin = std::io::stdin();
            let mut locked = stdin.lock();
            cmd_auth_set_with_reader(store.as_ref(), args.target, &mut locked, io.format, io.out)
        }
        AuthSubcommand::Clear(args) => {
            cmd_auth_clear(store.as_ref(), args.target, io.format, io.out)
        }
        AuthSubcommand::QrLogin(_) => {
            let shutdown = Arc::new(GracefulShutdown::new());
            let _signal_guard = install_signal_handler(&shutdown);
            let stop = shutdown.stop_event.clone();
            cmd_auth_qr_login(store.as_ref(), &stop, io.format, io.out, io.err)
        }
        AuthSubcommand::GoogleLogin(args) => {
            let shutdown = Arc::new(GracefulShutdown::new());
            let _signal_guard = install_signal_handler(&shutdown);
            let stop = shutdown.stop_event.clone();
            let stdin = std::io::stdin();
            let mut locked = stdin.lock();
            cmd_auth_google_login_with_reader(
                store.as_ref(),
                &paths.app_home,
                &paths.db_path,
                args,
                &mut locked,
                &stop,
                io.format,
                io.out,
            )
        }
    }
}

/// Dispatch a parsed [`Cli`] command with injectable stdout/stderr streams and return its exit code.
pub(super) fn dispatch_with_io(
    cli: &Cli,
    out: &mut dyn Write,
    err: &mut dyn Write,
    run_sync: SyncRunner,
) -> i32 {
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

    let res: Result<i32, AppError> = match command {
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
            io.emit_error(&app_err.to_string());
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[test]
    fn sync_upgrades_before_loading_albums_and_discovery_cannot_upgrade_under_contention() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("state.sqlite3");
        w2g_db::demo::create_v20(&path).unwrap();
        let run = |args: &[&str]| {
            let mut out = Vec::new();
            let mut err = Vec::new();
            let code = crate::cli::run_with_args_io_and_sync(
                ["weibo2gphotos", "--home", home.path().to_str().unwrap()]
                    .into_iter()
                    .chain(args.iter().copied()),
                &mut out,
                &mut err,
                |settings, db, _, _, _| {
                    assert_eq!(settings.albums[0].0, "Alpine light");
                    assert_eq!(db.job_runs.recent(1).unwrap(), []);
                    Ok(SyncStats::default())
                },
            );
            (code, String::from_utf8(out).unwrap())
        };
        let lock = crate::platform::lock::acquire_run_lock_for_db(&path, home.path()).unwrap();
        let sync = ["sync", "--dry-run", "--album", "Alpine light", "--json"];
        assert_eq!(run(&sync).0, 2);
        let (code, message) = run(&[
            "reset-account",
            "--mode",
            "discovery",
            "--uid",
            "7000001",
            "--json",
        ]);
        assert_eq!(code, 1, "{message}");
        assert!(message.contains("schema v20"), "{message}");
        assert_eq!(w2g_db::read_user_version(&path), Some(20));
        drop(lock);
        let (code, message) = run(&sync);
        assert_eq!(code, 0, "{message}");
        assert_eq!(
            w2g_db::read_user_version(&path),
            Some(w2g_core::constants::SCHEMA_VERSION)
        );
    }

    #[test]
    fn sync_toon_reports_success_and_preserves_large_counters() {
        fn stats(dry_run: bool) -> SyncStats {
            SyncStats {
                posts_checked: 5,
                uploaded: if dry_run { 0 } else { 3 },
                bytes_downloaded: 9_007_199_254_740_993,
                ..Default::default()
            }
        }

        let home = tempfile::tempdir().unwrap();
        for dry_run in [false, true] {
            let args = [
                "weibo2gphotos",
                "--home",
                home.path().to_str().unwrap(),
                "sync",
                "--toon",
                "--uids",
                "100",
                "--wall-pages",
                "2",
            ]
            .into_iter()
            .chain(dry_run.then_some("--dry-run"));
            let mut out = Vec::new();
            let mut err = Vec::new();
            let code = crate::cli::run_with_args_io_and_sync(
                args,
                &mut out,
                &mut err,
                |settings, db, _, wall_pages, _| {
                    assert_eq!(settings.albums[0].1, ["100"]);
                    assert_eq!(db.db_path, settings.app_home.join("state.sqlite3"));
                    assert_eq!(wall_pages, Some(2));
                    Ok(stats(settings.dry_run))
                },
            );
            assert_eq!((code, std::str::from_utf8(&err).unwrap()), (0, ""));
            let decoded: serde_json::Value =
                toon_format::decode_strict(std::str::from_utf8(&out).unwrap()).unwrap();
            assert_eq!(
                decoded,
                serde_json::json!({
                    "ok": true,
                    "mode": "foreground",
                    "dry_run": dry_run,
                    "stats": stats(dry_run),
                })
            );
        }
    }

    #[test]
    fn maintenance_reports_incomplete_search_without_hiding_observed_matches() {
        use w2g_sync::maint::search_trash::SearchScanStatus;

        let matched = SearchTrashSummary {
            sources_checked: 2,
            completed_sources: 2,
            capped_collections: vec!["Fixture collection".to_owned()],
            matched: 2,
            status: SearchScanStatus::Partial,
            required_pages_read: 7,
            ..Default::default()
        };
        let report = SearchTrashJson {
            ok: matched.is_successful(),
            dry_run: true,
            summary: &matched,
        };
        let mut json = Vec::new();
        OutputFormat::Json.write(&mut json, &report).unwrap();
        let mut toon = Vec::new();
        OutputFormat::Toon.write(&mut toon, &report).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&json).unwrap();
        let toon: serde_json::Value =
            toon_format::decode_strict(std::str::from_utf8(&toon).unwrap()).unwrap();
        assert_eq!(json, toon);
        assert_eq!(json["ok"], false);
        assert_eq!(json["status"], "partial");
        assert_eq!(json["required_pages_read"], 7);
        assert_eq!(json["completed_sources"], 2);
        assert_eq!(json["capped_collections"][0], "Fixture collection");
        assert_eq!(json["matched"], 2);
        assert_eq!(json["trashed"], 0);
        assert_eq!(json["failed"], 0);
    }

    #[test]
    fn interrupted_search_apply_retains_scan_status_and_reports_remaining_work() {
        use std::num::NonZeroUsize;

        let trash = SearchTrashSummary {
            matched: 51,
            trashed: 50,
            not_completed: NonZeroUsize::new(1),
            ..Default::default()
        };
        let archive = SearchArchiveSummary {
            matched: 51,
            archived: 50,
            not_completed: NonZeroUsize::new(1),
            ..Default::default()
        };
        for format in [OutputFormat::Json, OutputFormat::Toon] {
            let mut trash_out = Vec::new();
            let mut archive_out = Vec::new();
            format
                .write(
                    &mut trash_out,
                    &SearchTrashJson {
                        ok: trash.is_successful(),
                        dry_run: false,
                        summary: &trash,
                    },
                )
                .unwrap();
            format
                .write(
                    &mut archive_out,
                    &SearchArchiveJson {
                        ok: archive.is_successful(),
                        dry_run: false,
                        summary: &archive,
                    },
                )
                .unwrap();
            for (raw, metric) in [(trash_out, "trashed"), (archive_out, "archived")] {
                let report: serde_json::Value = match format {
                    OutputFormat::Json => serde_json::from_slice(&raw).unwrap(),
                    OutputFormat::Toon => {
                        toon_format::decode_strict(std::str::from_utf8(&raw).unwrap()).unwrap()
                    }
                };
                assert_eq!(report["ok"], false);
                assert_eq!(report["status"], "complete");
                assert_eq!(report["matched"], 51);
                assert_eq!(report[metric], 50);
                assert_eq!(report["failed"], 0);
                assert_eq!(report["not_completed"], 1);
            }
        }
    }

    #[test]
    fn resolve_cli_paths_absolutizes_relative_home() {
        let cli = Cli::parse_from([
            "weibo2gphotos",
            "--home",
            "mock_home/studio",
            "--db",
            "mock.db",
        ]);
        let (home, cfg, db) = resolve_cli_paths(&cli);
        assert!(home.is_absolute(), "home must be absolute: {home:?}");
        assert_eq!(cfg, home.join("config.toml"));
        assert_eq!(db, home.join("mock.db"));
    }
}
