//! Integration test suite for `w2g-desktop`.

use std::sync::Mutex;

/// Process-wide guard serializing tests that initialize or tear down the global logger.
pub(crate) static LOG_TEST_LOCK: Mutex<()> = Mutex::new(());

mod dashboard_cache;
mod desktop;
mod scheduler_and_services;
