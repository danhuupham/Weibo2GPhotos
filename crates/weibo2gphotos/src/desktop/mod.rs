//! Desktop Studio backend runtime, loopback IPC, tray shell, and native `egui` UI.

pub(crate) mod auth_probe;
pub(crate) mod config_service;
pub mod dashboard_cache;
pub mod ipc;
pub mod ipc_server;
pub(crate) mod jobs;
mod jobs_maintenance;
mod jobs_sync;
pub mod runtime;
pub mod scheduler;
#[cfg(windows)]
pub(crate) mod shell;
pub mod types;
#[cfg(windows)]
pub mod ui;
pub(crate) mod watcher;
