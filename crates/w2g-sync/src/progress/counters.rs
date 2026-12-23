//! Thread-safe upload batch and discovery activity counters.

use std::sync::{Arc, Mutex};

use w2g_core::lock_mutex;

use crate::models::SyncStats;
use crate::progress::snapshot::{ActivitySnapshot, BatchSnapshot};

#[derive(Clone)]
struct ProgressHook(Arc<dyn Fn() + Send + Sync>);

impl std::fmt::Debug for ProgressHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProgressHook(..)")
    }
}

#[derive(Debug)]
struct NotifiedCell<T> {
    inner: Arc<Mutex<T>>,
    on_change: Option<ProgressHook>,
}

impl<T> Clone for NotifiedCell<T> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            on_change: self.on_change.clone(),
        }
    }
}

impl<T: Default> Default for NotifiedCell<T> {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(T::default())),
            on_change: None,
        }
    }
}

impl<T: Default> NotifiedCell<T> {
    fn with_notifier(on_change: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(T::default())),
            on_change: Some(ProgressHook(on_change)),
        }
    }

    fn update(&self, mutate: impl FnOnce(&mut T)) {
        let mut guard = lock_mutex(&self.inner);
        mutate(&mut guard);
        drop(guard);
        if let Some(ref hook) = self.on_change {
            (hook.0)();
        }
    }

    fn read<R>(&self, inspect: impl FnOnce(&T) -> R) -> R {
        let guard = lock_mutex(&self.inner);
        inspect(&guard)
    }
}

#[derive(Debug, Default)]
struct BatchInner {
    active: Option<ActiveBatch>,
}

#[derive(Debug, Clone)]
struct ActiveBatch {
    album: String,
    number: usize,
    total: usize,
}

/// Thread-safe progress tracker for the batch currently being uploaded.
#[derive(Debug, Clone, Default)]
pub struct BatchProgress(NotifiedCell<BatchInner>);

impl BatchProgress {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Construct a batch progress tracker that invokes `on_change` whenever the active batch changes.
    #[must_use]
    pub fn with_notifier(on_change: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self(NotifiedCell::with_notifier(on_change))
    }

    /// Mark the start of an upload batch.
    pub fn begin(&self, album: &str, number: usize, total: usize) {
        self.0.update(|guard| {
            guard.active = Some(ActiveBatch {
                album: album.to_owned(),
                number,
                total,
            });
        });
    }

    /// Clear the active batch once upload finishes or aborts.
    pub fn finish(&self) {
        self.0.update(|guard| {
            guard.active = None;
        });
    }

    /// Return a point-in-time snapshot of the active batch, if any.
    #[must_use]
    pub fn snapshot(&self) -> Option<BatchSnapshot> {
        self.0.read(|guard| {
            guard.active.as_ref().map(|b| BatchSnapshot {
                album: b.album.clone(),
                number: b.number,
                total: b.total,
            })
        })
    }
}

#[derive(Debug, Default)]
struct ActivityInner {
    snap: ActivitySnapshot,
}

/// Thread-safe tracker of how many UIDs are actively being discovered.
#[derive(Debug, Clone, Default)]
pub struct RunActivity(NotifiedCell<ActivityInner>);

impl RunActivity {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Construct a discovery activity tracker that invokes `on_change` on every progress update.
    #[must_use]
    pub fn with_notifier(on_change: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self(NotifiedCell::with_notifier(on_change))
    }

    pub fn set_run_id(&self, run_id: Option<i64>) {
        self.0.update(|guard| guard.snap.run_id = run_id);
    }

    pub fn start_discovery(&self, total_uids: usize) {
        self.0.update(|guard| {
            guard.snap.total_uids = total_uids;
            guard.snap.done_uids = 0;
            guard.snap.discovering = true;
        });
    }

    pub fn mark_uid_discovered(&self) {
        self.0.update(|guard| {
            guard.snap.done_uids = guard
                .snap
                .done_uids
                .saturating_add(1)
                .min(guard.snap.total_uids);
        });
    }

    pub fn finish_discovery(&self) {
        self.0.update(|guard| {
            guard.snap.discovering = false;
        });
    }

    pub fn update_from_stats(&self, stats: &SyncStats) {
        self.0.update(|guard| {
            guard.snap.photos_rejected = stats.rejected();
            guard.snap.photos_failed = stats.failed;
        });
    }

    #[must_use]
    pub fn snapshot(&self) -> ActivitySnapshot {
        self.0.read(|guard| guard.snap.clone())
    }
}
