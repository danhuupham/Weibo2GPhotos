//! Background post-batch work (`w2g-metadata`): live metadata, trash, and startup backlog.

pub mod backlog;
pub mod pool;

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{
    Receiver, RecvTimeoutError, Select, Sender, TryRecvError, bounded, unbounded,
};
use w2g_core::lock_mutex;
use w2g_core::logging::{LogFieldValue, log_debug, log_error, log_info, log_warn};
use w2g_core::shutdown::StopEvent;
use w2g_db::core::SyncDatabase;
use w2g_gphotos::error::RpcError;
use w2g_gphotos::metadata::favorites::FAVORITE_BATCH_SIZE;
use w2g_gphotos::metadata::parallel::MAX_METADATA_WORKERS;
use w2g_gphotos::metadata::tasks::{
    MetadataEntry, MetadataTask, MetadataTaskOutcome, count_metadata_outcomes,
};
use w2g_gphotos::rpc::client::GPhotosClient;

use crate::commit::metadata::{metadata_tasks, report_missing_captions};
use crate::dedup::retire::TrashTarget;
use crate::error::SyncError;
use crate::post_batch::backlog::StartupDrainState;
pub use crate::post_batch::backlog::{STARTUP_CAPTION_SLICE, StartupMetadataBacklog};
use crate::post_batch::pool::{MetadataPool, PoolCompletion, PoolItem, PoolWorkerContext};

/// Maximum number of committed batches whose metadata tasks stay in flight concurrently.
pub const METADATA_JOBS_IN_FLIGHT: usize = 2;

/// Maximum time to wait for queued post-batch metadata/trash jobs during normal shutdown.
pub const METADATA_JOIN_TIMEOUT: Duration = Duration::from_secs(300);

/// Maximum time to wait for queued displaced-photo trash during graceful stop.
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

struct CoordinatorChannels {
    meta_rx: Receiver<MetadataJob>,
    trash_rx: Receiver<TrashJob>,
    wake_rx: Receiver<()>,
    done_tx: Sender<()>,
}

struct InFlightBatch {
    uid: String,
    album_name: String,
    batch: usize,
    pids: Vec<String>,
    expected: usize,
    outcomes: Vec<MetadataTaskOutcome>,
    failed_fatal: bool,
}

struct CoordinatorState {
    in_flight_batches: HashMap<u64, InFlightBatch>,
    favorites_in_flight: usize,
    trash_in_flight: usize,
    next_batch_id: u64,
    meta_closed: bool,
    trash_closed: bool,
}

impl CoordinatorState {
    fn new() -> Self {
        Self {
            in_flight_batches: HashMap::new(),
            favorites_in_flight: 0,
            trash_in_flight: 0,
            next_batch_id: 1,
            meta_closed: false,
            trash_closed: false,
        }
    }

    fn can_dispatch_metadata(&self) -> bool {
        self.in_flight_batches.len() < METADATA_JOBS_IN_FLIGHT
            && self.favorites_in_flight < METADATA_JOBS_IN_FLIGHT
    }

    fn is_drained(&self) -> bool {
        self.meta_closed
            && self.trash_closed
            && self.in_flight_batches.is_empty()
            && self.favorites_in_flight == 0
            && self.trash_in_flight == 0
    }

    fn handle_completion(
        &mut self,
        cfg: &WorkerConfig,
        shared: &SharedControl,
        event: PoolCompletion,
    ) {
        match event {
            PoolCompletion::Trash(res) => {
                self.trash_in_flight = self.trash_in_flight.saturating_sub(1);
                match res {
                    Ok(_count) => {}
                    Err(SyncError::GoogleAuthExpired(msg)) => {
                        log_error(
                            "post_batch",
                            None,
                            &[],
                            &format!("Google auth expired during background trash: {msg}"),
                        );
                        shared.record_auth_error(
                            cfg,
                            &RpcError::GoogleAuthExpired {
                                message: msg,
                                status_code: Some(401),
                            },
                        );
                    }
                    Err(err) => {
                        log_warn(
                            "post_batch",
                            None,
                            &[],
                            &format!("Background trash failed: {err}"),
                        );
                    }
                }
                shared.decrement_pending(1);
            }
            PoolCompletion::MetadataTask { batch_id, outcome } => {
                let mut completed_batch = None;
                if let Some(batch) = self.in_flight_batches.get_mut(&batch_id) {
                    match outcome {
                        Ok(o) => batch.outcomes.push(o),
                        Err(SyncError::GoogleAuthExpired(msg)) => {
                            shared.record_auth_error(
                                cfg,
                                &RpcError::GoogleAuthExpired {
                                    message: msg,
                                    status_code: Some(401),
                                },
                            );
                            batch.failed_fatal = true;
                        }
                        Err(err) => {
                            log_warn(
                                "post_batch",
                                None,
                                &[],
                                &format!("Background metadata for UID {} failed: {err}", batch.uid),
                            );
                            batch.outcomes.push(MetadataTaskOutcome::None);
                        }
                    }
                    if batch.failed_fatal || batch.outcomes.len() >= batch.expected {
                        completed_batch = self.in_flight_batches.remove(&batch_id);
                    }
                }
                if let Some(batch) = completed_batch {
                    finish_metadata_batch(cfg, shared, &batch);
                }
            }
            PoolCompletion::FavoriteBatch { job_count, outcome } => {
                self.favorites_in_flight = self.favorites_in_flight.saturating_sub(1);
                match outcome {
                    Ok(marked) => {
                        if marked > 0 && !shared.should_abort() {
                            log_debug(
                                "post_batch",
                                None,
                                &[],
                                &format!(
                                    "Applied {marked} favorite(s) across {job_count} batch(es) in the background."
                                ),
                            );
                        }
                    }
                    Err(SyncError::GoogleAuthExpired(msg)) => {
                        shared.record_auth_error(
                            cfg,
                            &RpcError::GoogleAuthExpired {
                                message: msg,
                                status_code: Some(401),
                            },
                        );
                    }
                    Err(err) => {
                        log_warn(
                            "post_batch",
                            None,
                            &[],
                            &format!(
                                "Background favorites for {job_count} batch(es) failed: {err}"
                            ),
                        );
                    }
                }
                shared.decrement_pending(job_count);
            }
        }
    }

    fn drain_completions(
        &mut self,
        cfg: &WorkerConfig,
        shared: &SharedControl,
        completion_rx: &Receiver<PoolCompletion>,
    ) {
        loop {
            match completion_rx.try_recv() {
                Ok(event) => self.handle_completion(cfg, shared, event),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    log_error(
                        "post_batch",
                        Some("metadata_pool_disconnected"),
                        &[],
                        "Metadata worker pool exited unexpectedly; aborting post-batch coordinator.",
                    );
                    shared.abort.store(true, Ordering::SeqCst);
                    break;
                }
            }
        }
    }

    fn dispatch_trash_jobs(
        &mut self,
        shared: &SharedControl,
        trash_rx: &Receiver<TrashJob>,
        pool: &MetadataPool,
    ) {
        while !self.trash_closed && !shared.should_abort() {
            match trash_rx.try_recv() {
                Ok(job) => {
                    pool.enqueue(PoolItem::Trash {
                        targets: job.targets,
                        context: job.context,
                        note: job.note,
                    });
                    self.trash_in_flight += 1;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.trash_closed = true;
                    break;
                }
            }
        }
    }

    fn dispatch_metadata_jobs(
        &mut self,
        cfg: &WorkerConfig,
        shared: &SharedControl,
        meta_rx: &Receiver<MetadataJob>,
        pool: &MetadataPool,
    ) {
        if is_stopping(cfg) {
            let mut dropped = 0usize;
            while !self.meta_closed {
                match meta_rx.try_recv() {
                    Ok(_) => dropped += 1,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        self.meta_closed = true;
                        break;
                    }
                }
            }
            shared.decrement_pending(dropped);
            return;
        }

        let meta_stop = cfg.stop_event.as_ref().or(cfg.force_event.as_ref());
        let mut pending_favs: Vec<(String, String, String)> = Vec::new();
        let mut pending_fav_jobs = 0usize;

        while !self.meta_closed
            && self.can_dispatch_metadata()
            && !shared.should_abort()
            && !is_stopping(cfg)
        {
            let job = match meta_rx.try_recv() {
                Ok(job) => job,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.meta_closed = true;
                    break;
                }
            };
            let pids: Vec<String> = job
                .photos
                .iter()
                .filter(|p| !p.caption_applied)
                .map(|p| p.pid.clone())
                .collect();
            let tasks = match metadata_tasks(
                &cfg.db,
                &job.uid,
                &job.photos,
                job.favorite_min_score,
                meta_stop,
            ) {
                Ok(t) => t,
                Err(err) => {
                    log_warn(
                        "post_batch",
                        None,
                        &[],
                        &format!(
                            "Could not build the Google Photos metadata of UID {}: {err}",
                            job.uid
                        ),
                    );
                    Vec::new()
                }
            };

            let is_pure_favorite = pids.is_empty()
                && tasks
                    .iter()
                    .all(|task| matches!(task, MetadataTask::Favorite(_)));
            if is_pure_favorite {
                let mut added = false;
                for task in tasks {
                    if let MetadataTask::Favorite(photos) = task {
                        for p in photos {
                            pending_favs.push((job.uid.clone(), p.pid, p.dedup_key));
                            added = true;
                        }
                    }
                }
                if !added {
                    shared.decrement_pending(1);
                    continue;
                }
                pending_fav_jobs += 1;
                if pending_favs.len() >= FAVORITE_BATCH_SIZE {
                    let items = std::mem::take(&mut pending_favs);
                    let job_count = std::mem::take(&mut pending_fav_jobs);
                    pool.enqueue(PoolItem::FavoriteBatch { items, job_count });
                    self.favorites_in_flight += 1;
                }
                continue;
            }

            let expected = tasks.len();
            let batch = InFlightBatch {
                uid: job.uid,
                album_name: job.album_name,
                batch: job.batch,
                pids,
                expected,
                outcomes: Vec::with_capacity(expected),
                failed_fatal: false,
            };
            if expected == 0 {
                finish_metadata_batch(cfg, shared, &batch);
                continue;
            }

            let batch_id = self.next_batch_id;
            self.next_batch_id = self.next_batch_id.wrapping_add(1);
            let uid = batch.uid.clone();
            self.in_flight_batches.insert(batch_id, batch);
            pool.enqueue_many(tasks.into_iter().map(|task| PoolItem::MetadataTask {
                batch_id,
                uid: uid.clone(),
                task,
            }));
        }

        if !pending_favs.is_empty() {
            if shared.should_abort() || is_stopping(cfg) {
                shared.decrement_pending(pending_fav_jobs);
            } else {
                pool.enqueue(PoolItem::FavoriteBatch {
                    items: pending_favs,
                    job_count: pending_fav_jobs,
                });
                self.favorites_in_flight += 1;
            }
        }
    }

    fn wait_next_event(
        &self,
        cfg: &WorkerConfig,
        chans: &CoordinatorChannels,
        completion_rx: &Receiver<PoolCompletion>,
    ) {
        let stopping = is_stopping(cfg);
        let has_external_events = cfg.stop_event.is_some() || cfg.force_event.is_some();

        let mut sel = Select::new();
        sel.recv(completion_rx);
        if !self.trash_closed {
            sel.recv(&chans.trash_rx);
        }
        if !self.meta_closed && (stopping || self.can_dispatch_metadata()) {
            sel.recv(&chans.meta_rx);
        }
        sel.recv(&chans.wake_rx);

        if has_external_events {
            let _ = sel.ready_timeout(crate::EXTERNAL_STOP_FALLBACK);
        } else {
            let _ = sel.ready();
        }
        let _ = chans.wake_rx.try_recv();
    }
}

/// Asynchronous worker running committed-batch metadata, displaced trash, and startup backlog.
pub struct PostBatchWorker {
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
        if targets.is_empty() || self.shared.has_auth_error() {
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

fn is_stopping(cfg: &WorkerConfig) -> bool {
    cfg.stop_event.as_ref().is_some_and(StopEvent::is_set)
        || cfg.force_event.as_ref().is_some_and(StopEvent::is_set)
}

fn finish_metadata_batch(cfg: &WorkerConfig, shared: &SharedControl, batch: &InFlightBatch) {
    if !batch.failed_fatal && !shared.should_abort() {
        let (captions, favorites) = count_metadata_outcomes(&batch.outcomes);
        if captions > 0 || favorites > 0 {
            log_debug(
                "post_batch",
                None,
                &[],
                &format!(
                    "Batch {} (UID {}): applied {captions} caption(s) and {favorites} favorite(s) in the background.",
                    batch.batch, batch.uid
                ),
            );
        }
        if !is_stopping(cfg) {
            report_missing_captions(
                &cfg.db,
                &batch.uid,
                &batch.album_name,
                batch.batch,
                &batch.pids,
            );
        }
    }
    shared.decrement_pending(1);
}

fn run_metadata_coordinator(
    cfg: &WorkerConfig,
    shared: &SharedControl,
    chans: CoordinatorChannels,
) {
    crate::cpu::lower_current_thread_priority();
    let workers = MAX_METADATA_WORKERS.min(cfg.upload_ceiling.max(1));
    let mut startup_state = StartupDrainState::new(cfg.startup_metadata.clone());
    let mut pool = MetadataPool::new();
    let (completion_tx, completion_rx) = unbounded::<PoolCompletion>();
    let worker_ctx = PoolWorkerContext {
        abort: &shared.abort,
        auth_failed: &shared.auth_failed,
        gp_client: &cfg.gp_client,
        db: &cfg.db,
        stop_event: cfg.stop_event.as_ref(),
        force_event: cfg.force_event.as_ref(),
    };

    thread::scope(|scope| {
        let mut spawned = 0usize;
        for idx in 0..workers {
            let work_rx = pool.receiver();
            let comp_tx = completion_tx.clone();
            let ctx_ref = &worker_ctx;
            match thread::Builder::new()
                .name(format!("w2g-meta-{idx}"))
                .spawn_scoped(scope, move || {
                    crate::cpu::lower_current_thread_priority();
                    MetadataPool::run_worker(&work_rx, &comp_tx, ctx_ref);
                }) {
                Ok(_) => spawned += 1,
                Err(err) => {
                    log_warn(
                        "post_batch",
                        None,
                        &[],
                        &format!("Could not spawn w2g-meta-{idx} worker: {err}"),
                    );
                }
            }
        }
        drop(completion_tx);
        if spawned == 0 {
            shared.abort.store(true, Ordering::SeqCst);
        }

        let mut state = CoordinatorState::new();
        while !shared.should_abort() {
            state.drain_completions(cfg, shared, &completion_rx);
            if shared.should_abort() {
                break;
            }
            state.dispatch_trash_jobs(shared, &chans.trash_rx, &pool);
            state.dispatch_metadata_jobs(cfg, shared, &chans.meta_rx, &pool);
            if shared.should_abort() {
                break;
            }

            let stopping = is_stopping(cfg);
            if state.in_flight_batches.is_empty()
                && state.favorites_in_flight == 0
                && state.trash_in_flight == 0
                && startup_state.has_pending()
                && !stopping
            {
                if startup_state.step(cfg, shared) {
                    break;
                }
                continue;
            }

            if state.is_drained() {
                break;
            }
            state.wait_next_event(cfg, &chans, &completion_rx);
        }

        let clear = shared.should_abort();
        pool.shutdown(clear);
        if clear {
            shared.close_senders();
            for _ in chans.meta_rx.try_iter() {}
            for _ in chans.trash_rx.try_iter() {}
            for _ in completion_rx.try_iter() {}
            shared.pending_count.store(0, Ordering::SeqCst);
        }
    });

    drop(chans.done_tx);
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use w2g_gphotos::rpc::client::RpcBackend;
    use w2g_gphotos::rpc::protocol::{CommitItem, LibraryPage, ScottyTicket, UploadQuality};

    use super::*;

    struct NoopBackend;

    impl RpcBackend for NoopBackend {
        fn find_remote_media_by_hash(&self, _sha1_hash: &[u8]) -> Result<Option<String>, RpcError> {
            Ok(None)
        }
        fn upload_file(
            &self,
            _data: &[u8],
            _sha_hash_b64: &str,
            _file_size: usize,
        ) -> Result<ScottyTicket, RpcError> {
            Err(RpcError::WireDecode("noop".to_owned()))
        }
        fn commit_upload(
            &self,
            _item: &CommitItem,
            _quality: UploadQuality,
        ) -> Result<String, RpcError> {
            Ok("mk".to_owned())
        }
        fn commit_uploads(
            &self,
            _items: &[CommitItem],
            _quality: UploadQuality,
        ) -> Result<Vec<Option<String>>, RpcError> {
            Ok(Vec::new())
        }
        fn create_album(
            &self,
            _album_name: &str,
            _media_keys: &[String],
        ) -> Result<String, RpcError> {
            Ok("ga".to_owned())
        }
        fn add_media_to_album(
            &self,
            _album_media_key: &str,
            _media_keys: &[String],
        ) -> Result<(), RpcError> {
            Ok(())
        }
        fn get_library_state(&self, _sync_token: &str) -> Result<LibraryPage, RpcError> {
            Ok(LibraryPage {
                resume_token: String::new(),
                items: Vec::new(),
                albums: Vec::new(),
            })
        }
        fn get_library_page_init(&self, _resume_token: &str) -> Result<LibraryPage, RpcError> {
            Ok(LibraryPage {
                resume_token: String::new(),
                items: Vec::new(),
                albums: Vec::new(),
            })
        }
        fn set_item_caption(&self, _dedup_key: &str, _caption: &str) -> Result<(), RpcError> {
            Ok(())
        }
        fn set_favorite(&self, _dedup_key: &str, _is_favorite: bool) -> Result<(), RpcError> {
            Ok(())
        }
        fn set_favorites(
            &self,
            _dedup_keys: &[String],
            _is_favorite: bool,
        ) -> Result<(), RpcError> {
            Ok(())
        }
        fn move_remote_media_to_trash(&self, _dedup_keys: &[String]) -> Result<(), RpcError> {
            Ok(())
        }
    }

    #[test]
    fn drain_completions_aborts_coordinator_on_disconnected_pool() {
        let dir = TempDir::new().unwrap();
        let db = Arc::new(SyncDatabase::open(dir.path().join("state.sqlite3")).unwrap());
        let gp_client = Arc::new(GPhotosClient::with_backend(
            "test-auth",
            Arc::new(NoopBackend),
        ));
        let cfg = WorkerConfig {
            gp_client,
            db,
            stop_event: None,
            force_event: None,
            upload_ceiling: 1,
            startup_metadata: None,
            on_fatal_auth: None,
        };
        let (meta_tx, _meta_rx) = unbounded();
        let (trash_tx, _trash_rx) = unbounded();
        let (wake_tx, _wake_rx) = bounded(1);
        let shared = SharedControl {
            meta_tx: Mutex::new(Some(meta_tx)),
            trash_tx: Mutex::new(Some(trash_tx)),
            wake_tx,
            closed: AtomicBool::new(false),
            abort: AtomicBool::new(false),
            auth_failed: AtomicBool::new(false),
            auth_error: Mutex::new(None),
            blocked_destinations: Mutex::default(),
            pending_count: AtomicUsize::new(1),
        };
        let (completion_tx, completion_rx) = unbounded::<PoolCompletion>();
        drop(completion_tx);

        let mut state = CoordinatorState::new();
        state.trash_in_flight = 1;
        assert!(!shared.should_abort());
        state.drain_completions(&cfg, &shared, &completion_rx);
        assert!(shared.should_abort());
    }
}
