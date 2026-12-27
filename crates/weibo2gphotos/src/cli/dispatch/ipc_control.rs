use super::{CliIo, CliPaths};
#[cfg(windows)]
use crate::cli::SyncArgs;
use crate::cli::foreground;
#[cfg(windows)]
use crate::error::AppError;
use serde::Serialize;
use std::io::Write;
use std::path::Path;
#[cfg(windows)]
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
#[cfg(windows)]
use w2g_core::paths::resolve_path;
#[cfg(windows)]
use w2g_desktop::ipc::{
    AppEndpoint, allow_foreground_window, probe_or_wait_starting_app, send_app_show,
    send_app_sync_start,
};
use w2g_desktop::ipc::{
    IpcError, app_lock_path_for_db, fetch_app_state, probe_running_app, send_app_quit,
    send_app_stop,
};
use w2g_desktop::types::JobKind;
#[cfg(windows)]
use w2g_desktop::types::SyncStartReq;

#[cfg(windows)]
const BACKGROUND_WAIT_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(windows)]
const BACKGROUND_POLL_INTERVAL: Duration = Duration::from_millis(150);
const STOP_WAIT_TIMEOUT: Duration = Duration::from_secs(180);
const STOP_POLL_INTERVAL: Duration = Duration::from_millis(250);
const QUIT_WAIT_TIMEOUT: Duration = Duration::from_secs(15);
const QUIT_POLL_INTERVAL: Duration = Duration::from_millis(200);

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

#[cfg(windows)]
fn apply_no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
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

pub(super) fn handle_stop(db_path: &Path, force: bool, io: &mut CliIo<'_>) -> i32 {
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

pub(super) fn handle_quit(db_path: &Path, io: &mut CliIo<'_>) -> i32 {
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
pub(super) fn handle_sync_background(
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

#[cfg(windows)]
pub(super) fn launch_desktop_studio(
    paths: &CliPaths,
    minimized: bool,
    gui_host: bool,
    err_out: &mut dyn Write,
) -> i32 {
    if gui_host {
        w2g_studio::run_desktop_app(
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
pub(super) fn launch_desktop_studio(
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
    w2g_studio::run_desktop_app(&paths.app_home, &paths.config_path, &paths.db_path, false)
}

#[cfg(not(any(windows, all(feature = "gpui-studio", target_os = "linux"))))]
pub(super) fn launch_desktop_studio(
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
