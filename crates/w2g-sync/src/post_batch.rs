//! Background post-batch metadata plus run-scoped deferred displacement receipts.

pub mod backlog;
mod coordinator;
pub mod pool;
mod retirement;
#[cfg(test)]
mod tests;
mod worker;

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender};
use w2g_core::lock_mutex;
use w2g_core::shutdown::StopEvent;
use w2g_db::core::SyncDatabase;
use w2g_gphotos::error::RpcError;
use w2g_gphotos::metadata::tasks::MetadataEntry;
use w2g_gphotos::rpc::client::GPhotosClient;

use crate::dedup::retire::TrashTarget;
use retirement::DeferredRetirements;

pub use crate::post_batch::backlog::{STARTUP_CAPTION_SLICE, StartupMetadataBacklog};

/// Maximum number of committed batches whose metadata tasks stay in flight concurrently.
pub const METADATA_JOBS_IN_FLIGHT: usize = 2;

/// Maximum time to wait for queued post-batch metadata/trash jobs during normal shutdown.
pub const METADATA_JOIN_TIMEOUT: Duration = Duration::from_secs(300);

/// Maximum time to wait for the post-batch worker during graceful stop.
pub const GRACEFUL_STOP_METADATA_TIMEOUT: Duration = Duration::from_secs(15);

/// Maximum time to wait for an aborted worker to exit after `close()` times out.
const POST_ABORT_JOIN_GRACE: Duration = Duration::from_secs(2);

struct MetadataJob {
    uid: String,
    album_name: String,
    batch: usize,
    photos: Vec<MetadataEntry>,
    favorite_min_score: Option<f64>,
}

struct TrashJob {
    targets: Vec<TrashTarget>,
    context: String,
    note: String,
}

/// Callback invoked once on the first fatal Google authentication error encountered by the worker.
pub type FatalAuthCallback = Arc<dyn Fn(&RpcError) + Send + Sync>;

struct WorkerConfig {
    gp_client: Arc<GPhotosClient>,
    db: Arc<SyncDatabase>,
    stop_event: Option<StopEvent>,
    force_event: Option<StopEvent>,
    upload_ceiling: usize,
    startup_metadata: Option<StartupMetadataBacklog>,
    on_fatal_auth: Option<FatalAuthCallback>,
}

struct SharedControl {
    meta_tx: Mutex<Option<Sender<MetadataJob>>>,
    trash_tx: Mutex<Option<Sender<TrashJob>>>,
    wake_tx: Sender<()>,
    closed: AtomicBool,
    abort: AtomicBool,
    auth_failed: AtomicBool,
    auth_error: Mutex<Option<RpcError>>,
    blocked_destinations: Mutex<Vec<String>>,
    pending_count: AtomicUsize,
}

impl SharedControl {
    fn close_senders(&self) {
        let meta = lock_mutex(&self.meta_tx).take();
        drop(meta);
        let trash = lock_mutex(&self.trash_tx).take();
        drop(trash);
    }

    fn has_auth_error(&self) -> bool {
        self.auth_failed.load(Ordering::SeqCst)
    }

    fn should_abort(&self) -> bool {
        self.abort.load(Ordering::SeqCst) || self.has_auth_error()
    }

    fn decrement_pending(&self, amount: usize) {
        if amount == 0 {
            return;
        }
        let _ = self
            .pending_count
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |cur| {
                Some(cur.saturating_sub(amount))
            });
    }

    fn record_auth_error(&self, cfg: &WorkerConfig, err: &RpcError) {
        let first = {
            let mut guard = lock_mutex(&self.auth_error);
            let first = guard.is_none();
            if first {
                *guard = Some(err.clone());
                self.auth_failed.store(true, Ordering::SeqCst);
            }
            first
        };
        let _ = self.wake_tx.try_send(());
        if first && let Some(cb) = cfg.on_fatal_auth.as_deref() {
            cb(err);
        }
    }
}

/// Asynchronous worker running committed-batch metadata, displaced trash, and startup backlog.
pub struct PostBatchWorker {
    // The scheduler owns the only drain, after upload and reconciliation workers join.
    deferred_retirements: Option<Mutex<DeferredRetirements>>,
    shared: Arc<SharedControl>,
    done_rx: Receiver<()>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl fmt::Debug for PostBatchWorker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostBatchWorker")
            .field("abort", &self.shared.abort.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

fn is_stopping(cfg: &WorkerConfig) -> bool {
    cfg.stop_event.as_ref().is_some_and(StopEvent::is_set)
        || cfg.force_event.as_ref().is_some_and(StopEvent::is_set)
}
