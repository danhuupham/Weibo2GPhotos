//! Live Google Photos shard creation, probing, backfill, and superseded-shell removal.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Instant;

use w2g_core::datetime::format_album_shard_title;
use w2g_core::logging::{LogFieldValue, log_debug, log_info, log_warn};
use w2g_core::shutdown::StopEvent;
use w2g_db::repair_jobs::{CreatedShardShell, RepairJournal};
use w2g_db::{AlbumShardRecord, ReadOnlyDb, SyncDatabase};
use w2g_gphotos::collections::{AlbumPage, AlbumSortOrder, read_album_page};
use w2g_gphotos::error::{google_http_status, is_auth_failure};
use w2g_gphotos::rpc::client::{ALBUM_BATCH_SIZE, ALBUM_ITEM_LIMIT, GPhotosClient};
use w2g_gphotos::{retry_mutation_rpc, retry_mutation_rpc_finalizing};

use super::plan::{
    plan_album_split_with_reader, resolve_target_album_names, shard_layout_needs_rebalance,
    validate_threshold,
};
use super::resume::{inject_resumed_shells, prune_resumed_journal};
use super::{AlbumShardView, AlbumSplitPlan, PlannedShard, SplitAlbumsSummary};
use crate::maint::error::{MaintError, split_non_auth_rpc};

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

fn or_fenced(done: bool) -> Result<(), MaintError> {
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

struct ResolvedSplitPayloads {
    /// Ranges to (re)create, aligned with `shard_keys`.
    rebuild_ranges: Vec<PlannedShard>,
    shard_keys: Vec<Vec<String>>,
    /// Shards whose counts and member keys match the planned range.
    verified_kept: Vec<AlbumShardView>,
    primary_keys: Vec<String>,
    /// Media keys to add to the existing primary (in-place reconcile).
    primary_add_keys: Vec<String>,
    /// Size after additions, unless a missing dedup key makes the count uncertain.
    primary_before_removals: Option<usize>,
    /// Dedup keys to remove from the primary after the DB swap.
    primary_remove_dedups: Vec<String>,
    /// `(dedup_key, media_key, year)` for every uploaded item at resolve
    /// time; compared against a fresh snapshot to skip the late relist.
    /// Captured before media-key backfill, so albums with missing keys
    /// simply never skip (the relist runs and copies correctly).
    resolve_snapshot: HashSet<(String, String, i32)>,

    backfills: Vec<(String, String, String)>,
    superseded_existing_ids: Vec<String>,
}

struct RemoteCollectionProbe {
    superseded_existing_ids: Vec<String>,
    first_pages: HashMap<String, AlbumPage>,
}

/// A calendar-year change can exchange photos between ranges without changing their counts.
fn collection_members(
    gp_client: &GPhotosClient,
    album_id: &str,
    first_page: AlbumPage,
    stop_event: Option<&StopEvent>,
) -> Result<HashSet<String>, MaintError> {
    let mut keys = HashSet::new();
    let mut seen_tokens = HashSet::new();
    let mut page = first_page;
    loop {
        let (items, _, next) = page;
        for item in items {
            if item.dedup_key.is_empty() || !keys.insert(item.dedup_key) {
                return Err(MaintError::Validation(
                    "Missing or duplicate photo key in album listing during repair".to_owned(),
                ));
            }
        }
        if next.is_empty() {
            return Ok(keys);
        }
        check_stop(stop_event)?;
        if !seen_tokens.insert(next.clone()) {
            return Err(MaintError::Validation(
                "Repeated album page token during repair".to_owned(),
            ));
        }
        page = read_album_page(gp_client, album_id, &next)?.ok_or_else(|| {
            MaintError::Validation("Incomplete album listing during repair".to_owned())
        })?;
    }
}

fn probe_existing_collections(
    gp_client: &GPhotosClient,
    plan: &AlbumSplitPlan,
    stop_event: Option<&StopEvent>,
) -> Result<RemoteCollectionProbe, MaintError> {
    let mut ids_to_probe = Vec::new();
    if let Some(ref pid) = plan.previous_primary_album_id
        && !pid.trim().is_empty()
    {
        ids_to_probe.push(pid.clone());
    }
    for shard in &plan.previous_shards {
        if !shard.album_id.trim().is_empty() && !ids_to_probe.contains(&shard.album_id) {
            ids_to_probe.push(shard.album_id.clone());
        }
    }

    let mut out = RemoteCollectionProbe {
        superseded_existing_ids: Vec::new(),
        first_pages: HashMap::new(),
    };
    for col_id in ids_to_probe {
        check_stop(stop_event)?;
        match read_album_page(gp_client, &col_id, "") {
            Ok(Some(page)) => {
                out.first_pages.insert(col_id.clone(), page);
                out.superseded_existing_ids.push(col_id);
            }
            Ok(None) => {
                return Err(MaintError::Validation(
                    "Missing album listing during repair".to_owned(),
                ));
            }
            Err(err) => {
                let err = split_non_auth_rpc(err)?;
                if plan.previous_primary_album_id.as_ref() != Some(&col_id)
                    && matches!(google_http_status(&err), Some(400 | 403 | 404))
                {
                    continue;
                }
                return Err(MaintError::from_gphotos(err));
            }
        }
    }
    Ok(out)
}

fn lookup_media_key_by_dedup(
    gp_client: &GPhotosClient,
    dedup_key: &str,
    cache: &mut HashMap<String, Option<String>>,
    stop_event: Option<&StopEvent>,
) -> Result<Option<String>, MaintError> {
    let trimmed = dedup_key.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if let Some(cached) = cache.get(trimmed) {
        return Ok(cached.clone());
    }
    check_stop(stop_event)?;
    let resolved = match gp_client.find_remote_media_by_dedup_key(trimmed) {
        Ok(found) => found,
        Err(err) => {
            let err = split_non_auth_rpc(err)?;
            log_warn(
                "maintenance.album_split",
                Some("media_key_backfill_lookup_failed"),
                &[("error", LogFieldValue::from(err.to_string()))],
                &format!("Failed to resolve media_key from dedup_key: {err}"),
            );
            return Ok(None);
        }
    };
    cache.insert(trimmed.to_owned(), resolved.clone());
    Ok(resolved)
}

/// Require matching membership and a clean tracked count. In rebalance mode only
/// exact planned-range matches qualify; in plain mode previous shards sit outside
/// the plan by construction and are kept subject to the same proof.
fn verified_kept_shards(
    ctx: &SplitExecCtx<'_>,
    plan: &AlbumSplitPlan,
    probe: &mut RemoteCollectionProbe,
    all_items: &[w2g_db::records::AlbumUploadedItem],
) -> Result<Vec<AlbumShardView>, MaintError> {
    if ctx.force_rebuild {
        return Ok(Vec::new());
    }
    let mut verified = Vec::new();
    for prev in &plan.previous_shards {
        let Some(page) = probe.first_pages.remove(&prev.album_id) else {
            continue;
        };
        let planned_match = plan
            .new_shards
            .iter()
            .any(|p| p.start_year == prev.start_year && p.end_year == prev.end_year);
        if plan.rebalance && !planned_match {
            continue;
        }
        let mut expected = all_items
            .iter()
            .filter(|item| item.year >= prev.start_year && item.year <= prev.end_year);
        let snapshot_count = expected.clone().count();
        let (tracked, dirty) = ctx.db.repair_jobs.physical_state(&prev.album_id)?;
        if dirty || tracked != Some(i64::try_from(snapshot_count).unwrap_or(i64::MAX)) {
            continue;
        }
        let mut keys = collection_members(ctx.gp_client, &prev.album_id, page, ctx.stop_event)?;
        if keys.len() == snapshot_count
            && expected.all(|item| item.dedup_key.as_ref().is_some_and(|dk| keys.remove(dk)))
        {
            verified.push(prev.clone());
        }
    }
    Ok(verified)
}

/// Ranges to (re)create: the planned shards plus any unverified previous shard
/// that no planned range covers (plain-split path only; in rebalance mode the
/// planned ranges already cover every year).
fn rebuild_ranges_for_plan(
    plan: &AlbumSplitPlan,
    verified_kept: &[AlbumShardView],
    all_items: &[w2g_db::records::AlbumUploadedItem],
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

fn resolve_media_keys_for_plan(
    ctx: &SplitExecCtx<'_>,
    plan: &AlbumSplitPlan,
) -> Result<ResolvedSplitPayloads, MaintError> {
    let all_items = ctx.db.albums.list_album_uploaded_items(&plan.album_name)?;
    let mut probe = probe_existing_collections(ctx.gp_client, plan, ctx.stop_event)?;
    // On a first split all uploaded items belong to the primary. Later repairs need its actual members.
    let primary_members = if !plan.previous_shards.is_empty()
        && let Some(id) = &plan.previous_primary_album_id
        && let Some(page) = probe.first_pages.remove(id)
    {
        Some(collection_members(ctx.gp_client, id, page, ctx.stop_event)?)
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
            .map_or(all_items.len(), HashSet::len),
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
            .is_none_or(|keys| dk.is_some_and(|key| keys.contains(key)));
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
        } else if primary_seen.insert(mk.clone()) {
            if let Some(key) = dk {
                new_primary_dedups.insert(key.to_owned());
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

fn create_collection_sorted(
    gp_client: &GPhotosClient,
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

fn collect_orphan_shard_ids(
    gp_client: &GPhotosClient,
    new_shards: &[PlannedShard],
    kept_ids: &HashSet<String>,
) -> Result<Vec<String>, MaintError> {
    let titles: HashSet<&str> = new_shards.iter().map(|s| s.title.as_str()).collect();
    if titles.is_empty() {
        return Ok(Vec::new());
    }
    let albums = match gp_client.list_albums() {
        Ok(list) => list,
        Err(err) => {
            let _ = split_non_auth_rpc(err)?;
            return Ok(Vec::new());
        }
    };
    Ok(albums
        .into_iter()
        .filter(|a| titles.contains(a.title.as_str()) && !kept_ids.contains(&a.album_id))
        .map(|a| a.album_id)
        .collect())
}

/// Execution context shared by the split executor steps.
struct SplitExecCtx<'a> {
    gp_client: &'a GPhotosClient,
    db: &'a SyncDatabase,
    job: &'a w2g_db::AlbumRepairJob,
    stop_event: Option<&'a StopEvent>,
    fence: FenceCheck<'a>,
    on_journal: JournalSink<'a>,
    force_rebuild: bool,
}

/// Commit the atomic routing+journal swap, failing loudly on a lost lease.
fn commit_swap_or_fenced(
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

fn execute_album_split_plan_inner(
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

    let kept_ids: HashSet<String> = payloads
        .verified_kept
        .iter()
        .map(|s| s.album_id.clone())
        .collect();
    let orphan_ids = collect_orphan_shard_ids(gp_client, &plan.new_shards, &kept_ids)?;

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

    let new_primary_id =
        reconcile_primary(ctx, &plan, &payloads, &final_shards, &orphan_ids, journal)?;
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
    for id in payloads
        .superseded_existing_ids
        .into_iter()
        .chain(orphan_ids)
    {
        if id != new_primary_id
            && !final_shards.iter().any(|s| s.album_id == id)
            && seen_remove.insert(id.clone())
        {
            to_remove.push(id);
        }
    }
    check_fence(fence)?;
    plan.removed_album_ids =
        remove_superseded_shells(gp_client, &plan.album_name, to_remove, stop_event, fence)?;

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

/// Create every rebuild range's collection (journaled + physically counted),
/// appending records to `final_shards` and album ids back into the plan.
fn create_rebuild_shards(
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
        let (album_id, sort_synced) =
            create_collection_sorted(ctx.gp_client, &range.title, keys, ctx.stop_event, ctx.fence)?;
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
struct LateItemRelist {
    copies: HashMap<String, Vec<String>>,
    strays: Vec<String>,
    primary_listed: Option<usize>,
}

/// `(dedup_key, media_key, year)` snapshot of an uploaded-item list, used to
/// detect whether anything landed in the DB since payload resolution.
fn uploaded_snapshot(
    items: &[w2g_db::records::AlbumUploadedItem],
) -> HashSet<(String, String, i32)> {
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
fn relist_late_items(
    ctx: &SplitExecCtx<'_>,
    plan: &AlbumSplitPlan,
    payloads: &ResolvedSplitPayloads,
    final_shards: &[AlbumShardRecord],
    primary_target: Option<&str>,
    relist_ids: &[String],
) -> Result<LateItemRelist, MaintError> {
    let fresh = ctx.db.albums.list_album_uploaded_items(&plan.album_name)?;
    // Reuse the pre-swap membership check unless a concurrent attach changed the snapshot.
    if uploaded_snapshot(&fresh) == payloads.resolve_snapshot {
        return Ok(LateItemRelist {
            primary_listed: payloads.primary_before_removals,
            ..LateItemRelist::default()
        });
    }
    let mut year_by_dedup: HashMap<&str, i32> = HashMap::new();
    let mut year_by_media: HashMap<&str, i32> = HashMap::new();
    let mut dedup_by_media: HashMap<&str, &str> = HashMap::new();
    for item in &fresh {
        if let Some(dk) = item.dedup_key.as_deref().filter(|s| !s.is_empty()) {
            year_by_dedup.insert(dk, item.year);
        }
        if let Some(mk) = item.media_key.as_deref().filter(|s| !s.is_empty()) {
            year_by_media.insert(mk, item.year);
            if let Some(dk) = item.dedup_key.as_deref().filter(|s| !s.is_empty()) {
                dedup_by_media.insert(mk, dk);
            }
        }
    }
    let primary_media: HashSet<&str> = payloads.primary_keys.iter().map(String::as_str).collect();
    let primary_dedups: HashSet<&str> = primary_media
        .iter()
        .filter_map(|mk| dedup_by_media.get(mk).copied())
        .collect();
    // Payload-provided membership per final shard (empty for verified-kept
    // shards, whose contents are not relisted: late copies there are
    // unconditional and idempotent).
    let mut shard_sets: Vec<(HashSet<String>, HashSet<String>)> =
        Vec::with_capacity(final_shards.len());
    for shard in final_shards {
        let mut dedups = HashSet::new();
        let mut media = HashSet::new();
        if let Some(idx) = payloads
            .rebuild_ranges
            .iter()
            .position(|r| r.start_year == shard.start_year && r.end_year == shard.end_year)
        {
            for mk in &payloads.shard_keys[idx] {
                media.insert(mk.clone());
                if let Some(dk) = dedup_by_media.get(mk.as_str()) {
                    dedups.insert((*dk).to_owned());
                }
            }
        }
        shard_sets.push((dedups, media));
    }
    let mut copies: HashMap<String, Vec<String>> = HashMap::new();
    let mut strays: Vec<String> = Vec::new();
    let mut primary_listed = 0usize;
    for col_id in relist_ids {
        let listed_primary = primary_target == Some(col_id.as_str());
        let mut token = String::new();
        let mut seen_tokens: HashSet<String> = HashSet::new();
        loop {
            check_stop(ctx.stop_event)?;
            let Some((items, _, next)) = read_album_page(ctx.gp_client, col_id, &token)? else {
                break;
            };
            if listed_primary {
                primary_listed += items.len();
            }
            for item in &items {
                let year = year_by_dedup
                    .get(item.dedup_key.as_str())
                    .copied()
                    .or_else(|| year_by_media.get(item.photo_id.as_str()).copied());
                let payload_member = primary_dedups.contains(item.dedup_key.as_str())
                    || primary_media.contains(item.photo_id.as_str());
                let shard_idx = year.and_then(|y| {
                    final_shards
                        .iter()
                        .position(|s| y >= s.start_year && y <= s.end_year)
                });
                match shard_idx {
                    Some(idx) => {
                        let already = shard_sets[idx].0.contains(&item.dedup_key)
                            || shard_sets[idx].1.contains(&item.photo_id);
                        if listed_primary && !item.dedup_key.is_empty() {
                            strays.push(item.dedup_key.clone());
                        }
                        if !already {
                            copies
                                .entry(final_shards[idx].album_id.clone())
                                .or_default()
                                .push(item.photo_id.clone());
                        }
                    }
                    None => {
                        // Primary-routed or unknown: superseded shells are
                        // deleted after the swap, so copy to the primary first.
                        if !listed_primary {
                            match primary_target {
                                Some(target) => {
                                    if !payload_member {
                                        copies
                                            .entry(target.to_owned())
                                            .or_default()
                                            .push(item.photo_id.clone());
                                    }
                                }
                                None => {
                                    return Err(MaintError::Other(format!(
                                        "Cannot split album '{}': item {} in superseded collection {col_id} has no primary target to copy to.",
                                        plan.album_name, item.photo_id
                                    )));
                                }
                            }
                        }
                    }
                }
            }
            if next.is_empty() || !seen_tokens.insert(next.clone()) {
                break;
            }
            token = next;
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
fn execute_late_copies(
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
/// Returns the dedups to remove from the primary after unlocking.
fn swap_primary_under_lock(
    ctx: &SplitExecCtx<'_>,
    plan: &AlbumSplitPlan,
    payloads: &ResolvedSplitPayloads,
    final_shards: &[AlbumShardRecord],
    orphan_ids: &[String],
    journal: &mut RepairJournal,
    primary_id: &str,
) -> Result<Vec<String>, MaintError> {
    let db = ctx.db;
    let album_lock = ctx.gp_client.album_lock(&plan.album_name);
    let _guard = lock_album_for_repair(&album_lock, &plan.album_name, ctx.stop_event)?;
    check_fence(ctx.fence)?;
    let superseded = superseded_shard_ids(plan, final_shards, orphan_ids);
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
    journal.pending_removals.clone_from(&removals);
    journal.superseded_shells = superseded;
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
    Ok(removals)
}

/// Reconcile the primary collection and commit the shard swap. Ordering (the DB
/// swap is the commit point): add missing items to the existing primary, swap DB
/// records keeping the primary id, then remove strays and journal the remainder.
/// A failure before the swap leaves DB + primary membership intact; after it,
/// at worst duplicates remain for the journaled cleanup to finish. Only the
/// swap segment holds the album lock (see `swap_primary_under_lock`).
fn reconcile_primary(
    ctx: &SplitExecCtx<'_>,
    plan: &AlbumSplitPlan,
    payloads: &ResolvedSplitPayloads,
    final_shards: &[AlbumShardRecord],
    orphan_ids: &[String],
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
            let superseded = superseded_shard_ids(plan, final_shards, orphan_ids);
            let relist = relist_late_items(ctx, plan, payloads, final_shards, None, &superseded)?;
            let _copies_in = execute_late_copies(ctx, plan, &relist.copies)?;
            check_fence(ctx.fence)?;
            journal.pending_removals.clear();
            journal.superseded_shells = superseded;
            commit_swap_or_fenced(ctx, plan, final_shards, Some(("", false)), journal)?;
            return Ok(String::new());
        }
        check_fence(ctx.fence)?;
        let (created_id, primary_sort_synced) = create_collection_sorted(
            gp_client,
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
            let superseded = superseded_shard_ids(plan, final_shards, orphan_ids);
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
    let pending_removals = swap_primary_under_lock(
        ctx,
        plan,
        payloads,
        final_shards,
        orphan_ids,
        journal,
        &primary_id,
    )?;
    remove_primary_dedups(
        &mut RemovePrimaryCtx {
            gp_client,
            db,
            primary_id: &primary_id,
            stop_event,
            fence: ctx.fence,
            journal,
            on_journal: ctx.on_journal,
        },
        &pending_removals,
    )?;
    Ok(primary_id)
}

/// Previous shard ids (plus title-matched orphans) that the final shard set no
/// longer references; the primary id is never included (in-place reconcile).
fn superseded_shard_ids(
    plan: &AlbumSplitPlan,
    final_shards: &[AlbumShardRecord],
    orphan_ids: &[String],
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
    for id in orphan_ids {
        push_new(id, &mut out);
    }
    out
}

/// Context for [`remove_primary_dedups`].
struct RemovePrimaryCtx<'a> {
    gp_client: &'a GPhotosClient,
    db: &'a SyncDatabase,
    primary_id: &'a str,
    stop_event: Option<&'a StopEvent>,
    fence: FenceCheck<'a>,
    journal: &'a mut RepairJournal,
    on_journal: JournalSink<'a>,
}

/// Remove `dedup_keys` from the primary collection post-swap: paginate once to map
/// dedup keys to album-item keys, then remove in chunks with a fence check and a
/// physical-count decrement per confirmed chunk. Mirrors progress into the journal.
fn remove_primary_dedups(
    ctx: &mut RemovePrimaryCtx<'_>,
    dedup_keys: &[String],
) -> Result<usize, MaintError> {
    if dedup_keys.is_empty() {
        return Ok(0);
    }
    let targets: HashSet<&str> = dedup_keys.iter().map(String::as_str).collect();
    let mut key_by_dedup: HashMap<String, String> = HashMap::new();
    let mut token = String::new();
    let mut seen_tokens: HashSet<String> = HashSet::new();
    loop {
        check_stop(ctx.stop_event)?;
        let Some((items, _cover, next)) = read_album_page(ctx.gp_client, ctx.primary_id, &token)?
        else {
            break;
        };
        for item in items {
            if targets.contains(item.dedup_key.as_str()) {
                key_by_dedup.insert(item.dedup_key, item.photo_id);
            }
        }
        if next.is_empty() || !seen_tokens.insert(next.clone()) {
            break;
        }
        token = next;
    }
    let mut removed = 0usize;
    for chunk in dedup_keys.chunks(ALBUM_BATCH_SIZE) {
        check_fence(ctx.fence)?;
        check_stop(ctx.stop_event)?;
        let keys: Vec<String> = chunk
            .iter()
            .filter_map(|dedup| key_by_dedup.get(dedup.as_str()).cloned())
            .collect();
        if keys.is_empty() {
            continue;
        }
        let label = format!(
            "Removing {} stray item(s) from primary album {}",
            keys.len(),
            ctx.primary_id
        );
        retry_mutation_rpc(
            &label,
            ctx.gp_client.retry_sleeps_enabled(),
            ctx.stop_event,
            || ctx.gp_client.remove_items_from_album(&keys),
        )
        .map_err(MaintError::from_gphotos)?;
        let _ = ctx.db.repair_jobs.bump_physical_count(
            ctx.primary_id,
            -(i64::try_from(keys.len()).unwrap_or(i64::MAX)),
            false,
        );
        removed += keys.len();
        ctx.journal
            .pending_removals
            .retain(|pending| !chunk.contains(pending));
        // A lost lease here must abort: the persisted journal still lists this
        // chunk for the new owner, whose resume removal is idempotent.
        (ctx.on_journal)(ctx.journal)?;
    }
    Ok(removed)
}

fn remove_superseded_shells(
    gp_client: &GPhotosClient,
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

/// Enqueue a durable repair job for `album_name`. The sync commit path only
/// enqueues; execution happens in the repair executor (Desktop worker or CLI).
pub fn enqueue_album_repair(
    db: &SyncDatabase,
    album_name: &str,
    reason: &str,
) -> Result<w2g_db::AlbumRepairJob, MaintError> {
    Ok(db.repair_jobs.enqueue(album_name, reason)?)
}

/// Whether `album_name`'s shard layout drifted (uncovered year or a shard at the
/// trigger threshold), mirroring the pre-repair check the sync path used inline.
fn album_layout_drifted(
    db: &SyncDatabase,
    album_name: &str,
    threshold: usize,
) -> Result<bool, MaintError> {
    let shards = db.albums.get_album_shards(album_name)?;
    if shards.is_empty() {
        return Ok(false);
    }
    // Never collapse a sharded album whose total no longer warrants shards.
    let total_uploaded =
        usize::try_from(db.albums.album_uploaded_count(album_name)?.max(0)).unwrap_or(0);
    if total_uploaded < threshold {
        return Ok(false);
    }
    let by_year: BTreeMap<i32, usize> = db
        .albums
        .count_album_uploaded_years(album_name)?
        .into_iter()
        .collect();
    let ranges: Vec<(i32, i32)> = shards.iter().map(|s| (s.start_year, s.end_year)).collect();
    Ok(shard_layout_needs_rebalance(&ranges, &by_year, threshold))
}

/// Count items physically present in one remote collection (reconciliation source).
fn count_collection_items(
    gp_client: &GPhotosClient,
    album_id: &str,
    stop_event: Option<&StopEvent>,
) -> Result<i64, MaintError> {
    let mut total: i64 = 0;
    let mut token = String::new();
    let mut seen_tokens: HashSet<String> = HashSet::new();
    loop {
        check_stop(stop_event)?;
        let Some((items, _cover, next)) = read_album_page(gp_client, album_id, &token)? else {
            break;
        };
        total += i64::try_from(items.len()).unwrap_or(i64::MAX);
        if next.is_empty() || !seen_tokens.insert(next.clone()) {
            break;
        }
        token = next;
    }
    Ok(total)
}

/// Collection ids (primary first, then shards) whose physical counts this album tracks.
fn album_collection_ids(db: &SyncDatabase, album_name: &str) -> Result<Vec<String>, MaintError> {
    let mut ids = Vec::new();
    if let Some(primary_id) = db.albums.get_album_id(album_name)?
        && !primary_id.trim().is_empty()
    {
        ids.push(primary_id);
    }
    for shard in db.albums.get_album_shards(album_name)? {
        if !shard.album_id.trim().is_empty() && !ids.contains(&shard.album_id) {
            ids.push(shard.album_id);
        }
    }
    Ok(ids)
}

/// Reconcile dirty/untracked physical counts by reading each collection once.
fn reconcile_dirty_physical_counts(
    gp_client: &GPhotosClient,
    db: &SyncDatabase,
    album_name: &str,
    stop_event: Option<&StopEvent>,
) -> Result<(), MaintError> {
    for album_id in album_collection_ids(db, album_name)? {
        let (tracked, dirty) = db.repair_jobs.physical_state(&album_id)?;
        if tracked.is_some() && !dirty {
            continue;
        }
        let actual = count_collection_items(gp_client, &album_id, stop_event)?;
        db.repair_jobs
            .set_physical_count(&album_id, actual, false)?;
    }
    Ok(())
}

/// Whether any tracked physical count disagrees with the logical (DB year) count.
fn physical_mismatch(db: &SyncDatabase, album_name: &str) -> Result<bool, MaintError> {
    let years = db.albums.count_album_uploaded_years(album_name)?;
    let mut expected: Vec<(String, i64)> = Vec::new();
    if let Some(primary_id) = db
        .albums
        .get_album_id(album_name)?
        .filter(|id| !id.trim().is_empty())
    {
        let logical =
            i64::try_from(db.albums.count_primary_uploaded(album_name)?).unwrap_or(i64::MAX);
        expected.push((primary_id, logical));
    }
    for shard in db.albums.get_album_shards(album_name)? {
        let logical: usize = years
            .iter()
            .filter(|(year, _)| **year >= shard.start_year && **year <= shard.end_year)
            .map(|(_, count)| *count)
            .sum();
        expected.push((shard.album_id, i64::try_from(logical).unwrap_or(i64::MAX)));
    }
    for (album_id, logical) in expected {
        let (tracked, dirty) = db.repair_jobs.physical_state(&album_id)?;
        if dirty || tracked != Some(logical) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Enqueue repairs for albums whose layout drifted (or whose primary is full).
/// Called once at the end of a sync run; execution happens in the repair executor.
pub fn enqueue_drifted_album_repairs(
    db: &SyncDatabase,
    threshold: usize,
    stop_event: Option<&StopEvent>,
) -> Result<Vec<String>, MaintError> {
    let mut enqueued = Vec::new();
    for name in db.photos.list_albums_with_uploaded_photos()? {
        if stop_event.is_some_and(StopEvent::is_set) {
            break;
        }
        let drifted = album_layout_drifted(db, &name, threshold)?;
        let primary_full = db.albums.count_primary_uploaded(&name)? >= threshold;
        if drifted || primary_full {
            let reason = if drifted {
                "layout_drift"
            } else {
                "primary_full"
            };
            db.repair_jobs.enqueue(&name, reason)?;
            enqueued.push(name);
        }
    }
    Ok(enqueued)
}

/// Outcome summary of one [`run_pending_repairs`] drain.
#[derive(Debug, Default)]
pub struct AlbumRepairSummary {
    pub processed: usize,
    pub completed: usize,
    pub plans: Vec<AlbumSplitPlan>,
    pub failed: Vec<(String, String)>,
}

enum RepairOutcome {
    Done(AlbumSplitPlan),
    NoOp,
    Failed(String),
}

/// Parameters shared by the repair executor entry points.
#[derive(Debug)]
pub struct RepairRunCtx<'a> {
    pub gp_client: &'a GPhotosClient,
    pub db: &'a SyncDatabase,
    pub owner: &'a str,
    pub stop_event: Option<&'a StopEvent>,
    pub threshold: usize,
    pub force_rebalance: bool,
    pub force_rebuild: bool,
}

/// Process one claimed repair job: resume post-swap cleanup from the journal when
/// present, otherwise replan under the album lock and execute incrementally.
fn lock_album_for_repair<'a>(
    album_lock: &'a std::sync::Arc<std::sync::Mutex<()>>,
    album_name: &str,
    stop_event: Option<&StopEvent>,
) -> Result<std::sync::MutexGuard<'a, ()>, MaintError> {
    let lock_started = Instant::now();
    let lock_result = GPhotosClient::lock_album_stop_aware(album_lock, stop_event);
    let lock_wait_ms = lock_started.elapsed().as_millis() as i64;
    if lock_wait_ms > 1_000 {
        log_warn(
            "album_split.repair",
            Some("album_lock_wait"),
            &[
                ("album", LogFieldValue::Str(album_name.to_owned())),
                ("wait_ms", LogFieldValue::Int(lock_wait_ms)),
            ],
            &format!("Waited {lock_wait_ms}ms for album lock of '{album_name}'."),
        );
    }
    match lock_result {
        Some(guard) => Ok(guard),
        None => Err(MaintError::Interrupted(
            "Album repair aborted while waiting for the album lock.".to_owned(),
        )),
    }
}

fn process_one_repair(
    ctx: &RepairRunCtx<'_>,
    job: &w2g_db::AlbumRepairJob,
) -> Result<RepairOutcome, MaintError> {
    let gp_client = ctx.gp_client;
    let db = ctx.db;
    let owner = ctx.owner;
    let stop_event = ctx.stop_event;
    let threshold = ctx.threshold;
    let force_rebuild = ctx.force_rebuild;
    // The job row carries the name at enqueue time; resolve the current name so a
    // rename since enqueue cannot strand the repair on the old logical album.
    let album_name = db
        .albums
        .album_name_for_num(job.album_num)?
        .unwrap_or_else(|| job.album_name.clone());
    // The album lock is held only for the swap segment inside
    // `reconcile_primary` (relist + late-item copies + DB swap + journal);
    // probing, shard creation, and post-swap cleanup run unlocked so sync
    // attach for this and other albums is not blocked for the whole repair.
    let jobs = &db.repair_jobs;
    let fence = || Ok(jobs.check_fence(job.job_id, owner, job.generation)?);
    let complete = || or_fenced(jobs.complete(job.job_id, owner, job.generation)?);
    let on_journal = |journal: &RepairJournal| {
        or_fenced(jobs.set_journal(job.job_id, owner, job.generation, journal)?)
    };
    let mut journal = job.parsed_journal();

    if journal.swap_done {
        if !journal.pending_removals.is_empty()
            && let Some(primary_id) = db
                .albums
                .get_album_id(&album_name)?
                .filter(|id| !id.trim().is_empty())
        {
            let pending = journal.pending_removals.clone();
            remove_primary_dedups(
                &mut RemovePrimaryCtx {
                    gp_client,
                    db,
                    primary_id: &primary_id,
                    stop_event,
                    fence: &fence,
                    journal: &mut journal,
                    on_journal: &on_journal,
                },
                &pending,
            )?;
        }
        if !journal.superseded_shells.is_empty() {
            check_fence(&fence)?;
            let shells = std::mem::take(&mut journal.superseded_shells);
            remove_superseded_shells(gp_client, &album_name, shells, stop_event, &fence)?;
        }
        complete()?;
        return Ok(RepairOutcome::NoOp);
    }
    // A previous attempt died before the swap: verify its journaled shard
    // shells for reuse (see prune_resumed_journal) instead of deleting them.
    let resumed_shells: Vec<CreatedShardShell> =
        if !journal.created_shells.is_empty() || !journal.created_shard_shells.is_empty() {
            prune_resumed_journal(
                gp_client,
                db,
                &album_name,
                &mut journal,
                &fence,
                &on_journal,
                stop_event,
            )?
        } else {
            Vec::new()
        };

    reconcile_dirty_physical_counts(gp_client, db, &album_name, stop_event)?;
    let drifted = album_layout_drifted(db, &album_name, threshold)?;
    let mut plan = plan_album_split_with_reader(
        &db.read_view(),
        &album_name,
        threshold,
        drifted || ctx.force_rebalance,
        force_rebuild,
        &BTreeMap::new(),
    )?;
    if plan.is_none() && (force_rebuild || physical_mismatch(db, &album_name)?) {
        // Internal force also clears reuse candidates and may plan an
        // empty layout; the empty-layout guard keys on actual `force_rebuild`.
        plan = plan_album_split_with_reader(
            &db.read_view(),
            &album_name,
            threshold,
            true,
            true,
            &BTreeMap::new(),
        )?;
    }
    let Some(mut plan) = plan else {
        complete()?;
        return Ok(RepairOutcome::NoOp);
    };
    // Reused shells from the aborted attempt join previous_shards so the
    // executor's probe + verified-kept logic treats them like any other
    // existing shard, including the check against its actual members.
    inject_resumed_shells(&mut plan, &resumed_shells, &album_name);
    if plan.new_shards.is_empty() && !force_rebuild {
        complete()?;
        return Ok(RepairOutcome::NoOp);
    }

    let exec_ctx = SplitExecCtx {
        gp_client,
        db,
        job,
        stop_event,
        fence: &fence,
        on_journal: &on_journal,
        force_rebuild,
    };
    match execute_album_split_plan_inner(plan, &exec_ctx, &mut journal) {
        Ok(done) => {
            complete()?;
            Ok(RepairOutcome::Done(done))
        }
        Err(err) => {
            // Keep journaled shells: fully-built shard shells are verified
            // and reused by the next pass instead of deleting their adds.
            // The in-flight shell was already cleaned up inside
            // create_collection_sorted; unjournaled shells are prune-shells'
            // job. fail() preserves the journal text for the resume path.
            let message = err.to_string();
            let failed = jobs.fail(job.job_id, owner, job.generation, &message);
            if err.is_google_auth_expired() || matches!(err, MaintError::Interrupted(_)) {
                Err(err)
            } else {
                or_fenced(failed?)?;
                Ok(RepairOutcome::Failed(message))
            }
        }
    }
}

/// Claim and process due repair jobs oldest-first, up to `max_jobs` claims.
/// Auth expiry and shutdown propagate; per-album failures are recorded and skipped.
pub fn run_pending_repairs(
    gp_client: &GPhotosClient,
    db: &SyncDatabase,
    owner: &str,
    stop_event: Option<&StopEvent>,
    max_jobs: usize,
    threshold: usize,
) -> Result<AlbumRepairSummary, MaintError> {
    let mut summary = AlbumRepairSummary::default();
    for _ in 0..max_jobs.max(1) {
        if stop_event.is_some_and(StopEvent::is_set) {
            break;
        }
        let Some(job) = db.repair_jobs.list_due(1)?.into_iter().next() else {
            break;
        };
        let Some(claimed) = db.repair_jobs.claim(job.job_id, job.generation, owner)? else {
            continue;
        };
        summary.processed += 1;
        let run_ctx = RepairRunCtx {
            gp_client,
            db,
            owner,
            stop_event,
            threshold,
            force_rebalance: false,
            force_rebuild: false,
        };
        match process_one_repair(&run_ctx, &claimed)? {
            RepairOutcome::Done(plan) => {
                summary.completed += 1;
                summary.plans.push(plan);
            }
            RepairOutcome::NoOp => summary.completed += 1,
            RepairOutcome::Failed(message) => {
                summary.failed.push((claimed.album_name.clone(), message));
            }
        }
    }
    Ok(summary)
}

/// Enqueue and immediately process one album's repair (CLI `album split` path).
pub fn repair_album_now(
    ctx: &RepairRunCtx<'_>,
    album_name: &str,
    reason: &str,
) -> Result<Option<AlbumSplitPlan>, MaintError> {
    let job = ctx.db.repair_jobs.enqueue(album_name, reason)?;
    let Some(claimed) = ctx
        .db
        .repair_jobs
        .claim(job.job_id, job.generation, ctx.owner)?
    else {
        return Err(MaintError::Other(format!(
            "album repair for '{album_name}' is already running under another owner"
        )));
    };
    Ok(match process_one_repair(ctx, &claimed)? {
        RepairOutcome::Done(plan) => Some(plan),
        RepairOutcome::NoOp => None,
        RepairOutcome::Failed(message) => {
            return Err(MaintError::Other(format!("album repair failed: {message}")));
        }
    })
}

/// Plan and optionally execute year-sharded album splits across matching albums.
pub fn split_albums_pass(
    gp_auth_data: &str,
    db_path: &std::path::Path,
    album_filters: &[String],
    threshold: usize,
    rebalance: bool,
    rebuild: bool,
    dry_run: bool,
    stop_event: Option<&StopEvent>,
) -> Result<SplitAlbumsSummary, MaintError> {
    split_albums_pass_with_client(
        db_path,
        album_filters,
        threshold,
        rebalance,
        rebuild,
        dry_run,
        None,
        gp_auth_data,
        true,
        stop_event,
    )
}

/// Plan and optionally execute year-sharded album splits using an optional injected [`GPhotosClient`].
#[expect(
    clippy::fn_params_excessive_bools,
    reason = "maintenance pass entry point with injectable client and flags"
)]
pub fn split_albums_pass_with_client(
    db_path: &std::path::Path,
    album_filters: &[String],
    threshold: usize,
    rebalance: bool,
    rebuild: bool,
    dry_run: bool,
    gp_client: Option<&GPhotosClient>,
    gp_auth_data: &str,
    sleep_enabled: bool,
    stop_event: Option<&StopEvent>,
) -> Result<SplitAlbumsSummary, MaintError> {
    validate_threshold(threshold)?;
    // One selection path for preview and live: both honor `rebuild`.
    let select_plans = |ro: &ReadOnlyDb| -> Result<(usize, Vec<AlbumSplitPlan>), MaintError> {
        let (names, _) = resolve_target_album_names(ro, album_filters)?;
        let mut plans = Vec::new();
        for name in &names {
            if let Some(plan) = plan_album_split_with_reader(
                ro,
                name,
                threshold,
                rebalance,
                rebuild,
                &BTreeMap::new(),
            )? {
                plans.push(plan);
            }
        }
        Ok((names.len(), plans))
    };
    if dry_run {
        let ro = ReadOnlyDb::open(db_path)?;
        let (evaluated_albums, plans) = select_plans(&ro)?;
        let planned_count = plans.len();
        return Ok(SplitAlbumsSummary {
            threshold,
            rebalance,
            dry_run: true,
            evaluated_albums,
            planned_count,
            split_count: 0,
            plans,
            failed: Vec::new(),
        });
    }

    let db = SyncDatabase::open_existing(db_path)?;
    let (evaluated_albums, pending_plans) = select_plans(&db.read_view())?;
    let planned_count = pending_plans.len();
    if pending_plans.is_empty() && !rebuild && !rebalance {
        return Ok(SplitAlbumsSummary {
            threshold,
            rebalance,
            dry_run: false,
            evaluated_albums,
            planned_count: 0,
            split_count: 0,
            plans: Vec::new(),
            failed: Vec::new(),
        });
    }

    let owned_client;
    let client_ref = if let Some(c) = gp_client {
        c
    } else {
        owned_client =
            GPhotosClient::new(gp_auth_data, "", "", None)?.with_retry_sleeps(sleep_enabled);
        &owned_client
    };

    let mut done_plans = Vec::new();
    let mut failed = Vec::new();
    for plan in pending_plans {
        check_stop(stop_event)?;
        let name = plan.album_name;
        match repair_album_now(
            &RepairRunCtx {
                gp_client: client_ref,
                db: &db,
                owner: "cli-album-split",
                stop_event,
                threshold,
                force_rebalance: rebalance,
                force_rebuild: rebuild,
            },
            &name,
            "cli_split",
        ) {
            Ok(Some(done)) => done_plans.push(done),
            Ok(None) => {}
            Err(err)
                if err.is_google_auth_expired() || matches!(err, MaintError::Interrupted(_)) =>
            {
                return Err(err);
            }
            Err(err) => {
                failed.push((name, err.to_string()));
            }
        }
    }

    let split_count = done_plans.len();
    Ok(SplitAlbumsSummary {
        threshold,
        rebalance,
        dry_run: false,
        evaluated_albums,
        planned_count,
        split_count,
        plans: done_plans,
        failed,
    })
}
