//! Headless Desktop Studio backend runtime, job orchestration, scheduler,
//! Live Feed watcher, authenticated loopback IPC, dashboard query cache, and shared services.

#![forbid(unsafe_code)]

pub mod app_ops;
pub mod auth_probe;
pub mod config_service;
pub mod dashboard_cache;
#[cfg(feature = "demo")]
pub mod demo;
pub mod foreground;
pub mod formatting;
pub mod ipc;
pub mod ipc_server;
pub mod jobs;
pub mod runtime;
pub mod scheduler;
pub mod services;
pub mod types;
pub mod updates;
pub mod watcher;

/// Discover portrait inference adapters without opening a library or using account credentials.
///
/// The first tuple element is the persistent adapter key; the second is the display label.
/// This can initialize GPU drivers and must run off the Studio UI thread.
///
/// # Errors
/// Returns a diagnostic when the runtime cannot enumerate adapters.
pub fn inference_adapters() -> Result<Vec<(String, String)>, String> {
    w2g_sync::sync_run::inference_adapters().map_err(|error| error.to_string())
}
