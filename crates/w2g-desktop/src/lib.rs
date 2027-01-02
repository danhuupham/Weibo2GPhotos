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
pub mod opencode;
pub mod runtime;
pub mod scheduler;
pub mod services;
pub mod types;
pub mod updates;
pub mod watcher;
