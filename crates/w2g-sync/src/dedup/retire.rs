//! Displaced Google Photos trashing, byte-identical re-upload mutation, and batch dedup cleanup.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use w2g_core::constants::ATTACH_PENDING_ERROR;
use w2g_core::logging::{log_debug, log_info, log_warn};
use w2g_core::models::{CaptionStatus, PhotoStatus};
use w2g_core::pacing::{RETRY_MUTATION, retry_with_sleeper};
use w2g_core::shutdown::StopEvent;
use w2g_db::DISPLACED_TRASH_PENDING_PREFIX;
use w2g_db::core::SyncDatabase;
use w2g_db::photos::LibraryItemUse;
use w2g_db::records::PhotoRecord;
use w2g_gphotos::dedup::calculate_sha1_hash;
use w2g_gphotos::error::{RpcError, is_fatal_google_error};
use w2g_gphotos::rpc::client::GPhotosClient;
use w2g_gphotos::sleep_for_client;
use w2g_gphotos::uploader::{LibraryUploadRequest, UploadItem};
use w2g_media::exif_mutate::mutate_image_for_fresh_upload;
use w2g_media::phash_index::AlbumHashIndex;

use crate::commit::batch::{BatchCommitter, BatchOwners, log_attach_pending, upload_item};
use crate::commit::lifecycle::{AlbumGroup, attach_album, upload_to_library_with_checkpoints};
use crate::error::{SyncError, split_non_auth_rpc};
use crate::models::{CandidateResult, DisplacedPhoto, SyncStats};
use crate::post_batch::PostBatchWorker;

/// One displaced photo queued for Google Photos trash and local retirement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashTarget {
    pub uid: String,
    pub pid: String,
    pub dedup_key: String,
}

fn trash_displaced_item(
    gp_client: &GPhotosClient,
    dedup_key: &str,
    pid: &str,
    uid: &str,
    context: &str,
    stop_event: Option<&StopEvent>,
) -> Result<bool, SyncError> {
    let label = format!("trash {context} ({pid})");
    let res = retry_with_sleeper(
        || gp_client.move_remote_media_to_trash(&[dedup_key.to_owned()]),
        RETRY_MUTATION,
        is_fatal_google_error,
        &label,
        stop_event,
        false,
        |delay, stop| sleep_for_client(gp_client, delay, stop),
    )
    .map_err(RpcError::from);
    match res {
        Ok(()) => Ok(true),
        Err(err) => {
            let err = split_non_auth_rpc(err)?;
            log_warn(
                "dedup.retire",
                None,
                &[],
                &format!(
                    "Could not trash displaced photo {pid} of UID {uid} ({context}): {err}; the album keeps both copies for now."
                ),
            );
            Ok(false)
        }
    }
}

fn execute_remote_trash_batch(
    gp_client: &GPhotosClient,
    unique_targets: &[&TrashTarget],
    context: &str,
    stop_event: Option<&StopEvent>,
) -> (Vec<String>, Option<SyncError>) {
    if unique_targets.is_empty() {
        return (Vec::new(), None);
    }
    if unique_targets.len() == 1 {
        let single = unique_targets[0];
        return match trash_displaced_item(
            gp_client,
            &single.dedup_key,
            &single.pid,
            &single.uid,
            context,
            stop_event,
        ) {
            Ok(true) => (vec![single.dedup_key.clone()], None),
            Ok(false) => (Vec::new(), None),
            Err(err) => (Vec::new(), Some(err)),
        };
    }

    let dedup_keys: Vec<String> = unique_targets.iter().map(|t| t.dedup_key.clone()).collect();
    let label = format!("Moving {} photo(s) to trash ({context})", dedup_keys.len());
    let trash_res = retry_with_sleeper(
        || gp_client.move_remote_media_to_trash(&dedup_keys),
        RETRY_MUTATION,
        is_fatal_google_error,
        &label,
        stop_event,
        false,
        |delay, stop| sleep_for_client(gp_client, delay, stop),
    )
    .map_err(RpcError::from);

    match trash_res {
        Ok(()) => (dedup_keys, None),
        Err(err) => {
            let err = match split_non_auth_rpc(err) {
                Ok(non_auth) => non_auth,
                Err(auth_err) => return (Vec::new(), Some(auth_err)),
            };
            log_debug(
                "dedup.retire",
                None,
                &[],
                &format!(
                    "Batched trash for {} displaced photo(s) failed ({err}); falling back to single-item calls.",
                    unique_targets.len()
                ),
            );
            let mut trashed_keys = Vec::new();
            for target in unique_targets {
                if stop_event.is_some_and(StopEvent::is_set) {
                    break;
                }
                match trash_displaced_item(
                    gp_client,
                    &target.dedup_key,
                    &target.pid,
                    &target.uid,
                    context,
                    stop_event,
                ) {
                    Ok(true) => trashed_keys.push(target.dedup_key.clone()),
                    Ok(false) => {}
                    Err(auth_err) => return (trashed_keys, Some(auth_err)),
                }
            }
            (trashed_keys, None)
        }
    }
}

/// Move displaced photos to Google Photos trash, settling pending DB rows only when remote trash resolves.
pub fn trash_displaced_targets(
    gp_client: &GPhotosClient,
    db: &SyncDatabase,
    targets: &[TrashTarget],
    context: &str,
    note: &str,
    stop_event: Option<&StopEvent>,
) -> Result<usize, SyncError> {
    if targets.is_empty() || stop_event.is_some_and(StopEvent::is_set) {
        return Ok(0);
    }

    let mut unique_targets: Vec<&TrashTarget> = Vec::new();
    let mut shared_keys: Vec<String> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();
    for item in targets {
        if item.dedup_key.is_empty() || !seen_keys.insert(item.dedup_key.clone()) {
            continue;
        }
        match db.photos.library_item_use(&item.dedup_key)? {
            LibraryItemUse::Uploaded => shared_keys.push(item.dedup_key.clone()),
            // Do not settle or trash while an upload may still need this item.
            LibraryItemUse::Pending => {}
            LibraryItemUse::Unreferenced => unique_targets.push(item),
        }
    }

    let (trashed_keys, auth_err) =
        execute_remote_trash_batch(gp_client, &unique_targets, context, stop_event);

    let mut settled_keys = Vec::with_capacity(trashed_keys.len() + shared_keys.len());
    settled_keys.extend(trashed_keys.iter().cloned());
    settled_keys.extend(shared_keys);

    let mut note_map: HashMap<String, String> = HashMap::with_capacity(trashed_keys.len());
    for key in &trashed_keys {
        note_map.insert(key.clone(), note.to_owned());
    }
    if !settled_keys.is_empty() || !note_map.is_empty() {
        db.photos
            .finalize_displaced_trash(&note_map, &settled_keys)?;
    }
    if let Some(err) = auth_err {
        return Err(err);
    }
    Ok(trashed_keys.len())
}

/// Retire displaced photos locally and either trash remotely or enqueue on `PostBatchWorker`.
pub fn retire_displaced_items(
    gp_client: &GPhotosClient,
    db: &SyncDatabase,
    displaced_items: &[DisplacedPhoto],
    album_name: &str,
    hash_index: Option<&AlbumHashIndex>,
    post_batch: Option<&PostBatchWorker>,
    stop_event: Option<&StopEvent>,
    allow_remote_trash: bool,
) -> Result<(), SyncError> {
    retire_displaced_items_for_owners(
        gp_client,
        db,
        displaced_items,
        BatchOwners {
            album: album_name,
            selected_uids: None,
        },
        hash_index,
        post_batch,
        stop_event,
        allow_remote_trash,
    )
}

pub(crate) fn retire_displaced_items_for_owners(
    gp_client: &GPhotosClient,
    db: &SyncDatabase,
    displaced_items: &[DisplacedPhoto],
    owners: BatchOwners<'_>,
    hash_index: Option<&AlbumHashIndex>,
    post_batch: Option<&PostBatchWorker>,
    stop_event: Option<&StopEvent>,
    allow_remote_trash: bool,
) -> Result<(), SyncError> {
    let album_name = owners.album;
    if displaced_items.is_empty() {
        return Ok(());
    }

    let allowed = owners.displaced_owners(db, displaced_items.iter())?;
    let replaced_note = format!("Replaced by higher-quality duplicate in {album_name}");
    let pending_note = format!("{DISPLACED_TRASH_PENDING_PREFIX}{replaced_note}");
    let mut pending_pairs = Vec::new();
    let mut settled_pairs = Vec::new();
    let mut trash_targets = Vec::new();
    for item in displaced_items {
        if allowed
            .as_ref()
            .is_some_and(|uids| !uids.contains(item.uid.as_str()))
        {
            continue;
        }
        // A PID may appear under multiple UIDs. Only release this exact owner's hash.
        if let Some(index) = hash_index {
            index.unregister(&item.pid, Some(&item.uid));
        }
        let pair = (item.uid.as_str(), item.pid.as_str());
        if item.dedup_key.is_empty() {
            settled_pairs.push(pair);
        } else {
            pending_pairs.push(pair);
            trash_targets.push(TrashTarget {
                uid: item.uid.clone(),
                pid: item.pid.clone(),
                dedup_key: item.dedup_key.clone(),
            });
        }
    }
    if !pending_pairs.is_empty() {
        db.photos
            .mark_replaced_batch(&pending_pairs, &pending_note)?;
    }
    if !settled_pairs.is_empty() {
        db.photos
            .mark_replaced_batch(&settled_pairs, &replaced_note)?;
    }
    if !allow_remote_trash || trash_targets.is_empty() {
        return Ok(());
    }

    owners.retain_owned_keys(db, gp_client, &mut trash_targets, |target| {
        &target.dedup_key
    })?;
    if trash_targets.is_empty() {
        return Ok(());
    }
    if let Some(worker) = post_batch {
        worker.submit_displaced_trash(album_name, trash_targets);
        return Ok(());
    }
    let context = format!("displaced in {album_name}");
    let note = format!("Displaced in {album_name}");
    trash_displaced_targets(gp_client, db, &trash_targets, &context, &note, stop_event)?;
    Ok(())
}

/// Inputs for re-uploading byte-identical displacement winners.
#[derive(Debug)]
pub struct IdenticalReplacementInput<'a> {
    pub uid: &'a str,
    pub album_name: &'a str,
    pub threads: usize,
    pub matched: &'a [CandidateResult],
}

/// One planned mutated re-upload, aligned by index with its `UploadItem`.
struct ReuploadTarget<'a> {
    record_idx: usize,
    uid: &'a str,
    displaced: Vec<&'a DisplacedPhoto>,
}

fn plan_identical_reuploads<'a>(
    input: &IdenticalReplacementInput<'a>,
    selected_uids: Option<&HashSet<&str>>,
    records: &mut [PhotoRecord],
) -> (
    Vec<DisplacedPhoto>,
    Vec<ReuploadTarget<'a>>,
    Vec<UploadItem>,
) {
    let mut deferred_displaced = Vec::new();
    let mut targets: Vec<ReuploadTarget<'a>> = Vec::new();
    let mut reupload_items = Vec::new();

    let candidates_by_name: HashMap<&str, &CandidateResult> = input
        .matched
        .iter()
        .filter(|r| !r.displaced.is_empty())
        .filter_map(|r| r.filename.as_deref().map(|fname| (fname, r)))
        .collect();
    for (idx, rec) in records.iter_mut().enumerate() {
        if rec.status != PhotoStatus::Uploaded {
            continue;
        }
        let Some(fname) = rec.filename.as_deref() else {
            continue;
        };
        let Some(candidate) = candidates_by_name.get(fname) else {
            continue;
        };
        let Some(new_mk) = rec.media_key.as_deref().filter(|k| !k.is_empty()) else {
            continue;
        };
        let displaced: Vec<_> = candidate
            .displaced
            .iter()
            .filter(|photo| selected_uids.is_none_or(|uids| uids.contains(photo.uid.as_str())))
            .collect();
        if !displaced.iter().any(|photo| photo.media_key == new_mk) {
            deferred_displaced.extend(displaced.into_iter().cloned());
            continue;
        }
        let Some(mut item) = upload_item(candidate) else {
            continue;
        };
        let Some(mutated) = mutate_image_for_fresh_upload(&item.data) else {
            log_info(
                "dedup.retire",
                None,
                &[],
                &format!(
                    "Winner {fname} shares remote media_key with displaced copy and format cannot be mutated; keeping existing item."
                ),
            );
            continue;
        };
        log_debug(
            "dedup.retire",
            None,
            &[],
            &format!(
                "Re-uploading mutated copy for {fname} to separate media_key from displaced duplicate."
            ),
        );
        item.hash_value = Some(calculate_sha1_hash(&mutated).0);
        item.data = Arc::from(mutated);
        let uid = if candidate.cand.uid.is_empty() {
            input.uid
        } else {
            candidate.cand.uid.as_str()
        };
        targets.push(ReuploadTarget {
            record_idx: idx,
            uid,
            displaced,
        });
        // Grouped settlement must never restore the displaced copy's keys.
        rec.status = PhotoStatus::Pending;
        rec.media_key = None;
        rec.dedup_key = Some(item.dedup_key());
        rec.caption_status = CaptionStatus::Pending;
        rec.last_error = None;
        reupload_items.push(item);
    }

    (deferred_displaced, targets, reupload_items)
}

/// Release the failed winner without discarding its hash checkpoint.
fn mark_winner_failed(
    rec: &mut PhotoRecord,
    hash_index: Option<&AlbumHashIndex>,
    uid: &str,
    stats: &mut SyncStats,
    detail: &str,
) {
    rec.last_error = Some(detail.to_owned());
    stats.uploaded = stats.uploaded.saturating_sub(1);
    stats.failed += 1;
    if let Some(index) = hash_index {
        index.unregister(&rec.pid, Some(uid));
    }
}

/// Handle edge case where a displaced photo was byte-identical (same `media_key`) to the replacement.
///
/// Mutates the payload with an inert metadata marker and re-uploads so the winner gets a fresh
/// `media_key`/`dedup_key`, returning only displaced copies that are safe to retire after DB commit.
/// The shared lifecycle helper checkpoints the mutated SHA-1 before the remote commit and the
/// confirmed keys before attach; ambiguous errors never discard that intent in memory either.
pub fn replace_identical_items(
    committer: &BatchCommitter<'_>,
    input: &IdenticalReplacementInput<'_>,
    records: &mut [PhotoRecord],
    stats: &mut SyncStats,
) -> Result<Vec<DisplacedPhoto>, SyncError> {
    let allowed = committer.owners(input.album_name).displaced_owners(
        committer.db,
        input
            .matched
            .iter()
            .flat_map(|candidate| &candidate.displaced),
    )?;
    let (mut deferred_displaced, targets, reupload_items) =
        plan_identical_reuploads(input, allowed.as_ref(), records);
    if targets.is_empty() {
        return Ok(deferred_displaced);
    }

    let outcome = match upload_to_library_with_checkpoints(
        committer.db,
        committer.gp_client,
        &[AlbumGroup::new(input.album_name, input.uid, input.matched)],
        LibraryUploadRequest {
            items: &reupload_items,
            threads: input.threads.max(1),
            max_upload_attempts: 2,
            batch: 0,
            stop_event: committer.stop_event,
            staged: None,
        },
    ) {
        Ok(outcome) => outcome,
        Err(err @ (SyncError::GoogleAuthExpired(_) | SyncError::GPhotos(_))) => {
            let detail = err.to_string();
            for target in &targets {
                mark_winner_failed(
                    &mut records[target.record_idx],
                    committer.hash_index,
                    target.uid,
                    stats,
                    &detail,
                );
            }
            if err.is_google_auth_expired() {
                return Err(err);
            }
            return Ok(deferred_displaced);
        }
        // DB/validation errors propagate; DB checkpoints (if any) stand.
        Err(err) => return Err(err),
    };

    let attach_result = attach_album(
        committer,
        input.album_name,
        0,
        &reupload_items,
        &outcome.result,
    );
    if let Err(source) = &attach_result {
        log_attach_pending(&outcome.result, input.album_name, &source.to_string());
        AlbumGroup::new(input.album_name, input.uid, input.matched).record_attach_failure(
            committer.db,
            &reupload_items,
            &outcome.result,
            committer.stop_event,
            source,
        )?;
    }

    for (target, item) in targets.iter().zip(&reupload_items) {
        let rec = &mut records[target.record_idx];
        let fname = item.filename.as_str();
        if let Some(note) = outcome.trashed_filenames.get(fname) {
            rec.status = PhotoStatus::Trashed;
            rec.last_error.clone_from(note);
            stats.uploaded = stats.uploaded.saturating_sub(1);
            if let Some(index) = committer.hash_index {
                index.unregister(&rec.pid, Some(target.uid));
            }
        } else if let Some(new_mk) = outcome.result.media_keys.get(fname) {
            rec.media_key = Some(new_mk.clone());
            if !attach_result
                .as_ref()
                .is_ok_and(|res| res.media_keys.contains_key(fname))
            {
                rec.last_error = Some(ATTACH_PENDING_ERROR.to_owned());
                stats.uploaded = stats.uploaded.saturating_sub(1);
                continue;
            }
            rec.status = PhotoStatus::Uploaded;
            if item.caption.is_some() {
                rec.caption_status = CaptionStatus::Applied;
            }
            for &d in &target.displaced {
                if d.media_key != *new_mk && rec.dedup_key.as_ref() != Some(&d.dedup_key) {
                    deferred_displaced.push(d.clone());
                }
            }
        } else {
            let detail = outcome
                .result
                .item_errors
                .get(fname)
                .map_or("mutated re-upload returned no media_key", String::as_str);
            mark_winner_failed(rec, committer.hash_index, target.uid, stats, detail);
        }
    }

    if let Err(source) = attach_result {
        split_non_auth_rpc(source)?;
    }
    Ok(deferred_displaced)
}
