use std::collections::{HashMap, HashSet};
use std::time::Instant;

use w2g_core::logging::{LogFieldValue, log_debug, log_info, log_warn};
use w2g_core::models::{CaptionStatus, PhotoStatus};
use w2g_db::records::PhotoRecord;
use w2g_gphotos::uploader::UploadResult;
use w2g_media::phash_index::Reservation;

use super::prepare::{internal_album_input, release_reservation_for_pid};
use super::{
    BatchCommitter, CommitAlbumBatchInput, InternalBatchInput, InternalCommitOutput,
    PreparedFullUpload, UidUploadFailCounts,
};
use crate::commit::attach::maybe_auto_split_album;
use crate::commit::metadata::{apply_metadata_entries, metadata_entries, report_missing_captions};
use crate::commit::records::{
    CollectedBatchRecords, GroupedUidCommit, PartitionedOutcome, build_grouped_uid_commits,
    collect_records, collect_uid_upload_fail_counts, persist_grouped_commits, resolve_cand_uid,
};
use crate::dedup::retire::{
    IdenticalReplacementInput, replace_identical_items, retire_displaced_items_for_owners,
};
use crate::error::SyncError;
use crate::models::{CandidateResult, DisplacedPhoto, SyncStats};

fn dispatch_uid_metadata(
    committer: &BatchCommitter<'_>,
    input: &InternalBatchInput<'_>,
    uid: &str,
    uid_batch: usize,
    uid_matched: &[CandidateResult],
    uid_records: &[PhotoRecord],
) -> usize {
    if !committer.curate_metadata {
        return uid_records
            .iter()
            .filter(|rec| rec.status == PhotoStatus::Uploaded)
            .count();
    }
    let mut uploaded_filenames = HashSet::new();
    let mut dedup_keys_by_filename = HashMap::new();
    let mut applied_caption_pids = HashSet::new();
    let mut committed_uploaded = 0usize;
    let mut missing_caption_pids = Vec::new();

    for rec in uid_records {
        if rec.status == PhotoStatus::Uploaded {
            committed_uploaded += 1;
            if rec.caption_status == CaptionStatus::Applied {
                applied_caption_pids.insert(rec.pid.clone());
            } else {
                missing_caption_pids.push(rec.pid.clone());
            }
            if let Some(ref fname) = rec.filename {
                uploaded_filenames.insert(fname.clone());
                if let Some(ref dk) = rec.dedup_key {
                    dedup_keys_by_filename.insert(fname.clone(), dk.clone());
                }
            }
        }
    }

    let mut metadata_photos = metadata_entries(
        uid_matched,
        &uploaded_filenames,
        &dedup_keys_by_filename,
        &applied_caption_pids,
    );
    // Other albums have not necessarily been verified. Their shared captions
    // and favorites remain durable for the owner-checked startup pass.
    if let Err(err) = committer.owners(input.album_name).retain_owned_keys(
        committer.db,
        committer.gp_client,
        &mut metadata_photos,
        |entry| &entry.dedup_key,
    ) {
        log_warn(
            "commit.batch",
            None,
            &[],
            &format!("Deferring metadata: cannot check library owners: {err}"),
        );
        return committed_uploaded;
    }
    if let Some(worker) = committer.post_batch {
        if !metadata_photos.is_empty() {
            worker.submit_metadata(
                uid.to_owned(),
                input.album_name.to_owned(),
                uid_batch,
                metadata_photos,
                input.favorite_min_score,
            );
        } else if !missing_caption_pids.is_empty() {
            report_missing_captions(
                committer.db,
                uid,
                input.album_name,
                uid_batch,
                &missing_caption_pids,
            );
        }
    } else {
        let (captions_applied, favorites_marked) = apply_metadata_entries(
            committer.gp_client,
            committer.db,
            uid,
            &metadata_photos,
            input.favorite_min_score,
            input.threads,
            committer.stop_event,
        );
        if captions_applied > 0 || favorites_marked > 0 {
            log_debug(
                "commit.batch",
                None,
                &[],
                &format!(
                    "Applied {captions_applied} caption(s) and {favorites_marked} favorite(s)."
                ),
            );
        }
        if !missing_caption_pids.is_empty() {
            report_missing_captions(
                committer.db,
                uid,
                input.album_name,
                uid_batch,
                &missing_caption_pids,
            );
        }
    }
    committed_uploaded
}

fn finalize_batch_metadata_and_logs(
    committer: &BatchCommitter<'_>,
    input: &InternalBatchInput<'_>,
    matched: &[CandidateResult],
    grouped: &[GroupedUidCommit],
    batches_by_uid: &HashMap<String, i64>,
) -> usize {
    let mut committed_uploaded = 0usize;
    let mut total_records = 0usize;
    for group in grouped {
        total_records += group.photos.len();
        let uid_matched: Vec<CandidateResult> = matched
            .iter()
            .filter(|r| resolve_cand_uid(r, input.fallback_uid) == group.uid)
            .cloned()
            .collect();
        let uid_batch = batches_by_uid
            .get(&group.uid)
            .and_then(|&b| usize::try_from(b.max(0)).ok())
            .unwrap_or(input.batch_num);
        committed_uploaded += dispatch_uid_metadata(
            committer,
            input,
            &group.uid,
            uid_batch,
            &uid_matched,
            &group.photos,
        );
    }

    if committed_uploaded > 0 {
        log_info(
            "commit.batch",
            Some("batch_committed"),
            &[
                ("album", LogFieldValue::Str(input.album_name.to_owned())),
                ("batch", LogFieldValue::Int(input.batch_num as i64)),
                ("uploaded", LogFieldValue::Int(committed_uploaded as i64)),
                ("uids", LogFieldValue::Int(grouped.len() as i64)),
            ],
            &format!(
                "Batch {}: committed {committed_uploaded} uploaded photo(s) across {} UID(s) to '{}'.",
                input.batch_num,
                grouped.len(),
                input.album_name
            ),
        );
    } else {
        log_debug(
            "commit.batch",
            Some("batch_recorded"),
            &[
                ("album", LogFieldValue::Str(input.album_name.to_owned())),
                ("batch", LogFieldValue::Int(input.batch_num as i64)),
            ],
            &format!(
                "Batch {}: recorded {total_records} non-upload item(s).",
                input.batch_num
            ),
        );
    }
    committed_uploaded
}

/// Auth-expired retire failures abort; other failures only warn (the
/// displaced rows keep their pending-trash note and retry on a later run).
fn handle_retire_result(
    retire_res: Result<(), SyncError>,
    album_name: &str,
) -> Result<(), SyncError> {
    match retire_res {
        Ok(()) => Ok(()),
        Err(err) if err.is_google_auth_expired() => Err(err),
        Err(err) => {
            log_warn(
                "commit.batch",
                Some("retire_displaced_failed"),
                &[
                    ("album", LogFieldValue::Str(album_name.to_owned())),
                    ("error", LogFieldValue::Str(err.to_string())),
                ],
                &format!(
                    "Retiring displaced duplicates for '{album_name}' failed after persist (displaced rows retry later): {err}"
                ),
            );
            Ok(())
        }
    }
}

fn resolve_safe_to_retire(
    committer: &BatchCommitter<'_>,
    input: &InternalBatchInput<'_>,
    matched: &[CandidateResult],
    mut collected: CollectedBatchRecords,
    stats: &mut SyncStats,
) -> Result<(Vec<DisplacedPhoto>, CollectedBatchRecords), SyncError> {
    if !matched.iter().any(|r| !r.displaced.is_empty()) {
        return Ok((Vec::new(), collected));
    }
    match replace_identical_items(
        committer,
        &IdenticalReplacementInput {
            uid: input.fallback_uid,
            album_name: input.album_name,
            threads: input.threads,
            matched,
        },
        &mut collected.records,
        stats,
    ) {
        Ok(safe) => Ok((safe, collected)),
        Err(err) => {
            // Persist grouped only on auth (records already hold their checkpointed
            // pending state); other errors leave DB checkpoints untouched.
            if err.is_google_auth_expired() {
                let grouped = build_grouped_uid_commits(input, collected);
                if let Err(persist_err) =
                    persist_grouped_commits(committer.db, input.album_name, &grouped)
                {
                    let mut persisted_keys: Vec<&str> = grouped
                        .iter()
                        .flat_map(|g| g.photos.iter())
                        .filter_map(|rec| rec.media_key.as_deref())
                        .collect();
                    persisted_keys.sort_unstable();
                    log_warn(
                        "commit.batch",
                        Some("attach_pending_persist_failed"),
                        &[
                            ("album", LogFieldValue::Str(input.album_name.to_owned())),
                            ("batch", LogFieldValue::Int(input.batch_num as i64)),
                            ("media_keys", LogFieldValue::Str(persisted_keys.join(","))),
                            (
                                "error",
                                LogFieldValue::Str(format!("{err}; persist failed: {persist_err}")),
                            ),
                        ],
                        "Could not persist batch records after a failed identical replacement; committed media keys were logged for manual recovery.",
                    );
                }
            }
            Err(err)
        }
    }
}

/// Post-upload half of a batch commit: collect/resolve records, persist,
/// retire displaced duplicates, commit reservations, finalize metadata/logs.
/// Runs on the settler thread in group order (see `commit_batch_internal`).
pub(super) fn finish_commit_batch(
    committer: &BatchCommitter<'_>,
    input: &InternalBatchInput<'_>,
    matched: &[CandidateResult],
    non_upload: &[CandidateResult],
    upload_res: &UploadResult,
    upload_attach_ms: i64,
    stats: &mut SyncStats,
    reservations: &mut [Reservation],
) -> Result<InternalCommitOutput, SyncError> {
    let mut phase_last = Instant::now();
    let collected = collect_records(
        committer,
        PartitionedOutcome {
            fallback_uid: input.fallback_uid,
            force_upload: input.force_upload,
            matched,
            non_upload,
            upload_res,
        },
        stats,
        reservations,
    );

    let (safe_to_retire, collected) =
        resolve_safe_to_retire(committer, input, matched, collected, stats)?;

    let collect_ms = phase_last.elapsed().as_millis() as i64;
    phase_last = Instant::now();
    let grouped = build_grouped_uid_commits(input, collected);
    let uid_counts = collect_uid_upload_fail_counts(&grouped);
    let committed_batches = persist_grouped_commits(committer.db, input.album_name, &grouped)?;
    stats.batches_synced += 1;
    let persist_ms = phase_last.elapsed().as_millis() as i64;
    phase_last = Instant::now();

    // Retire (including its DB finalize) runs BEFORE reservations commit:
    // committing a reservation is what wakes same-uid waiters, and they must
    // observe the displaced photo already finalized. A non-auth retire
    // failure is handled after reservations so it cannot skip metadata or
    // misreport uploaded items (see handle_retire_result).
    let retire_res = if safe_to_retire.is_empty() {
        Ok(())
    } else {
        retire_displaced_items_for_owners(
            committer.gp_client,
            committer.db,
            &safe_to_retire,
            committer.owners(input.album_name),
            committer.hash_index,
            committer.post_batch,
            committer.stop_event,
            committer.trash_displaced_duplicates,
        )
    };

    let uploaded_pids: HashSet<&str> = grouped
        .iter()
        .flat_map(|g| g.photos.iter())
        .filter(|rec| rec.status == PhotoStatus::Uploaded)
        .map(|rec| rec.pid.as_str())
        .collect();
    for res in reservations.iter_mut() {
        if uploaded_pids.contains(res.pid()) {
            res.commit();
        }
    }
    handle_retire_result(retire_res, input.album_name)?;

    let batches_by_uid: HashMap<String, i64> = committed_batches.iter().cloned().collect();
    let committed_uploaded =
        finalize_batch_metadata_and_logs(committer, input, matched, &grouped, &batches_by_uid);

    if matched
        .iter()
        .any(|result| uploaded_pids.contains(result.cand.pid.as_str()))
    {
        maybe_auto_split_album(committer, input.album_name, &[])?;
    }

    log_info(
        "commit.batch",
        Some("batch_phase_timing"),
        &[
            ("album", LogFieldValue::Str(input.album_name.to_owned())),
            ("batch", LogFieldValue::Int(input.batch_num as i64)),
            ("items", LogFieldValue::from(matched.len())),
            ("upload_attach_ms", LogFieldValue::Int(upload_attach_ms)),
            ("collect_ms", LogFieldValue::Int(collect_ms)),
            ("persist_ms", LogFieldValue::Int(persist_ms)),
            (
                "post_persist_ms",
                LogFieldValue::Int(phase_last.elapsed().as_millis() as i64),
            ),
        ],
        &format!(
            "Batch phase timing for '{}' batch {}: upload/attach {}ms, collect {}ms, persist {}ms.",
            input.album_name, input.batch_num, upload_attach_ms, collect_ms, persist_ms
        ),
    );

    Ok(InternalCommitOutput {
        committed_uploaded,
        committed_batches,
        uid_counts,
    })
}

fn log_trashed_after_prep(
    committer: &BatchCommitter<'_>,
    input: &InternalBatchInput<'_>,
    prep: &PreparedFullUpload,
) {
    if prep.upload_items.is_empty() {
        return;
    }
    if prep.upload_dedup_keys.is_empty() {
        return;
    }
    let refs: Vec<&str> = prep.upload_dedup_keys.iter().map(String::as_str).collect();
    match committer.db.photos.trashed_notes_for_dedup_keys(&refs) {
        Ok(notes) if !notes.is_empty() => {
            log_warn(
                "commit.batch",
                Some("batch_trashed_after_prep"),
                &[
                    ("album", LogFieldValue::Str(input.album_name.to_owned())),
                    ("count", LogFieldValue::Int(notes.len() as i64)),
                ],
                &format!(
                    "{} photo(s) in '{}' became trashed after upload preparation but before settle; the worker RPC already uploaded them.",
                    notes.len(),
                    input.album_name
                ),
            );
        }
        Ok(_) => {}
        Err(err) => {
            log_warn(
                "commit.batch",
                Some("batch_trashed_after_prep_check_failed"),
                &[
                    ("album", LogFieldValue::Str(input.album_name.to_owned())),
                    ("error", LogFieldValue::Str(err.to_string())),
                ],
                &format!(
                    "Could not re-check trashed keys after upload preparation for '{}'.",
                    input.album_name
                ),
            );
        }
    }
}

/// Settler half of the split path: release deferred trashed reservations in
/// order, then collect/resolve/persist/retire/finalize like the inline path.
pub(crate) fn finish_prepared_album_batch(
    committer: &BatchCommitter<'_>,
    input: &CommitAlbumBatchInput<'_>,
    prep: &PreparedFullUpload,
    upload_res: &UploadResult,
    upload_attach_ms: i64,
    stats: &mut SyncStats,
    reservations: &mut [Reservation],
) -> Result<(usize, UidUploadFailCounts), SyncError> {
    let internal = internal_album_input(input);
    for pid in &prep.trashed_pids {
        release_reservation_for_pid(reservations, pid);
    }
    log_trashed_after_prep(committer, &internal, prep);
    let out = finish_commit_batch(
        committer,
        &internal,
        &prep.matched,
        &prep.non_upload,
        upload_res,
        upload_attach_ms,
        stats,
        reservations,
    )?;
    Ok((out.committed_uploaded, out.uid_counts))
}
