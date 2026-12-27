//! Reconcile existing year ranges in place, including albums below the split threshold.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde::Serialize;
use w2g_core::shutdown::StopEvent;
use w2g_db::{AlbumUploadedItem, DbAccess, SyncDatabase};
use w2g_gphotos::retry_mutation_rpc;
use w2g_gphotos::rpc::client::{ALBUM_BATCH_SIZE, ALBUM_ITEM_LIMIT, GPhotosClient};

use super::exec::check_stop;
use super::probe::collection_members;
use super::repair::check_repair_bindings;
use crate::maint::MaintError;

#[derive(Debug, Default, Serialize)]
pub struct MembershipReport {
    pub albums: usize,
    pub additions: usize,
    pub removals: usize,
    pub duplicates: usize,
    pub untracked: usize,
    pub unresolved: usize,
}

#[derive(Default)]
struct Collection {
    id: String,
    members: HashMap<String, String>,
    add: Vec<String>,
    verify: Vec<String>,
    remove: Vec<String>,
}

/// The caller must hold the DB and Google Photos maintenance locks when applying.
pub fn repair_shard_membership(
    client: &GPhotosClient,
    path: &Path,
    album: &str,
    apply: bool,
    stop: Option<&StopEvent>,
) -> Result<MembershipReport, MaintError> {
    let db = DbAccess::open_existing(path, !apply)?;
    let reader = db.reader();
    let shards = reader.get_album_shards(album)?;
    if shards.is_empty() {
        return Err(MaintError::InvalidInput(format!(
            "No saved shards for '{album}'."
        )));
    }
    let primary = reader
        .get_album_id(album)?
        .ok_or_else(|| MaintError::Validation(format!("Missing primary binding for '{album}'.")))?;
    check_repair_bindings(reader, album)?;
    let items = AlbumUploadedItem::distinct(reader.list_album_uploaded_items(album)?)?;
    let mut collections: Vec<_> = shards
        .iter()
        .map(|s| s.album_id.clone())
        .chain([primary])
        .map(|id| Collection {
            id,
            ..Collection::default()
        })
        .collect();
    read_members(client, collections.iter_mut(), stop)?;
    let mut report = MembershipReport {
        albums: collections.len(),
        ..MembershipReport::default()
    };
    let mut known = HashSet::new();
    for item in items {
        let Some(key) = item.dedup_key.filter(|k| !k.is_empty()) else {
            report.unresolved += 1;
            continue;
        };
        known.insert(key.clone());
        let target = shards
            .iter()
            .position(|s| (s.start_year..=s.end_year).contains(&item.year))
            .unwrap_or(shards.len());
        let present = collections
            .iter()
            .filter(|c| c.members.contains_key(&key))
            .count();
        if present > 1 {
            report.duplicates += 1;
        }
        let missing = !collections[target].members.contains_key(&key);
        if missing {
            check_stop(stop)?;
            // A missing library item must never be restored from Trash by a shard repair.
            let media = match item.media_key.filter(|m| !m.is_empty()) {
                Some(m) if present > 0 => Some(m),
                _ => client.find_remote_media_by_dedup_key(&key)?,
            };
            let Some(media) = media else {
                report.unresolved += 1;
                continue;
            };
            collections[target].add.push(media);
            report.additions += 1;
        }
        if !missing && present == 1 {
            continue;
        }
        for (idx, c) in collections.iter_mut().enumerate() {
            if idx != target && c.members.contains_key(&key) {
                c.remove.push(key.clone());
                report.removals += 1;
            }
        }
        collections[target].verify.push(key);
    }
    for c in &collections {
        report.untracked += c.members.keys().filter(|k| !known.contains(*k)).count();
        if c.members.len() + c.add.len() > ALBUM_ITEM_LIMIT {
            return Err(MaintError::Validation(format!(
                "No room to repair '{album}' before removing misplaced photos."
            )));
        }
    }
    if let Some(writer) = db.writer() {
        apply_changes(client, writer, &mut collections, stop)
            .map_err(|err| MaintError::ShardApply(Box::new(err)))?;
    }
    Ok(report)
}

fn read_members<'a>(
    client: &GPhotosClient,
    selected: impl Iterator<Item = &'a mut Collection>,
    stop: Option<&StopEvent>,
) -> Result<(), MaintError> {
    for chunk in selected.collect::<Vec<_>>().chunks_mut(4) {
        std::thread::scope(|scope| -> Result<(), MaintError> {
            let reads: Vec<_> = chunk
                .iter_mut()
                .map(|c| {
                    scope.spawn(move || {
                        c.members = collection_members(client, &c.id, None, stop)?;
                        Ok::<_, MaintError>(())
                    })
                })
                .collect();
            for task in reads {
                task.join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

fn apply_changes(
    client: &GPhotosClient,
    db: &SyncDatabase,
    collections: &mut [Collection],
    stop: Option<&StopEvent>,
) -> Result<(), MaintError> {
    for c in collections.iter().filter(|c| !c.add.is_empty()) {
        check_stop(stop)?;
        db.repair_jobs.set_physical_count(
            &c.id,
            i64::try_from(c.members.len() + c.add.len()).unwrap_or(i64::MAX),
            true,
        )?;
        for batch in c.add.chunks(ALBUM_BATCH_SIZE) {
            retry_mutation_rpc(
                "Adding missing shard photos",
                client.retry_sleeps_enabled(),
                stop,
                || client.api.add_media_to_album(&c.id, batch),
            )?;
        }
    }

    // Even an existing destination may have lost a photo since the preview.
    read_members(
        client,
        collections.iter_mut().filter(|c| !c.verify.is_empty()),
        stop,
    )?;
    for c in collections.iter() {
        if c.verify.iter().any(|key| !c.members.contains_key(key)) {
            return Err(MaintError::Validation(
                "Unconfirmed shard membership. No removals sent.".into(),
            ));
        }
    }
    for c in collections.iter().filter(|c| !c.remove.is_empty()) {
        db.repair_jobs.set_physical_count(
            &c.id,
            i64::try_from(c.members.len()).unwrap_or(i64::MAX),
            true,
        )?;
    }
    for c in collections.iter().filter(|c| !c.remove.is_empty()) {
        let ids: Vec<_> = c
            .remove
            .iter()
            .filter_map(|key| c.members.get(key).cloned())
            .collect();
        for batch in ids.chunks(ALBUM_BATCH_SIZE) {
            check_stop(stop)?;
            retry_mutation_rpc(
                "Detaching misplaced shard photos",
                client.retry_sleeps_enabled(),
                stop,
                || client.remove_items_from_album(batch),
            )?;
        }
    }
    read_members(
        client,
        collections.iter_mut().filter(|c| !c.remove.is_empty()),
        stop,
    )?;
    for c in collections.iter() {
        if c.remove.iter().any(|key| c.members.contains_key(key))
            || c.verify.iter().any(|key| !c.members.contains_key(key))
        {
            return Err(MaintError::Validation(
                "Unconfirmed shard membership after removal.".into(),
            ));
        }
    }
    for c in collections {
        db.repair_jobs.set_physical_count(
            &c.id,
            i64::try_from(c.members.len()).unwrap_or(i64::MAX),
            false,
        )?;
    }
    Ok(())
}
