//! Headless CLI and native Desktop Studio host binary.

#![forbid(unsafe_code)]

use std::process::ExitCode;

fn main() -> ExitCode {
    let raw_args: Vec<_> = std::env::args_os().collect();
    #[cfg(windows)]
    if let Some(exit) = w2g_desktop::updates::native::startup(&raw_args) {
        return exit;
    }
    w2g_desktop::app_ops::install_sync_thread_priority_hook();
    w2g_platform::keyring::install_os_keyring_store();
    weibo2gphotos::cli::cli_entrypoint_with_args(raw_args)
}
