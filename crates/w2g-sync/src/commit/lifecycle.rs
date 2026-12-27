//! Durable library commits: store the payload hash before Stage 2 and confirmed
//! keys before album attach. A crash between RPC and checkpoint needs a hash lookup.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

use w2g_core::constants::ATTACH_PENDING_ERROR;
use w2g_core::logging::{LogFieldValue, log_info};
use w2g_core::models::PhotoStatus;
use w2g_core::shutdown::StopEvent;
use w2g_db::{PendingUpload, SyncDatabase, UploadCheckpoint};
use w2g_gphotos::dedup::sha1_bytes_to_dedup_key;
use w2g_gphotos::error::{RpcError, is_auth_failure};
use w2g_gphotos::rpc::client::GPhotosClient;
use w2g_gphotos::uploader::{
    AttachAlbumRequest, LibraryUploadRequest, StagedBatch, UploadItem, UploadResult,
    attach_uploaded_items_to_album, upload_items_to_library,
};

use super::attach::DbAlbumStore;
use super::batch::BatchCommitter;
use super::records::{photo_record_from_result, resolve_cand_uid};
use crate::error::SyncError;
use crate::models::{CandidateResult, ScreenOutcome};

pub(crate) struct AlbumGroup<'a> {
    album_name: &'a str,
    fallback_uid: &'a str,
    results: &'a [CandidateResult],
}

impl<'a> AlbumGroup<'a> {
    pub(crate) fn new(
        album_name: &'a str,
        fallback_uid: &'a str,
        results: &'a [CandidateResult],
    ) -> Self {
        Self {
            album_name,
            fallback_uid,
            results,
        }
    }

    /// Call only after RPC retries and any 404 recovery have been exhausted.
    /// Grouped uploads share a result, but only this attach's confirmed keys failed.
    pub(crate) fn record_attach_failure(
        &self,
        db: &SyncDatabase,
        items: &[UploadItem],
        library: &UploadResult,
        stop_event: Option<&StopEvent>,
        err: &RpcError,
    ) -> Result<(), SyncError> {
        // A destination that the user needs to disambiguate is not a failed photo.
        if is_auth_failure(err)
            || matches!(
                err,
                RpcError::Aborted(_)
                    | RpcError::InvalidAuthData(_)
                    | RpcError::AmbiguousAlbumTitle { .. }
                    | RpcError::AlbumBindingBlocked(_)
            )
            || stop_event.is_some_and(StopEvent::is_set)
        {
            return Ok(());
        }
        let keys: Vec<_> = select_candidates(std::slice::from_ref(self), items)?
            .into_iter()
            .filter_map(|(_, uid, candidate)| {
                let key = library.media_keys.get(candidate.filename.as_deref()?)?;
                Some((uid, candidate.cand.pid.as_str(), key.as_str()))
            })
            .collect();
        db.photos.record_attach_failures(&keys)?;
        Ok(())
    }
}

/// RPC responses are keyed by filename, but the queue is keyed by (UID, PID).
/// Refuse ambiguous mappings before any remote mutation, including subset retries.
fn select_candidates<'a>(
    groups: &[AlbumGroup<'a>],
    items: &[UploadItem],
) -> Result<Vec<(&'a str, &'a str, &'a CandidateResult)>, SyncError> {
    let mut by_name = HashMap::new();
    for group in groups {
        for candidate in group.results {
            if candidate.status != ScreenOutcome::Matched || candidate.data.is_none() {
                continue;
            }
            let Some(name) = candidate.filename.as_deref() else {
                continue;
            };
            let uid = resolve_cand_uid(candidate, group.fallback_uid);
            if by_name
                .insert(name, (group.album_name, uid, candidate))
                .is_some()
            {
                return Err(SyncError::InvalidInput(format!(
                    "Duplicate upload filename: {name}"
                )));
            }
        }
    }
    let mut seen = HashSet::with_capacity(items.len());
    let mut selected = Vec::with_capacity(items.len());
    for item in items {
        let Some((album, uid, candidate)) = by_name.remove(item.filename.as_str()) else {
            return Err(SyncError::InvalidInput(format!(
                "Missing or repeated upload candidate: {}",
                item.filename
            )));
        };
        if !seen.insert((uid, &candidate.cand.pid)) {
            return Err(SyncError::InvalidInput(format!(
                "Duplicate upload photo: {uid}/{}",
                candidate.cand.pid
            )));
        }
        selected.push((album, uid, candidate));
    }
    Ok(selected)
}

/// Recovered and already-trashed photos need per-album settlement.
pub(crate) fn has_any_pending_or_trashed(
    db: &SyncDatabase,
    groups: &[AlbumGroup<'_>],
    items: &[UploadItem],
) -> Result<bool, SyncError> {
    for group in groups {
        for r in group.results {
            if r.status == ScreenOutcome::Matched
                && r.data.is_some()
                && db
                    .photos
                    .pending_upload(resolve_cand_uid(r, group.fallback_uid), &r.cand.pid)?
                    .is_some()
            {
                return Ok(true);
            }
        }
    }
    let keys: Vec<_> = items.iter().map(UploadItem::dedup_key).collect();
    Ok(!db.photos.trashed_notes_for_dedup_keys(&keys)?.is_empty())
}

pub(crate) struct LibraryCommitOutcome {
    pub(crate) result: UploadResult,
    /// Already settled in the checkpoint, so exclude these from attach and failure accounting.
    pub(crate) trashed_filenames: HashMap<String, Option<String>>,
}

fn checkpoint_confirmed(
    db: &SyncDatabase,
    mut rows: Vec<UploadCheckpoint<'_>>,
    mut result: UploadResult,
) -> Result<LibraryCommitOutcome, SyncError> {
    rows.retain(|row| {
        row.photo
            .filename
            .as_ref()
            .is_some_and(|name| result.media_keys.contains_key(name))
    });
    let keys: Vec<_> = rows
        .iter()
        .filter_map(|row| row.photo.dedup_key.as_deref())
        .collect();
    let notes = db.photos.trashed_notes_for_dedup_keys(&keys)?;
    let mut trashed_filenames = HashMap::new();
    let mut counts = HashMap::new();
    for row in &mut rows {
        let photo = &mut row.photo;
        let Some(name) = photo.filename.as_ref() else {
            continue;
        };
        photo.media_key = result.media_keys.get(name).cloned();
        if let Some(note) = photo.dedup_key.as_ref().and_then(|dk| notes.get(dk)) {
            photo.status = PhotoStatus::Trashed;
            photo.last_error.clone_from(note);
            *counts.entry(row.album_name).or_insert(0usize) += 1;
            trashed_filenames.insert(name.clone(), note.clone());
            result.media_keys.remove(name);
            result.dedup_keys.remove(name);
            result.filenames.remove(name);
        } else {
            photo.last_error = Some(ATTACH_PENDING_ERROR.to_owned());
        }
    }
    db.photos.checkpoint_uploads(&rows)?;
    for (album, count) in counts {
        log_info(
            "commit.attach",
            Some("attach_pending_settled_trashed"),
            &[
                ("album", LogFieldValue::from(album)),
                ("trashed", LogFieldValue::from(count)),
            ],
            &format!("Settled {count} already-trashed photo(s) in '{album}' without attaching."),
        );
    }
    result.count = result.media_keys.len();
    Ok(LibraryCommitOutcome {
        result,
        trashed_filenames,
    })
}

/// Stage 2 consumes every ticket it receives, including any filtered since staging.
fn staged_subset<'a>(
    staged: &'a StagedBatch,
    hashes: &HashMap<&str, &str>,
) -> Result<Cow<'a, StagedBatch>, SyncError> {
    let tickets = &staged.staged;
    let mut seen = HashSet::new();
    let mut filtered = false;
    for ticket in &tickets.staged_commits {
        let name = ticket.file_name.as_str();
        let Some(hash) = hashes.get(name) else {
            filtered = true;
            continue;
        };
        if !seen.insert(name)
            || tickets.uploaded_items.contains_key(name)
            || sha1_bytes_to_dedup_key(&ticket.sha1_hash) != *hash
        {
            return Err(SyncError::InvalidInput(format!(
                "Duplicate or mismatched upload ticket: {name}"
            )));
        }
    }
    let allowed = |name: &String| hashes.contains_key(name.as_str());
    if !filtered
        && tickets
            .uploaded_items
            .keys()
            .chain(tickets.item_errors.keys())
            .all(allowed)
    {
        return Ok(Cow::Borrowed(staged));
    }
    let mut subset = staged.clone();
    subset
        .staged
        .staged_commits
        .retain(|ticket| allowed(&ticket.file_name));
    subset.staged.uploaded_items.retain(|name, _| allowed(name));
    subset.staged.item_errors.retain(|name, _| allowed(name));
    Ok(Cow::Owned(subset))
}

/// Checkpoint all albums together before the RPC and again before the first attach.
pub(crate) fn upload_to_library_with_checkpoints(
    db: &SyncDatabase,
    gp_client: &GPhotosClient,
    groups: &[AlbumGroup<'_>],
    req: LibraryUploadRequest<'_>,
) -> Result<LibraryCommitOutcome, SyncError> {
    let selected = select_candidates(groups, req.items)?;
    let rows: Vec<_> = selected
        .into_iter()
        .zip(req.items)
        .map(|((album_name, uid, candidate), item)| UploadCheckpoint {
            album_name,
            uid,
            photo: photo_record_from_result(
                candidate,
                PhotoStatus::Pending,
                None,
                Some(item.dedup_key()),
                None,
                false,
            ),
        })
        .collect();
    let hashes: HashMap<_, _> = rows
        .iter()
        .filter_map(|row| {
            Some((
                row.photo.filename.as_deref()?,
                row.photo.dedup_key.as_deref()?,
            ))
        })
        .collect();
    let staged = req.staged.map(|s| staged_subset(s, &hashes)).transpose()?;
    let keys: Vec<_> = hashes.values().copied().collect();
    if !db.photos.trashed_notes_for_dedup_keys(&keys)?.is_empty() {
        return Err(SyncError::Other(
            "Photo trashed during upload preparation; cancelled library commit".to_owned(),
        ));
    }
    db.photos.checkpoint_uploads(&rows)?;
    let result = upload_items_to_library(
        gp_client,
        LibraryUploadRequest {
            staged: staged.as_deref(),
            ..req
        },
    )
    .map_err(SyncError::from_gphotos)?;
    checkpoint_confirmed(db, rows, result)
}

/// A failed lookup is not a miss. Only a confirmed miss allows uploading current
/// bytes in place of the original payload, even when `force_upload` is enabled.
pub(super) fn resolve_pending_recovery<'a>(
    committer: &BatchCommitter<'_>,
    group: &AlbumGroup<'_>,
    items: &'a [UploadItem],
) -> Result<(LibraryCommitOutcome, Cow<'a, [UploadItem]>), SyncError> {
    let selected = select_candidates(std::slice::from_ref(group), items)?;
    let mut result = UploadResult::default();
    let mut confirmed = Vec::new();
    for ((album_name, uid, candidate), item) in selected.into_iter().zip(items) {
        let (media_key, dedup_key) = match committer
            .db
            .photos
            .pending_upload(uid, &candidate.cand.pid)?
        {
            None => continue,
            Some(PendingUpload::Attach {
                media_key,
                dedup_key,
            }) => (media_key, dedup_key),
            Some(PendingUpload::Reconcile { dedup_key }) => {
                let Some(key) = committer
                    .gp_client
                    .find_remote_media_by_dedup_key(&dedup_key)
                    .map_err(SyncError::from_gphotos)?
                else {
                    continue;
                };
                (key, Some(dedup_key))
            }
        };
        // The persisted key can refer to earlier CDN bytes, or to a mutated replacement.
        // Check that exact hash for trash before attaching even a known media key.
        confirmed.push(UploadCheckpoint {
            album_name,
            uid,
            photo: photo_record_from_result(
                candidate,
                PhotoStatus::Pending,
                None,
                dedup_key.clone(),
                None,
                false,
            ),
        });
        result.filenames.insert(item.filename.clone());
        result.media_keys.insert(item.filename.clone(), media_key);
        if let Some(key) = dedup_key {
            result.dedup_keys.insert(item.filename.clone(), key);
        }
    }
    let needs = if result.media_keys.is_empty() {
        Cow::Borrowed(items)
    } else {
        Cow::Owned(
            items
                .iter()
                .filter(|item| !result.media_keys.contains_key(&item.filename))
                .cloned()
                .collect(),
        )
    };
    Ok((
        checkpoint_confirmed(committer.db, confirmed, result)?,
        needs,
    ))
}

pub(crate) fn attach_album(
    committer: &BatchCommitter<'_>,
    album_name: &str,
    batch_num: usize,
    items: &[UploadItem],
    library_res: &UploadResult,
) -> Result<UploadResult, RpcError> {
    attach_uploaded_items_to_album(
        committer.gp_client,
        AttachAlbumRequest {
            items,
            album_name,
            db: &DbAlbumStore(committer.db, committer.selected_album_uids),
            batch: batch_num,
            stop_event: committer.stop_event,
            started_at: Instant::now(),
        },
        library_res,
    )
}

pub(super) fn merge_upload_result(into: &mut UploadResult, other: UploadResult) {
    into.count += other.count;
    into.filenames.extend(other.filenames);
    into.media_keys.extend(other.media_keys);
    into.dedup_keys.extend(other.dedup_keys);
    into.item_errors.extend(other.item_errors);
}
