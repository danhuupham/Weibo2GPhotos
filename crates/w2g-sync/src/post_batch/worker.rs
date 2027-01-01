use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{RecvTimeoutError, bounded, unbounded};
use w2g_core::lock_mutex;
use w2g_core::logging::{LogFieldValue, log_error, log_info, log_warn};
use w2g_core::shutdown::StopEvent;
use w2g_db::core::SyncDatabase;
use w2g_gphotos::error::RpcError;
use w2g_gphotos::metadata::parallel::MAX_METADATA_WORKERS;
use w2g_gphotos::metadata::tasks::MetadataEntry;
use w2g_gphotos::rpc::client::GPhotosClient;

use super::coordinator::{CoordinatorChannels, run_metadata_coordinator};
use super::{
    DeferredRetirements, FatalAuthCallback, MetadataJob, POST_ABORT_JOIN_GRACE, PostBatchWorker,
    SharedControl, TrashJob, WorkerConfig,
};
use crate::dedup::retire::TrashTarget;
use crate::post_batch::backlog::StartupMetadataBacklog;

impl PostBatchWorker {
    /// Construct and immediately start a worker with default thread count and no startup backlog.
    #[must_use]
    pub fn start(
        gp_client: Arc<GPhotosClient>,
        db: Arc<SyncDatabase>,
        stop_event: Option<StopEvent>,
    ) -> Self {
        Self::start_with_options(gp_client, db, stop_event, None, MAX_METADATA_WORKERS, None)
    }

    /// Construct and immediately start a worker with explicit options.
    #[must_use]
    pub fn start_with_options(
        gp_client: Arc<GPhotosClient>,
        db: Arc<SyncDatabase>,
        stop_event: Option<StopEvent>,
        force_event: Option<StopEvent>,
        upload_ceiling: usize,
        startup_metadata: Option<StartupMetadataBacklog>,
    ) -> Self {
        Self::start_with_config(WorkerConfig {
            gp_client,
            db,
            stop_event,
            force_event,
            upload_ceiling,
            startup_metadata,
            on_fatal_auth: None,
        })
    }

    /// Construct and immediately start a worker with explicit options and a fatal-auth hook.
    #[must_use]
    pub fn start_with_fatal_auth_hook(
        gp_client: Arc<GPhotosClient>,
        db: Arc<SyncDatabase>,
        stop_event: Option<StopEvent>,
        force_event: Option<StopEvent>,
        upload_ceiling: usize,
        startup_metadata: Option<StartupMetadataBacklog>,
        on_fatal_auth: FatalAuthCallback,
    ) -> Self {
        Self::start_with_config(WorkerConfig {
            gp_client,
            db,
            stop_event,
            force_event,
            upload_ceiling,
            startup_metadata,
            on_fatal_auth: Some(on_fatal_auth),
        })
    }

    /// Start the streaming scheduler's metadata worker. Displaced receipts are
    /// collected separately; no background worker may Trash while uploads run.
    pub(crate) fn start_for_sync(
        gp_client: Arc<GPhotosClient>,
        db: Arc<SyncDatabase>,
        stop_event: Option<StopEvent>,
        force_event: Option<StopEvent>,
        upload_ceiling: usize,
        mut startup_metadata: Option<StartupMetadataBacklog>,
        on_fatal_auth: FatalAuthCallback,
    ) -> Self {
        let startup = startup_metadata
            .as_mut()
            .map(|backlog| std::mem::take(&mut backlog.displaced_trash))
            .unwrap_or_default();
        let mut worker = Self::start_with_fatal_auth_hook(
            gp_client,
            db,
            stop_event,
            force_event,
            upload_ceiling,
            startup_metadata,
            on_fatal_auth,
        );
        worker.deferred_retirements = Some(Mutex::new(DeferredRetirements::new(startup)));
        worker
    }

    fn start_with_config(cfg: WorkerConfig) -> Self {
        let (meta_tx, meta_rx) = unbounded();
        let (trash_tx, trash_rx) = unbounded();
        let (wake_tx, wake_rx) = bounded(1);
        let (done_tx, done_rx) = bounded(0);

        let shared = Arc::new(SharedControl {
            meta_tx: Mutex::new(Some(meta_tx)),
            trash_tx: Mutex::new(Some(trash_tx)),
            wake_tx,
            closed: AtomicBool::new(false),
            abort: AtomicBool::new(false),
            auth_failed: AtomicBool::new(false),
            auth_error: Mutex::new(None),
            blocked_destinations: Mutex::default(),
            pending_count: AtomicUsize::new(0),
        });

        let chans = CoordinatorChannels {
            meta_rx,
            trash_rx,
            wake_rx,
            done_tx,
        };
        let shared_worker = Arc::clone(&shared);
        let handle = match thread::Builder::new()
            .name("w2g-metadata".to_owned())
            .spawn(move || run_metadata_coordinator(&cfg, &shared_worker, chans))
        {
            Ok(h) => Some(h),
            Err(err) => {
                log_error(
                    "post_batch",
                    None,
                    &[],
                    &format!("Could not spawn w2g-metadata worker: {err}"),
                );
                shared.closed.store(true, Ordering::SeqCst);
                shared.close_senders();
                None
            }
        };
        Self {
            deferred_retirements: None,
            shared,
            done_rx,
            handle: Mutex::new(handle),
        }
    }

    /// Queue the captions and favorites of one committed batch.
    pub fn submit_metadata(
        &self,
        uid: String,
        album_name: String,
        batch: usize,
        photos: Vec<MetadataEntry>,
        favorite_min_score: Option<f64>,
    ) {
        if photos.is_empty() || self.shared.has_auth_error() {
            return;
        }
        let guard = lock_mutex(&self.shared.meta_tx);
        let Some(tx) = guard.as_ref() else {
            return;
        };
        if self.shared.has_auth_error() {
            return;
        }
        self.shared.pending_count.fetch_add(1, Ordering::SeqCst);
        if tx
            .send(MetadataJob {
                uid,
                album_name,
                batch,
                photos,
                favorite_min_score,
            })
            .is_err()
        {
            self.shared.decrement_pending(1);
        }
    }

    /// Enqueue a batch of displaced photos for Google Photos trash.
    pub fn submit_trash(&self, targets: Vec<TrashTarget>, context: String, note: String) {
        if self.deferred_retirements.is_some() || targets.is_empty() || self.shared.has_auth_error()
        {
            return;
        }
        let guard = lock_mutex(&self.shared.trash_tx);
        let Some(tx) = guard.as_ref() else {
            return;
        };
        if self.shared.has_auth_error() {
            return;
        }
        self.shared.pending_count.fetch_add(1, Ordering::SeqCst);
        if tx
            .send(TrashJob {
                targets,
                context,
                note,
            })
            .is_err()
        {
            self.shared.decrement_pending(1);
        }
    }

    /// Record a live displacement under its original logical album scope.
    /// Standalone, non-streaming callers may use the ordinary background path.
    pub(crate) fn submit_displaced_trash(&self, album: &str, targets: Vec<TrashTarget>) {
        if let Some(queue) = &self.deferred_retirements {
            lock_mutex(queue).extend(album, targets);
        } else {
            self.submit_trash(
                targets,
                format!("displaced in {album}"),
                format!("Displaced in {album}"),
            );
        }
    }

    /// The scheduler calls this only after all upload-capable workers have joined.
    pub(crate) fn take_deferred_retirements(&self) -> DeferredRetirements {
        self.deferred_retirements
            .as_ref()
            .map(|queue| std::mem::take(&mut *lock_mutex(queue)))
            .unwrap_or_default()
    }

    /// Wake the coordinator immediately after an external stop or abort transition.
    pub fn notify_stop(&self) {
        let _ = self.shared.wake_tx.try_send(());
    }

    /// Return the first fatal `GoogleAuthExpired` error encountered by the worker, if any.
    #[must_use]
    pub fn auth_error(&self) -> Option<RpcError> {
        lock_mutex(&self.shared.auth_error).clone()
    }

    /// Take maintenance-only destination failures for the final sync outcome.
    pub(crate) fn take_blocked_destinations(&self) -> Vec<String> {
        std::mem::take(&mut *lock_mutex(&self.shared.blocked_destinations))
    }

    /// Return the number of pending or queued jobs.
    #[must_use]
    pub fn pending_jobs(&self) -> usize {
        self.shared.pending_count.load(Ordering::SeqCst)
    }

    /// Stop accepting new jobs and wait up to `timeout` for queued jobs to drain.
    pub fn close(&self, timeout: Duration) {
        let already_closed = self.shared.closed.swap(true, Ordering::SeqCst);
        let pending = self.shared.pending_count.load(Ordering::SeqCst);
        if pending > 0 && !already_closed {
            log_info(
                "post_batch",
                None,
                &[],
                &format!(
                    "Waiting up to {:.0}s for {} background metadata/trash task(s)...",
                    timeout.as_secs_f64(),
                    pending
                ),
            );
        }

        let immediate_abort = timeout.is_zero();
        if immediate_abort {
            self.shared.abort.store(true, Ordering::SeqCst);
        }
        self.shared.close_senders();
        let _ = self.shared.wake_tx.try_send(());

        let effective_wait = if immediate_abort {
            Duration::from_secs(2)
        } else {
            timeout
        };
        let worker_done = match self.done_rx.recv_timeout(effective_wait) {
            Err(RecvTimeoutError::Disconnected) | Ok(()) => true,
            Err(RecvTimeoutError::Timeout) => {
                self.shared.abort.store(true, Ordering::SeqCst);
                let _ = self.shared.wake_tx.try_send(());
                if immediate_abort {
                    false
                } else {
                    log_warn_timeout(timeout);
                    matches!(
                        self.done_rx.recv_timeout(POST_ABORT_JOIN_GRACE),
                        Ok(()) | Err(RecvTimeoutError::Disconnected)
                    )
                }
            }
        };

        let handle_opt = lock_mutex(&self.handle).take();
        if let Some(handle) = handle_opt
            && (worker_done || handle.is_finished() || !self.shared.abort.load(Ordering::SeqCst))
        {
            let _ = handle.join();
        }
    }
}

fn log_warn_timeout(timeout: Duration) {
    log_warn(
        "post_batch",
        Some("metadata_timeout"),
        &[(
            "timeout_s",
            LogFieldValue::Int(timeout.as_secs().min(i64::MAX as u64) as i64),
        )],
        &format!(
            "The background metadata worker did not finish within {:.0}s; its remaining captions stay pending for the next run.",
            timeout.as_secs_f64()
        ),
    );
}

impl Drop for PostBatchWorker {
    fn drop(&mut self) {
        self.shared.abort.store(true, Ordering::SeqCst);
        self.shared.closed.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.shared.meta_tx.lock() {
            let _ = guard.take();
        }
        if let Ok(mut guard) = self.shared.trash_tx.lock() {
            let _ = guard.take();
        }
        let _ = self.shared.wake_tx.try_send(());
        if let Ok(mut guard) = self.handle.lock()
            && guard.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}
