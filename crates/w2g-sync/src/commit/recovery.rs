//! Isolate stale album-attach keys after HTTP 404 without replaying a fresh commit.

use std::collections::HashSet;

use w2g_core::constants::ATTACH_PENDING_ERROR;
use w2g_core::logging::{LogFieldValue, log_warn};
use w2g_core::models::PhotoStatus;
use w2g_db::UploadCheckpoint;
use w2g_gphotos::dedup::dedup_key_to_sha1_bytes;
use w2g_gphotos::error::{RpcError, google_http_status, is_auth_failure};
use w2g_gphotos::uploader::{LibraryUploadRequest, UploadItem, UploadResult};
use w2g_media::phash_index::Reservation;

use super::attach::{committed_media_keys, log_attach_pending};
use super::batch::{
    BatchCommitter, InternalBatchInput, exclude_checkpointed_trash, filter_already_trashed_matched,
};
use super::lifecycle::{
    AlbumGroup, attach_album, merge_upload_result, upload_to_library_with_checkpoints,
};
use super::records::{photo_record_from_result, resolve_cand_uid};
use crate::error::SyncError;
use crate::models::CandidateResult;

enum HashRecovery {
    Missing,
    Deferred(&'static str),
}

/// A readable album does not prove a media object is gone. Probe the
/// *persisted* content identity, not newly downloaded bytes. An unknown
/// answer defers only this item without clearing or replaying its upload.
fn probe_recovered_key(
    committer: &BatchCommitter<'_>,
    input: &InternalBatchInput<'_>,
    item: &UploadItem,
    library: &UploadResult,
) -> Result<HashRecovery, SyncError> {
    let stored = library.dedup_keys.get(&item.filename);
    let Some(hash) = stored.and_then(|key| dedup_key_to_sha1_bytes(key)) else {
        return Ok(HashRecovery::Deferred(
            "Album attachment returned HTTP 404 and the saved content hash is invalid",
        ));
    };
    let found = match committer.gp_client.api.find_remote_media_by_hash(&hash) {
        Ok(None) => return Ok(HashRecovery::Missing),
        Ok(Some(key)) => key,
        Err(err) if is_auth_failure(&err) => return Err(SyncError::from_gphotos(err)),
        Err(
            RpcError::Transport { .. }
            | RpcError::WireDecode(_)
            | RpcError::HttpStatus {
                status: 404 | 408 | 429 | 500..=599,
                ..
            },
        ) => {
            return Ok(HashRecovery::Deferred(
                "Album attachment returned HTTP 404; the saved content hash could not be verified",
            ));
        }
        Err(err) => return Err(SyncError::from_gphotos(err)),
    };
    if !found.is_empty() && library.media_keys.get(&item.filename) != Some(&found) {
        // The service knows this same payload under a different ID. Checkpoint
        // it without rewriting the original hash; normal recovery attaches it
        // after repeating the destination and trash checks.
        let candidate = input
            .results
            .iter()
            .find(|result| result.filename.as_deref() == Some(item.filename.as_str()))
            .ok_or_else(|| SyncError::InvalidInput("Missing recovery candidate".into()))?;
        committer.db.photos.checkpoint_uploads(&[UploadCheckpoint {
            album_name: input.album_name,
            uid: resolve_cand_uid(candidate, input.fallback_uid),
            photo: photo_record_from_result(
                candidate,
                PhotoStatus::Pending,
                Some(found),
                stored.cloned(),
                Some(ATTACH_PENDING_ERROR.to_owned()),
                false,
            ),
        }])?;
    }
    Ok(HashRecovery::Deferred(
        "Album attachment returned HTTP 404; the saved content hash did not confirm absence",
    ))
}

/// A 404 for a fresh key must not trigger another forced upload.
fn isolate_dead_items(
    committer: &BatchCommitter<'_>,
    input: &InternalBatchInput<'_>,
    items: &[UploadItem],
    fresh: &[UploadItem],
    library: &UploadResult,
    merged: &mut UploadResult,
) -> Result<Vec<UploadItem>, SyncError> {
    let mut dead = Vec::new();
    for item in items {
        if !library.media_keys.contains_key(&item.filename) {
            continue;
        }
        let recovered = !fresh.iter().any(|new| new.filename == item.filename);
        if !recovered || library.media_keys.len() > 1 {
            match attach_album(
                committer,
                input.album_name,
                input.batch_num,
                std::slice::from_ref(item),
                library,
            ) {
                Ok(res) => {
                    merge_upload_result(merged, res);
                    continue;
                }
                Err(err) if recovered && google_http_status(&err) == Some(404) => {}
                Err(err) => {
                    log_attach_pending(library, input.album_name, &err.to_string());
                    return Err(input.attach_error(
                        committer,
                        std::slice::from_ref(item),
                        library,
                        err,
                    ));
                }
            }
        }
        match probe_recovered_key(committer, input, item, library)? {
            HashRecovery::Missing => dead.push(item.clone()),
            HashRecovery::Deferred(reason) => {
                merged
                    .item_errors
                    .insert(item.filename.clone(), reason.to_owned());
            }
        }
    }
    Ok(dead)
}

/// Clear only keys that returned 404 again. A missing commit reply still needs its hash.
fn clear_dead_keys(
    committer: &BatchCommitter<'_>,
    input: &InternalBatchInput<'_>,
    matched: &[CandidateResult],
    dead: &[UploadItem],
    merged: &mut UploadResult,
) -> Result<(), SyncError> {
    let note = "Google Photos returned HTTP 404 attaching media_key after forced re-upload";
    let names: HashSet<_> = dead.iter().map(|item| item.filename.as_str()).collect();
    let mut rows = Vec::with_capacity(dead.len());
    for candidate in matched {
        let Some(name) = candidate.filename.as_deref().filter(|n| names.contains(n)) else {
            continue;
        };
        merged.item_errors.insert(name.to_owned(), note.to_owned());
        rows.push(UploadCheckpoint {
            album_name: input.album_name,
            uid: resolve_cand_uid(candidate, input.fallback_uid),
            photo: photo_record_from_result(
                candidate,
                PhotoStatus::Pending,
                None,
                None,
                Some(note.to_owned()),
                false,
            ),
        });
    }
    committer.db.photos.checkpoint_uploads(&rows)?;
    log_warn(
        "commit.batch",
        Some("attach_pending_404_cleared"),
        &[
            ("album", LogFieldValue::from(input.album_name)),
            ("cleared", LogFieldValue::from(rows.len())),
        ],
        note,
    );
    Ok(())
}

pub(super) fn recover_attach_pending_404(
    committer: &BatchCommitter<'_>,
    input: &InternalBatchInput<'_>,
    matched: &mut Vec<CandidateResult>,
    non_upload: &mut Vec<CandidateResult>,
    reservations: &mut [Reservation],
    upload_items: &[UploadItem],
    fresh: &[UploadItem],
    library: &UploadResult,
) -> Result<UploadResult, SyncError> {
    // A concurrent search-and-trash may have settled items during attach retries.
    filter_already_trashed_matched(
        committer.db,
        input.album_name,
        matched,
        non_upload,
        reservations,
    )?;
    let names: HashSet<_> = matched
        .iter()
        .filter_map(|r| r.filename.as_deref())
        .collect();
    let items: Vec<_> = upload_items
        .iter()
        .filter(|item| names.contains(item.filename.as_str()))
        .cloned()
        .collect();
    log_warn(
        "commit.batch",
        Some("attach_pending_404_reupload"),
        &[
            ("album", LogFieldValue::from(input.album_name)),
            (
                "media_key",
                LogFieldValue::from(committed_media_keys(library)),
            ),
        ],
        "Album attach returned HTTP 404; isolating dead persisted keys.",
    );
    let mut merged = UploadResult {
        item_errors: library.item_errors.clone(),
        ..UploadResult::default()
    };
    let dead = isolate_dead_items(committer, input, &items, fresh, library, &mut merged)?;
    if dead.is_empty() {
        return Ok(merged);
    }
    let outcome = upload_to_library_with_checkpoints(
        committer.db,
        committer.gp_client,
        &[AlbumGroup::new(
            input.album_name,
            input.fallback_uid,
            matched,
        )],
        LibraryUploadRequest {
            items: &dead,
            threads: input.threads.max(1),
            max_upload_attempts: 2,
            batch: input.batch_num,
            force_upload: true,
            stop_event: committer.stop_event,
            staged: None,
        },
    )?;
    exclude_checkpointed_trash(matched, reservations, &outcome.trashed_filenames);
    let retried = outcome.result;
    match attach_album(
        committer,
        input.album_name,
        input.batch_num,
        &dead,
        &retried,
    ) {
        Ok(res) => merge_upload_result(&mut merged, res),
        Err(err) if google_http_status(&err) == Some(404) => {
            let stale = isolate_dead_items(committer, input, &dead, &[], &retried, &mut merged)?;
            merged.item_errors.extend(retried.item_errors);
            if !stale.is_empty() {
                clear_dead_keys(committer, input, matched, &stale, &mut merged)?;
            }
        }
        Err(err) => {
            log_attach_pending(&retried, input.album_name, &err.to_string());
            return Err(input.attach_error(committer, &dead, &retried, err));
        }
    }
    Ok(merged)
}
