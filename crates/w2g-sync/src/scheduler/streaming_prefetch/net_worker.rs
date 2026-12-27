use std::sync::Arc;

use w2g_weibo::cdn::PreviewFetch;

use super::admission::{admit_completed_candidate, screening_ctx_for};
use super::pool::StreamPrefetchPool;
use super::{CpuFinalizeJob, CpuPreviewJob, NetHighJob, NetJob, StreamWorkItem};
use crate::models::ScreenOutcome;
use crate::scheduler::balancer::{
    AutoBalancer, is_download_pressure_error, is_severe_download_error,
};
use crate::scheduler::ready_pool::ReadyPool;
use crate::scheduler::state::SyncRunContext;
use crate::screen::candidate::{MediaByteFetch, ProcessedCandidate, prefilter_candidate_meta};

struct NetActiveGuard<'a>(&'a StreamPrefetchPool, bool);

impl Drop for NetActiveGuard<'_> {
    fn drop(&mut self) {
        self.0.finish_net_job(self.1);
    }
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

pub(super) fn run_stream_net_worker(
    ctx: &SyncRunContext,
    pool: &StreamPrefetchPool,
    ready_pool: &ReadyPool,
) {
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
