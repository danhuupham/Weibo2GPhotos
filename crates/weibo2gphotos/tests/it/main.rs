//! Integration test suite for `weibo2gphotos`.

use std::sync::Mutex;

/// Process-wide guard serializing tests that initialize or tear down the global logger.
pub(crate) static LOG_TEST_LOCK: Mutex<()> = Mutex::new(());

mod cli_weibo;
mod dashboard_cache;
mod desktop;
#[cfg(target_os = "linux")]
mod linux_cli;
mod platform_and_tools;
mod progress_maintenance_cli;
mod sync_plan_cli;
