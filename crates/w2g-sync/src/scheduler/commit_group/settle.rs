use std::collections::HashMap;
use std::time::Instant;

use w2g_core::logging::{LogFieldValue, log_info, log_warn};
use w2g_gphotos::uploader::UploadResult;

use super::prepare::commit_inputs;
use super::{PhaseAOutcome, PreattachedResults, PreparedPhaseA, prepare_group_phase_a};
use crate::commit::batch::{
    BatchUploadStage, PreparedFullUpload, commit_album_batch_with_stage,
    finish_prepared_album_batch, log_album_attach_pending,
};
use crate::error::SyncError;
use crate::models::{CandidateResult, ScreenOutcome, SyncStats};
use crate::scheduler::state::{PreparedBatch, PreparedGroup, SyncRunContext};
use crate::screen::increment_rejection_stat;

fn count_result_posts(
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
fn release_prepared_batch(ctx: &SyncRunContext, mut batch: PreparedBatch) {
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

fn persist_live_run_progress(ctx: &SyncRunContext) {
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

/// How [`settle_prepared_batch`] obtains the upload result for one batch:
/// either the legacy in-line stage, or the prepared finish for a batch whose
/// RPC phase already ran on a Phase A worker.
enum BatchSettleOp<'a> {
    Stage(BatchUploadStage<'a>),
    PreparedFinish {
        prep: PreparedFullUpload,
        upload_res: UploadResult,
        upload_attach_ms: i64,
    },
}

fn settle_prepared_batch(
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
