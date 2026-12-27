use std::sync::Arc;

use w2g_motion_photo::is_motion_photo;

use super::admission::{admit_completed_candidate, screening_ctx_for};
use super::pool::StreamPrefetchPool;
use super::{CpuFinalizeJob, CpuJob, CpuPreviewJob, NetHighJob};
use crate::models::ScreenOutcome;
use crate::scheduler::ready_pool::ReadyPool;
use crate::scheduler::state::SyncRunContext;
use crate::screen::candidate::{
    ProcessedCandidate, finalize_screened_original, screen_fetched_original, screen_preview_bytes,
};

struct PreviewGuard<'a>(&'a StreamPrefetchPool);

impl Drop for PreviewGuard<'_> {
    fn drop(&mut self) {
        self.0.finish_cpu_preview();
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

pub(super) fn run_stream_cpu_worker(
    ctx: &SyncRunContext,
    pool: &StreamPrefetchPool,
    ready_pool: &ReadyPool,
) {
    crate::cpu::lower_current_thread_priority();
    while let Some(job) = pool.pop_cpu_job(&ctx.abort) {
        match job {
            CpuJob::Preview(p) => handle_cpu_preview_job(ctx, pool, ready_pool, *p),
            CpuJob::Finalize(f) => handle_cpu_finalize_job(ctx, pool, ready_pool, *f),
        }
    }
}
