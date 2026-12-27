use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

use w2g_core::lock_mutex;
use w2g_core::logging::{LogFieldValue, log_info, log_warn};
use w2g_gphotos::error::{GPhotosError, RpcError};
use w2g_gphotos::uploader::{
    AttachAlbumRequest, LibraryUploadRequest, UploadItem, UploadResult,
    attach_uploaded_items_to_album,
};
use w2g_media::phash_index::Reservation;

use super::{PhaseAOutcome, PreattachedResults, PreparedPhaseA};
use crate::commit::batch::{
    BatchCommitter, CommitAlbumBatchInput, DbAlbumStore, can_preattach_album, collect_upload_items,
    log_album_attach_pending, prepare_single_album_batch, run_prepared_album_batch,
};
use crate::commit::lifecycle::{
    AlbumGroup, has_any_pending_or_trashed, upload_to_library_with_checkpoints,
};
use crate::commit::metadata::favorite_min_score;
use crate::error::SyncError;
use crate::scheduler::balancer::{is_severe_upload_error, is_upload_pressure_error};
use crate::scheduler::state::{PreparedBatch, PreparedGroup, SyncRunContext};

const MAX_CONCURRENT_ALBUM_ATTACHES: usize = 6;

/// Borrow the batch for preparation, upload or settlement. Release the album-state lock
/// before calling the commit layer, and keep one index for the lifetime of this batch.
pub(super) fn commit_inputs<'a>(
    ctx: &'a SyncRunContext,
    batch: &'a mut PreparedBatch,
) -> (
    BatchCommitter<'a>,
    CommitAlbumBatchInput<'a>,
    &'a mut [Reservation],
) {
    let min_score = ctx.with_album_states(|albums| {
        let state = &albums[batch.album_idx];
        if batch.hash_index.is_none() {
            batch.hash_index.clone_from(&state.hash_index);
        }
        favorite_min_score(Some(&state.filters))
    });
    let committer = BatchCommitter {
        gp_client: &ctx.gp_client,
        db: &ctx.db,
        hash_index: batch.hash_index.as_ref(),
        post_batch: Some(&ctx.post_batch),
        stop_event: Some(ctx.abort.stop_event()),
        trash_displaced_duplicates: ctx.trash_displaced_duplicates,
        split_threshold: ctx.split_threshold,
        // A batch may attach a library item shared with an out-of-scope account.
        // Leave automatic metadata to the next run's ownership-filtered startup.
        curate_metadata: !ctx.scoped_run && ctx.default_filters.metadata_mode.curates(),
        selected_album_uids: Some(&batch.uids),
    };
    let input = CommitAlbumBatchInput {
        album_name: &batch.album_name,
        batch_num: batch.batch_num,
        seen_posts: &batch.posts,
        results: &batch.results,
        threads: ctx.balancer.target_upload(),
        force_upload: ctx.force_upload,
        staged: batch.staged.as_ref(),
        favorite_min_score: min_score,
    };
    (committer, input, &mut batch.reservations)
}

/// Ensure staged-ticket placement + preparation for a single-batch group.
/// Best-effort when called from the collector (Phase A re-runs preparation
/// when this was skipped or failed, surfacing the error in seq order).
pub(in crate::scheduler) fn prepare_single_batch_group(
    ctx: &SyncRunContext,
    group: &mut PreparedGroup,
) -> Result<(), SyncError> {
    if group.single_prep.is_some() {
        return Ok(());
    }
    let [batch] = group.batches.as_mut_slice() else {
        return Ok(());
    };
    if let Some(staged) = group.staged.take() {
        batch.staged = Some(staged);
    }
    let (committer, input, _) = commit_inputs(ctx, batch);
    group.single_prep = Some(prepare_single_album_batch(&committer, &input)?);
    Ok(())
}

struct PreattachTask {
    batch_idx: usize,
    album_name: String,
    batch_num: usize,
    upload_items: Vec<UploadItem>,
}

fn preattach_group_albums(
    ctx: &SyncRunContext,
    batches: &[PreparedBatch],
    library_res: &UploadResult,
    max_workers: usize,
) -> PreattachedResults {
    let mut tasks = Vec::new();
    for (batch_idx, batch) in batches.iter().enumerate() {
        let upload_items = collect_upload_items(&batch.results);
        if can_preattach_album(
            &ctx.db,
            &batch.album_name,
            &upload_items,
            ctx.split_threshold,
        ) {
            tasks.push(PreattachTask {
                batch_idx,
                album_name: batch.album_name.clone(),
                batch_num: batch.batch_num,
                upload_items,
            });
        }
    }
    if tasks.len() <= 1 || max_workers <= 1 {
        return Vec::new();
    }

    let workers = max_workers
        .clamp(1, MAX_CONCURRENT_ALBUM_ATTACHES)
        .min(tasks.len());
    let next_idx = AtomicUsize::new(0);
    let auth_aborted = AtomicBool::new(false);
    let slot_mutexes: Vec<Mutex<Option<Result<UploadResult, SyncError>>>> =
        (0..batches.len()).map(|_| Mutex::new(None)).collect();

    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    if auth_aborted.load(Ordering::Acquire) {
                        break;
                    }
                    let idx = next_idx.fetch_add(1, Ordering::AcqRel);
                    let Some(task) = tasks.get(idx) else {
                        break;
                    };
                    let store = DbAlbumStore(&ctx.db, Some(&batches[task.batch_idx].uids));
                    let res = match attach_uploaded_items_to_album(
                        &ctx.gp_client,
                        AttachAlbumRequest {
                            items: &task.upload_items,
                            album_name: &task.album_name,
                            db: &store,
                            batch: task.batch_num,
                            stop_event: Some(ctx.abort.stop_event()),
                            started_at: Instant::now(),
                        },
                        library_res,
                    ) {
                        Ok(res) => Ok(res),
                        Err(err) => {
                            let batch = &batches[task.batch_idx];
                            log_album_attach_pending(
                                &batch.results,
                                library_res,
                                &task.album_name,
                                &err.to_string(),
                            );
                            AlbumGroup::new(
                                &task.album_name,
                                batch.uids.first().map_or("", String::as_str),
                                &batch.results,
                            )
                            .record_attach_failure(
                                &ctx.db,
                                &task.upload_items,
                                library_res,
                                Some(ctx.abort.stop_event()),
                                &err,
                            )
                            .and_then(|()| Err(SyncError::from_gphotos(err)))
                        }
                    };
                    if let Err(ref err) = res
                        && err.is_google_auth_expired()
                    {
                        auth_aborted.store(true, Ordering::Release);
                    }
                    *lock_mutex(&slot_mutexes[task.batch_idx]) = Some(res);
                }
            });
        }
    });

    slot_mutexes
        .into_iter()
        .map(|mutex| lock_mutex(&mutex).take())
        .collect()
}

fn collect_group_upload_items(
    group: &PreparedGroup,
) -> (Vec<UploadItem>, usize, Option<(String, usize)>) {
    let mut all_upload_items = Vec::new();
    let mut uploading_albums = 0usize;
    let mut single_uploading_label: Option<(String, usize)> = None;
    for b in &group.batches {
        let items = collect_upload_items(&b.results);
        if !items.is_empty() {
            uploading_albums += 1;
            if uploading_albums == 1 {
                single_uploading_label = Some((b.album_name.clone(), b.batch_num));
            }
            all_upload_items.extend(items);
        }
    }
    (all_upload_items, uploading_albums, single_uploading_label)
}

fn run_library_upload_phase(
    ctx: &SyncRunContext,
    group: &PreparedGroup,
    items: &[UploadItem],
    uploading_albums: usize,
    progress_batch_num: usize,
    upload_concurrency: usize,
) -> Result<Option<(UploadResult, PreattachedResults)>, SyncError> {
    let groups: Vec<AlbumGroup<'_>> = group
        .batches
        .iter()
        .map(|b| {
            AlbumGroup::new(
                &b.album_name,
                b.uids.first().map_or("", String::as_str),
                &b.results,
            )
        })
        .collect();
    // Per-album settlement isolates lookup errors and filters recovered or trashed items.
    match has_any_pending_or_trashed(&ctx.db, &groups, items) {
        Ok(false) => {}
        Ok(true) => return Ok(None),
        Err(err) => {
            log_warn(
                "scheduler.prefetch",
                Some("attach_pending_lookup_failed"),
                &[("error", LogFieldValue::from(err.to_string()))],
                "Could not check pending uploads; settling albums individually.",
            );
            return Ok(None);
        }
    }
    let upload_started = Instant::now();
    let _priority_guard = ctx.gp_client.api.enter_priority_scope();
    let lib_res = upload_to_library_with_checkpoints(
        &ctx.db,
        &ctx.gp_client,
        &groups,
        LibraryUploadRequest {
            items,
            threads: upload_concurrency,
            max_upload_attempts: 2,
            batch: progress_batch_num,
            force_upload: ctx.force_upload,
            stop_event: Some(ctx.abort.stop_event()),
            staged: group.staged.as_ref(),
        },
    )?
    .result;
    if uploading_albums > 1 && lib_res.count > 0 {
        log_info(
            "scheduler.prefetch",
            Some("cross_album_upload_committed"),
            &[
                ("albums", LogFieldValue::Int(uploading_albums as i64)),
                ("uploaded", LogFieldValue::Int(lib_res.count as i64)),
                (
                    "duration_ms",
                    LogFieldValue::Int(upload_started.elapsed().as_millis() as i64),
                ),
            ],
            &format!(
                "Committed {} photo(s) across {} albums in one upload batch.",
                lib_res.count, uploading_albums
            ),
        );
    }
    let preattach_started = Instant::now();
    let preattached = preattach_group_albums(ctx, &group.batches, &lib_res, upload_concurrency);
    log_info(
        "scheduler.prefetch",
        Some("preattach_timing"),
        &[
            (
                "duration_ms",
                LogFieldValue::Int(preattach_started.elapsed().as_millis() as i64),
            ),
            ("albums", LogFieldValue::Int(uploading_albums as i64)),
        ],
        "Preattach phase finished.",
    );
    Ok(Some((lib_res, preattached)))
}

/// Phase A checkpoints and attaches; Phase B finalizes in sequence order.
fn prepare_single_batch_phase_a(
    ctx: &SyncRunContext,
    seq: u64,
    mut group: PreparedGroup,
) -> PreparedPhaseA {
    if let Err(err) = prepare_single_batch_group(ctx, &mut group) {
        return PreparedPhaseA {
            seq,
            group,
            outcome: PhaseAOutcome::InlineUploadFailed {
                err,
                rpc_attempted: false,
            },
        };
    }
    let Some(mut prep) = group.single_prep.take() else {
        return PreparedPhaseA {
            seq,
            group,
            outcome: PhaseAOutcome::InlineUploadFailed {
                err: SyncError::from_gphotos(RpcError::Other(
                    "single-batch preparation missing".to_owned(),
                )),
                rpc_attempted: false,
            },
        };
    };
    if ctx.abort.should_abort() {
        return PreparedPhaseA {
            seq,
            group,
            outcome: PhaseAOutcome::Aborted,
        };
    }
    let Some(batch) = group.batches.first_mut() else {
        return PreparedPhaseA {
            seq,
            group,
            outcome: PhaseAOutcome::InlineUploadFailed {
                err: SyncError::from_gphotos(RpcError::Other(
                    "single-batch group missing its batch".to_owned(),
                )),
                rpc_attempted: false,
            },
        };
    };
    let (committer, input, reservations) = commit_inputs(ctx, batch);
    let run_res = run_prepared_album_batch(&committer, &input, &mut prep, reservations);
    match run_res {
        Ok((upload_res, rpc_ms)) => PreparedPhaseA {
            seq,
            group,
            outcome: PhaseAOutcome::InlineUploaded {
                prep,
                upload_res,
                rpc_ms,
            },
        },
        Err(err) => PreparedPhaseA {
            seq,
            group,
            outcome: PhaseAOutcome::InlineUploadFailed {
                err,
                rpc_attempted: true,
            },
        },
    }
}

pub(crate) fn prepare_group_phase_a(
    ctx: &SyncRunContext,
    seq: u64,
    group: PreparedGroup,
) -> PreparedPhaseA {
    if ctx.abort.should_abort() {
        return PreparedPhaseA {
            seq,
            group,
            outcome: PhaseAOutcome::Aborted,
        };
    }
    if group.batches.len() == 1 {
        if ctx.dry_run {
            return PreparedPhaseA {
                seq,
                group,
                outcome: PhaseAOutcome::InlineSingle,
            };
        }
        return prepare_single_batch_phase_a(ctx, seq, group);
    }
    if group.batches.is_empty() || ctx.dry_run {
        return PreparedPhaseA {
            seq,
            group,
            outcome: PhaseAOutcome::InlineGroupSettle,
        };
    }

    let (all_upload_items, uploading_albums, single_uploading_label) =
        collect_group_upload_items(&group);

    if all_upload_items.is_empty() {
        return PreparedPhaseA {
            seq,
            group,
            outcome: PhaseAOutcome::InlineGroupSettle,
        };
    }

    let (progress_label, progress_batch_num) = if uploading_albums == 1
        && let Some((name, num)) = single_uploading_label
    {
        (name, num)
    } else {
        (
            format!("{uploading_albums} albums"),
            group.batches[0].batch_num,
        )
    };
    let uploaded_items = all_upload_items.len();
    let upload_concurrency = ctx.balancer.target_upload().max(1);

    let upload_phase = run_library_upload_phase(
        ctx,
        &group,
        &all_upload_items,
        uploading_albums,
        progress_batch_num,
        upload_concurrency,
    );
    match upload_phase {
        Ok(None) => PreparedPhaseA {
            seq,
            group,
            outcome: PhaseAOutcome::InlineGroupSettle,
        },
        Ok(Some((lib_res, preattached))) => PreparedPhaseA {
            seq,
            group,
            outcome: PhaseAOutcome::LibraryCommitted {
                progress_label,
                progress_batch_num,
                uploaded_items,
                lib_res,
                preattached,
            },
        },
        Err(err) => {
            if let SyncError::GPhotos(GPhotosError::Rpc(rpc)) = &err
                && is_upload_pressure_error(rpc)
            {
                ctx.balancer
                    .record_upload_error(is_severe_upload_error(rpc));
            }
            PreparedPhaseA {
                seq,
                group,
                outcome: PhaseAOutcome::UploadFailed(err),
            }
        }
    }
}
