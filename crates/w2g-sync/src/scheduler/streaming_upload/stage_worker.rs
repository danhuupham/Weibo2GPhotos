use std::collections::HashMap;
use std::time::Duration;

use crossbeam_channel::Sender;
use w2g_core::logging::{LogFieldValue, log_debug, log_error, log_warn};
use w2g_core::pacing::RETRY_UPLOAD;
use w2g_gphotos::error::{compact_error, is_auth_failure};
use w2g_gphotos::rpc::client::StagedSingleItem;
use w2g_gphotos::uploader::{
    UploadItem, retry_upload_concurrency, sleep_for_client, stage_one_upload,
};

use super::slot_gate::UploadSlotGate;
use super::{StagedItemOutcome, StagedReadyItem};
use crate::commit::batch::upload_item;
use crate::error::SyncError;
use crate::scheduler::balancer::{is_severe_upload_error, is_upload_pressure_error};
use crate::scheduler::ready_pool::{NonUploadItem, ReadyItem, ReadyPool};
use crate::scheduler::state::{SyncRunContext, WakeSignal};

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

pub(super) fn run_stage1_upload_worker(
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
