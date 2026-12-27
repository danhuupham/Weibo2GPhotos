use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, bounded};
use w2g_core::logging::{LogFieldValue, log_info, log_warn};

use super::chunking::{
    CommitOverflow, build_prepared_group_from_staged, collect_next_commit_chunk,
};
use super::{
    COMMIT_FLUSH_WINDOW_FAST, COMMIT_FLUSH_WINDOW_LIVE, StreamingUploadStage, release_ready_item,
};
use crate::error::SyncError;
use crate::post_batch::PostBatchWorker;
use crate::scheduler::commit_group::{
    PhaseAOutcome, PreparedPhaseA, discard_prepared_groups, prepare_group_phase_a,
    prepare_single_batch_group, settle_prepared_group_phase_b,
};
use crate::scheduler::ready_pool::ReadyPool;
use crate::scheduler::state::{PreparedGroup, SyncRunContext, WakeSignal};

fn log_pipeline_snapshot(
    ctx: &SyncRunContext,
    ready_pool: &ReadyPool,
    upload_stage: &StreamingUploadStage,
    path: &str,
) {
    log_info(
        "scheduler.streaming",
        Some("pipeline_snapshot"),
        &[
            ("path", LogFieldValue::Str(path.to_owned())),
            (
                "staged_len",
                LogFieldValue::from(upload_stage.staged_rx.len()),
            ),
            ("ready_items", LogFieldValue::from(ready_pool.len())),
            (
                "ready_mb",
                LogFieldValue::from(ready_pool.used_bytes() / (1024 * 1024)),
            ),
            (
                "dl_target",
                LogFieldValue::from(ctx.balancer.target_download()),
            ),
            (
                "ul_target",
                LogFieldValue::from(ctx.balancer.target_upload()),
            ),
        ],
        "Pipeline snapshot after group commit.",
    );
}

fn settle_one_prepared(
    ctx: &SyncRunContext,
    prepared: PreparedPhaseA,
    ready_pool: &ReadyPool,
    upload_stage: &StreamingUploadStage,
    commit_err: &mut Option<SyncError>,
) {
    let path = prepared.path_label();
    match settle_prepared_group_phase_b(ctx, prepared) {
        Ok(()) => log_pipeline_snapshot(ctx, ready_pool, upload_stage, path),
        Err(err) if err.is_google_auth_expired() => {
            if commit_err.is_none() {
                *commit_err = Some(err);
            }
            ctx.abort.signal_stop();
        }
        Err(err) => {
            log_warn(
                "scheduler.streaming",
                None,
                &[],
                &format!("Streaming batch commit failed: {err}"),
            );
            if commit_err.is_none() {
                *commit_err = Some(err);
            }
        }
    }
}

/// Main Stage 2 commit loop packing up to `COMMIT_BATCH_SIZE` (50) staged items per RPC and
/// piggybacking buffered non-upload DB persistence.
/// Concurrent Phase A (Stage 2 commit + preattach) workers feeding the in-order
/// commit-thread settler. Bounded queues keep buffered photo bytes in check in
/// practice, but staged results retain their `Arc<[u8]>` payloads until settle
/// drops the batch, so watch RSS alongside the `pipeline_snapshot` depths.
const PHASE_A_WORKERS: usize = 2;
const PHASE_A_QUEUE_CAPACITY: usize = 2;
const PHASE_A_RESULT_CAPACITY: usize = 2;

/// Max groups the collector may submit ahead of the settler's next seq.
/// Bounds reorder-buffer memory when a slow group leads; the settler always
/// receives, so workers can never block on a result nobody collects.
const PHASE_A_INFLIGHT_WINDOW: u64 = 4;

#[expect(
    clippy::needless_pass_by_value,
    reason = "owned channel ends must drop to disconnect the collector/workers/settler pipeline"
)]
fn run_phase_a_worker(
    ctx: Arc<SyncRunContext>,
    job_rx: Receiver<(u64, PreparedGroup)>,
    result_tx: Sender<PreparedPhaseA>,
) {
    while let Ok((seq, group)) = job_rx.recv() {
        // A panicking worker must still deliver a terminal result for its seq,
        // otherwise the settler waits forever on a result that never comes.
        let prepared = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            prepare_group_phase_a(&ctx, seq, group)
        })) {
            Ok(prepared) => prepared,
            Err(payload) => {
                let aborted = PreparedPhaseA {
                    seq,
                    group: PreparedGroup {
                        batches: Vec::new(),
                        staged: None,
                        single_prep: None,
                    },
                    outcome: PhaseAOutcome::Aborted,
                };
                let _ = result_tx.send(aborted);
                std::panic::resume_unwind(payload);
            }
        };
        if result_tx.send(prepared).is_err() {
            return;
        }
    }
}

/// While Phase A workers have capacity, collect with the longer live flush
/// window so trickling Stage 1 output still packs into full commit batches
/// (the synchronous loop previously accumulated during commit itself).
fn effective_flush_window(base: Duration, seq: u64, settled_seq: &AtomicU64) -> Duration {
    let in_flight = seq.saturating_sub(settled_seq.load(Ordering::Acquire));
    if in_flight < PHASE_A_WORKERS as u64 {
        base.max(COMMIT_FLUSH_WINDOW_LIVE)
    } else {
        base
    }
}

fn run_commit_collector(
    ctx: &SyncRunContext,
    ready_pool: &ReadyPool,
    upload_stage: &StreamingUploadStage,
    post_batch: &PostBatchWorker,
    wake: &WakeSignal,
    flush_window: Duration,
    collector_ends: (Arc<AtomicU64>, Sender<(u64, PreparedGroup)>),
) {
    let (settled_seq, job_tx) = collector_ends;
    let mut overflow = CommitOverflow::default();
    let mut seq: u64 = 0;
    while let Some((chunk, isolated_attach)) = collect_next_commit_chunk(
        ctx,
        ready_pool,
        upload_stage,
        wake,
        &mut overflow,
        effective_flush_window(flush_window, seq, &settled_seq),
    ) {
        if post_batch.auth_error().is_some() {
            for entry in chunk {
                release_ready_item(ctx, entry.item);
            }
            ctx.abort.signal_stop();
            break;
        }
        let non_uploads = if isolated_attach {
            Vec::new()
        } else {
            ready_pool.drain_non_upload()
        };
        let mut group = build_prepared_group_from_staged(ctx, chunk, non_uploads);
        if group.batches.is_empty() {
            continue;
        }
        // In-order preparation for single-batch groups, off the settler;
        // best-effort here — Phase A re-runs it and surfaces errors in seq order.
        if group.batches.len() == 1
            && !ctx.dry_run
            && !ctx.abort.should_abort()
            && let Err(err) = prepare_single_batch_group(ctx, &mut group)
        {
            let batch = &group.batches[0];
            log_warn(
                "commit.batch",
                Some("single_batch_prep_failed"),
                &[
                    ("album", LogFieldValue::Str(batch.album_name.clone())),
                    ("batch", LogFieldValue::Int(batch.batch_num as i64)),
                    ("error", LogFieldValue::Str(err.to_string())),
                ],
                &format!(
                    "Collector preparation failed for '{}' batch {}; Phase A will retry it in order.",
                    batch.album_name, batch.batch_num
                ),
            );
        }
        // In-flight window: never submit more than PHASE_A_INFLIGHT_WINDOW groups
        // ahead of the settler, bounding reorder-buffer memory when a slow group
        // leads. The settler always receives, so no send/recv deadlock is possible.
        while seq >= settled_seq.load(Ordering::Acquire) + PHASE_A_INFLIGHT_WINDOW {
            if ctx.abort.should_abort() {
                discard_prepared_groups(ctx, vec![group]);
                overflow.release_all(ctx);
                return;
            }
            thread::sleep(Duration::from_millis(25));
        }
        match job_tx.send((seq, group)) {
            Ok(()) => seq += 1,
            Err(crossbeam_channel::SendError((_seq, group))) => {
                discard_prepared_groups(ctx, vec![group]);
                break;
            }
        }
    }
    overflow.release_all(ctx);

    // Flush any remaining non-upload rows when exiting normally (not aborted).
    if !ctx.abort.should_abort() {
        let trailing_nu = ready_pool.drain_non_upload();
        if !trailing_nu.is_empty() {
            let group = build_prepared_group_from_staged(ctx, Vec::new(), trailing_nu);
            if !group.batches.is_empty()
                && let Err(crossbeam_channel::SendError((_seq, group))) = job_tx.send((seq, group))
            {
                discard_prepared_groups(ctx, vec![group]);
            }
        }
    }
}

pub(crate) fn run_streaming_commit_loop(
    ctx: &Arc<SyncRunContext>,
    ready_pool: &Arc<ReadyPool>,
    upload_stage: &StreamingUploadStage,
    post_batch: &PostBatchWorker,
    wall_page_delay: f64,
) -> Option<SyncError> {
    let wake = Arc::new(WakeSignal::new());
    let wake_abort = Arc::clone(&wake);
    ctx.abort.register_waker(move || wake_abort.notify_all());
    let wake_nu = Arc::clone(&wake);
    ready_pool.register_non_upload_waker(move || wake_nu.notify_all());

    let flush_window = if wall_page_delay > 0.0 {
        COMMIT_FLUSH_WINDOW_LIVE
    } else {
        COMMIT_FLUSH_WINDOW_FAST
    };

    let settled_seq = Arc::new(AtomicU64::new(0));
    let (job_tx, job_rx) = bounded::<(u64, PreparedGroup)>(PHASE_A_QUEUE_CAPACITY);
    let (result_tx, result_rx) = bounded::<PreparedPhaseA>(PHASE_A_RESULT_CAPACITY);

    thread::scope(|scope| {
        for idx in 0..PHASE_A_WORKERS {
            let worker_ctx = Arc::clone(ctx);
            let worker_rx = job_rx.clone();
            let worker_tx = result_tx.clone();
            let spawned = thread::Builder::new()
                .name(format!("w2g-phasea-{idx}"))
                .spawn_scoped(scope, move || {
                    run_phase_a_worker(worker_ctx, worker_rx, worker_tx);
                });
            if let Err(err) = spawned {
                ctx.abort.signal_stop();
                return Some(SyncError::Io(err));
            }
        }
        drop(job_rx);
        drop(result_tx);

        let collector_ctx = Arc::clone(ctx);
        let collector_wake = Arc::clone(&wake);
        let collector_settled = Arc::clone(&settled_seq);
        scope.spawn(move || {
            run_commit_collector(
                &collector_ctx,
                ready_pool,
                upload_stage,
                post_batch,
                &collector_wake,
                flush_window,
                (collector_settled, job_tx),
            );
        });

        // Settler: Phase B runs here in group sequence order. Graceful stop still
        // settles every group whose Phase A completed; force-stop handling (persist
        // attach-pending for committed groups, discard the rest) lives in Phase B.
        // The settler always receives (the collector enforces the in-flight window),
        // so workers can never block on a result send nobody collects.
        let mut commit_err: Option<SyncError> = None;
        let mut buffer: HashMap<u64, PreparedPhaseA> = HashMap::new();
        let mut next_seq: u64 = 0;
        let mut last_snapshot = Instant::now();
        'settle_loop: loop {
            match result_rx.recv_timeout(Duration::from_millis(100)) {
                Ok(prepared) => {
                    buffer.insert(prepared.seq, prepared);
                    let mut settled_any = false;
                    while let Some(prepared) = buffer.remove(&next_seq) {
                        next_seq += 1;
                        settled_any = true;
                        settle_one_prepared(
                            ctx,
                            prepared,
                            ready_pool,
                            upload_stage,
                            &mut commit_err,
                        );
                    }
                    if settled_any {
                        settled_seq.store(next_seq, Ordering::Release);
                        last_snapshot = Instant::now();
                    }
                }
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    if last_snapshot.elapsed() >= Duration::from_secs(30) {
                        log_pipeline_snapshot(ctx, ready_pool, upload_stage, "waiting");
                        last_snapshot = Instant::now();
                    }
                }
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    break 'settle_loop;
                }
            }
        }
        // Channel closed: every queued job produced a result. Settle the contiguous
        // remainder in order; anything beyond a gap (should not happen) is discarded.
        while let Some(prepared) = buffer.remove(&next_seq) {
            next_seq += 1;
            settle_one_prepared(ctx, prepared, ready_pool, upload_stage, &mut commit_err);
        }
        if !buffer.is_empty() {
            let leftover: Vec<PreparedGroup> = buffer
                .into_values()
                .map(|prepared| prepared.group)
                .collect();
            discard_prepared_groups(ctx, leftover);
        }
        commit_err
    })
}
