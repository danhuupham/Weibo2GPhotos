//! Offline tests for two-stage uploads, album recovery, dedup fallback, and binary-split commits.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard};

use w2g_core::logging::shutdown_logging;
use w2g_gphotos::rpc::client::RpcBackend;

#[cfg(test)]
mod destinations;
#[cfg(test)]
mod priority;
#[cfg(test)]
mod recovery;

static LOG_TEST_LOCK: Mutex<()> = Mutex::new(());

pub(super) struct LoggingTestGuard {
    _guard: MutexGuard<'static, ()>,
}

impl LoggingTestGuard {
    pub(super) fn acquire() -> Self {
        Self {
            _guard: w2g_core::lock_mutex(&LOG_TEST_LOCK),
        }
    }
}

impl Drop for LoggingTestGuard {
    fn drop(&mut self) {
        shutdown_logging();
    }
}

pub(super) struct BinarySplitMockBackend {
    pub(super) poisoned_files: HashSet<String>,
    pub(super) transient_prefix: Option<String>,
    pub(super) auth_fail_file: Option<String>,
    pub(super) panic_on_file: Option<String>,
    pub(super) batch_sizes: Mutex<Vec<usize>>,
    pub(super) single_commits: Mutex<Vec<String>>,
}

impl BinarySplitMockBackend {
    pub(super) fn new(
        poisoned_files: &[&str],
        transient_prefix: Option<&str>,
        auth_fail_file: Option<&str>,
    ) -> Arc<Self> {
        Self::with_panic(poisoned_files, transient_prefix, auth_fail_file, None)
    }

    pub(super) fn with_panic(
        poisoned_files: &[&str],
        transient_prefix: Option<&str>,
        auth_fail_file: Option<&str>,
        panic_on_file: Option<&str>,
    ) -> Arc<Self> {
        Arc::new(Self {
            poisoned_files: poisoned_files.iter().map(|s| (*s).to_owned()).collect(),
            transient_prefix: transient_prefix.map(str::to_owned),
            auth_fail_file: auth_fail_file.map(str::to_owned),
            panic_on_file: panic_on_file.map(str::to_owned),
            batch_sizes: Mutex::new(Vec::new()),
            single_commits: Mutex::new(Vec::new()),
        })
    }

    pub(super) fn as_backend(self: &Arc<Self>) -> Arc<dyn RpcBackend> {
        Arc::<Self>::clone(self)
    }

    pub(super) fn assert_no_simulated_panic(&self, file_name: &str) {
        assert!(
            self.panic_on_file.as_deref() != Some(file_name),
            "simulated worker panic on {file_name}"
        );
    }
}
