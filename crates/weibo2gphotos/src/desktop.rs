//! Desktop Studio backend runtime, loopback IPC, and native GPUI shell.

pub(crate) mod auth_probe;
pub(crate) mod config_service;
pub mod dashboard_cache;
#[cfg(feature = "studio-demo")]
pub mod demo;
#[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
pub(crate) mod gpui_ui;
pub mod ipc;
pub mod ipc_server;
pub(crate) mod jobs;
mod jobs_maintenance;
mod jobs_sync;
pub mod runtime;
pub mod scheduler;
#[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
pub(crate) mod shell;
pub mod types;
pub(crate) mod watcher;
