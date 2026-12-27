use std::collections::{HashMap, HashSet};
use std::time::Instant;

use w2g_core::datetime::format_album_shard_title;
use w2g_core::logging::{LogFieldValue, log_debug, log_warn};
use w2g_core::shutdown::StopEvent;
use w2g_db::repair_jobs::{CreatedShardShell, RepairJournal};
use w2g_db::{AlbumShardRecord, AlbumUploadedItem, SyncDatabase};
use w2g_gphotos::collections::AlbumSortOrder;
use w2g_gphotos::error::is_auth_failure;
use w2g_gphotos::retry_mutation_rpc;
use w2g_gphotos::rpc::client::{ALBUM_BATCH_SIZE, ALBUM_ITEM_LIMIT, GPhotosClient};

use super::cleanup::{cleanup_incomplete_collection, superseded_shard_ids};
use super::exec::{FenceCheck, SplitExecCtx, check_fence, check_stop, commit_swap_or_fenced};
use super::probe::{
    collection_members, lookup_media_key_by_dedup, probe_existing_collections, verified_kept_shards,
};
use super::repair::{count_collection_items, lock_album_for_repair};
use super::{AlbumShardView, AlbumSplitPlan, PlannedShard};
use crate::maint::error::{MaintError, split_non_auth_rpc};

pub(super) struct ResolvedSplitPayloads {
    /// Ranges to (re)create, aligned with `shard_keys`.
    pub(super) rebuild_ranges: Vec<PlannedShard>,
    pub(super) shard_keys: Vec<Vec<String>>,
    /// Shards whose counts and member keys match the planned range.
    pub(super) verified_kept: Vec<AlbumShardView>,
    pub(super) primary_keys: Vec<String>,
    /// Media keys to add to the existing primary (in-place reconcile).
    pub(super) primary_add_keys: Vec<String>,
    /// Size after additions, unless shared or missing keys require a recount.
    pub(super) primary_before_removals: Option<usize>,
    /// Dedup keys to remove from the primary after the DB swap.
    pub(super) primary_remove_dedups: Vec<String>,
    /// `(dedup_key, media_key, year)` for every uploaded item at resolve
    /// time; compared against a fresh snapshot to skip the late relist.
    /// Captured before media-key backfill, so albums with missing keys
    /// simply never skip (the relist runs and copies correctly).
    pub(super) resolve_snapshot: HashSet<(String, String, i32)>,
    pub(super) uploaded_rows: usize,

    pub(super) backfills: Vec<(String, String, String)>,
    pub(super) superseded_existing_ids: Vec<String>,
}

/// Ranges to (re)create: the planned shards plus any unverified previous shard
/// that no planned range covers (plain-split path only; in rebalance mode the
/// planned ranges already cover every year).
fn rebuild_ranges_for_plan(
    plan: &AlbumSplitPlan,
    verified_kept: &[AlbumShardView],
    all_items: &[AlbumUploadedItem],
) -> Vec<PlannedShard> {
    // Verified-kept ranges are reused untouched: never (re)create them.
    let mut ranges: Vec<PlannedShard> = plan
        .new_shards
        .iter()
        .filter(|p| {
            !verified_kept
                .iter()
                .any(|v| v.start_year == p.start_year && v.end_year == p.end_year)
        })
        .cloned()
        .collect();
    if plan.rebalance {
        return ranges;
    }
    for prev in &plan.previous_shards {
        let verified = verified_kept
            .iter()
            .any(|s| s.start_year == prev.start_year && s.end_year == prev.end_year);
        let covered = plan
            .new_shards
            .iter()
            .any(|p| prev.start_year >= p.start_year && prev.end_year <= p.end_year);
        if !verified && !covered {
            ranges.push(PlannedShard {
                start_year: prev.start_year,
                end_year: prev.end_year,
                title: format_album_shard_title(&plan.album_name, prev.start_year, prev.end_year),
                count: all_items
                    .iter()
                    .filter(|item| item.year >= prev.start_year && item.year <= prev.end_year)
                    .count(),
                album_id: None,
            });
        }
    }
    ranges
}

pub(super) fn resolve_media_keys_for_plan(
    ctx: &SplitExecCtx<'_>,
    plan: &AlbumSplitPlan,
) -> Result<ResolvedSplitPayloads, MaintError> {
    let rows = ctx.db.albums.list_album_uploaded_items(&plan.album_name)?;
    let uploaded_rows = rows.len();
    let all_items = AlbumUploadedItem::distinct(rows)?;
    let mut probe = probe_existing_collections(ctx.gp_client, plan, ctx.stop_event)?;
    // On a first split all uploaded items belong to the primary. Later repairs need its actual members.
    let primary_members = if !plan.previous_shards.is_empty()
        && let Some(id) = &plan.previous_primary_album_id
        && let Some(page) = probe.first_pages.remove(id)
    {
        Some(collection_members(
            ctx.gp_client,
            id,
            Some(page),
            ctx.stop_event,
        )?)
    } else {
        None
    };
    let verified_kept = verified_kept_shards(ctx, plan, &mut probe, &all_items)?;
    let rebuild_ranges = rebuild_ranges_for_plan(plan, &verified_kept, &all_items);

    let resolve_snapshot = uploaded_snapshot(&all_items);
    let mut shard_keys: Vec<Vec<String>> = vec![Vec::new(); rebuild_ranges.len()];
    let mut shard_seen: Vec<HashSet<String>> = vec![HashSet::new(); rebuild_ranges.len()];
    let mut primary_keys: Vec<String> = Vec::new();
    let mut primary_seen: HashSet<String> = HashSet::new();
    let mut primary_add_keys = Vec::new();
    let mut primary_before_removals = Some(
        primary_members
            .as_ref()
            .map_or(all_items.len(), HashMap::len),
    );
    let mut old_physical_dedups: HashSet<String> = HashSet::new();
    let mut new_primary_dedups: HashSet<String> = HashSet::new();
    let mut backfills: Vec<(String, String, String)> = Vec::new();
    let mut unresolved: Vec<(String, String)> = Vec::new();
    let mut dedup_lookup_cache: HashMap<String, Option<String>> = HashMap::new();

    for item in &all_items {
        let dk = item.dedup_key.as_deref().filter(|s| !s.is_empty());
        let in_primary = primary_members
            .as_ref()
            .is_none_or(|keys| dk.is_some_and(|key| keys.contains_key(key)));
        if in_primary && let Some(key) = dk {
            old_physical_dedups.insert(key.to_owned());
        }
        if verified_kept
            .iter()
            .any(|s| (s.start_year..=s.end_year).contains(&item.year))
        {
            continue;
        }
        let resolved_mk = if let Some(mk) = item.media_key.as_deref().filter(|s| !s.is_empty()) {
            Some(mk.to_owned())
        } else if let Some(key) = dk {
            lookup_media_key_by_dedup(ctx.gp_client, key, &mut dedup_lookup_cache, ctx.stop_event)?
        } else {
            None
        };
        let Some(mk) = resolved_mk else {
            unresolved.push((item.uid.clone(), item.pid.clone()));
            continue;
        };
        if item.media_key.as_deref().unwrap_or("").is_empty() {
            backfills.push((item.uid.clone(), item.pid.clone(), mk.clone()));
        }
        if let Some(idx) = rebuild_ranges
            .iter()
            .position(|s| (s.start_year..=s.end_year).contains(&item.year))
        {
            if shard_seen[idx].insert(mk.clone()) {
                shard_keys[idx].push(mk);
            }
        } else {
            if let Some(key) = dk {
                new_primary_dedups.insert(key.to_owned());
            }
            if !primary_seen.insert(mk.clone()) {
                continue;
            }
            if !in_primary {
                primary_add_keys.push(mk.clone());
                if dk.is_none() {
                    primary_before_removals = None;
                }
            }
            primary_keys.push(mk);
        }
    }

    if !unresolved.is_empty() {
        let (uid, pid) = &unresolved[0];
        return Err(MaintError::Validation(format!(
            "Cannot split album '{}': {} uploaded item(s) could not be resolved to Google Photos media keys (first: {uid}:{pid}). \
             No albums were created or removed; re-run the split when the lookup succeeds.",
            plan.album_name,
            unresolved.len()
        )));
    }
    validate_resolved_payloads(plan, &rebuild_ranges, &shard_keys, &primary_keys)?;
    if primary_members.is_none() && old_physical_dedups.len() != all_items.len() {
        primary_before_removals = None;
    }

    let primary_remove_dedups: Vec<String> = old_physical_dedups
        .difference(&new_primary_dedups)
        .cloned()
        .collect();

    Ok(ResolvedSplitPayloads {
        rebuild_ranges,
        shard_keys,
        verified_kept,
        primary_keys,
        primary_before_removals: primary_before_removals
            .map(|count| count + primary_add_keys.len()),
        primary_add_keys,
        primary_remove_dedups,
        resolve_snapshot,
        uploaded_rows,
        backfills,
        superseded_existing_ids: probe.superseded_existing_ids,
    })
}

fn validate_resolved_payloads(
    plan: &AlbumSplitPlan,
    rebuild_ranges: &[PlannedShard],
    shard_keys: &[Vec<String>],
    primary_keys: &[String],
) -> Result<(), MaintError> {
    for (shard, keys) in rebuild_ranges.iter().zip(shard_keys.iter()) {
        if shard.count > 0 && keys.is_empty() {
            return Err(MaintError::Validation(format!(
                "Cannot split album '{}': shard '{}' ({} items) resolved 0 Google Photos media keys.",
                plan.album_name, shard.title, shard.count
            )));
        }
        if keys.len() > ALBUM_ITEM_LIMIT {
            return Err(MaintError::Validation(format!(
                "Cannot split album '{}': shard '{}' would hold {} items (exceeds {ALBUM_ITEM_LIMIT}).",
                plan.album_name,
                shard.title,
                keys.len()
            )));
        }
    }
    if plan.new_primary_uploaded > 0 && primary_keys.is_empty() {
        return Err(MaintError::Validation(format!(
            "Cannot split album '{}': primary partition ({} items) resolved 0 Google Photos media keys.",
            plan.album_name, plan.new_primary_uploaded
        )));
    }
    if primary_keys.len() > ALBUM_ITEM_LIMIT {
        return Err(MaintError::Validation(format!(
            "Cannot split album '{}': primary album would hold {} items (exceeds {ALBUM_ITEM_LIMIT}).",
            plan.album_name,
            primary_keys.len()
        )));
    }
    Ok(())
}

pub(super) fn create_collection_sorted(
    gp_client: &GPhotosClient,
    db: &SyncDatabase,
    title: &str,
    media_keys: &[String],
    stop_event: Option<&StopEvent>,
    fence: FenceCheck<'_>,
) -> Result<(String, bool), MaintError> {
    check_stop(stop_event)?;
    if media_keys.is_empty() {
        return Err(MaintError::Other(format!(
            "No media keys to create album '{title}'."
        )));
    }
    let (first_batch, rest) = media_keys.split_at(media_keys.len().min(ALBUM_BATCH_SIZE));
    let create_label = format!("Creating album '{title}'");
    let album_id = retry_mutation_rpc(
        &create_label,
        gp_client.retry_sleeps_enabled(),
        stop_event,
        || gp_client.api.create_album(title, first_batch),
    )
    .map_err(MaintError::from_gphotos)?;
    if album_id.trim().is_empty() {
        return Err(MaintError::Other(format!(
            "Google Photos returned no album id for '{title}'."
        )));
    }

    if let Some(owner) = db.albums.conflicting_album_binding(&album_id, None)? {
        return Err(MaintError::Validation(format!(
            "Google Photos returned album ID {album_id:?} which is already bound to {owner:?}; repair stopped."
        )));
    }

    for (idx, chunk) in rest.chunks(ALBUM_BATCH_SIZE).enumerate() {
        if let Err(stop_err) = check_stop(stop_event) {
            cleanup_incomplete_collection(gp_client, title, &album_id);
            return Err(stop_err);
        }
        if let Err(fence_err) = check_fence(fence) {
            cleanup_incomplete_collection(gp_client, title, &album_id);
            return Err(fence_err);
        }
        let chunk_label = format!(
            "Adding items to album '{title}' ({album_id}, chunk {})",
            idx + 2
        );
        let chunk_started = Instant::now();
        let chunk_result = retry_mutation_rpc(
            &chunk_label,
            gp_client.retry_sleeps_enabled(),
            stop_event,
            || gp_client.api.add_media_to_album(&album_id, chunk),
        );
        log_debug(
            "maintenance.album_split",
            Some("chunk_timing"),
            &[
                ("album", LogFieldValue::from(title)),
                ("chunk", LogFieldValue::from((idx + 2) as i64)),
                ("items", LogFieldValue::from(chunk.len())),
                (
                    "elapsed_ms",
                    LogFieldValue::from(chunk_started.elapsed().as_millis() as i64),
                ),
            ],
            &format!(
                "chunk {} of '{title}': {} item(s) in {} ms.",
                idx + 2,
                chunk.len(),
                chunk_started.elapsed().as_millis()
            ),
        );
        if let Err(err) = chunk_result {
            if !is_auth_failure(&err) {
                cleanup_incomplete_collection(gp_client, title, &album_id);
            }
            return Err(MaintError::from_gphotos(err));
        }
    }

    let sort_label = format!("Setting sort order of album '{title}' ({album_id})");
    let sort_synced = match retry_mutation_rpc(
        &sort_label,
        gp_client.retry_sleeps_enabled(),
        stop_event,
        || {
            gp_client.reorder_collection_by_timestamp(
                &album_id,
                AlbumSortOrder::NewestFirst.is_descending(),
            )
        },
    ) {
        Ok(_) => true,
        Err(err) => {
            let err = split_non_auth_rpc(err)?;
            log_warn(
                "maintenance.album_split",
                Some("shard_sort_order_failed"),
                &[
                    ("album", LogFieldValue::from(title)),
                    ("album_id", LogFieldValue::from(album_id.as_str())),
                    ("error", LogFieldValue::from(err.to_string())),
                ],
                &format!(
                    "Created '{title}' ({album_id}) but failed to set NewestFirst sort order: {err}"
                ),
            );
            false
        }
    };
    Ok((album_id, sort_synced))
}

/// Create every rebuild range's collection (journaled + physically counted),
/// appending records to `final_shards` and album ids back into the plan.
pub(super) fn create_rebuild_shards(
    ctx: &SplitExecCtx<'_>,
    plan: &mut AlbumSplitPlan,
    payloads: &ResolvedSplitPayloads,
    journal: &mut RepairJournal,
    final_shards: &mut Vec<AlbumShardRecord>,
) -> Result<(), MaintError> {
    for (range, keys) in payloads
        .rebuild_ranges
        .iter()
        .zip(payloads.shard_keys.iter())
    {
        if keys.is_empty() {
            continue;
        }
        check_fence(ctx.fence)?;
        let (album_id, sort_synced) = create_collection_sorted(
            ctx.gp_client,
            ctx.db,
            &range.title,
            keys,
            ctx.stop_event,
            ctx.fence,
        )?;
        journal.created_shells.push(album_id.clone());
        journal.created_shard_shells.push(CreatedShardShell {
            start_year: range.start_year,
            end_year: range.end_year,
            album_id: album_id.clone(),
            sort_synced,
        });
        (ctx.on_journal)(journal)?;
        if let Err(err) = ctx.db.repair_jobs.set_physical_count(
            &album_id,
            i64::try_from(keys.len()).unwrap_or(i64::MAX),
            false,
        ) {
            log_warn(
                "maintenance.album_split",
                Some("physical_count_set_failed"),
                &[("error", LogFieldValue::from(err.to_string()))],
                &format!("Created '{album_id}' but failed to record its physical count: {err}"),
            );
        }
        if let Some(planned) = plan
            .new_shards
            .iter_mut()
            .find(|p| p.start_year == range.start_year && p.end_year == range.end_year)
        {
            planned.album_id = Some(album_id.clone());
        }
        final_shards.push(AlbumShardRecord {
            start_year: range.start_year,
            end_year: range.end_year,
            album_id,
            sort_synced,
        });
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct LateItemRelist {
    pub(super) copies: HashMap<String, Vec<String>>,
    pub(super) strays: Vec<String>,
    pub(super) primary_listed: Option<usize>,
}

/// `(dedup_key, media_key, year)` snapshot of an uploaded-item list, used to
/// detect whether anything landed in the DB since payload resolution.
fn uploaded_snapshot(items: &[AlbumUploadedItem]) -> HashSet<(String, String, i32)> {
    items
        .iter()
        .map(|item| {
            (
                item.dedup_key.clone().unwrap_or_default(),
                item.media_key.clone().unwrap_or_default(),
                item.year,
            )
        })
        .collect()
}

/// Relist old collections (primary + superseded shards; caller holds the
/// album lock) and plan copies for items that landed there since payload
/// resolution — concurrent sync attach during the unlocked repair phases.
/// Known items route by DB year; on the non-skip path, unknown items in
/// superseded shells copy to the primary (never deleted) so shell deletion
/// cannot lose membership. When the DB snapshot has not changed,
/// that preservation deliberately does not happen (owner waiver).
/// Returns `(copies by target album_id, primary stray dedups, primary listed count)`.
pub(super) fn relist_late_items(
    ctx: &SplitExecCtx<'_>,
    plan: &AlbumSplitPlan,
    payloads: &ResolvedSplitPayloads,
    final_shards: &[AlbumShardRecord],
    primary_target: Option<&str>,
    relist_ids: &[String],
) -> Result<LateItemRelist, MaintError> {
    // A grouped attach can release the album lock before its checkpoint settles as uploaded.
    let rows = ctx.db.albums.list_album_committed_items(&plan.album_name)?;
    let uploaded_rows = rows.len();
    let fresh = AlbumUploadedItem::distinct(rows)?;
    let snapshot = uploaded_snapshot(&fresh);
    if uploaded_rows == payloads.uploaded_rows && snapshot == payloads.resolve_snapshot {
        return Ok(LateItemRelist {
            primary_listed: payloads.primary_before_removals,
            ..LateItemRelist::default()
        });
    }
    let mut by_dedup = HashMap::new();
    for item in &fresh {
        if let Some(dk) = item.dedup_key.as_deref().filter(|s| !s.is_empty()) {
            by_dedup.entry(dk).or_insert(item);
        }
    }
    if payloads.resolve_snapshot.iter().any(|entry| {
        let (dk, mk, year) = entry;
        // A late hash can merge a media-only row into another alias, losing its old key.
        (dk.is_empty() && !mk.is_empty() && !snapshot.contains(entry))
            || by_dedup.get(dk.as_str()).is_some_and(|p| p.year != *year)
    }) {
        return Err(MaintError::Validation(
            "A shared photo changed years or identity during repair. Retry to replan its destination.".into(),
        ));
    }
    let mut primary_media: HashSet<String> = payloads.primary_keys.iter().cloned().collect();
    let mut shard_media: Vec<HashSet<String>> = final_shards
        .iter()
        .map(|shard| {
            payloads
                .rebuild_ranges
                .iter()
                .position(|r| r.start_year == shard.start_year && r.end_year == shard.end_year)
                .map_or_else(HashSet::new, |idx| {
                    payloads.shard_keys[idx].iter().cloned().collect()
                })
        })
        .collect();
    let mut copies: HashMap<String, Vec<String>> = HashMap::new();
    let mut strays = Vec::new();
    let mut primary_listed = 0;
    for col_id in relist_ids {
        let listed_primary = primary_target == Some(col_id.as_str());
        let members = collection_members(ctx.gp_client, col_id, None, ctx.stop_event)?;
        if listed_primary {
            primary_listed = members.len();
        }
        for dk in members.into_keys() {
            let item = by_dedup.get(dk.as_str());
            let shard_idx = item.and_then(|item| {
                final_shards
                    .iter()
                    .position(|s| (s.start_year..=s.end_year).contains(&item.year))
            });
            if listed_primary && shard_idx.is_none() {
                continue;
            }
            // Album item IDs are only valid for removal. Adding a photo requires its library key.
            let media_key = if let Some(mk) = item
                .and_then(|item| item.media_key.as_deref())
                .filter(|s| !s.is_empty())
            {
                mk.to_owned()
            } else {
                check_stop(ctx.stop_event)?;
                ctx.gp_client
                    .find_remote_media_by_dedup_key(&dk)?
                    .ok_or_else(|| {
                        MaintError::Validation(
                            "Cannot resolve a late album photo before repair".to_owned(),
                        )
                    })?
            };
            let (target, known) = if let Some(idx) = shard_idx {
                if listed_primary && !primary_media.contains(&media_key) {
                    strays.push(dk);
                }
                (final_shards[idx].album_id.as_str(), &mut shard_media[idx])
            } else {
                let target = primary_target.ok_or_else(|| MaintError::Other(format!(
                    "Cannot split album '{}': a photo in a superseded collection has no primary target.",
                    plan.album_name
                )))?;
                (target, &mut primary_media)
            };
            if known.insert(media_key.clone()) {
                copies.entry(target.to_owned()).or_default().push(media_key);
            }
        }
    }
    Ok(LateItemRelist {
        copies,
        strays,
        primary_listed: Some(primary_listed),
    })
}

/// Copy late items into their final collections (caller holds the album
/// lock, before the DB swap). Any failure aborts the swap; originals remain
/// in the old collections, so no membership is lost.
pub(super) fn execute_late_copies(
    ctx: &SplitExecCtx<'_>,
    plan: &AlbumSplitPlan,
    copies: &HashMap<String, Vec<String>>,
) -> Result<HashMap<String, usize>, MaintError> {
    let mut copies_in: HashMap<String, usize> = HashMap::new();
    for (target_id, keys) in copies {
        for chunk in keys.chunks(ALBUM_BATCH_SIZE) {
            check_fence(ctx.fence)?;
            let _ = ctx.db.repair_jobs.bump_physical_count(
                target_id,
                i64::try_from(chunk.len()).unwrap_or(i64::MAX),
                true,
            );
            let label = format!(
                "Copying {} late item(s) to album '{}' ({target_id})",
                chunk.len(),
                plan.album_name
            );
            retry_mutation_rpc(
                &label,
                ctx.gp_client.retry_sleeps_enabled(),
                ctx.stop_event,
                || ctx.gp_client.api.add_media_to_album(target_id, chunk),
            )
            .map_err(MaintError::from_gphotos)?;
            *copies_in.entry(target_id.clone()).or_insert(0) += chunk.len();
        }
    }
    Ok(copies_in)
}

/// Swap segment for the existing-primary path, under the album lock: fence,
/// relist + copy late items, DB swap, journal, exact physical counts.
pub(super) fn swap_primary_under_lock(
    ctx: &SplitExecCtx<'_>,
    plan: &AlbumSplitPlan,
    payloads: &ResolvedSplitPayloads,
    final_shards: &[AlbumShardRecord],
    journal: &mut RepairJournal,
    primary_id: &str,
) -> Result<(), MaintError> {
    let db = ctx.db;
    let album_lock = ctx.gp_client.album_lock(&plan.album_name);
    let _guard = lock_album_for_repair(&album_lock, &plan.album_name, ctx.stop_event)?;
    check_fence(ctx.fence)?;
    let superseded = superseded_shard_ids(plan, final_shards);
    let mut relist_ids = vec![primary_id.to_owned()];
    relist_ids.extend(superseded.iter().cloned());
    let relist = relist_late_items(
        ctx,
        plan,
        payloads,
        final_shards,
        Some(primary_id),
        &relist_ids,
    )?;
    let copies_in = execute_late_copies(ctx, plan, &relist.copies)?;
    // Without a dedup key an idempotent add may already have been present.
    let primary_total = if let Some(listed) = relist.primary_listed {
        let added = copies_in.get(primary_id).copied().unwrap_or(0);
        i64::try_from(listed + added).unwrap_or(i64::MAX)
    } else {
        count_collection_items(ctx.gp_client, primary_id, ctx.stop_event)?
    };
    check_fence(ctx.fence)?;
    let mut removals = payloads.primary_remove_dedups.clone();
    removals.extend(relist.strays);
    removals.sort_unstable();
    removals.dedup();
    journal.pending_removals = removals;
    journal.pending_primary_id = Some(primary_id.to_owned());
    journal.superseded_shells = superseded;
    journal.superseded_shells_verified = true;
    // A restart after this point resumes cleanup of the superseded shells.
    commit_swap_or_fenced(ctx, plan, final_shards, None, journal)?;
    let _ = db
        .repair_jobs
        .set_physical_count(primary_id, primary_total, false);
    // Rebuilt shards (below) get exact counts; a kept shard that received
    // late copies stays dirty (bumped in `execute_late_copies`) and will be
    // rebuilt by a later repair — accepted rare-path cost.
    for shard in final_shards {
        let Some(&copied_count) = copies_in.get(&shard.album_id) else {
            continue;
        };
        if let Some(idx) = payloads
            .rebuild_ranges
            .iter()
            .position(|r| r.start_year == shard.start_year && r.end_year == shard.end_year)
        {
            let total = payloads.shard_keys[idx].len() + copied_count;
            let _ = db.repair_jobs.set_physical_count(
                &shard.album_id,
                i64::try_from(total).unwrap_or(i64::MAX),
                false,
            );
        }
    }
    Ok(())
}
