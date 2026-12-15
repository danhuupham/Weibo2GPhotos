//! Windowless Windows launcher (`weibo2gphotos-studio.exe`) for Desktop Studio.
//!
//! Compiles with `#![windows_subsystem = "windows"]` so GUI/tray launches from Explorer,
//! shortcuts, or `HKCU\...\Run` never flash a console window while spawning the sibling
//! `weibo2gphotos.exe` host with `CREATE_NO_WINDOW`.
#![windows_subsystem = "windows"]

use std::ffi::OsString;
use std::io;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};

const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, thiserror::Error)]
enum LauncherError {
    #[error("Failed to locate current executable: {0}")]
    LocateExecutable(#[source] io::Error),
    #[error("Sibling binary not found at {}", .0.display())]
    MissingSibling(PathBuf),
    #[error("Failed to launch {}: {source}", path.display())]
    Spawn {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

fn sibling_cli_path() -> Result<PathBuf, LauncherError> {
    let current = std::env::current_exe().map_err(LauncherError::LocateExecutable)?;
    Ok(current.with_file_name("weibo2gphotos.exe"))
}

/// Forward arguments to `weibo2gphotos.exe`, ensuring Desktop Studio runs in-process via
/// `app --gui-host` whenever no non-GUI subcommand or help/version flag is given.
#[cfg(test)]
fn build_forward_args(args: &[OsString]) -> Vec<OsString> {
    build_forward_args_and_detach(args).0
}

/// Also report whether the FWD launch is a detached GUI launch (app/`--gui-host`
/// with no help/version): only those may null stdio and return on spawn.
fn build_forward_args_and_detach(args: &[OsString]) -> (Vec<OsString>, bool) {
    let mut subcommand: Option<String> = None;
    let mut has_gui_host = false;
    let mut has_help_or_version = false;
    let mut idx = 0usize;

    while idx < args.len() {
        let s = args[idx].to_string_lossy();
        if s == "--gui-host" {
            has_gui_host = true;
            idx += 1;
            continue;
        }
        if matches!(s.as_ref(), "-h" | "--help" | "-V" | "--version") {
            has_help_or_version = true;
            idx += 1;
            continue;
        }
        if matches!(s.as_ref(), "--home" | "--config" | "--db") {
            idx += 2;
            continue;
        }
        if s.starts_with("--home=")
            || s.starts_with("--config=")
            || s.starts_with("--db=")
            || s == "--minimized"
        {
            idx += 1;
            continue;
        }
        if s.starts_with('-') {
            idx += 1;
            continue;
        }
        subcommand = Some(s.into_owned());
        idx += 1;
        break;
    }

    for arg in args.iter().skip(idx) {
        let s = arg.to_string_lossy();
        if s == "--gui-host" {
            has_gui_host = true;
        } else if matches!(s.as_ref(), "-h" | "--help" | "-V" | "--version") {
            has_help_or_version = true;
        }
    }

    let mut out = args.to_vec();
    if !has_help_or_version {
        match subcommand.as_deref() {
            None => {
                out.push(OsString::from("app"));
                out.push(OsString::from("--gui-host"));
            }
            Some("app") if !has_gui_host => {
                out.push(OsString::from("--gui-host"));
            }
            _ => {}
        }
    }
    let detach = !has_help_or_version && matches!(subcommand.as_deref(), None | Some("app"));
    (out, detach)
}

fn apply_no_window(cmd: &mut Command) {
    cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
}

fn run_launcher(args: &[OsString]) -> Result<ExitCode, LauncherError> {
    let cli_exe = sibling_cli_path()?;
    if !cli_exe.is_file() {
        return Err(LauncherError::MissingSibling(cli_exe));
    }

    let (forwarded, detach) = build_forward_args_and_detach(args);
    let mut cmd = Command::new(&cli_exe);
    cmd.args(&forwarded);
    if detach {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        apply_no_window(&mut cmd);
        cmd.spawn()
            .map(|_| ExitCode::SUCCESS)
            .map_err(|source| LauncherError::Spawn {
                path: cli_exe,
                source,
            })
    } else {
        // Non-GUI subcommands (status/sync/help/...): inherit this console,
        // wait for completion, and propagate the child's exit code.
        let status = cmd.status().map_err(|source| LauncherError::Spawn {
            path: cli_exe,
            source,
        })?;
        let code = status
            .code()
            .and_then(|c| u8::try_from(c).ok())
            .unwrap_or(1);
        Ok(ExitCode::from(code))
    }
}

#[expect(clippy::print_stderr, reason = "launcher CLI error output")]
fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match run_launcher(&args) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{build_forward_args, build_forward_args_and_detach};
    use std::ffi::OsString;

    fn as_os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn appends_app_gui_host_for_bare_and_flagged_gui_launches() {
        assert_eq!(
            build_forward_args(&as_os(&[])),
            as_os(&["app", "--gui-host"])
        );
        assert_eq!(
            build_forward_args(&as_os(&["--minimized"])),
            as_os(&["--minimized", "app", "--gui-host"])
        );
        assert_eq!(
            build_forward_args(&as_os(&[
                "--home",
                r"D:\Data",
                "--config",
                "c.toml",
                "--db",
                "d.db",
                "--minimized"
            ])),
            as_os(&[
                "--home",
                r"D:\Data",
                "--config",
                "c.toml",
                "--db",
                "d.db",
                "--minimized",
                "app",
                "--gui-host"
            ])
        );
        assert_eq!(
            build_forward_args(&as_os(&["--home=D:\\Data", "app", "--minimized"])),
            as_os(&["--home=D:\\Data", "app", "--minimized", "--gui-host"])
        );
        assert_eq!(
            build_forward_args(&as_os(&["app", "--gui-host"])),
            as_os(&["app", "--gui-host"])
        );
        assert_eq!(
            build_forward_args(&as_os(&["--home", r"D:\Data", "status", "--json"])),
            as_os(&["--home", r"D:\Data", "status", "--json"])
        );
        assert_eq!(build_forward_args(&as_os(&["--help"])), as_os(&["--help"]));
        assert_eq!(
            build_forward_args(&as_os(&["app", "--help"])),
            as_os(&["app", "--help"])
        );
    }

    #[test]
    fn detach_only_for_gui_launches() {
        let detach = |args: &[&str]| build_forward_args_and_detach(&as_os(args)).1;
        assert!(detach(&[]));
        assert!(detach(&["app"]));
        assert!(detach(&["--minimized"]));
        assert!(detach(&["app", "--gui-host"]));
        assert!(!detach(&["status", "--json"]));
        assert!(!detach(&["sync"]));
        assert!(!detach(&["--help"]));
        assert!(!detach(&["app", "--help"]));
        assert!(!detach(&["--version"]));
    }
}
