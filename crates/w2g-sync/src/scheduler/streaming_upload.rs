//! Continuous Stage 1 Scotty uploader pool and full-50-item Stage 2 commit consumer over [`ReadyPool`].

mod chunking;
mod collector;
mod slot_gate;
mod stage_worker;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{Receiver, bounded};
use w2g_core::lock_mutex;
use w2g_gphotos::rpc::client::COMMIT_BATCH_SIZE;
use w2g_gphotos::rpc::protocol::CommitItem;

use crate::error::SyncError;
use crate::models::SyncStats;
use crate::scheduler::ready_pool::{ReadyItem, ReadyPool};
use crate::scheduler::state::{SyncRunContext, WakeSignal};
use crate::screen::increment_rejection_stat;
use slot_gate::UploadSlotGate;
use stage_worker::run_stage1_upload_worker;

pub(crate) use collector::run_streaming_commit_loop;
pub(crate) use stage_worker::{release_non_upload_item, release_ready_item};

const COMMIT_FLUSH_WINDOW_LIVE: Duration = Duration::from_secs(3);
const COMMIT_FLUSH_WINDOW_FAST: Duration = Duration::from_millis(25);
const STAGED_CHANNEL_CAPACITY: usize = COMMIT_BATCH_SIZE * 2;

enum StagedItemOutcome {
    Commit(CommitItem),
    ExistingKey(String),
    AttachPending,
    Failed(String),
}

struct StagedReadyItem {
    item: ReadyItem,
    outcome: StagedItemOutcome,
}

/// Persistent Stage 1 upload worker pool consuming [`ReadyPool`] under [`AutoBalancer`] limits.
pub(crate) struct StreamingUploadStage {
    staged_rx: Receiver<StagedReadyItem>,
    slot_gate: Arc<UploadSlotGate>,
    handles: Mutex<Vec<JoinHandle<()>>>,
}

impl StreamingUploadStage {
    pub(crate) fn start(
        ctx: &Arc<SyncRunContext>,
        ready_pool: &Arc<ReadyPool>,
    ) -> Result<Self, SyncError> {
        let (staged_tx, staged_rx) = bounded(STAGED_CHANNEL_CAPACITY);
        let slot_gate = Arc::new(UploadSlotGate::new());
        let abort_wake = Arc::new(WakeSignal::new());

        let gate_abort = Arc::clone(&slot_gate);
        ctx.abort.register_waker(move || gate_abort.notify_all());
        let wake_abort = Arc::clone(&abort_wake);
        ctx.abort.register_waker(move || wake_abort.notify_all());
        let gate_bal = Arc::clone(&slot_gate);
        ctx.balancer
            .register_upload_waker(move || gate_bal.notify_all());

        let workers = if ctx.pipeline_depth <= 1 {
            1
        } else {
            ctx.balancer.upload_ceiling().max(1)
        };
        let mut handles = Vec::with_capacity(workers);
        for idx in 0..workers {
            let w_ctx = Arc::clone(ctx);
            let w_pool = Arc::clone(ready_pool);
            let w_gate = Arc::clone(&slot_gate);
            let w_tx = staged_tx.clone();
            let w_wake = Arc::clone(&abort_wake);
            let handle = thread::Builder::new()
                .name(format!("w2g-upload-{idx}"))
                .spawn(move || {
                    run_stage1_upload_worker(&w_ctx, &w_pool, &w_gate, &w_tx, &w_wake);
                })
                .map_err(SyncError::Io)?;
            handles.push(handle);
        }
        drop(staged_tx);

        Ok(Self {
            staged_rx,
            slot_gate,
            handles: Mutex::new(handles),
        })
    }

    fn has_active_workers(&self) -> bool {
        self.slot_gate.has_active_workers()
    }

    pub(crate) fn drain_and_join(&self, ctx: &SyncRunContext) {
        self.slot_gate.notify_all();
        for leftover in self.staged_rx.try_iter() {
            release_ready_item(ctx, leftover.item);
        }
        let handles = std::mem::take(&mut *lock_mutex(&self.handles));
        for h in handles {
            let _ = h.join();
        }
        for leftover in self.staged_rx.try_iter() {
            release_ready_item(ctx, leftover.item);
        }
    }
}

/// Lightweight dry-run consumer draining `ReadyPool` without invoking Google Photos or mutating DB.
pub(crate) fn run_streaming_dry_run_loop(ctx: &SyncRunContext, ready_pool: &ReadyPool) {
    let mut any_settled = false;
    while let Some(mut item) = ready_pool.pop_for_upload(&ctx.abort) {
        any_settled = true;
        if let Some(mut res) = item.reservation.take() {
            res.release();
        }
        let uid = item.resolved_uid().to_owned();
        let delta = SyncStats {
            matched: 1,
            uploaded: 1,
            bytes_downloaded: item.bytes_downloaded,
            ..SyncStats::default()
        };
        let mut post_counts = HashMap::new();
        post_counts.insert((uid.clone(), item.result.cand.post_id.clone()), 1);
        ctx.merge_stats(&delta);
        ctx.with_album_states_mut(|albums| {
            if let Some(st) = albums.get_mut(item.album_idx) {
                ctx.release_batch_posts_locked(st, item.album_idx, &[], &post_counts, false);
                st.stats.merge(&delta);
                st.per_uid_stats.entry(uid).or_default().merge(&delta);
                st.uploaded_count_cached += 1;
            }
        });
        drain_dry_run_non_uploads(ctx, ready_pool, &mut any_settled);
    }
    drain_dry_run_non_uploads(ctx, ready_pool, &mut any_settled);
    if any_settled {
        let batch_delta = SyncStats {
            batches_synced: 1,
            ..SyncStats::default()
        };
        ctx.merge_stats(&batch_delta);
    }
}

fn drain_dry_run_non_uploads(ctx: &SyncRunContext, ready_pool: &ReadyPool, any_settled: &mut bool) {
    for nu in ready_pool.drain_non_upload() {
        *any_settled = true;
        let uid = nu.resolved_uid().to_owned();
        let mut delta = SyncStats {
            bytes_downloaded: nu.bytes_downloaded,
            ..SyncStats::default()
        };
        increment_rejection_stat(&mut delta, nu.result.status);
        let mut post_counts = HashMap::new();
        post_counts.insert((uid.clone(), nu.result.cand.post_id.clone()), 1);
        ctx.merge_stats(&delta);
        ctx.with_album_states_mut(|albums| {
            if let Some(st) = albums.get_mut(nu.album_idx) {
                ctx.release_batch_posts_locked(st, nu.album_idx, &[], &post_counts, false);
                st.stats.merge(&delta);
                st.per_uid_stats.entry(uid).or_default().merge(&delta);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use crate::scheduler::commit_group::PreparedPhaseA;
    use crate::scheduler::state::PreparedGroup;

    #[test]
    fn prepared_types_are_send_for_phase_a_workers() {
        fn assert_send<T: Send>() {}
        assert_send::<PreparedGroup>();
        assert_send::<PreparedPhaseA>();
    }
}
