//! Unified Windows CLI and Desktop Studio host binary (`weibo2gphotos.exe`).

use std::process::ExitCode;

fn main() -> ExitCode {
    weibo2gphotos::platform::cpu::install_sync_thread_priority_hook();
    let raw_args: Vec<_> = std::env::args_os().collect();
    weibo2gphotos::cli::cli_entrypoint_with_args(raw_args)
}
