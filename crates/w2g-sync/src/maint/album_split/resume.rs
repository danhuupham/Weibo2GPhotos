//! Repair journal resumption: verify shells journaled by an aborted split
//! attempt, prune the journal before replanning, and register verified
//! shells for reuse by the executor in the sibling exec module.

use std::collections::{BTreeMap, HashSet};

use w2g_core::datetime::format_album_shard_title;
use w2g_core::shutdown::StopEvent;
use w2g_db::SyncDatabase;
use w2g_db::repair_jobs::{CreatedShardShell, RepairJournal};
use w2g_gphotos::collections::read_album_page;
use w2g_gphotos::error::google_http_status;
use w2g_gphotos::rpc::client::GPhotosClient;

use super::exec::{FenceCheck, check_fence, check_stop, cleanup_incomplete_collection};
use super::{AlbumShardView, AlbumSplitPlan};
use crate::maint::error::{MaintError, split_non_auth_rpc};

/// Collection ids the DB currently references (primary + shards). A stale
/// pre-swap journal must never delete a live collection, so every resume or
/// cleanup decision excludes these.
fn referenced_collection_ids(
    db: &SyncDatabase,
    album_name: &str,
) -> Result<HashSet<String>, MaintError> {
    let mut referenced = HashSet::new();
    if let Some(id) = db
        .albums
        .get_album_id(album_name)?
        .filter(|id| !id.trim().is_empty())
    {
        referenced.insert(id);
    }
    referenced.extend(
        db.albums
            .get_album_shards(album_name)?
            .into_iter()
            .map(|s| s.album_id),
    );
    Ok(referenced)
}

/// Verify fully-built shard shells journaled by an aborted attempt for reuse:
/// reachable, not DB-referenced, range not already covered by a DB shard (or a
/// previously kept entry), and clean tracked physical count equal to the
/// current DB snapshot for the range — the same trust level as
/// `verified_kept_shards`. Everything else is rejected and deleted by the caller.
fn verify_resumed_shells(
    gp_client: &GPhotosClient,
    db: &SyncDatabase,
    album_name: &str,
    journal: &RepairJournal,
    stop_event: Option<&StopEvent>,
) -> Result<Vec<CreatedShardShell>, MaintError> {
    if journal.created_shard_shells.is_empty() {
        return Ok(Vec::new());
    }
    let referenced = referenced_collection_ids(db, album_name)?;
    let existing_ranges: HashSet<(i32, i32)> = db
        .albums
        .get_album_shards(album_name)?
        .iter()
        .map(|s| (s.start_year, s.end_year))
        .collect();
    let years: BTreeMap<i32, usize> = db
        .albums
        .count_album_uploaded_years(album_name)?
        .into_iter()
        .collect();
    let mut kept = Vec::new();
    let mut seen_ranges: HashSet<(i32, i32)> = HashSet::new();
    for shell in &journal.created_shard_shells {
        let range = (shell.start_year, shell.end_year);
        if referenced.contains(&shell.album_id)
            || existing_ranges.contains(&range)
            || !seen_ranges.insert(range)
        {
            continue;
        }
        check_stop(stop_event)?;
        match read_album_page(gp_client, &shell.album_id, "") {
            Ok(Some(_)) => {}
            Ok(None) => continue,
            Err(err) => {
                let err = split_non_auth_rpc(err)?;
                if matches!(google_http_status(&err), Some(400 | 403 | 404)) {
                    continue;
                }
                return Err(MaintError::from_gphotos(err));
            }
        }
        let snapshot: usize = years
            .range(shell.start_year..=shell.end_year)
            .map(|(_, count)| *count)
            .sum();
        let (tracked, dirty) = db.repair_jobs.physical_state(&shell.album_id)?;
        if !dirty && tracked == Some(i64::try_from(snapshot).unwrap_or(i64::MAX)) {
            kept.push(shell.clone());
        }
    }
    Ok(kept)
}

/// Prune an aborted attempt's journal before replanning: keep only verified
/// shard shells (see [`verify_resumed_shells`]) for reuse via the normal
/// verified-kept path, persist the pruned journal BEFORE deleting anything
/// (a crash in between can only orphan rejected shells for prune-shells,
/// never delete a reused one), then delete the rest (old-format entries, the
/// created primary shell, mismatched/duplicate shells). DB-referenced ids are
/// never deleted.
pub(super) fn prune_resumed_journal(
    gp_client: &GPhotosClient,
    db: &SyncDatabase,
    album_name: &str,
    journal: &mut RepairJournal,
    fence: FenceCheck<'_>,
    on_journal: &dyn Fn(&RepairJournal) -> Result<(), MaintError>,
    stop_event: Option<&StopEvent>,
) -> Result<Vec<CreatedShardShell>, MaintError> {
    let resumed_shells = verify_resumed_shells(gp_client, db, album_name, journal, stop_event)?;
    let kept_ids: HashSet<String> = resumed_shells
        .iter()
        .map(|shell| shell.album_id.clone())
        .collect();
    let referenced = referenced_collection_ids(db, album_name)?;
    let mut delete_ids: Vec<String> = Vec::new();
    for album_id in journal
        .created_shells
        .iter()
        .chain(journal.created_shard_shells.iter().map(|s| &s.album_id))
    {
        if !kept_ids.contains(album_id)
            && !referenced.contains(album_id)
            && !delete_ids.contains(album_id)
        {
            delete_ids.push(album_id.clone());
        }
    }
    journal.created_shells = kept_ids.iter().cloned().collect();
    journal.created_shard_shells.clone_from(&resumed_shells);
    on_journal(journal)?;
    for album_id in &delete_ids {
        check_fence(fence)?;
        cleanup_incomplete_collection(gp_client, "created shell", album_id);
    }
    Ok(resumed_shells)
}

/// Register verified resumed shells as previous shards so the executor's
/// probe + verified-kept logic handles them like any other existing shard
/// (resolve derives `previous_ranges` from the DB, keeping primary-removal
/// math based on pre-swap reality).
pub(super) fn inject_resumed_shells(
    plan: &mut AlbumSplitPlan,
    resumed_shells: &[CreatedShardShell],
    album_name: &str,
) {
    for shell in resumed_shells {
        plan.previous_shards.push(AlbumShardView {
            start_year: shell.start_year,
            end_year: shell.end_year,
            title: format_album_shard_title(album_name, shell.start_year, shell.end_year),
            album_id: shell.album_id.clone(),
            sort_synced: shell.sort_synced,
        });
    }
}
