//! Windowless Windows launcher (`weibo2gphotos-studio.exe`) for Desktop Studio.
//!
//! Compiles with `#![cfg_attr(windows, windows_subsystem = "windows")]` so GUI/tray launches from Explorer,
//! shortcuts, or `HKCU\...\Run` never flash a console window while spawning the sibling
//! `weibo2gphotos.exe` host with `CREATE_NO_WINDOW`.
#![cfg_attr(windows, windows_subsystem = "windows")]
#![forbid(unsafe_code)]

#[cfg(not(any(windows, all(feature = "gpui-studio", target_os = "linux"))))]
fn main() -> std::process::ExitCode {
    use std::io::Write;
    let _ = writeln!(
        std::io::stderr().lock(),
        "This build does not include Desktop Studio. Use the weibo2gphotos CLI instead."
    );
    std::process::ExitCode::FAILURE
}

#[cfg(windows)]
#[path = "studio/windows.rs"]
mod windows;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    windows::run()
}

#[cfg(all(feature = "gpui-studio", target_os = "linux"))]
fn main() -> std::process::ExitCode {
    w2g_desktop::app_ops::install_sync_thread_priority_hook();
    w2g_platform::keyring::install_os_keyring_store();
    let mut args: Vec<_> = std::env::args_os().collect();
    args.insert(1, "app".into());
    weibo2gphotos::cli::cli_entrypoint_with_args(args)
}
