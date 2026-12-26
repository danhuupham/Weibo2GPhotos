//! Batch/group settlement and commit orchestration for the prefetch pipeline.

use std::collections::HashMap;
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

use crate::commit::batch::{
    BatchCommitter, BatchUploadStage, CommitAlbumBatchInput, DbAlbumStore, PreparedFullUpload,
    can_preattach_album, collect_upload_items, commit_album_batch_with_stage,
    finish_prepared_album_batch, log_album_attach_pending, prepare_single_album_batch,
    run_prepared_album_batch,
};
use crate::commit::lifecycle::{
    AlbumGroup, has_any_pending_or_trashed, upload_to_library_with_checkpoints,
};
use crate::commit::metadata::favorite_min_score;
use crate::error::SyncError;
use crate::models::{CandidateResult, ScreenOutcome, SyncStats};
use crate::scheduler::balancer::{is_severe_upload_error, is_upload_pressure_error};
use crate::scheduler::state::{PreparedBatch, PreparedGroup, SyncRunContext};
use crate::screen::increment_rejection_stat;

pub(crate) fn count_result_posts(
    results: &[CandidateResult],
    fallback_uid: &str,
) -> HashMap<(String, String), usize> {
    let mut counts = HashMap::new();
    for r in results {
        let uid = if r.cand.uid.is_empty() {
            fallback_uid.to_owned()
        } else {
            r.cand.uid.clone()
        };
        *counts.entry((uid, r.cand.post_id.clone())).or_insert(0) += 1;
    }
    counts
}

fn release_album_batch_locks_with_counts(
    ctx: &SyncRunContext,
    album_idx: usize,
    posts: &[(String, String)],
    post_item_counts: &HashMap<(String, String), usize>,
) {
    ctx.with_album_states_mut(|albums| {
        if let Some(st) = albums.get_mut(album_idx) {
            ctx.release_batch_posts_locked(st, album_idx, posts, post_item_counts, true);
            st.in_flight_batches = st.in_flight_batches.saturating_sub(1);
        }
    });
    ctx.notify_work_ready();
}

/// Release reservations and in-flight post locks for an uncommitted batch.
pub(crate) fn release_prepared_batch(ctx: &SyncRunContext, mut batch: PreparedBatch) {
    for mut res in batch.reservations.drain(..) {
        res.release();
    }
    let fallback_uid = batch.uids.first().map_or("", String::as_str);
    let post_item_counts = count_result_posts(&batch.results, fallback_uid);
    release_album_batch_locks_with_counts(ctx, batch.album_idx, &batch.posts, &post_item_counts);
}

/// Discard all buffered prepared batches cleanly without losing queued pending rows.
pub fn discard_prepared_batches(ctx: &SyncRunContext, batches: Vec<PreparedBatch>) {
    for batch in batches {
        release_prepared_batch(ctx, batch);
    }
}

/// Discard all buffered prepared groups cleanly without losing queued pending rows.
pub(crate) fn discard_prepared_groups(ctx: &SyncRunContext, groups: Vec<PreparedGroup>) {
    for group in groups {
        discard_prepared_batches(ctx, group.batches);
    }
}

pub(super) fn persist_live_run_progress(ctx: &SyncRunContext) {
    let Some(run_id) = ctx.run_id else {
        return;
    };
    let params = ctx
        .snapshot_stats()
        .to_progress_params(run_id, ctx.started_at.elapsed().as_secs_f64());
    if let Err(err) = ctx.db.runs.update_sync_run_progress(&params) {
        log_warn(
            "scheduler.prefetch",
            Some("sync_run_progress_failed"),
            &[("run_id", LogFieldValue::Int(run_id))],
            &format!("Could not persist live sync_runs progress: {err}"),
        );
    }
}

fn accumulate_per_uid_stats(
    batch: &PreparedBatch,
    dry_run: bool,
) -> (usize, HashMap<String, SyncStats>) {
    let fallback_uid = batch.uids.first().map_or("", String::as_str);
    let mut total = 0;
    let mut map: HashMap<String, SyncStats> = HashMap::new();
    for r in &batch.results {
        let uid = if r.cand.uid.is_empty() {
            fallback_uid
        } else {
            r.cand.uid.as_str()
        };
        let entry = map.entry(uid.to_owned()).or_default();
        if r.status == ScreenOutcome::Matched {
            entry.matched += 1;
            if r.data.is_some() {
                total += 1;
                if dry_run {
                    entry.uploaded += 1;
                }
            }
        } else {
            increment_rejection_stat(entry, r.status);
        }
    }
    (total, map)
}

fn mark_batch_upload_failed(
    batch: &PreparedBatch,
    per_uid_deltas: &mut HashMap<String, SyncStats>,
) {
    let fallback_uid = batch.uids.first().map_or("", String::as_str);
    for r in &batch.results {
        if r.status == ScreenOutcome::Matched && r.data.is_some() {
            let uid = if r.cand.uid.is_empty() {
                fallback_uid
            } else {
                r.cand.uid.as_str()
            };
            per_uid_deltas.entry(uid.to_owned()).or_default().failed += 1;
        }
    }
}

fn finalize_album_batch_settlement(
    ctx: &SyncRunContext,
    batch: PreparedBatch,
    stats_delta: &SyncStats,
    per_uid_deltas: HashMap<String, SyncStats>,
    total_upload_candidates: usize,
) {
    let album_idx = batch.album_idx;
    let album_name = batch.album_name;
    let posts = batch.posts;
    let fallback_uid = batch.uids.first().map_or("", String::as_str);
    let post_item_counts = count_result_posts(&batch.results, fallback_uid);
    let mut reservations = batch.reservations;

    ctx.merge_stats(stats_delta);
    for mut res in reservations.drain(..) {
        res.release();
    }

    let updated_uploaded_count = if ctx.dry_run {
        None
    } else {
        ctx.db.albums.album_uploaded_count(&album_name).ok()
    };

    ctx.with_album_states_mut(|albums| {
        if let Some(st) = albums.get_mut(album_idx) {
            ctx.release_batch_posts_locked(st, album_idx, &posts, &post_item_counts, false);
            st.in_flight_batches = st.in_flight_batches.saturating_sub(1);
            st.stats.merge(stats_delta);
            for (uid, uid_delta) in per_uid_deltas {
                st.per_uid_stats.entry(uid).or_default().merge(&uid_delta);
            }
            if let Some(refreshed) = updated_uploaded_count {
                st.uploaded_count_cached = refreshed;
            } else if let Ok(delta_i64) = i64::try_from(total_upload_candidates) {
                st.uploaded_count_cached += delta_i64;
            }
        }
    });

    ctx.notify_work_ready();
}

const MAX_CONCURRENT_ALBUM_ATTACHES: usize = 6;

/// How [`settle_prepared_batch`] obtains the upload result for one batch:
/// either the legacy in-line stage, or the prepared finish for a batch whose
/// RPC phase already ran on a Phase A worker.
pub(super) enum BatchSettleOp<'a> {
    Stage(BatchUploadStage<'a>),
    PreparedFinish {
        prep: PreparedFullUpload,
        upload_res: UploadResult,
        upload_attach_ms: i64,
    },
}

/// Borrow the batch for preparation, upload or settlement. Release the album-state lock
/// before calling the commit layer, and keep one index for the lifetime of this batch.
fn commit_inputs<'a>(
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

pub(super) fn settle_prepared_batch(
    ctx: &SyncRunContext,
    mut batch: PreparedBatch,
    op: BatchSettleOp<'_>,
    manage_progress: bool,
) -> Result<(), SyncError> {
    let (total_upload_candidates, mut per_uid_deltas) =
        accumulate_per_uid_stats(&batch, ctx.dry_run);

    if manage_progress {
        ctx.batch_progress
            .begin(&batch.album_name, batch.batch_num, total_upload_candidates);
    }
    let mut stats_delta = std::mem::take(&mut batch.stats_delta);

    let commit_res = if ctx.dry_run {
        stats_delta.uploaded += total_upload_candidates as u64;
        stats_delta.batches_synced += 1;
        Ok(total_upload_candidates)
    } else {
        let (committer, input, reservations) = commit_inputs(ctx, &mut batch);
        let commit_out = match op {
            BatchSettleOp::Stage(stage) => commit_album_batch_with_stage(
                &committer,
                &input,
                stage,
                &mut stats_delta,
                reservations,
            ),
            BatchSettleOp::PreparedFinish {
                prep,
                upload_res,
                upload_attach_ms,
            } => finish_prepared_album_batch(
                &committer,
                &input,
                &prep,
                &upload_res,
                upload_attach_ms,
                &mut stats_delta,
                reservations,
            ),
        };
        match commit_out {
            Ok((uploaded, uid_counts)) => {
                for (uid, (up, fail)) in uid_counts {
                    let entry = per_uid_deltas.entry(uid).or_default();
                    entry.uploaded += up;
                    entry.failed += fail;
                }
                Ok(uploaded)
            }
            Err(err) => {
                mark_batch_upload_failed(&batch, &mut per_uid_deltas);
                Err(err)
            }
        }
    };

    if manage_progress {
        ctx.batch_progress.finish();
    }
    finalize_album_batch_settlement(
        ctx,
        batch,
        &stats_delta,
        per_uid_deltas,
        total_upload_candidates,
    );
    if manage_progress && !ctx.dry_run {
        persist_live_run_progress(ctx);
    }

    commit_res.map(|_| ())
}

/// Ensure staged-ticket placement + preparation for a single-batch group.
/// Best-effort when called from the collector (Phase A re-runs preparation
/// when this was skipped or failed, surfacing the error in seq order).
pub(super) fn prepare_single_batch_group(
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

/// Phase B for a single-batch group whose RPC already ran on a worker:
/// force-stop only warns (the worker lifecycle already checkpointed the
/// confirmed keys before attach); graceful stop settles in order.
fn settle_inline_uploaded(
    ctx: &SyncRunContext,
    group: PreparedGroup,
    prep: PreparedFullUpload,
    upload_res: UploadResult,
    rpc_ms: i64,
) -> Result<(), SyncError> {
    let mut group = group;
    if ctx.abort.is_force_stopping() {
        for batch in &group.batches {
            log_album_attach_pending(
                &batch.results,
                &upload_res,
                &batch.album_name,
                "force stop after inline upload",
            );
        }
        discard_prepared_batches(ctx, group.batches);
        return Ok(());
    }
    // Graceful stop settles (records already committed by the worker
    // RPC must persist), unlike the legacy InlineSingle discard.
    if group.batches.is_empty() {
        return Ok(());
    }
    let mut batch = group.batches.remove(0);
    batch.staged = group.staged.take().or(batch.staged);
    let upload_attach_ms = prep.prep_ms + rpc_ms;
    settle_prepared_batch(
        ctx,
        batch,
        BatchSettleOp::PreparedFinish {
            prep,
            upload_res,
            upload_attach_ms,
        },
        true,
    )
}

/// Commit a single [`PreparedBatch`] via `commit_album_batch`, updating album state and settling locks.
pub fn commit_prepared_batch(ctx: &SyncRunContext, batch: PreparedBatch) -> Result<(), SyncError> {
    settle_prepared_batch(
        ctx,
        batch,
        BatchSettleOp::Stage(BatchUploadStage::FullUpload),
        true,
    )
}

fn fail_all_group_batches(ctx: &SyncRunContext, batches: Vec<PreparedBatch>) {
    let single = batches.len() == 1;
    for mut batch in batches {
        let (total_upload_candidates, mut per_uid_deltas) = accumulate_per_uid_stats(&batch, false);
        if single {
            ctx.batch_progress
                .begin(&batch.album_name, batch.batch_num, total_upload_candidates);
        }
        let stats_delta = std::mem::take(&mut batch.stats_delta);
        mark_batch_upload_failed(&batch, &mut per_uid_deltas);
        finalize_album_batch_settlement(
            ctx,
            batch,
            &stats_delta,
            per_uid_deltas,
            total_upload_candidates,
        );
    }
    if single {
        ctx.batch_progress.finish();
    }
    persist_live_run_progress(ctx);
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

fn drain_remaining_group_on_auth_expired(
    ctx: &SyncRunContext,
    iter: std::vec::IntoIter<PreparedBatch>,
    mut preattached_iter: std::vec::IntoIter<Option<Result<UploadResult, SyncError>>>,
    library_res: Option<&UploadResult>,
    manage_progress: bool,
    auth_err: &SyncError,
) {
    let mut to_discard = Vec::new();
    let err_msg = auth_err.to_string();
    for rem_batch in iter {
        match preattached_iter.next().flatten() {
            Some(Ok(res)) => {
                let _ = settle_prepared_batch(
                    ctx,
                    rem_batch,
                    BatchSettleOp::Stage(BatchUploadStage::Preattached(res)),
                    manage_progress,
                );
            }
            Some(Err(_)) => to_discard.push(rem_batch),
            None => {
                if let Some(lib_res) = library_res {
                    log_album_attach_pending(
                        &rem_batch.results,
                        lib_res,
                        &rem_batch.album_name,
                        &err_msg,
                    );
                }
                to_discard.push(rem_batch);
            }
        }
    }
    if !to_discard.is_empty() {
        discard_prepared_batches(ctx, to_discard);
    }
}

fn settle_group_batches(
    ctx: &SyncRunContext,
    batches: Vec<PreparedBatch>,
    library_res: Option<&UploadResult>,
    preattached: PreattachedResults,
    manage_progress: bool,
) -> Result<(), SyncError> {
    let mut first_err: Option<SyncError> = None;
    let mut preattached_iter = preattached.into_iter();
    let mut iter = batches.into_iter();
    while let Some(batch) = iter.next() {
        let stage = match preattached_iter.next().flatten() {
            Some(Ok(res)) => BatchUploadStage::Preattached(res),
            Some(Err(err)) => BatchUploadStage::PreattachFailed(err),
            None => match library_res {
                Some(res) => BatchUploadStage::Preuploaded(res),
                None => BatchUploadStage::FullUpload,
            },
        };
        if let Err(err) =
            settle_prepared_batch(ctx, batch, BatchSettleOp::Stage(stage), manage_progress)
        {
            if err.is_google_auth_expired() {
                drain_remaining_group_on_auth_expired(
                    ctx,
                    iter,
                    preattached_iter,
                    library_res,
                    manage_progress,
                    &err,
                );
                return Err(err);
            }
            if first_err.is_none() {
                first_err = Some(err);
            }
        }
    }
    match first_err {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

type PreattachedResults = Vec<Option<Result<UploadResult, SyncError>>>;

/// Outcome of Phase A ([`prepare_group_phase_a`]), settled in group order by
/// [`settle_prepared_group_phase_b`] on the commit thread.
#[derive(Debug)]
pub(crate) enum PhaseAOutcome {
    /// Dry-run single-batch group: Phase B settles it via the legacy `FullUpload` path.
    InlineSingle,
    /// Single-batch group whose upload/attach RPC already ran on a Phase A
    /// worker; Phase B only persists/finalizes in order.
    InlineUploaded {
        prep: PreparedFullUpload,
        upload_res: UploadResult,
        rpc_ms: i64,
    },
    /// Single-batch preparation or worker RPC failed; Phase B finalizes the
    /// failure like the legacy settle error path (or discards when aborted
    /// before any RPC was attempted).
    InlineUploadFailed { err: SyncError, rpc_attempted: bool },
    /// Dry-run or attach-pending group: Phase B settles without a library result.
    InlineGroupSettle,
    /// Stage 2 library commit succeeded; attach may already be done by preattach.
    LibraryCommitted {
        progress_label: String,
        progress_batch_num: usize,
        uploaded_items: usize,
        lib_res: UploadResult,
        preattached: PreattachedResults,
    },
    /// Stage 2 upload failed; Phase B finalizes via `fail_all_group_batches`.
    UploadFailed(SyncError),
    /// Abort was already requested before Phase A started; Phase B discards the
    /// uncommitted group (mirrors the pre-pipeline `should_abort` discard).
    Aborted,
}

/// A [`PreparedGroup`] after Phase A, carried back to the commit thread in sequence order.
#[derive(Debug)]
pub(crate) struct PreparedPhaseA {
    pub seq: u64,
    pub group: PreparedGroup,
    pub outcome: PhaseAOutcome,
}

impl PreparedPhaseA {
    /// Snapshot label for the `pipeline_snapshot` log on the commit thread.
    pub(crate) fn path_label(&self) -> &'static str {
        match &self.outcome {
            PhaseAOutcome::InlineSingle | PhaseAOutcome::InlineUploaded { .. } => "single",
            PhaseAOutcome::InlineGroupSettle => "inline_group",
            PhaseAOutcome::LibraryCommitted { .. } => "parallel",
            PhaseAOutcome::InlineUploadFailed { .. } | PhaseAOutcome::UploadFailed(_) => "failed",
            PhaseAOutcome::Aborted => "aborted",
        }
    }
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

/// Phase B for one group, always on the commit thread in group sequence order:
/// settlement, progress begin/finish, failure finalization, and live-progress persist.
pub(crate) fn settle_prepared_group_phase_b(
    ctx: &SyncRunContext,
    prepared: PreparedPhaseA,
) -> Result<(), SyncError> {
    let PreparedPhaseA { group, outcome, .. } = prepared;
    match outcome {
        PhaseAOutcome::InlineSingle => {
            // Dry-run only: live single-batch groups take InlineUploaded.
            let mut group = group;
            if ctx.abort.should_abort() {
                discard_prepared_batches(ctx, group.batches);
                return Ok(());
            }
            if group.batches.is_empty() {
                return Ok(());
            }
            let mut batch = group.batches.remove(0);
            batch.staged = group.staged.take().or(batch.staged);
            settle_prepared_batch(
                ctx,
                batch,
                BatchSettleOp::Stage(BatchUploadStage::FullUpload),
                true,
            )
        }
        PhaseAOutcome::InlineUploaded {
            prep,
            upload_res,
            rpc_ms,
        } => settle_inline_uploaded(ctx, group, prep, upload_res, rpc_ms),
        PhaseAOutcome::InlineUploadFailed { err, rpc_attempted } => {
            if !rpc_attempted && ctx.abort.should_abort() {
                discard_prepared_batches(ctx, group.batches);
                return Ok(());
            }
            fail_all_group_batches(ctx, group.batches);
            Err(err)
        }
        PhaseAOutcome::InlineGroupSettle => {
            if ctx.abort.should_abort() {
                discard_prepared_batches(ctx, group.batches);
                return Ok(());
            }
            settle_group_batches(ctx, group.batches, None, Vec::new(), true)
        }
        PhaseAOutcome::Aborted => {
            discard_prepared_batches(ctx, group.batches);
            Ok(())
        }
        PhaseAOutcome::UploadFailed(err) => {
            ctx.batch_progress.finish();
            fail_all_group_batches(ctx, group.batches);
            Err(err)
        }
        PhaseAOutcome::LibraryCommitted {
            progress_label,
            progress_batch_num,
            uploaded_items,
            lib_res,
            preattached,
        } => {
            if ctx.abort.is_force_stopping() {
                // Force-stop must not silently drop library-committed keys: they were
                // checkpointed before preattach, so only warn per album, then discard.
                for batch in &group.batches {
                    log_album_attach_pending(
                        &batch.results,
                        &lib_res,
                        &batch.album_name,
                        "force stop after library commit",
                    );
                }
                discard_prepared_batches(ctx, group.batches);
                return Ok(());
            }
            ctx.batch_progress
                .begin(&progress_label, progress_batch_num, uploaded_items);
            let settle_started = Instant::now();
            let settle_batches = group.batches.len();
            let res = settle_group_batches(ctx, group.batches, Some(&lib_res), preattached, false);
            log_info(
                "scheduler.prefetch",
                Some("group_settle_timing"),
                &[
                    (
                        "duration_ms",
                        LogFieldValue::Int(settle_started.elapsed().as_millis() as i64),
                    ),
                    ("batches", LogFieldValue::from(settle_batches)),
                ],
                "Group settle phase finished.",
            );
            ctx.batch_progress.finish();
            persist_live_run_progress(ctx);
            res
        }
    }
}

/// Commit a [`PreparedGroup`], sharing Stage 1 + Stage 2 upload across coalesced albums before
/// attaching and persisting each album individually.
pub fn commit_prepared_group(ctx: &SyncRunContext, group: PreparedGroup) -> Result<(), SyncError> {
    let prepared = prepare_group_phase_a(ctx, 0, group);
    settle_prepared_group_phase_b(ctx, prepared)
}
