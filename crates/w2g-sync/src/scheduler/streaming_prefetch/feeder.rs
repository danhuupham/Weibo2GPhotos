use std::sync::Arc;
use std::time::Duration;

use w2g_core::lock_mutex;
use w2g_core::logging::{LogFieldValue, log_debug, log_warn};

use super::AlbumChunkMeta;
use super::admission::release_aborted_candidate;
use super::cpu_worker::run_stream_cpu_worker;
use super::net_worker::run_stream_net_worker;
use super::pool::StreamPrefetchPool;
use crate::album_bindings::ensure_album_verified;
use crate::error::SyncError;
use crate::models::Candidate;
use crate::scheduler::queue::{next_album_pending_chunk_with_budget, photos_per_batch};
use crate::scheduler::ready_pool::ReadyPool;
use crate::scheduler::rotation::select_next_album_streaming;
use crate::scheduler::state::SyncRunContext;

/// Cap on live download/screen worker threads spawned by the feeder.
const LIVE_WORKERS_CAP: usize = 4;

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

struct InjectionGateCloser<'a>(&'a SyncRunContext);

impl Drop for InjectionGateCloser<'_> {
    fn drop(&mut self) {
        self.0.close_injection_gate();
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
