//! Continuous Stage 1 Scotty uploader pool and full-50-item Stage 2 commit consumer over [`ReadyPool`].

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, TryRecvError, after, bounded, select};
use w2g_core::logging::{LogFieldValue, log_debug, log_error, log_info, log_warn};
use w2g_core::pacing::RETRY_UPLOAD;
use w2g_core::{lock_mutex, wait_condvar_timeout};
use w2g_gphotos::error::{compact_error, is_auth_failure};
use w2g_gphotos::rpc::client::{COMMIT_BATCH_SIZE, StagedSingleItem, StagedUpload};
use w2g_gphotos::rpc::protocol::CommitItem;
use w2g_gphotos::uploader::{
    StagedBatch, UploadItem, retry_upload_concurrency, sleep_for_client, stage_one_upload,
};

use crate::EXTERNAL_STOP_FALLBACK;
use crate::commit::batch::upload_item;
use crate::error::SyncError;
use crate::models::{FailureKind, ScreenOutcome, SyncStats};
use crate::post_batch::PostBatchWorker;
use crate::scheduler::abort::RunAbort;
use crate::scheduler::balancer::{AutoBalancer, is_severe_upload_error, is_upload_pressure_error};
use crate::scheduler::commit_group::{
    PhaseAOutcome, PreparedPhaseA, discard_prepared_groups, prepare_group_phase_a,
    prepare_single_batch_group, settle_prepared_group_phase_b,
};
use crate::scheduler::ready_pool::{
    NON_UPLOAD_FLUSH_THRESHOLD, NonUploadItem, ReadyItem, ReadyPool,
};
use crate::scheduler::state::{PreparedBatch, PreparedGroup, SyncRunContext, WakeSignal};
use crate::screen::increment_rejection_stat;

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

#[derive(Default)]
struct UploadSlotState {
    claimed: usize,
}

struct UploadSlotGate {
    state: Mutex<UploadSlotState>,
    cv: Condvar,
    claimed_counter: AtomicUsize,
    in_flight_uploads: AtomicUsize,
}

impl UploadSlotGate {
    fn new() -> Self {
        Self {
            state: Mutex::new(UploadSlotState::default()),
            cv: Condvar::new(),
            claimed_counter: AtomicUsize::new(0),
            in_flight_uploads: AtomicUsize::new(0),
        }
    }

    fn acquire<'a>(
        &'a self,
        balancer: &AutoBalancer,
        abort: &RunAbort,
    ) -> Option<UploadSlotGuard<'a>> {
        let mut guard = lock_mutex(&self.state);
        loop {
            if abort.should_abort() {
                return None;
            }
            if guard.claimed < balancer.target_upload().max(1) {
                guard.claimed += 1;
                self.claimed_counter.store(guard.claimed, Ordering::Release);
                return Some(UploadSlotGuard { gate: self });
            }
            guard = wait_condvar_timeout(&self.cv, guard, EXTERNAL_STOP_FALLBACK).0;
        }
    }

    fn enter_in_flight<'a>(&'a self, ctx: &'a SyncRunContext) -> InFlightUploadGuard<'a> {
        let now = self.in_flight_uploads.fetch_add(1, Ordering::AcqRel) + 1;
        ctx.set_active_upload_workers(now);
        InFlightUploadGuard { gate: self, ctx }
    }

    fn in_flight_count(&self) -> usize {
        self.in_flight_uploads.load(Ordering::Acquire)
    }

    fn has_active_workers(&self) -> bool {
        self.claimed_counter.load(Ordering::Acquire) > 0
            || self.in_flight_uploads.load(Ordering::Acquire) > 0
    }

    fn notify_all(&self) {
        let guard = lock_mutex(&self.state);
        drop(guard);
        self.cv.notify_all();
    }
}

struct UploadSlotGuard<'a> {
    gate: &'a UploadSlotGate,
}

impl Drop for UploadSlotGuard<'_> {
    fn drop(&mut self) {
        let mut guard = lock_mutex(&self.gate.state);
        guard.claimed = guard.claimed.saturating_sub(1);
        self.gate
            .claimed_counter
            .store(guard.claimed, Ordering::Release);
        drop(guard);
        self.gate.cv.notify_one();
    }
}

struct InFlightUploadGuard<'a> {
    gate: &'a UploadSlotGate,
    ctx: &'a SyncRunContext,
}

impl Drop for InFlightUploadGuard<'_> {
    fn drop(&mut self) {
        let prev = self.gate.in_flight_uploads.fetch_sub(1, Ordering::AcqRel);
        self.ctx.set_active_upload_workers(prev.saturating_sub(1));
    }
}

/// Release a discarded [`ReadyItem`]'s pHash reservation and per-post streaming count cleanly.
pub(crate) fn release_ready_item(ctx: &SyncRunContext, mut item: ReadyItem) {
    if let Some(mut res) = item.reservation.take() {
        res.release();
    }
    let mut counts = HashMap::new();
    counts.insert(
        (
            item.resolved_uid().to_owned(),
            item.result.cand.post_id.clone(),
        ),
        1,
    );
    ctx.release_streaming_post_items(item.album_idx, &counts, true);
}

/// Release a discarded [`NonUploadItem`]'s per-post streaming count cleanly.
pub(crate) fn release_non_upload_item(ctx: &SyncRunContext, item: &NonUploadItem) {
    let mut counts = HashMap::new();
    counts.insert(
        (
            item.resolved_uid().to_owned(),
            item.result.cand.post_id.clone(),
        ),
        1,
    );
    ctx.release_streaming_post_items(item.album_idx, &counts, true);
}

/// Stage 1 skips both typed pending states (attach-by-key and hash-only
/// reconcile) regardless of `last_error`; a lookup failure also skips, and the
/// commit lifecycle surfaces the DB error in sequence order.
fn needs_upload_recovery(ctx: &SyncRunContext, uid: &str, pid: &str) -> bool {
    match ctx.db.photos.pending_upload(uid, pid) {
        Ok(state) => state.is_some(),
        Err(err) => {
            log_warn(
                "scheduler.streaming",
                Some("pending_upload_lookup_failed"),
                &[
                    ("uid", LogFieldValue::Str(uid.to_owned())),
                    ("pid", LogFieldValue::Str(pid.to_owned())),
                    ("error", LogFieldValue::Str(err.to_string())),
                ],
                &format!("Could not check pending-upload state for {pid}; skipping Stage 1."),
            );
            true
        }
    }
}

enum SingleStageStep {
    Emitted(StagedItemOutcome),
    Aborted,
    AuthExpired(SyncError),
}

fn stage_single_item_with_retry(ctx: &SyncRunContext, upload_item: &UploadItem) -> SingleStageStep {
    let first_concurrency = ctx.balancer.target_upload().max(1);
    match stage_one_upload(
        &ctx.gp_client,
        upload_item,
        first_concurrency,
        ctx.force_upload,
        false,
        Some(ctx.abort.stop_event()),
    ) {
        Ok(StagedSingleItem::Commit(ci)) => {
            ctx.balancer.record_upload_ok();
            return SingleStageStep::Emitted(StagedItemOutcome::Commit(ci));
        }
        Ok(StagedSingleItem::ExistingKey(mk)) => {
            ctx.balancer.record_upload_ok();
            return SingleStageStep::Emitted(StagedItemOutcome::ExistingKey(mk));
        }
        Ok(StagedSingleItem::Aborted) => return SingleStageStep::Aborted,
        Err(err) if is_auth_failure(&err) => {
            return SingleStageStep::AuthExpired(SyncError::GoogleAuthExpired(err.to_string()));
        }
        Err(err) => {
            if is_upload_pressure_error(&err) {
                ctx.balancer
                    .record_upload_error(is_severe_upload_error(&err));
            }
            log_debug(
                "scheduler.streaming",
                Some("stage1_item_retry"),
                &[
                    ("file", LogFieldValue::Str(upload_item.filename.clone())),
                    ("error", LogFieldValue::Str(compact_error(&err))),
                ],
                &format!(
                    "Stage 1 upload failed for {} ({}); retrying once.",
                    upload_item.filename,
                    compact_error(&err)
                ),
            );
        }
    }

    let delay = RETRY_UPLOAD.delay_for(1);
    if sleep_for_client(&ctx.gp_client, delay, Some(ctx.abort.stop_event()))
        || ctx.abort.should_abort()
    {
        return SingleStageStep::Aborted;
    }

    let _retry_guard = ctx.gp_client.enter_upload_retry_priority();
    let retry_concurrency = retry_upload_concurrency(ctx.balancer.target_upload().max(1));
    match stage_one_upload(
        &ctx.gp_client,
        upload_item,
        retry_concurrency,
        ctx.force_upload,
        true,
        Some(ctx.abort.stop_event()),
    ) {
        Ok(StagedSingleItem::Commit(ci)) => {
            ctx.balancer.record_upload_ok();
            SingleStageStep::Emitted(StagedItemOutcome::Commit(ci))
        }
        Ok(StagedSingleItem::ExistingKey(mk)) => {
            ctx.balancer.record_upload_ok();
            SingleStageStep::Emitted(StagedItemOutcome::ExistingKey(mk))
        }
        Ok(StagedSingleItem::Aborted) => SingleStageStep::Aborted,
        Err(err) if is_auth_failure(&err) => {
            SingleStageStep::AuthExpired(SyncError::GoogleAuthExpired(err.to_string()))
        }
        Err(err) => {
            if is_upload_pressure_error(&err) {
                ctx.balancer
                    .record_upload_error(is_severe_upload_error(&err));
            }
            SingleStageStep::Emitted(StagedItemOutcome::Failed(compact_error(&err)))
        }
    }
}

fn try_send_staged_with_abort(
    ctx: &SyncRunContext,
    tx: &Sender<StagedReadyItem>,
    abort_wake: &WakeSignal,
    mut staged: StagedReadyItem,
) -> bool {
    loop {
        if ctx.abort.should_abort() {
            release_ready_item(ctx, staged.item);
            return false;
        }
        match tx.try_send(staged) {
            Ok(()) => return true,
            Err(crossbeam_channel::TrySendError::Disconnected(returned)) => {
                release_ready_item(ctx, returned.item);
                return false;
            }
            Err(crossbeam_channel::TrySendError::Full(returned)) => {
                staged = returned;
                abort_wake.wait_once_timeout(Duration::from_millis(25), || {
                    ctx.abort.should_abort() || !tx.is_full()
                });
            }
        }
    }
}

fn run_stage1_upload_worker(
    ctx: &SyncRunContext,
    ready_pool: &ReadyPool,
    slot_gate: &UploadSlotGate,
    staged_tx: &Sender<StagedReadyItem>,
    abort_wake: &WakeSignal,
) {
    crate::cpu::lower_current_thread_priority();
    loop {
        let Some(slot_guard) = slot_gate.acquire(&ctx.balancer, &ctx.abort) else {
            break;
        };
        let Some(mut item) = ready_pool.pop_for_upload(&ctx.abort) else {
            drop(slot_guard);
            break;
        };
        if ctx.abort.should_abort() {
            release_ready_item(ctx, item);
            drop(slot_guard);
            break;
        }

        // Even a forced upload may resolve to a library item owned by another
        // album. Wait for its returned media key before writing a caption.
        if ctx.gp_client.has_album_binding_run() {
            item.result.cand.caption = None;
        }
        let in_flight_guard = slot_gate.enter_in_flight(ctx);
        let outcome = if needs_upload_recovery(ctx, item.resolved_uid(), &item.result.cand.pid) {
            StagedItemOutcome::AttachPending
        } else if let Some(upload_item) = upload_item(&item.result) {
            match stage_single_item_with_retry(ctx, &upload_item) {
                SingleStageStep::Emitted(out) => out,
                SingleStageStep::Aborted => {
                    drop(in_flight_guard);
                    release_ready_item(ctx, item);
                    drop(slot_guard);
                    break;
                }
                SingleStageStep::AuthExpired(auth_err) => {
                    log_error(
                        "scheduler.streaming",
                        Some("stage1_auth_expired"),
                        &[],
                        &format!("Google auth expired during Stage 1 upload: {auth_err}"),
                    );
                    drop(in_flight_guard);
                    release_ready_item(ctx, item);
                    ready_pool.close_on_abort();
                    ctx.abort.record_fatal_abort(auth_err);
                    drop(slot_guard);
                    break;
                }
            }
        } else {
            StagedItemOutcome::Failed("Missing upload bytes or filename".to_owned())
        };

        let active_now = slot_gate.in_flight_count();
        drop(in_flight_guard);
        drop(slot_guard);
        ctx.balancer
            .maybe_rebalance(ready_pool.snapshot(!ready_pool.is_closed(), active_now));

        if !try_send_staged_with_abort(
            ctx,
            staged_tx,
            abort_wake,
            StagedReadyItem { item, outcome },
        ) {
            break;
        }
    }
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

struct AlbumBucket {
    album_idx: usize,
    album_num: u32,
    album_name: String,
    uids: Vec<String>,
    hash_index: Option<w2g_media::phash_index::AlbumHashIndex>,
    posts_seen: HashSet<(String, String)>,
    posts: Vec<(String, String)>,
    results: Vec<crate::models::CandidateResult>,
    reservations: Vec<w2g_media::phash_index::Reservation>,
    stats_delta: SyncStats,
}

impl AlbumBucket {
    fn record_post(&mut self, uid: &str, post_id: &str) {
        let key = (uid.to_owned(), post_id.to_owned());
        if self.posts_seen.insert(key.clone()) {
            self.posts.push(key);
        }
    }
}

fn bucket_for_album<'a>(
    order: &mut Vec<usize>,
    buckets: &'a mut HashMap<usize, AlbumBucket>,
    album_idx: usize,
    album_num: u32,
    album_name: &str,
    uids: &[String],
    hash_index: Option<w2g_media::phash_index::AlbumHashIndex>,
) -> &'a mut AlbumBucket {
    let entry = buckets.entry(album_idx).or_insert_with(|| {
        order.push(album_idx);
        AlbumBucket {
            album_idx,
            album_num,
            album_name: album_name.to_owned(),
            uids: uids.to_vec(),
            hash_index: hash_index.clone(),
            posts_seen: HashSet::new(),
            posts: Vec::new(),
            results: Vec::new(),
            reservations: Vec::new(),
            stats_delta: SyncStats::default(),
        }
    });
    if entry.hash_index.is_none() {
        entry.hash_index = hash_index;
    }
    entry
}

fn build_prepared_group_from_staged(
    ctx: &SyncRunContext,
    staged_items: Vec<StagedReadyItem>,
    non_uploads: Vec<NonUploadItem>,
) -> PreparedGroup {
    let mut order: Vec<usize> = Vec::new();
    let mut buckets: HashMap<usize, AlbumBucket> = HashMap::new();
    let mut combined_staged = StagedUpload::default();
    let mut has_staged_tickets = false;

    for mut entry in staged_items {
        let uid = entry.item.resolved_uid().to_owned();
        let bucket = bucket_for_album(
            &mut order,
            &mut buckets,
            entry.item.album_idx,
            entry.item.album_num,
            &entry.item.album_name,
            &entry.item.uids,
            entry.item.hash_index.clone(),
        );
        bucket.record_post(&uid, &entry.item.result.cand.post_id);
        bucket.stats_delta.bytes_downloaded += entry.item.bytes_downloaded;
        bucket.stats_delta.matched += 1;

        match entry.outcome {
            StagedItemOutcome::Commit(ci) => {
                has_staged_tickets = true;
                combined_staged.staged_commits.push(ci);
                if let Some(res) = entry.item.reservation.take() {
                    bucket.reservations.push(res);
                }
                bucket.results.push(entry.item.result);
            }
            StagedItemOutcome::ExistingKey(mk) => {
                has_staged_tickets = true;
                if let Some(ref fname) = entry.item.result.filename {
                    combined_staged.uploaded_items.insert(fname.clone(), mk);
                }
                if let Some(res) = entry.item.reservation.take() {
                    bucket.reservations.push(res);
                }
                bucket.results.push(entry.item.result);
            }
            StagedItemOutcome::AttachPending => {
                if let Some(res) = entry.item.reservation.take() {
                    bucket.reservations.push(res);
                }
                bucket.results.push(entry.item.result);
            }
            StagedItemOutcome::Failed(err_msg) => {
                if let Some(mut res) = entry.item.reservation.take() {
                    res.release();
                }
                entry.item.result.status = ScreenOutcome::Failed;
                entry.item.result.data = None;
                entry.item.result.error = Some(err_msg);
                entry.item.result.failure_kind = FailureKind::Retryable;
                bucket.results.push(entry.item.result);
            }
        }
    }

    for nu in non_uploads {
        let uid = nu.resolved_uid().to_owned();
        let bucket = bucket_for_album(
            &mut order,
            &mut buckets,
            nu.album_idx,
            nu.album_num,
            &nu.album_name,
            &nu.uids,
            None,
        );
        bucket.record_post(&uid, &nu.result.cand.post_id);
        bucket.stats_delta.bytes_downloaded += nu.bytes_downloaded;
        // `collect_records` increments `stats.failed` for every `ScreenOutcome::Failed` row.
        if nu.result.status != ScreenOutcome::Failed {
            increment_rejection_stat(&mut bucket.stats_delta, nu.result.status);
        }
        bucket.results.push(nu.result);
    }

    let mut batches = Vec::with_capacity(order.len());
    ctx.with_album_states_mut(|albums| {
        for album_idx in order {
            let Some(bucket) = buckets.remove(&album_idx) else {
                continue;
            };
            let batch_num = albums.get_mut(album_idx).map_or(1, |st| {
                st.batch_num += 1;
                st.batch_num
            });
            let candidates_len = bucket.results.len();
            batches.push(PreparedBatch {
                album_idx: bucket.album_idx,
                album_num: bucket.album_num,
                album_name: bucket.album_name,
                uids: bucket.uids,
                batch_num,
                posts: bucket.posts,
                results: bucket.results,
                reservations: bucket.reservations,
                stats_delta: bucket.stats_delta,
                staged: None,
                hash_index: bucket.hash_index,
                candidates_len,
                permit_weight: 0,
            });
        }
    });

    PreparedGroup {
        batches,
        staged: has_staged_tickets.then(|| StagedBatch {
            staged: combined_staged,
            started_at: Instant::now(),
        }),
        single_prep: None,
    }
}

#[derive(Default)]
struct CommitOverflow {
    peeked: Option<StagedReadyItem>,
    deferred_attach_pending: VecDeque<StagedReadyItem>,
}

impl CommitOverflow {
    fn take_next(&mut self) -> Option<StagedReadyItem> {
        self.peeked
            .take()
            .or_else(|| self.deferred_attach_pending.pop_front())
    }

    fn release_all(mut self, ctx: &SyncRunContext) {
        if let Some(leftover) = self.peeked.take() {
            release_ready_item(ctx, leftover.item);
        }
        while let Some(leftover) = self.deferred_attach_pending.pop_front() {
            release_ready_item(ctx, leftover.item);
        }
    }
}

/// Try to add `next` into the active normal Stage 2 chunk.
///
/// Returns `true` to keep filling the chunk, or `false` when `next` must start the next chunk.
fn absorb_into_normal_chunk(
    next: StagedReadyItem,
    seen_filenames: &mut HashSet<String>,
    chunk: &mut Vec<StagedReadyItem>,
    overflow: &mut CommitOverflow,
) -> bool {
    if matches!(next.outcome, StagedItemOutcome::AttachPending) {
        // Park interleaved attach-pending rows instead of cutting a 50-item commit chunk short.
        overflow.deferred_attach_pending.push_back(next);
        return true;
    }
    let dup_name = next
        .item
        .result
        .filename
        .as_ref()
        .is_some_and(|n| seen_filenames.contains(n));
    if dup_name {
        overflow.peeked = Some(next);
        return false;
    }
    if let Some(ref fname) = next.item.result.filename {
        seen_filenames.insert(fname.clone());
    }
    chunk.push(next);
    true
}

/// Try to add `next` into the active attach-pending chunk.
///
/// Returns `true` when the item joined the chunk, or `false` when it was
/// parked in `overflow.peeked` to start the next chunk (a non-attach-pending
/// item, or a duplicate filename). Callers guarantee `peeked` is empty.
fn absorb_into_attach_pending_chunk(
    next: StagedReadyItem,
    seen_filenames: &mut HashSet<String>,
    chunk: &mut Vec<StagedReadyItem>,
    overflow: &mut CommitOverflow,
) -> bool {
    let dup_name = next
        .item
        .result
        .filename
        .as_ref()
        .is_some_and(|n| seen_filenames.contains(n));
    if !matches!(next.outcome, StagedItemOutcome::AttachPending) || dup_name {
        overflow.peeked = Some(next);
        return false;
    }
    if let Some(ref fname) = next.item.result.filename {
        seen_filenames.insert(fname.clone());
    }
    chunk.push(next);
    true
}

/// Pack consecutive attach-pending items into one chunk up to the commit cap
/// instead of isolating each item into its own single-item batch: deferred
/// overflow rows drain first with no waiting, then staged items, waiting up
/// to `flush_window` for trickling Stage 1 output like the normal chunk path.
fn collect_attach_pending_chunk(
    ctx: &SyncRunContext,
    ready_pool: &ReadyPool,
    upload_stage: &StreamingUploadStage,
    wake: &WakeSignal,
    overflow: &mut CommitOverflow,
    flush_window: Duration,
    first: StagedReadyItem,
) -> Vec<StagedReadyItem> {
    let commit_batch_cap = COMMIT_BATCH_SIZE.min(ctx.default_filters.photos_per_batch.max(1));
    let mut seen_filenames: HashSet<String> = HashSet::new();
    if let Some(ref fname) = first.item.result.filename {
        seen_filenames.insert(fname.clone());
    }
    let mut chunk = vec![first];
    while chunk.len() < commit_batch_cap {
        let Some(next) = overflow.deferred_attach_pending.pop_front() else {
            break;
        };
        if !absorb_into_attach_pending_chunk(next, &mut seen_filenames, &mut chunk, overflow) {
            return chunk;
        }
    }
    let deadline = Instant::now() + flush_window;
    while chunk.len() < commit_batch_cap {
        match upload_stage.staged_rx.try_recv() {
            Ok(next) => {
                if !absorb_into_attach_pending_chunk(
                    next,
                    &mut seen_filenames,
                    &mut chunk,
                    overflow,
                ) {
                    break;
                }
            }
            Err(TryRecvError::Disconnected) => break,
            Err(TryRecvError::Empty) => {
                if ready_pool.non_upload_len() >= NON_UPLOAD_FLUSH_THRESHOLD {
                    break;
                }
                let upstream_active = !ready_pool.is_closed()
                    || !ready_pool.is_empty()
                    || upload_stage.has_active_workers();
                let remaining = deadline.saturating_duration_since(Instant::now());
                if !upstream_active || remaining.is_zero() || ctx.abort.should_abort() {
                    break;
                }
                let wake_rx = wake.subscribe();
                if ctx.abort.should_abort() {
                    break;
                }
                select! {
                    recv(upload_stage.staged_rx) -> res => match res {
                        Ok(next) => {
                            if !absorb_into_attach_pending_chunk(
                                next,
                                &mut seen_filenames,
                                &mut chunk,
                                overflow,
                            ) {
                                break;
                            }
                        }
                        Err(_) => break,
                    },
                    recv(wake_rx) -> _ => {}
                    recv(after(remaining)) -> _ => break,
                }
            }
        }
    }
    chunk
}

fn collect_next_commit_chunk(
    ctx: &SyncRunContext,
    ready_pool: &ReadyPool,
    upload_stage: &StreamingUploadStage,
    wake: &WakeSignal,
    overflow: &mut CommitOverflow,
    flush_window: Duration,
) -> Option<(Vec<StagedReadyItem>, bool)> {
    let first = if let Some(item) = overflow.take_next() {
        if ctx.abort.should_abort() {
            release_ready_item(ctx, item.item);
            return None;
        }
        item
    } else {
        loop {
            if ctx.abort.should_abort() {
                return None;
            }
            match upload_stage.staged_rx.try_recv() {
                Ok(item) => break item,
                Err(TryRecvError::Disconnected) => return None,
                Err(TryRecvError::Empty) => {}
            }
            if ready_pool.non_upload_len() >= NON_UPLOAD_FLUSH_THRESHOLD {
                return Some((Vec::new(), false));
            }
            let wake_rx = wake.subscribe();
            if ctx.abort.should_abort() {
                return None;
            }
            select! {
                recv(upload_stage.staged_rx) -> res => match res {
                    Ok(item) => break item,
                    Err(_) => return None,
                },
                recv(wake_rx) -> _ => {}
                recv(after(EXTERNAL_STOP_FALLBACK)) -> _ => {}
            }
        }
    };

    if matches!(first.outcome, StagedItemOutcome::AttachPending) {
        let chunk = collect_attach_pending_chunk(
            ctx,
            ready_pool,
            upload_stage,
            wake,
            overflow,
            flush_window,
            first,
        );
        return Some((chunk, true));
    }

    let mut seen_filenames: HashSet<String> = HashSet::new();
    if let Some(ref fname) = first.item.result.filename {
        seen_filenames.insert(fname.clone());
    }
    let commit_batch_cap = COMMIT_BATCH_SIZE.min(ctx.default_filters.photos_per_batch.max(1));
    let mut chunk = vec![first];
    let deadline = Instant::now() + flush_window;

    while chunk.len() < commit_batch_cap {
        match upload_stage.staged_rx.try_recv() {
            Ok(next) => {
                if !absorb_into_normal_chunk(next, &mut seen_filenames, &mut chunk, overflow) {
                    break;
                }
            }
            Err(TryRecvError::Disconnected) => break,
            Err(TryRecvError::Empty) => {
                let upstream_active = !ready_pool.is_closed()
                    || !ready_pool.is_empty()
                    || upload_stage.has_active_workers();
                let remaining = deadline.saturating_duration_since(Instant::now());
                if !upstream_active || remaining.is_zero() || ctx.abort.should_abort() {
                    break;
                }
                let wake_rx = wake.subscribe();
                if ctx.abort.should_abort() {
                    break;
                }
                select! {
                    recv(upload_stage.staged_rx) -> res => match res {
                        Ok(next) => {
                            if !absorb_into_normal_chunk(
                                next,
                                &mut seen_filenames,
                                &mut chunk,
                                overflow,
                            ) {
                                break;
                            }
                        }
                        Err(_) => break,
                    },
                    recv(wake_rx) -> _ => {}
                    recv(after(remaining)) -> _ => break,
                }
            }
        }
    }

    Some((chunk, false))
}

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
    use super::*;

    #[test]
    fn prepared_types_are_send_for_phase_a_workers() {
        fn assert_send<T: Send>() {}
        assert_send::<PreparedGroup>();
        assert_send::<PreparedPhaseA>();
    }
}
