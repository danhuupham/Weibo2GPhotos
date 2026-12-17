//! Windowless Windows launcher (`weibo2gphotos-studio.exe`) for Desktop Studio.
//!
//! Compiles with `#![cfg_attr(windows, windows_subsystem = "windows")]` so GUI/tray launches from Explorer,
//! shortcuts, or `HKCU\...\Run` never flash a console window while spawning the sibling
//! `weibo2gphotos.exe` host with `CREATE_NO_WINDOW`.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    use std::io::Write;
    let _ = writeln!(
        std::io::stderr().lock(),
        "Desktop Studio requires Windows. Use the weibo2gphotos CLI instead."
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
