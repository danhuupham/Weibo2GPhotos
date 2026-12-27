use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use crossbeam_channel::{TryRecvError, after, select};
use w2g_gphotos::rpc::client::{COMMIT_BATCH_SIZE, StagedUpload};
use w2g_gphotos::uploader::StagedBatch;

use super::{StagedItemOutcome, StagedReadyItem, StreamingUploadStage, release_ready_item};
use crate::EXTERNAL_STOP_FALLBACK;
use crate::models::{FailureKind, ScreenOutcome, SyncStats};
use crate::scheduler::ready_pool::{NON_UPLOAD_FLUSH_THRESHOLD, NonUploadItem, ReadyPool};
use crate::scheduler::state::{PreparedBatch, PreparedGroup, SyncRunContext, WakeSignal};
use crate::screen::increment_rejection_stat;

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

pub(super) fn build_prepared_group_from_staged(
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
pub(super) struct CommitOverflow {
    peeked: Option<StagedReadyItem>,
    deferred_attach_pending: VecDeque<StagedReadyItem>,
}

impl CommitOverflow {
    fn take_next(&mut self) -> Option<StagedReadyItem> {
        self.peeked
            .take()
            .or_else(|| self.deferred_attach_pending.pop_front())
    }

    pub(super) fn release_all(mut self, ctx: &SyncRunContext) {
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

pub(super) fn collect_next_commit_chunk(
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
