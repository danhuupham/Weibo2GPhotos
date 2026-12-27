//! Headless Weibo-to-Google-Photos sync engine, scheduler, post-batch metadata worker,
//! progress reporting, and maintenance services.

#![forbid(unsafe_code)]

mod album_bindings;
pub mod commit;
pub mod cpu;
pub mod dedup;
pub mod discovery;
pub mod error;
mod execution_scope;
pub mod maint;
pub mod models;
mod plan_display;
pub mod ports;
pub mod post_batch;
pub mod progress;
pub mod run_plan;
pub mod scheduler;
pub mod screen;
pub mod sync_run;

pub use error::SyncError;

/// Fallback wait slice so external raw [`w2g_core::shutdown::StopEvent`] signals still wake promptly.
pub(crate) const EXTERNAL_STOP_FALLBACK: std::time::Duration =
    std::time::Duration::from_millis(250);
