//! Decoupled streaming prefetch (`w2g-prefetch`) feeding byte-bounded [`ReadyPool`] with
//! per-item screening, lock-free uncontested admission, and dynamic [`AutoBalancer`] gating.
//!
//! Key items: `streaming_prefetch_worker`, `NetHighJob`, `CpuFinalizeJob`.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use w2g_core::logging::{LogFieldValue, log_debug, log_warn};
use w2g_core::{lock_mutex, wait_condvar_timeout};
use w2g_media::aspect_ratio::AspectRatioFilter;
use w2g_media::face_filter::FacePolicy;
use w2g_media::gif_filter::GifFilter;
use w2g_media::phash_index::AlbumHashIndex;
use w2g_motion_photo::is_motion_photo;
use w2g_weibo::cdn::PreviewFetch;

use crate::EXTERNAL_STOP_FALLBACK;
use crate::album_bindings::ensure_album_verified;
use crate::dedup::arbitrate::{AlbumCollisionCtx, CollisionProbe, resolve_displaced_photos};
use crate::error::SyncError;
use crate::models::{Candidate, ScreenOutcome};
use crate::scheduler::abort::RunAbort;
use crate::scheduler::balancer::{
    AutoBalancer, is_download_pressure_error, is_severe_download_error,
};
use crate::scheduler::queue::{next_album_pending_chunk_with_budget, photos_per_batch};
use crate::scheduler::ready_pool::{NonUploadItem, ReadyItem, ReadyPool};
use crate::scheduler::rotation::select_next_album_streaming;
use crate::scheduler::state::SyncRunContext;
use crate::screen::candidate::{
    MediaByteFetch, PreparedCandidateMeta, PreviewMatch, ProcessedCandidate, ScreenedOriginal,
    ScreeningContext, finalize_screened_original, prefilter_candidate_meta,
    screen_fetched_original, screen_preview_bytes,
};

/// Cap on live download/screen worker threads spawned by the feeder.
const LIVE_WORKERS_CAP: usize = 4;

struct AlbumChunkMeta {
    album_idx: usize,
    album_num: u32,
    album_name: String,
    uids: Vec<String>,
    hash_index: Option<AlbumHashIndex>,
    aspect_ratio_filter: AspectRatioFilter,
    gif_filter: GifFilter,
    face_policy: FacePolicy,
}

impl AlbumChunkMeta {
    fn fallback_uid(&self) -> &str {
        self.uids.first().map_or("", String::as_str)
    }
}

struct StreamWorkItem {
    album: Arc<AlbumChunkMeta>,
    cand: Candidate,
}

enum NetHighJob {
    FetchMatchedLarge {
        item: StreamWorkItem,
        meta: PreparedCandidateMeta,
        preview_matched: Option<PreviewMatch>,
        bytes_downloaded: u64,
    },
    FetchLiveOnly {
        item: StreamWorkItem,
        meta: PreparedCandidateMeta,
        original: ScreenedOriginal,
        bytes_downloaded: u64,
    },
}

impl NetHighJob {
    const fn needs_live_gate(&self) -> bool {
        matches!(self, Self::FetchLiveOnly { .. })
    }

    fn into_item(self) -> StreamWorkItem {
        match self {
            Self::FetchMatchedLarge { item, .. } | Self::FetchLiveOnly { item, .. } => item,
        }
    }
}

enum NetJob {
    Initial(Box<StreamWorkItem>),
    High(Box<NetHighJob>, bool),
}

struct CpuPreviewJob {
    item: StreamWorkItem,
    meta: PreparedCandidateMeta,
    preview_bytes: Vec<u8>,
    bytes_downloaded: u64,
}

enum CpuFinalizeJob {
    ScreenOriginal {
        item: StreamWorkItem,
        meta: PreparedCandidateMeta,
        large_res: MediaByteFetch,
        preview_matched: Option<PreviewMatch>,
        bytes_downloaded: u64,
    },
    AlreadyScreened {
        item: StreamWorkItem,
        meta: PreparedCandidateMeta,
        original: ScreenedOriginal,
        prefetched_live: Option<MediaByteFetch>,
        bytes_downloaded: u64,
    },
}

impl CpuFinalizeJob {
    fn into_item(self) -> StreamWorkItem {
        match self {
            Self::ScreenOriginal { item, .. } | Self::AlreadyScreened { item, .. } => item,
        }
    }
}

enum CpuJob {
    Preview(Box<CpuPreviewJob>),
    Finalize(Box<CpuFinalizeJob>),
}

#[derive(Default)]
struct StreamPoolState {
    net_high_queue: VecDeque<NetHighJob>,
    net_initial_queue: VecDeque<StreamWorkItem>,
    cpu_finalize_queue: VecDeque<CpuFinalizeJob>,
    cpu_preview_queue: VecDeque<CpuPreviewJob>,
    live_in_flight: usize,
    active_net_workers: usize,
    cpu_preview_inflight: usize,
    in_flight_items: usize,
    closed: bool,
    aborted: bool,
}

struct StreamPrefetchPool {
    state: Mutex<StreamPoolState>,
    net_cv: Condvar,
    cpu_cv: Condvar,
    feed_cv: Condvar,
    live_cap: usize,
    cpu_preview_cap: usize,
    max_in_flight: usize,
}

struct NetActiveGuard<'a>(&'a StreamPrefetchPool, bool);

impl Drop for NetActiveGuard<'_> {
    fn drop(&mut self) {
        self.0.finish_net_job(self.1);
    }
}

struct PreviewGuard<'a>(&'a StreamPrefetchPool);

impl Drop for PreviewGuard<'_> {
    fn drop(&mut self) {
        self.0.finish_cpu_preview();
    }
}

impl StreamPrefetchPool {
    fn new(live_cap: usize, download_ceiling: usize, max_in_flight: usize) -> Self {
        Self {
            state: Mutex::new(StreamPoolState::default()),
            net_cv: Condvar::new(),
            cpu_cv: Condvar::new(),
            feed_cv: Condvar::new(),
            live_cap: live_cap.max(1),
            cpu_preview_cap: download_ceiling.saturating_mul(2).max(16),
            max_in_flight: max_in_flight.max(1),
        }
    }

    fn enqueue_items(&self, album: &Arc<AlbumChunkMeta>, candidates: Vec<Candidate>) {
        let mut guard = lock_mutex(&self.state);
        guard.in_flight_items = guard.in_flight_items.saturating_add(candidates.len());
        for cand in candidates {
            guard.net_initial_queue.push_back(StreamWorkItem {
                album: Arc::clone(album),
                cand,
            });
        }
        drop(guard);
        self.net_cv.notify_all();
    }

    fn pop_net_job(&self, balancer: &AutoBalancer, abort: &RunAbort) -> Option<NetJob> {
        let mut guard = lock_mutex(&self.state);
        loop {
            if abort.should_abort() || guard.aborted {
                return None;
            }
            if guard.active_net_workers < balancer.target_download() {
                let live_ok = guard.live_in_flight < self.live_cap;
                if let Some(pos) = guard
                    .net_high_queue
                    .iter()
                    .position(|job| !job.needs_live_gate() || live_ok)
                    && let Some(job) = guard.net_high_queue.remove(pos)
                {
                    let took_live = job.needs_live_gate();
                    if took_live {
                        guard.live_in_flight += 1;
                    }
                    guard.active_net_workers += 1;
                    return Some(NetJob::High(Box::new(job), took_live));
                }
                if !guard.net_initial_queue.is_empty()
                    && guard.cpu_preview_inflight < self.cpu_preview_cap
                    && let Some(item) = guard.net_initial_queue.pop_front()
                {
                    guard.active_net_workers += 1;
                    return Some(NetJob::Initial(Box::new(item)));
                }
            }
            if guard.closed && guard.in_flight_items == 0 {
                return None;
            }
            guard = wait_condvar_timeout(&self.net_cv, guard, EXTERNAL_STOP_FALLBACK).0;
        }
    }

    fn pop_cpu_job(&self, abort: &RunAbort) -> Option<CpuJob> {
        let mut guard = lock_mutex(&self.state);
        loop {
            if abort.should_abort() || guard.aborted {
                return None;
            }
            if let Some(job) = guard.cpu_finalize_queue.pop_front() {
                return Some(CpuJob::Finalize(Box::new(job)));
            }
            if let Some(job) = guard.cpu_preview_queue.pop_front() {
                return Some(CpuJob::Preview(Box::new(job)));
            }
            if guard.closed && guard.in_flight_items == 0 {
                return None;
            }
            guard = wait_condvar_timeout(&self.cpu_cv, guard, EXTERNAL_STOP_FALLBACK).0;
        }
    }

    fn push_net_high(&self, job: NetHighJob) {
        lock_mutex(&self.state).net_high_queue.push_back(job);
        self.net_cv.notify_one();
    }

    fn push_cpu_preview(&self, job: CpuPreviewJob) {
        let mut guard = lock_mutex(&self.state);
        guard.cpu_preview_inflight = guard.cpu_preview_inflight.saturating_add(1);
        guard.cpu_preview_queue.push_back(job);
        drop(guard);
        self.cpu_cv.notify_one();
    }

    fn push_cpu_finalize(&self, job: CpuFinalizeJob) {
        lock_mutex(&self.state).cpu_finalize_queue.push_back(job);
        self.cpu_cv.notify_one();
    }

    fn finish_net_job(&self, took_live: bool) {
        let mut guard = lock_mutex(&self.state);
        guard.active_net_workers = guard.active_net_workers.saturating_sub(1);
        if took_live {
            guard.live_in_flight = guard.live_in_flight.saturating_sub(1);
        }
        drop(guard);
        self.net_cv.notify_one();
    }

    fn finish_cpu_preview(&self) {
        let mut guard = lock_mutex(&self.state);
        guard.cpu_preview_inflight = guard.cpu_preview_inflight.saturating_sub(1);
        drop(guard);
        self.net_cv.notify_one();
    }

    fn mark_item_completed(&self, ctx: &SyncRunContext) {
        let (wake_workers, wake_feed, hit_zero) = {
            let mut guard = lock_mutex(&self.state);
            guard.in_flight_items = guard.in_flight_items.saturating_sub(1);
            let zero = guard.in_flight_items == 0;
            (
                guard.closed && zero,
                guard.in_flight_items < self.max_in_flight,
                zero,
            )
        };
        if wake_feed {
            self.feed_cv.notify_all();
        }
        if wake_workers {
            self.net_cv.notify_all();
            self.cpu_cv.notify_all();
        }
        if hit_zero {
            ctx.notify_work_ready();
        }
    }

    fn wait_for_feed_room(&self, abort: &RunAbort) -> bool {
        let mut guard = lock_mutex(&self.state);
        while !guard.closed
            && !guard.aborted
            && !abort.should_abort()
            && guard.in_flight_items >= self.max_in_flight
        {
            guard = wait_condvar_timeout(&self.feed_cv, guard, EXTERNAL_STOP_FALLBACK).0;
        }
        !guard.closed && !guard.aborted && !abort.should_abort()
    }

    fn in_flight_items(&self) -> usize {
        lock_mutex(&self.state).in_flight_items
    }

    fn close_graceful(&self) {
        lock_mutex(&self.state).closed = true;
        self.notify_all();
    }

    fn close_on_abort(&self) {
        let mut guard = lock_mutex(&self.state);
        guard.closed = true;
        guard.aborted = true;
        drop(guard);
        self.notify_all();
    }

    fn notify_net(&self) {
        let guard = lock_mutex(&self.state);
        drop(guard);
        self.net_cv.notify_all();
    }

    fn notify_all(&self) {
        let guard = lock_mutex(&self.state);
        drop(guard);
        self.net_cv.notify_all();
        self.cpu_cv.notify_all();
        self.feed_cv.notify_all();
    }

    fn drain_unstarted_items(&self) -> Vec<StreamWorkItem> {
        let mut guard = lock_mutex(&self.state);
        let mut drained = Vec::new();
        drained.extend(guard.net_initial_queue.drain(..));
        drained.extend(guard.net_high_queue.drain(..).map(NetHighJob::into_item));
        drained.extend(guard.cpu_preview_queue.drain(..).map(|j| j.item));
        drained.extend(
            guard
                .cpu_finalize_queue
                .drain(..)
                .map(CpuFinalizeJob::into_item),
        );
        guard.in_flight_items = 0;
        drained
    }
}

fn screening_ctx_for<'a>(
    ctx: &'a SyncRunContext,
    album: &'a AlbumChunkMeta,
) -> ScreeningContext<'a> {
    ScreeningContext {
        uid: album.fallback_uid(),
        uid_rank: 0,
        album_num: Some(album.album_num),
        album_name: &album.album_name,
        scoped_run: ctx.scoped_run,
        album_uids: &album.uids,
        db: &ctx.db,
        media: ctx.media.as_ref(),
        face_filter: ctx.face_filter.as_deref(),
        face_policy: album.face_policy,
        metadata_mode: ctx.default_filters.metadata_mode,
        aspect_ratio_filter: &album.aspect_ratio_filter,
        gif_filter: &album.gif_filter,
        hash_index: album.hash_index.as_ref(),
        stop_event: Some(ctx.abort.stop_event()),
        defer_collision_arbitration: album.hash_index.is_some(),
        cpu_limiter: Some(&ctx.cpu_limiter),
    }
}

fn release_aborted_candidate(ctx: &SyncRunContext, album: &AlbumChunkMeta, cand: &Candidate) {
    let uid = if cand.uid.is_empty() {
        album.fallback_uid().to_owned()
    } else {
        cand.uid.clone()
    };
    let mut counts = HashMap::new();
    counts.insert((uid, cand.post_id.clone()), 1);
    ctx.release_streaming_post_items(album.album_idx, &counts, true);
}

fn build_ready_item(album: &AlbumChunkMeta, out: ProcessedCandidate) -> ReadyItem {
    let payload_bytes = out.result.data.as_ref().map_or(0, |d| d.len());
    ReadyItem {
        album_idx: album.album_idx,
        album_num: album.album_num,
        album_name: album.album_name.clone(),
        uids: album.uids.clone(),
        result: out.result,
        reservation: out.reservation,
        quality: out.quality,
        bytes_downloaded: out.bytes_downloaded,
        payload_bytes,
        hash_index: album.hash_index.clone(),
    }
}

fn build_non_upload_item(album: &AlbumChunkMeta, mut out: ProcessedCandidate) -> NonUploadItem {
    if let Some(mut res) = out.reservation.take() {
        res.release();
    }
    out.result.data = None;
    NonUploadItem {
        album_idx: album.album_idx,
        album_num: album.album_num,
        album_name: album.album_name.clone(),
        uids: album.uids.clone(),
        result: out.result,
        bytes_downloaded: out.bytes_downloaded,
    }
}

fn arbitrate_and_push_colliding(
    ctx: &SyncRunContext,
    ready_pool: &ReadyPool,
    album: &AlbumChunkMeta,
    mut out: ProcessedCandidate,
) {
    let (Some(index), Some(phash), Some(quality)) = (
        album.hash_index.as_ref(),
        out.phash_u64,
        out.quality.clone(),
    ) else {
        let ready = build_ready_item(album, out);
        if let Err(rejected) = ready_pool.push_admitted(ready) {
            let cand = rejected.result.cand.clone();
            drop(rejected);
            release_aborted_candidate(ctx, album, &cand);
        }
        return;
    };

    let prep_lock = ctx.album_prepare_lock_for(&album.album_name);
    let _guard = lock_mutex(&prep_lock);
    let deferred = std::mem::take(&mut out.deferred_matches);
    let stop_flag = ctx.abort.stop_event().flag();

    loop {
        if ctx.abort.should_abort() || ready_pool.is_closed() {
            release_aborted_candidate(ctx, album, &out.result.cand);
            return;
        }
        let (in_pool_qualities, in_pool_keys) =
            ready_pool.snapshot_album_qualities(album.album_num);
        let probe = CollisionProbe {
            cand: &out.result.cand,
            cand_uid: &quality.uid,
            phash_int: phash,
            cand_quality: &quality,
            matched_hashes: &deferred,
        };
        let collision_ctx = AlbumCollisionCtx {
            db: &ctx.db,
            album_name: &album.album_name,
            // Full means all configured sources, not historical siblings still in SQLite.
            scoped_run: true,
            album_uids: &album.uids,
            hash_index: index,
            batch_qualities: Some(&in_pool_qualities),
            batch_in_flight: Some(&in_pool_keys),
            stop_flag: Some(stop_flag),
        };
        let decision = resolve_displaced_photos(&probe, &collision_ctx);
        if !decision.accepted {
            if decision.missing_dedup_key {
                out.result.status = ScreenOutcome::Failed;
                out.result.error =
                    Some("Uploaded duplicate missing dedup_key; waiting for backfill".to_owned());
            } else {
                out.result.status = ScreenOutcome::Duplicate;
                out.result.error = None;
            }
            out.result.displaced.clear();
            ready_pool.push_non_upload(build_non_upload_item(album, out));
            return;
        }

        out.reservation = decision.reservation;
        out.result.displaced = decision.displaced;
        let ready = build_ready_item(album, out);
        if decision.displaced_batch_keys.is_empty() {
            if let Err(rejected) = ready_pool.push_admitted(ready) {
                let cand = rejected.result.cand.clone();
                drop(rejected);
                release_aborted_candidate(ctx, album, &cand);
            }
            return;
        }

        match ready_pool.try_evict_keys_and_push(
            album.album_num,
            &decision.displaced_batch_keys,
            ready,
        ) {
            Ok(evicted) => {
                ready_pool.push_non_uploads(evicted);
                return;
            }
            Err(mut returned) => {
                if let Some(mut res) = returned.reservation.take() {
                    res.release();
                }
                if ctx.abort.should_abort() || ready_pool.is_closed() {
                    let cand = returned.result.cand.clone();
                    drop(returned);
                    release_aborted_candidate(ctx, album, &cand);
                    return;
                }
                // A Stage 1 worker popped one of the losers during arbitration; retry so
                // `wait_until_settled` waits for that in-flight upload to settle against DB.
                out = ProcessedCandidate {
                    result: returned.result,
                    reservation: None,
                    bytes_downloaded: returned.bytes_downloaded,
                    quality: returned.quality,
                    phash_u64: Some(phash),
                    deferred_matches: Vec::new(),
                };
            }
        }
    }
}

struct ItemCompletionGuard<'a>(&'a StreamPrefetchPool, &'a SyncRunContext);

impl Drop for ItemCompletionGuard<'_> {
    fn drop(&mut self) {
        self.0.mark_item_completed(self.1);
    }
}

fn admit_completed_candidate(
    ctx: &SyncRunContext,
    pool: &StreamPrefetchPool,
    ready_pool: &ReadyPool,
    album: &AlbumChunkMeta,
    mut out: ProcessedCandidate,
) {
    let _complete_guard = ItemCompletionGuard(pool, ctx);

    if ctx.abort.should_abort() || ready_pool.is_closed() {
        if let Some(mut res) = out.reservation.take() {
            res.release();
        }
        release_aborted_candidate(ctx, album, &out.result.cand);
        return;
    }

    if out.result.status != ScreenOutcome::Matched
        || out.result.data.is_none()
        || out.result.filename.is_none()
    {
        ready_pool.push_non_upload(build_non_upload_item(album, out));
        ctx.balancer
            .maybe_rebalance(ready_pool.snapshot(true, ctx.active_upload_workers()));
        return;
    }

    if out.deferred_matches.is_empty() {
        // Uncontested items already hold their pHash Reservation and bypass `album_prepare_lock`.
        let ready = build_ready_item(album, out);
        if let Err(mut rejected) = ready_pool.push_blocking(ready, &ctx.abort) {
            if let Some(mut res) = rejected.reservation.take() {
                res.release();
            }
            let cand = rejected.result.cand.clone();
            drop(rejected);
            release_aborted_candidate(ctx, album, &cand);
            return;
        }
        ctx.balancer
            .maybe_rebalance(ready_pool.snapshot(true, ctx.active_upload_workers()));
        return;
    }

    if !ready_pool.wait_for_space(&ctx.abort) {
        if let Some(mut res) = out.reservation.take() {
            res.release();
        }
        release_aborted_candidate(ctx, album, &out.result.cand);
        return;
    }

    arbitrate_and_push_colliding(ctx, ready_pool, album, out);
    ctx.balancer
        .maybe_rebalance(ready_pool.snapshot(true, ctx.active_upload_workers()));
}

fn record_media_fetch_feedback(balancer: &AutoBalancer, res: &MediaByteFetch) {
    match res {
        Ok(Some(_)) => balancer.record_download_ok(),
        Err(err) if is_download_pressure_error(err) => {
            balancer.record_download_error(is_severe_download_error(err));
        }
        Ok(None) | Err(_) => {}
    }
}

fn handle_initial_net_job(
    ctx: &SyncRunContext,
    pool: &StreamPrefetchPool,
    ready_pool: &ReadyPool,
    item: StreamWorkItem,
) {
    let album = Arc::clone(&item.album);
    if ctx.abort.should_abort() {
        admit_completed_candidate(
            ctx,
            pool,
            ready_pool,
            &album,
            ProcessedCandidate::rejected(item.cand, ScreenOutcome::Failed, 0),
        );
        return;
    }

    let sctx = screening_ctx_for(ctx, &album);
    let cand = item.cand.clone();
    let meta = match prefilter_candidate_meta(cand, &sctx) {
        Ok(meta) => meta,
        Err(rejected) => {
            admit_completed_candidate(ctx, pool, ready_pool, &album, *rejected);
            return;
        }
    };

    if meta.skip_preview
        || meta.cand.preview_url.is_empty()
        || meta.cand.preview_url == meta.cand.large_url
    {
        let large_res = ctx
            .media
            .fetch_image_bytes(&meta.cand.large_url, Some(ctx.abort.stop_event()));
        record_media_fetch_feedback(&ctx.balancer, &large_res);
        pool.push_cpu_finalize(CpuFinalizeJob::ScreenOriginal {
            item,
            meta,
            large_res,
            preview_matched: None,
            bytes_downloaded: 0,
        });
        return;
    }

    match ctx.media.fetch_preview_checked(
        &meta.cand.preview_url,
        album.gif_filter.enabled,
        Some(ctx.abort.stop_event()),
    ) {
        PreviewFetch::Bytes(preview_bytes) => {
            ctx.balancer.record_download_ok();
            let bytes_downloaded = preview_bytes.len() as u64;
            pool.push_cpu_preview(CpuPreviewJob {
                item,
                meta,
                preview_bytes,
                bytes_downloaded,
            });
        }
        PreviewFetch::Gif => {
            ctx.balancer.record_download_ok();
            let rejected = ProcessedCandidate::rejected(meta.cand, ScreenOutcome::Gif, 0)
                .with_filename(meta.filename);
            admit_completed_candidate(ctx, pool, ready_pool, &album, rejected);
        }
        PreviewFetch::Unavailable => {
            let large_res = ctx
                .media
                .fetch_image_bytes(&meta.cand.large_url, Some(ctx.abort.stop_event()));
            record_media_fetch_feedback(&ctx.balancer, &large_res);
            pool.push_cpu_finalize(CpuFinalizeJob::ScreenOriginal {
                item,
                meta,
                large_res,
                preview_matched: None,
                bytes_downloaded: 0,
            });
        }
    }
}

fn handle_high_net_job(
    ctx: &SyncRunContext,
    pool: &StreamPrefetchPool,
    ready_pool: &ReadyPool,
    job: NetHighJob,
) {
    match job {
        NetHighJob::FetchMatchedLarge {
            item,
            meta,
            preview_matched,
            bytes_downloaded,
        } => {
            let album = Arc::clone(&item.album);
            if ctx.abort.should_abort() {
                admit_completed_candidate(
                    ctx,
                    pool,
                    ready_pool,
                    &album,
                    ProcessedCandidate::rejected(meta.cand, ScreenOutcome::Failed, 0),
                );
                return;
            }
            let large_res = ctx
                .media
                .fetch_image_bytes(&meta.cand.large_url, Some(ctx.abort.stop_event()));
            record_media_fetch_feedback(&ctx.balancer, &large_res);
            pool.push_cpu_finalize(CpuFinalizeJob::ScreenOriginal {
                item,
                meta,
                large_res,
                preview_matched,
                bytes_downloaded,
            });
        }
        NetHighJob::FetchLiveOnly {
            item,
            meta,
            original,
            bytes_downloaded,
        } => {
            let album = Arc::clone(&item.album);
            if ctx.abort.should_abort() {
                admit_completed_candidate(
                    ctx,
                    pool,
                    ready_pool,
                    &album,
                    ProcessedCandidate::rejected(meta.cand, ScreenOutcome::Failed, 0),
                );
                return;
            }
            let prefetched_live = meta.cand.live_video_url.as_deref().map(|url| {
                let res = ctx
                    .media
                    .fetch_live_video_bytes(url, Some(ctx.abort.stop_event()));
                record_media_fetch_feedback(&ctx.balancer, &res);
                res
            });
            pool.push_cpu_finalize(CpuFinalizeJob::AlreadyScreened {
                item,
                meta,
                original,
                prefetched_live,
                bytes_downloaded,
            });
        }
    }
}

fn run_stream_net_worker(ctx: &SyncRunContext, pool: &StreamPrefetchPool, ready_pool: &ReadyPool) {
    crate::cpu::lower_current_thread_priority();
    while let Some(job) = pool.pop_net_job(&ctx.balancer, &ctx.abort) {
        match job {
            NetJob::Initial(item) => {
                let _guard = NetActiveGuard(pool, false);
                handle_initial_net_job(ctx, pool, ready_pool, *item);
            }
            NetJob::High(high, took_live) => {
                let _guard = NetActiveGuard(pool, took_live);
                handle_high_net_job(ctx, pool, ready_pool, *high);
            }
        }
    }
}

fn handle_cpu_preview_job(
    ctx: &SyncRunContext,
    pool: &StreamPrefetchPool,
    ready_pool: &ReadyPool,
    job: CpuPreviewJob,
) {
    let preview_guard = PreviewGuard(pool);
    let album = Arc::clone(&job.item.album);
    if ctx.abort.should_abort() {
        drop(preview_guard);
        admit_completed_candidate(
            ctx,
            pool,
            ready_pool,
            &album,
            ProcessedCandidate::rejected(job.meta.cand, ScreenOutcome::Failed, 0),
        );
        return;
    }

    let sctx = screening_ctx_for(ctx, &album);
    match screen_preview_bytes(
        &job.meta.cand,
        &job.meta.cand_uid,
        &sctx,
        &job.meta.filename,
        &job.preview_bytes,
        job.bytes_downloaded,
    ) {
        Ok(preview_matched) => {
            drop(job.preview_bytes);
            drop(preview_guard);
            pool.push_net_high(NetHighJob::FetchMatchedLarge {
                item: job.item,
                meta: job.meta,
                preview_matched,
                bytes_downloaded: job.bytes_downloaded,
            });
        }
        Err(rejected) => {
            drop(preview_guard);
            admit_completed_candidate(ctx, pool, ready_pool, &album, *rejected);
        }
    }
}

fn handle_cpu_finalize_job(
    ctx: &SyncRunContext,
    pool: &StreamPrefetchPool,
    ready_pool: &ReadyPool,
    job: CpuFinalizeJob,
) {
    match job {
        CpuFinalizeJob::ScreenOriginal {
            item,
            meta,
            large_res,
            preview_matched,
            mut bytes_downloaded,
        } => {
            let album = Arc::clone(&item.album);
            if ctx.abort.should_abort() {
                admit_completed_candidate(
                    ctx,
                    pool,
                    ready_pool,
                    &album,
                    ProcessedCandidate::rejected(meta.cand, ScreenOutcome::Failed, 0),
                );
                return;
            }
            let sctx = screening_ctx_for(ctx, &album);
            let original = match screen_fetched_original(
                &meta.cand,
                &sctx,
                &meta.filename,
                large_res,
                preview_matched,
                &mut bytes_downloaded,
            ) {
                Ok(orig) => orig,
                Err(rejected) => {
                    admit_completed_candidate(ctx, pool, ready_pool, &album, *rejected);
                    return;
                }
            };
            if meta.cand.live_video_url.is_some() && !is_motion_photo(&original.large_bytes) {
                pool.push_net_high(NetHighJob::FetchLiveOnly {
                    item,
                    meta,
                    original,
                    bytes_downloaded,
                });
                return;
            }
            let out = finalize_screened_original(
                meta.cand,
                &meta.cand_uid,
                meta.cand_uid_rank,
                meta.filename,
                original,
                None,
                &sctx,
                bytes_downloaded,
            );
            admit_completed_candidate(ctx, pool, ready_pool, &album, out);
        }
        CpuFinalizeJob::AlreadyScreened {
            item,
            meta,
            original,
            prefetched_live,
            bytes_downloaded,
        } => {
            let album = Arc::clone(&item.album);
            if ctx.abort.should_abort() {
                admit_completed_candidate(
                    ctx,
                    pool,
                    ready_pool,
                    &album,
                    ProcessedCandidate::rejected(meta.cand, ScreenOutcome::Failed, 0),
                );
                return;
            }
            let sctx = screening_ctx_for(ctx, &album);
            let out = finalize_screened_original(
                meta.cand,
                &meta.cand_uid,
                meta.cand_uid_rank,
                meta.filename,
                original,
                prefetched_live,
                &sctx,
                bytes_downloaded,
            );
            admit_completed_candidate(ctx, pool, ready_pool, &album, out);
        }
    }
}

fn run_stream_cpu_worker(ctx: &SyncRunContext, pool: &StreamPrefetchPool, ready_pool: &ReadyPool) {
    crate::cpu::lower_current_thread_priority();
    while let Some(job) = pool.pop_cpu_job(&ctx.abort) {
        match job {
            CpuJob::Preview(p) => handle_cpu_preview_job(ctx, pool, ready_pool, *p),
            CpuJob::Finalize(f) => handle_cpu_finalize_job(ctx, pool, ready_pool, *f),
        }
    }
}

fn reserve_streaming_chunk(
    ctx: &SyncRunContext,
    album_idx: usize,
    budget: usize,
) -> Option<(Arc<AlbumChunkMeta>, Vec<Candidate>)> {
    let maybe_reserved = ctx.with_album_states_mut(|albums| {
        let state = albums.get_mut(album_idx)?;
        let (_posts, candidates) = match next_album_pending_chunk_with_budget(
            &ctx.db,
            state,
            budget,
            ctx.pending_attempts_by_uid.as_ref(),
        ) {
            Ok(Some(reserved)) => reserved,
            Ok(None) => return None,
            Err(err) => {
                ctx.abort.record_fatal_abort(err.into());
                return None;
            }
        };
        let fallback_uid = state.uids.first().map_or("", String::as_str);
        ctx.register_streaming_post_counts(album_idx, fallback_uid, &candidates);
        // Build the chunk meta (media filters + small policy) inside the lock;
        // pHash is global-only, so no filters clone or phash `Arc` leaves it.
        let (aspect_ratio_filter, gif_filter) = SyncRunContext::media_filters_for(&state.filters);
        let meta = AlbumChunkMeta {
            album_idx,
            album_num: state.album_num,
            album_name: state.album_name.clone(),
            uids: state.uids.clone(),
            hash_index: state.hash_index.clone(),
            aspect_ratio_filter,
            gif_filter,
            face_policy: state.filters.face_policy(),
        };
        Some((meta, candidates))
    });
    let (mut meta, candidates) = maybe_reserved?;

    if meta.hash_index.is_none() {
        let idx = ctx.album_index_for(&meta.album_name, &ctx.default_filters);
        ctx.with_album_states_mut(|albums| {
            if let Some(st) = albums.get_mut(album_idx) {
                st.hash_index.clone_from(&idx);
            }
        });
        meta.hash_index = idx;
    }

    Some((Arc::new(meta), candidates))
}

fn next_ready_album_for_stream(ctx: &SyncRunContext) -> Option<(usize, u32)> {
    ctx.with_album_states(|albums| select_next_album_streaming(&ctx.db, albums, ctx))
}

struct InjectionGateCloser<'a>(&'a SyncRunContext);

impl Drop for InjectionGateCloser<'_> {
    fn drop(&mut self) {
        self.0.close_injection_gate();
    }
}

fn run_streaming_feeder_loop(
    ctx: &SyncRunContext,
    pool: &StreamPrefetchPool,
    ready_pool: &ReadyPool,
    chunk_cap: usize,
    max_in_flight: usize,
) {
    loop {
        if !ready_pool.wait_for_space(&ctx.abort) || !pool.wait_for_feed_room(&ctx.abort) {
            break;
        }
        let work_gen = ctx.work_generation();
        let Some((album_idx, _head_photos)) = next_ready_album_for_stream(ctx) else {
            if !ctx.has_pending_discovery() && pool.in_flight_items() == 0 {
                if let Some(ref gate) = ctx.injection_gate {
                    let mut guard = lock_mutex(gate);
                    if !ctx.has_pending_discovery()
                        && next_ready_album_for_stream(ctx).is_none()
                        && pool.in_flight_items() == 0
                    {
                        *guard = false;
                        break;
                    }
                    drop(guard);
                    continue;
                }
                break;
            }
            ctx.wait_for_work_timeout(work_gen, Duration::from_millis(250));
            continue;
        };

        if !ctx.dry_run {
            let album_name = ctx
                .with_album_states(|albums| albums.get(album_idx).map(|st| st.album_name.clone()));
            if let Some(album_name) = album_name {
                // Verify outside the album-state lock: the network call may take seconds.
                match ensure_album_verified(
                    &ctx.db,
                    &ctx.gp_client,
                    &album_name,
                    ctx.abort.stop_event(),
                ) {
                    Ok(()) => {}
                    Err(err) if err.is_google_auth_expired() => {
                        ctx.abort.record_fatal_abort(err);
                        break;
                    }
                    Err(SyncError::Interrupted(_)) => break,
                    Err(err) if matches!(&err, SyncError::Db(_) | SyncError::Io(_)) => {
                        ctx.abort.record_fatal_abort(err);
                        break;
                    }
                    Err(err) => {
                        if ctx.abort.is_stopping() {
                            break;
                        }
                        log_warn(
                            "scheduler.streaming",
                            Some("album_destination_blocked"),
                            &[
                                ("album", LogFieldValue::from(album_name.as_str())),
                                ("error", LogFieldValue::Str(err.to_string())),
                            ],
                            &format!(
                                "Skipping album '{album_name}' for this run: its Google Photos destination could not be verified: {err}"
                            ),
                        );
                        ctx.with_album_states_mut(|albums| {
                            if let Some(st) = albums.get_mut(album_idx) {
                                st.active = false;
                            }
                        });
                        ctx.record_blocked_destination(err.to_string());
                        continue;
                    }
                }
            }
        }

        let album_budget = ctx
            .with_album_states(|albums| {
                albums
                    .get(album_idx)
                    .map(|st| photos_per_batch(&st.filters))
            })
            .unwrap_or(chunk_cap)
            .min(max_in_flight);

        let Some((meta, candidates)) = reserve_streaming_chunk(ctx, album_idx, album_budget) else {
            ctx.wait_for_work_timeout(work_gen, Duration::from_millis(100));
            continue;
        };
        pool.enqueue_items(&meta, candidates);
    }
}

/// Decoupled streaming prefetch coordinator (`w2g-prefetch`) feeding `ready_pool` without
/// per-album batch serialization or straggler barriers.
pub(crate) fn streaming_prefetch_worker(ctx: &SyncRunContext, ready_pool: &Arc<ReadyPool>) {
    crate::cpu::lower_current_thread_priority();
    let _gate_closer = InjectionGateCloser(ctx);

    let download_ceiling = ctx.balancer.download_ceiling();
    let cpu_workers = ctx.cpu_threads.max(1);
    let live_cap = LIVE_WORKERS_CAP.min((download_ceiling / 2).max(1));
    let chunk_cap = ctx.default_filters.photos_per_batch.max(1);
    let max_in_flight = if ctx.pipeline_depth <= 1 {
        chunk_cap
    } else {
        download_ceiling.saturating_mul(4).max(chunk_cap)
    };
    let net_workers = if ctx.pipeline_depth <= 1 {
        1
    } else {
        download_ceiling
    };
    let pool = Arc::new(StreamPrefetchPool::new(
        live_cap,
        net_workers,
        max_in_flight,
    ));

    let abort_pool = Arc::clone(&pool);
    ctx.abort.register_waker(move || abort_pool.notify_all());
    let bal_pool = Arc::clone(&pool);
    ctx.balancer
        .register_download_waker(move || bal_pool.notify_net());

    log_debug(
        "scheduler.streaming",
        Some("prefetch_started"),
        &[
            ("download_ceiling", LogFieldValue::from(download_ceiling)),
            ("cpu_workers", LogFieldValue::from(cpu_workers)),
            (
                "ready_pool_mb",
                LogFieldValue::from(ready_pool.max_bytes() / (1024 * 1024)),
            ),
        ],
        "Streaming prefetch worker started.",
    );

    std::thread::scope(|scope| {
        for _ in 0..net_workers {
            let p = Arc::clone(&pool);
            let rp = Arc::clone(ready_pool);
            scope.spawn(move || run_stream_net_worker(ctx, &p, &rp));
        }
        for _ in 0..cpu_workers {
            let p = Arc::clone(&pool);
            let rp = Arc::clone(ready_pool);
            scope.spawn(move || run_stream_cpu_worker(ctx, &p, &rp));
        }

        run_streaming_feeder_loop(ctx, &pool, ready_pool, chunk_cap, max_in_flight);

        if ctx.abort.should_abort() || ready_pool.is_closed() {
            pool.close_on_abort();
        } else {
            pool.close_graceful();
        }
    });

    let drained = pool.drain_unstarted_items();
    if !drained.is_empty() {
        log_debug(
            "scheduler.streaming",
            Some("prefetch_drained"),
            &[("items", LogFieldValue::from(drained.len()))],
            &format!(
                "Releasing {} unstarted streaming candidate(s) on shutdown.",
                drained.len()
            ),
        );
        for item in drained {
            release_aborted_candidate(ctx, &item.album, &item.cand);
        }
    }

    if ctx.abort.should_abort() {
        ready_pool.close_on_abort();
    } else {
        ready_pool.close_graceful();
    }
    if ctx.has_abort_error() {
        log_warn(
            "scheduler.streaming",
            None,
            &[],
            "Streaming prefetch exited due to fatal abort error.",
        );
    }
}
