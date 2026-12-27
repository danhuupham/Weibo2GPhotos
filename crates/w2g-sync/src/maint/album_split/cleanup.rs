use std::collections::{BTreeMap, HashMap};

use w2g_core::logging::{LogFieldValue, log_warn};
use w2g_core::shutdown::StopEvent;
use w2g_db::repair_jobs::RepairJournal;
use w2g_db::{AlbumShardRecord, AlbumUploadedItem, SyncDatabase};
use w2g_gphotos::rpc::client::{ALBUM_BATCH_SIZE, GPhotosClient};
use w2g_gphotos::{retry_mutation_rpc, retry_mutation_rpc_finalizing};

use super::AlbumSplitPlan;
use super::backfill::{
    ResolvedSplitPayloads, create_collection_sorted, execute_late_copies, relist_late_items,
    swap_primary_under_lock,
};
use super::exec::{
    FenceCheck, JournalSink, SplitExecCtx, check_fence, check_stop, commit_swap_or_fenced,
};
use super::probe::collection_members;
use super::repair::lock_album_for_repair;
use crate::maint::error::{MaintError, split_non_auth_rpc};

pub(super) fn cleanup_incomplete_collection(
    gp_client: &GPhotosClient,
    title: &str,
    album_id: &str,
) {
    if let Err(cleanup_err) = gp_client.remove_collections(&[album_id.to_owned()]) {
        log_warn(
            "maintenance.album_split",
            Some("cleanup_incomplete_collection_failed"),
            &[
                ("album", LogFieldValue::from(title)),
                ("album_id", LogFieldValue::from(album_id)),
                ("error", LogFieldValue::from(cleanup_err.to_string())),
            ],
            &format!(
                "Failed to remove incomplete Google Photos album shell '{title}' ({album_id}): {cleanup_err}"
            ),
        );
    }
}

/// Reconcile the primary collection and commit the shard swap. Ordering (the DB
/// swap is the commit point): add missing items to the existing primary, swap DB
/// records keeping the primary id, then remove strays and journal the remainder.
/// A failure before the swap leaves DB + primary membership intact; after it,
/// at worst duplicates remain for the journaled cleanup to finish. The swap
/// and primary cleanup each acquire the album lock.
pub(super) fn reconcile_primary(
    ctx: &SplitExecCtx<'_>,
    plan: &AlbumSplitPlan,
    payloads: &ResolvedSplitPayloads,
    final_shards: &[AlbumShardRecord],
    journal: &mut RepairJournal,
) -> Result<String, MaintError> {
    let gp_client = ctx.gp_client;
    let db = ctx.db;
    let stop_event = ctx.stop_event;
    let Some(primary_id) = plan
        .previous_primary_album_id
        .clone()
        .filter(|id| !id.trim().is_empty())
    else {
        if payloads.primary_keys.is_empty() {
            // No primary to reconcile: still relist + copy late items from
            // superseded shells under the lock before swapping routing.
            let album_lock = gp_client.album_lock(&plan.album_name);
            let _guard = lock_album_for_repair(&album_lock, &plan.album_name, stop_event)?;
            check_fence(ctx.fence)?;
            let superseded = superseded_shard_ids(plan, final_shards);
            let relist = relist_late_items(ctx, plan, payloads, final_shards, None, &superseded)?;
            let _copies_in = execute_late_copies(ctx, plan, &relist.copies)?;
            check_fence(ctx.fence)?;
            journal.pending_removals.clear();
            journal.superseded_shells = superseded;
            journal.superseded_shells_verified = true;
            commit_swap_or_fenced(ctx, plan, final_shards, Some(("", false)), journal)?;
            return Ok(String::new());
        }
        check_fence(ctx.fence)?;
        let (created_id, primary_sort_synced) = create_collection_sorted(
            gp_client,
            db,
            &plan.album_name,
            &payloads.primary_keys,
            stop_event,
            ctx.fence,
        )?;
        journal.created_shells.push(created_id.clone());
        (ctx.on_journal)(journal)?;
        let copies_in = {
            let album_lock = gp_client.album_lock(&plan.album_name);
            let _guard = lock_album_for_repair(&album_lock, &plan.album_name, stop_event)?;
            check_fence(ctx.fence)?;
            let superseded = superseded_shard_ids(plan, final_shards);
            let relist = relist_late_items(
                ctx,
                plan,
                payloads,
                final_shards,
                Some(&created_id),
                &superseded,
            )?;
            let late_copies_in = execute_late_copies(ctx, plan, &relist.copies)?;
            check_fence(ctx.fence)?;
            journal.superseded_shells = superseded;
            journal.superseded_shells_verified = true;
            commit_swap_or_fenced(
                ctx,
                plan,
                final_shards,
                Some((&created_id, primary_sort_synced)),
                journal,
            )?;
            late_copies_in
        };
        let created_total =
            payloads.primary_keys.len() + copies_in.get(&created_id).copied().unwrap_or(0);
        if let Err(err) = db.repair_jobs.set_physical_count(
            &created_id,
            i64::try_from(created_total).unwrap_or(i64::MAX),
            false,
        ) {
            log_warn(
                "maintenance.album_split",
                Some("physical_count_set_failed"),
                &[("error", LogFieldValue::from(err.to_string()))],
                &format!(
                    "Created primary '{created_id}' but failed to record its physical count: {err}"
                ),
            );
        }
        return Ok(created_id);
    };

    for chunk in payloads.primary_add_keys.chunks(ALBUM_BATCH_SIZE) {
        check_fence(ctx.fence)?;
        let _ = db.repair_jobs.bump_physical_count(
            &primary_id,
            i64::try_from(chunk.len()).unwrap_or(i64::MAX),
            true,
        );
        let label = format!(
            "Adding {} missing item(s) to primary album '{}'",
            chunk.len(),
            plan.album_name
        );
        retry_mutation_rpc(&label, gp_client.retry_sleeps_enabled(), stop_event, || {
            gp_client.api.add_media_to_album(&primary_id, chunk)
        })
        .map_err(MaintError::from_gphotos)?;
    }
    swap_primary_under_lock(ctx, plan, payloads, final_shards, journal, &primary_id)?;
    remove_primary_dedups(&mut RemovePrimaryCtx {
        gp_client,
        db,
        album_name: &plan.album_name,
        stop_event,
        fence: ctx.fence,
        journal,
        on_journal: ctx.on_journal,
    })?;
    Ok(primary_id)
}

/// Previous shard IDs that the final shard set no
/// longer references; the primary id is never included (in-place reconcile).
pub(super) fn superseded_shard_ids(
    plan: &AlbumSplitPlan,
    final_shards: &[AlbumShardRecord],
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let push_new = |id: &str, out: &mut Vec<String>| {
        if !id.trim().is_empty()
            && !final_shards.iter().any(|s| s.album_id == id)
            && !out.iter().any(|existing| existing == id)
        {
            out.push(id.to_owned());
        }
    };
    for shard in &plan.previous_shards {
        push_new(&shard.album_id, &mut out);
    }
    out
}

/// Context for [`remove_primary_dedups`].
pub(super) struct RemovePrimaryCtx<'a> {
    pub(super) gp_client: &'a GPhotosClient,
    pub(super) db: &'a SyncDatabase,
    pub(super) album_name: &'a str,
    pub(super) stop_event: Option<&'a StopEvent>,
    pub(super) fence: FenceCheck<'a>,
    pub(super) journal: &'a mut RepairJournal,
    pub(super) on_journal: JournalSink<'a>,
}

/// Keep the journal intact until a complete listing confirms all detachments.
pub(super) fn remove_primary_dedups(ctx: &mut RemovePrimaryCtx<'_>) -> Result<(), MaintError> {
    let pending = &ctx.journal.pending_removals;
    if pending.is_empty() {
        return Ok(());
    }
    // A newer post can reclaim the primary between the swap and journal cleanup.
    let lock = ctx.gp_client.album_lock(ctx.album_name);
    let _guard = lock_album_for_repair(&lock, ctx.album_name, ctx.stop_event)?;
    check_fence(ctx.fence)?;
    let primary_id = ctx.db.albums.get_album_id(ctx.album_name)?
        .filter(|id| ctx.journal.pending_primary_id.as_ref() == Some(id))
        .ok_or_else(|| MaintError::Validation(format!(
            "Cannot resume cleanup for '{}'. The primary binding is missing or no longer matches the repair journal.",
            ctx.album_name
        )))?;
    let shards = ctx.db.albums.get_album_shards(ctx.album_name)?;
    let wanted: Vec<_> = pending.iter().map(String::as_str).collect();
    let rows = ctx
        .db
        .albums
        .attachment_history(ctx.album_name, &[], &wanted)?;
    let years: HashMap<_, _> = AlbumUploadedItem::distinct(rows)?
        .into_iter()
        .filter_map(|item| Some((item.dedup_key?, item.year)))
        .collect();
    let mut primary = collection_members(ctx.gp_client, &primary_id, None, ctx.stop_event)?;
    let mut destinations: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut ids = Vec::new();
    for key in pending {
        let year = years.get(key).ok_or_else(|| {
            MaintError::Validation("Unconfirmed photo year. Primary cleanup is pending.".into())
        })?;
        if let Some(shard) = shards
            .iter()
            .find(|s| (s.start_year..=s.end_year).contains(year))
        {
            // A previous attempt may have detached the photo before saving the journal.
            destinations.entry(&shard.album_id).or_default().push(key);
            if let Some(id) = primary.get(key) {
                ids.push(id.clone());
            }
        } else if !primary.contains_key(key) {
            return Err(MaintError::Validation(
                "Unconfirmed primary membership. Primary cleanup is pending.".into(),
            ));
        }
    }
    for (album_id, keys) in &destinations {
        let members = collection_members(ctx.gp_client, album_id, None, ctx.stop_event)?;
        if keys.iter().any(|key| !members.contains_key(*key)) {
            return Err(MaintError::Validation(
                "Unconfirmed shard membership. Primary cleanup is pending.".into(),
            ));
        }
    }
    let jobs = &ctx.db.repair_jobs;
    if !ids.is_empty() {
        check_fence(ctx.fence)?;
        jobs.set_physical_count(
            &primary_id,
            i64::try_from(primary.len()).unwrap_or(i64::MAX),
            true,
        )?;
    }
    for batch in ids.chunks(ALBUM_BATCH_SIZE) {
        check_fence(ctx.fence)?;
        check_stop(ctx.stop_event)?;
        retry_mutation_rpc(
            "Removing stray items from the primary album",
            ctx.gp_client.retry_sleeps_enabled(),
            ctx.stop_event,
            || ctx.gp_client.remove_items_from_album(batch),
        )
        .map_err(MaintError::from_gphotos)?;
    }
    if !ids.is_empty() {
        check_fence(ctx.fence)?;
        primary = collection_members(ctx.gp_client, &primary_id, None, ctx.stop_event)?;
        if destinations
            .values()
            .flatten()
            .any(|key| primary.contains_key(*key))
        {
            return Err(MaintError::Validation(
                "Unconfirmed primary removal. Primary cleanup is pending.".into(),
            ));
        }
    }
    check_fence(ctx.fence)?;
    jobs.set_physical_count(
        &primary_id,
        i64::try_from(primary.len()).unwrap_or(i64::MAX),
        false,
    )?;
    ctx.journal.pending_removals.clear();
    (ctx.on_journal)(ctx.journal)
}

pub(super) fn remove_superseded_shells(
    gp_client: &GPhotosClient,
    db: &SyncDatabase,
    album_name: &str,
    to_remove: Vec<String>,
    stop_event: Option<&StopEvent>,
    fence: FenceCheck<'_>,
) -> Result<Vec<String>, MaintError> {
    if to_remove.is_empty() {
        return Ok(Vec::new());
    }
    let mut removed = Vec::new();
    let mut leftover = Vec::new();
    let mut pending = to_remove.into_iter();
    while let Some(id) = pending.next() {
        // Lost ownership stops cleanup: the journaled superseded list stays
        // persisted for the new owner to resume. (A graceful stop does not —
        // see below.)
        if let Err(fence_err) = check_fence(fence) {
            leftover.push(id);
            leftover.extend(pending);
            log_leftover_shells(album_name, &leftover);
            return Err(fence_err);
        }
        if id.trim().is_empty() || db.albums.conflicting_album_binding(&id, None)?.is_some() {
            continue;
        }
        // Bounded cleanup (one delete per superseded shell): each shell gets at least one attempt
        // even after a graceful stop, because state.sqlite3 already points at the new albums and a
        // skipped delete would orphan the old shell with no record left to retry it.
        let remove_label = format!("Removing superseded collection '{id}' for '{album_name}'");
        match retry_mutation_rpc_finalizing(
            &remove_label,
            gp_client.retry_sleeps_enabled(),
            stop_event,
            || gp_client.remove_collections(std::slice::from_ref(&id)),
        ) {
            Ok(()) => removed.push(id),
            Err(err) => match split_non_auth_rpc(err) {
                Ok(err) => {
                    log_warn(
                        "maintenance.album_split",
                        Some("remove_superseded_failed"),
                        &[
                            ("album", LogFieldValue::from(album_name)),
                            ("album_id", LogFieldValue::from(id.as_str())),
                            ("error", LogFieldValue::from(err.to_string())),
                        ],
                        &format!(
                            "Split '{album_name}' succeeded, but failed to delete old Google Photos album shell {id}: {err}"
                        ),
                    );
                    leftover.push(id);
                }
                Err(fatal) => {
                    leftover.push(id);
                    leftover.extend(pending);
                    log_leftover_shells(album_name, &leftover);
                    return Err(fatal);
                }
            },
        }
    }
    log_leftover_shells(album_name, &leftover);
    Ok(removed)
}

fn log_leftover_shells(album_name: &str, leftover: &[String]) {
    if leftover.is_empty() {
        return;
    }
    log_warn(
        "maintenance.album_split",
        Some("superseded_shells_left"),
        &[
            ("album", LogFieldValue::from(album_name)),
            ("album_ids", LogFieldValue::from(leftover.join(","))),
        ],
        &format!(
            "Split '{album_name}' left {} superseded Google Photos album(s): {}. Run `weibo2gphotos album prune-shells` to remove them.",
            leftover.len(),
            leftover.join(", ")
        ),
    );
}
