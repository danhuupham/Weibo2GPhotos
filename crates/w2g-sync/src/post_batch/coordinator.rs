use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::thread;

use crossbeam_channel::{Receiver, Select, Sender, TryRecvError, unbounded};
use w2g_core::logging::{log_debug, log_error, log_warn};
use w2g_gphotos::error::RpcError;
use w2g_gphotos::metadata::favorites::FAVORITE_BATCH_SIZE;
use w2g_gphotos::metadata::parallel::MAX_METADATA_WORKERS;
use w2g_gphotos::metadata::tasks::{MetadataTask, MetadataTaskOutcome, count_metadata_outcomes};

use super::{
    METADATA_JOBS_IN_FLIGHT, MetadataJob, SharedControl, TrashJob, WorkerConfig, is_stopping,
};
use crate::commit::metadata::{metadata_tasks, report_missing_captions};
use crate::error::SyncError;
use crate::post_batch::backlog::StartupDrainState;
use crate::post_batch::pool::{MetadataPool, PoolCompletion, PoolItem, PoolWorkerContext};

pub(super) struct CoordinatorChannels {
    pub(super) meta_rx: Receiver<MetadataJob>,
    pub(super) trash_rx: Receiver<TrashJob>,
    pub(super) wake_rx: Receiver<()>,
    pub(super) done_tx: Sender<()>,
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

pub(super) struct CoordinatorState {
    in_flight_batches: HashMap<u64, InFlightBatch>,
    favorites_in_flight: usize,
    pub(super) trash_in_flight: usize,
    next_batch_id: u64,
    meta_closed: bool,
    trash_closed: bool,
}

impl CoordinatorState {
    pub(super) fn new() -> Self {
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

    pub(super) fn drain_completions(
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

pub(super) fn run_metadata_coordinator(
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
