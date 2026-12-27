//! Live Google Photos shard creation, probing, backfill, and superseded-shell removal.

use std::collections::HashSet;

use w2g_core::logging::{LogFieldValue, log_info};
use w2g_core::shutdown::StopEvent;
use w2g_db::repair_jobs::RepairJournal;
use w2g_db::{AlbumShardRecord, SyncDatabase};
use w2g_gphotos::rpc::client::GPhotosClient;

use super::AlbumSplitPlan;
use super::backfill::{create_rebuild_shards, resolve_media_keys_for_plan};
use super::cleanup::{reconcile_primary, remove_superseded_shells};
use crate::maint::error::MaintError;

pub(super) fn check_stop(stop_event: Option<&StopEvent>) -> Result<(), MaintError> {
    if stop_event.is_some_and(StopEvent::is_set) {
        Err(MaintError::Interrupted(
            "Album split aborted by shutdown signal.".to_owned(),
        ))
    } else {
        Ok(())
    }
}

/// Fencing oracle for the repair executor: returns `Ok(true)` while the caller
/// still owns the job lease at its claimed generation.
pub(crate) type FenceCheck<'a> = &'a (dyn Fn() -> Result<bool, MaintError> + Sync);

/// Journal persistence sink invoked after each mutation milestone.
pub(crate) type JournalSink<'a> = &'a (dyn Fn(&RepairJournal) -> Result<(), MaintError> + Sync);

pub(super) fn or_fenced(done: bool) -> Result<(), MaintError> {
    if done {
        Ok(())
    } else {
        Err(MaintError::Other(
            "album repair fenced out by a newer lease holder or an expired lease".to_owned(),
        ))
    }
}

pub(super) fn check_fence(fence: FenceCheck<'_>) -> Result<(), MaintError> {
    or_fenced(fence()?)
}

/// Execution context shared by the split executor steps.
pub(super) struct SplitExecCtx<'a> {
    pub(super) gp_client: &'a GPhotosClient,
    pub(super) db: &'a SyncDatabase,
    pub(super) job: &'a w2g_db::AlbumRepairJob,
    pub(super) stop_event: Option<&'a StopEvent>,
    pub(super) fence: FenceCheck<'a>,
    pub(super) on_journal: JournalSink<'a>,
    pub(super) force_rebuild: bool,
}

/// Commit the atomic routing+journal swap, failing loudly on a lost lease.
pub(super) fn commit_swap_or_fenced(
    ctx: &SplitExecCtx<'_>,
    plan: &AlbumSplitPlan,
    shards: &[AlbumShardRecord],
    primary: Option<(&str, bool)>,
    journal: &mut RepairJournal,
) -> Result<(), MaintError> {
    journal.swap_done = true;
    or_fenced(ctx.db.repair_jobs.commit_shard_swap(
        ctx.job,
        &plan.album_name,
        shards,
        primary,
        journal,
    )?)
}

pub(super) fn execute_album_split_plan_inner(
    mut plan: AlbumSplitPlan,
    ctx: &SplitExecCtx<'_>,
    journal: &mut RepairJournal,
) -> Result<AlbumSplitPlan, MaintError> {
    let gp_client = ctx.gp_client;
    let db = ctx.db;
    let stop_event = ctx.stop_event;
    let fence = ctx.fence;
    let _priority_guard = gp_client.api.enter_priority_scope();
    let payloads = resolve_media_keys_for_plan(ctx, &plan)?;

    if !payloads.backfills.is_empty() {
        let _ = db
            .albums
            .backfill_uploaded_media_keys(&payloads.backfills)?;
    }

    // Verified-kept shards are reused untouched; every other planned range is
    // (re)created below and its previous shell (if any) deleted after the swap.
    let mut final_shards: Vec<AlbumShardRecord> = payloads
        .verified_kept
        .iter()
        .map(|s| AlbumShardRecord {
            start_year: s.start_year,
            end_year: s.end_year,
            album_id: s.album_id.clone(),
            sort_synced: s.sort_synced,
        })
        .collect();
    for kept in &payloads.verified_kept {
        if let Some(planned) = plan
            .new_shards
            .iter_mut()
            .find(|p| p.start_year == kept.start_year && p.end_year == kept.end_year)
        {
            planned.album_id = Some(kept.album_id.clone());
        }
    }

    create_rebuild_shards(ctx, &mut plan, &payloads, journal, &mut final_shards)?;
    final_shards.sort_by_key(|s| s.start_year);

    let new_primary_id = reconcile_primary(ctx, &plan, &payloads, &final_shards, journal)?;
    if !new_primary_id.is_empty() {
        plan.new_primary_album_id = Some(new_primary_id.clone());
        gp_client.remember_remote_album(&plan.album_name, &new_primary_id);
    }
    for shard in &plan.new_shards {
        if let Some(ref id) = shard.album_id {
            gp_client.remember_remote_album(&shard.title, id);
        }
    }

    let mut to_remove = Vec::new();
    let mut seen_remove = HashSet::new();
    for id in payloads.superseded_existing_ids {
        if id != new_primary_id
            && !final_shards.iter().any(|s| s.album_id == id)
            && seen_remove.insert(id.clone())
        {
            to_remove.push(id);
        }
    }
    check_fence(fence)?;
    plan.removed_album_ids = remove_superseded_shells(
        gp_client,
        db,
        &plan.album_name,
        to_remove,
        stop_event,
        fence,
    )?;

    log_info(
        "maintenance.album_split",
        Some("album_split_done"),
        &[
            ("album", LogFieldValue::from(plan.album_name.as_str())),
            ("new_shards", LogFieldValue::from(plan.new_shards.len())),
            (
                "kept_shards",
                LogFieldValue::from(payloads.verified_kept.len()),
            ),
            (
                "primary_items",
                LogFieldValue::from(payloads.primary_keys.len()),
            ),
            (
                "removed_shells",
                LogFieldValue::from(plan.removed_album_ids.len()),
            ),
        ],
        &format!(
            "Split '{}' into {} new shard(s) and {} primary item(s) (removed {} old shell(s)).",
            plan.album_name,
            plan.new_shards.len(),
            payloads.primary_keys.len(),
            plan.removed_album_ids.len()
        ),
    );
    // Report shards actually reused, not planner candidates: an internal
    // forced replan clears candidates even when shards are verified-kept.
    plan.kept_shards = payloads.verified_kept;
    Ok(plan)
}
