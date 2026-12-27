use std::collections::HashMap;

use w2g_core::lock_mutex;

use super::AlbumChunkMeta;
use super::pool::StreamPrefetchPool;
use crate::dedup::arbitrate::{AlbumCollisionCtx, CollisionProbe, resolve_displaced_photos};
use crate::models::{Candidate, ScreenOutcome};
use crate::scheduler::ready_pool::{NonUploadItem, ReadyItem, ReadyPool};
use crate::scheduler::state::SyncRunContext;
use crate::screen::candidate::{ProcessedCandidate, ScreeningContext};

pub(super) fn screening_ctx_for<'a>(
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

pub(super) fn release_aborted_candidate(
    ctx: &SyncRunContext,
    album: &AlbumChunkMeta,
    cand: &Candidate,
) {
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

pub(super) fn admit_completed_candidate(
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
