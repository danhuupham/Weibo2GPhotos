//! Scoped worker pool executing post-batch metadata and displaced-photo trash RPCs.

use std::sync::atomic::{AtomicBool, Ordering};

use crossbeam_channel::{Receiver, Sender, unbounded};
use w2g_core::shutdown::StopEvent;
use w2g_db::core::SyncDatabase;
use w2g_gphotos::error::{as_auth_expired_error, is_auth_failure};
use w2g_gphotos::metadata::favorites::favorite_photos;
use w2g_gphotos::metadata::tasks::{MetadataTask, MetadataTaskOutcome, apply_metadata_task};
use w2g_gphotos::rpc::client::GPhotosClient;

use crate::commit::metadata::DbMetadataStore;
use crate::dedup::retire::{TrashTarget, trash_displaced_targets};
use crate::error::SyncError;

/// Unit of work dispatched by the post-batch coordinator to pool worker threads.
pub(crate) enum PoolItem {
    MetadataTask {
        batch_id: u64,
        uid: String,
        task: MetadataTask,
    },
    FavoriteBatch {
        items: Vec<(String, String, String)>,
        job_count: usize,
    },
    Trash {
        targets: Vec<TrashTarget>,
        context: String,
        note: String,
    },
}

/// Completion event sent back to the post-batch coordinator over a `crossbeam_channel` queue.
pub(crate) enum PoolCompletion {
    MetadataTask {
        batch_id: u64,
        outcome: Result<MetadataTaskOutcome, SyncError>,
    },
    FavoriteBatch {
        job_count: usize,
        outcome: Result<usize, SyncError>,
    },
    Trash(Result<usize, SyncError>),
}

/// Shared execution context passed into each `w2g-meta-*` pool worker thread.
pub(crate) struct PoolWorkerContext<'a> {
    pub(crate) abort: &'a AtomicBool,
    pub(crate) auth_failed: &'a AtomicBool,
    pub(crate) gp_client: &'a GPhotosClient,
    pub(crate) db: &'a SyncDatabase,
    pub(crate) stop_event: Option<&'a StopEvent>,
    pub(crate) force_event: Option<&'a StopEvent>,
}

/// Channel-backed MPMC FIFO task pool shared by `w2g-meta-*` scoped threads.
pub(crate) struct MetadataPool {
    tx: Option<Sender<PoolItem>>,
    rx: Receiver<PoolItem>,
}

impl MetadataPool {
    pub(crate) fn new() -> Self {
        let (tx, rx) = unbounded();
        Self { tx: Some(tx), rx }
    }

    pub(crate) fn receiver(&self) -> Receiver<PoolItem> {
        self.rx.clone()
    }

    pub(crate) fn enqueue(&self, item: PoolItem) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(item);
        }
    }

    pub(crate) fn enqueue_many(&self, items: impl IntoIterator<Item = PoolItem>) {
        if let Some(tx) = &self.tx {
            for item in items {
                if tx.send(item).is_err() {
                    break;
                }
            }
        }
    }

    pub(crate) fn shutdown(&mut self, clear_queue: bool) {
        let _ = self.tx.take();
        if clear_queue {
            for _ in self.rx.try_iter() {}
        }
    }

    pub(crate) fn run_worker(
        work_rx: &Receiver<PoolItem>,
        completion_tx: &Sender<PoolCompletion>,
        ctx: &PoolWorkerContext<'_>,
    ) {
        let meta_store = DbMetadataStore(ctx.db);
        let meta_stop = ctx.stop_event.or(ctx.force_event);
        while let Ok(item) = work_rx.recv() {
            let completion = match item {
                PoolItem::MetadataTask {
                    batch_id,
                    uid,
                    task,
                } => {
                    let outcome = if ctx.abort.load(Ordering::SeqCst)
                        || ctx.auth_failed.load(Ordering::SeqCst)
                        || ctx.stop_event.is_some_and(StopEvent::is_set)
                        || ctx.force_event.is_some_and(StopEvent::is_set)
                    {
                        Ok(MetadataTaskOutcome::None)
                    } else {
                        apply_metadata_task(ctx.gp_client, &meta_store, &uid, &task, meta_stop)
                            .map_err(|err| {
                                if is_auth_failure(&err) {
                                    SyncError::GoogleAuthExpired(
                                        as_auth_expired_error(err).to_string(),
                                    )
                                } else {
                                    SyncError::GPhotos(err.into())
                                }
                            })
                    };
                    PoolCompletion::MetadataTask { batch_id, outcome }
                }
                PoolItem::FavoriteBatch { items, job_count } => {
                    let outcome = if ctx.abort.load(Ordering::SeqCst)
                        || ctx.auth_failed.load(Ordering::SeqCst)
                        || ctx.stop_event.is_some_and(StopEvent::is_set)
                        || ctx.force_event.is_some_and(StopEvent::is_set)
                    {
                        Ok(0)
                    } else {
                        favorite_photos(ctx.gp_client, &meta_store, &items, meta_stop).map_err(
                            |err| {
                                if is_auth_failure(&err) {
                                    SyncError::GoogleAuthExpired(
                                        as_auth_expired_error(err).to_string(),
                                    )
                                } else {
                                    SyncError::GPhotos(err.into())
                                }
                            },
                        )
                    };
                    PoolCompletion::FavoriteBatch { job_count, outcome }
                }
                PoolItem::Trash {
                    targets,
                    context,
                    note,
                } => {
                    let res = if ctx.abort.load(Ordering::SeqCst)
                        || ctx.auth_failed.load(Ordering::SeqCst)
                    {
                        Ok(0)
                    } else {
                        trash_displaced_targets(
                            ctx.gp_client,
                            ctx.db,
                            &targets,
                            &context,
                            &note,
                            ctx.force_event,
                        )
                    };
                    PoolCompletion::Trash(res)
                }
            };

            if completion_tx.send(completion).is_err() {
                break;
            }
        }
    }
}
