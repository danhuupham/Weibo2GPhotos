//! Batch commit to Google Photos, DB persistence, and displacement repair.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::time::Instant;

use w2g_core::logging::{LogFieldValue, log_debug, log_info, log_warn};
use w2g_core::models::{CaptionStatus, PhotoStatus};
use w2g_core::shutdown::StopEvent;
use w2g_db::core::SyncDatabase;
use w2g_db::records::{PhotoRecord, PostRecord};
use w2g_gphotos::dedup::{calculate_sha1_hash, sha1_bytes_to_dedup_key};
use w2g_gphotos::error::{RpcError, google_http_status};
use w2g_gphotos::rpc::client::GPhotosClient;
use w2g_gphotos::uploader::{LibraryUploadRequest, StagedBatch, UploadItem, UploadResult};
use w2g_media::phash_index::{AlbumHashIndex, Reservation};

use crate::commit::metadata::{apply_metadata_entries, metadata_entries, report_missing_captions};
use crate::dedup::retire::{
    IdenticalReplacementInput, replace_identical_items, retire_displaced_items_for_owners,
};
use crate::error::SyncError;
use crate::models::{CandidateResult, DisplacedPhoto, ScreenOutcome, SyncStats};
use crate::post_batch::PostBatchWorker;

pub(crate) use super::attach::{
    DbAlbumStore, can_preattach_album, log_album_attach_pending, log_attach_pending,
    maybe_auto_split_album, upload_item_years,
};
use super::lifecycle::{
    AlbumGroup, LibraryCommitOutcome, attach_album, merge_upload_result, resolve_pending_recovery,
    upload_to_library_with_checkpoints,
};
pub use super::records::record_photo_failure;
use super::records::{
    CollectedBatchRecords, GroupedUidCommit, PartitionedOutcome, build_grouped_uid_commits,
    collect_records, collect_uid_upload_fail_counts, partition_results, persist_grouped_commits,
    resolve_cand_uid,
};
use super::recovery::recover_attach_pending_404;

/// Shared dependencies for committing a prepared batch.
pub struct BatchCommitter<'a> {
    pub gp_client: &'a GPhotosClient,
    pub db: &'a SyncDatabase,
    pub hash_index: Option<&'a AlbumHashIndex>,
    pub post_batch: Option<&'a PostBatchWorker>,
    pub stop_event: Option<&'a StopEvent>,
    pub trash_displaced_duplicates: bool,
    pub split_threshold: usize,
    pub curate_metadata: bool,
    /// Configured sources for this batch's logical album. `Some(&[])` grants no ownership.
    /// Standalone callers without a run plan retain their binding-run album check.
    pub selected_album_uids: Option<&'a [String]>,
}

#[derive(Clone, Copy)]
pub(crate) struct BatchOwners<'a> {
    pub album: &'a str,
    pub selected_uids: Option<&'a [String]>,
}

impl BatchOwners<'_> {
    /// Prepared displacement decisions may not widen the run, even if a UID has
    /// since moved to a different album. Look up each affected owner only once.
    pub(crate) fn displaced_owners<'a>(
        self,
        db: &SyncDatabase,
        displaced: impl Iterator<Item = &'a DisplacedPhoto>,
    ) -> Result<Option<HashSet<&'a str>>, SyncError> {
        let Some(selected) = self.selected_uids else {
            return Ok(None);
        };
        let uids: HashSet<_> = displaced.map(|photo| photo.uid.as_str()).collect();
        let mut allowed = HashSet::new();
        for uid in uids {
            if selected.iter().any(|selected| selected == uid)
                && db.albums.album_name_for_uid(uid)?.as_deref() == Some(self.album)
            {
                allowed.insert(uid);
            }
        }
        Ok(Some(allowed))
    }

    /// A library key, including any media-key aliases, may have several local owners.
    pub(crate) fn retain_owned_keys<T>(
        self,
        db: &SyncDatabase,
        gp: &GPhotosClient,
        entries: &mut Vec<T>,
        key: impl Fn(&T) -> &str,
    ) -> Result<(), SyncError> {
        if self.selected_uids.is_none() && !gp.has_album_binding_run() {
            return Ok(());
        }
        let keys = entries.iter().map(&key).collect();
        let owned = if let Some(uids) = self.selected_uids {
            let owners = uids.iter().map(|uid| (uid.as_str(), self.album)).collect();
            db.photos.dedup_keys_owned_by_scope(&keys, &owners)?
        } else {
            db.photos.dedup_keys_owned_by_album(&keys, self.album)?
        };
        entries.retain(|entry| owned.contains(key(entry)));
        Ok(())
    }
}

impl BatchCommitter<'_> {
    pub(crate) fn owners<'a>(&'a self, album: &'a str) -> BatchOwners<'a> {
        BatchOwners {
            album,
            selected_uids: self.selected_album_uids,
        }
    }
}

impl fmt::Debug for BatchCommitter<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BatchCommitter")
            .field("db_path", &self.db.db_path)
            .field("hash_index", &self.hash_index)
            .field("has_post_batch", &self.post_batch.is_some())
            .field("has_stop_event", &self.stop_event.is_some())
            .finish_non_exhaustive()
    }
}

/// Per-batch payload inputs passed to [`commit_batch`].
pub struct CommitBatchInput<'a> {
    pub uid: &'a str,
    pub album_name: &'a str,
    pub batch_num: usize,
    pub seen_posts: &'a [String],
    pub results: &'a [CandidateResult],
    pub post_records: &'a [PostRecord],
    pub threads: usize,
    pub force_upload: bool,
    pub staged: Option<&'a StagedBatch>,
    pub favorite_min_score: Option<f64>,
}

impl fmt::Debug for CommitBatchInput<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommitBatchInput")
            .field("uid", &self.uid)
            .field("album_name", &self.album_name)
            .field("batch_num", &self.batch_num)
            .field("seen_posts_len", &self.seen_posts.len())
            .field("results_len", &self.results.len())
            .field("post_records_len", &self.post_records.len())
            .field("threads", &self.threads)
            .field("force_upload", &self.force_upload)
            .field("has_staged", &self.staged.is_some())
            .field("favorite_min_score", &self.favorite_min_score)
            .finish()
    }
}

/// Album-scoped multi-UID batch payload passed to [`commit_album_batch`].
pub struct CommitAlbumBatchInput<'a> {
    pub album_name: &'a str,
    pub batch_num: usize,
    pub seen_posts: &'a [(String, String)],
    pub results: &'a [CandidateResult],
    pub threads: usize,
    pub force_upload: bool,
    pub staged: Option<&'a StagedBatch>,
    pub favorite_min_score: Option<f64>,
}

impl fmt::Debug for CommitAlbumBatchInput<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommitAlbumBatchInput")
            .field("album_name", &self.album_name)
            .field("batch_num", &self.batch_num)
            .field("seen_posts_len", &self.seen_posts.len())
            .field("results_len", &self.results.len())
            .field("threads", &self.threads)
            .field("force_upload", &self.force_upload)
            .field("has_staged", &self.staged.is_some())
            .field("favorite_min_score", &self.favorite_min_score)
            .finish()
    }
}

/// Build Google Photos [`UploadItem`]s for matched candidates with in-memory bytes.
#[must_use]
pub fn collect_upload_items(results: &[CandidateResult]) -> Vec<UploadItem> {
    results.iter().filter_map(upload_item).collect()
}

pub(crate) fn upload_item(r: &CandidateResult) -> Option<UploadItem> {
    if r.status != ScreenOutcome::Matched {
        return None;
    }
    Some(UploadItem {
        filename: r.filename.clone()?,
        data: Arc::clone(r.data.as_ref()?),
        timestamp: r
            .cand
            .created_at
            .map(w2g_core::datetime::ArchiveTimestamp::timestamp),
        hash_value: r.sha1.clone(),
        caption: r.cand.caption.clone(),
    })
}

pub(super) struct InternalBatchInput<'a> {
    pub(super) fallback_uid: &'a str,
    pub(super) album_name: &'a str,
    pub(super) batch_num: usize,
    pub(super) seen_posts: &'a [(String, String)],
    pub(super) results: &'a [CandidateResult],
    pub(super) post_records_by_uid: &'a [(&'a str, &'a [PostRecord])],
    pub(super) threads: usize,
    pub(super) force_upload: bool,
    pub(super) staged: Option<&'a StagedBatch>,
    pub(super) favorite_min_score: Option<f64>,
}

impl InternalBatchInput<'_> {
    pub(super) fn attach_error(
        &self,
        committer: &BatchCommitter<'_>,
        items: &[UploadItem],
        library: &UploadResult,
        err: RpcError,
    ) -> SyncError {
        AlbumGroup::new(self.album_name, self.fallback_uid, self.results)
            .record_attach_failure(committer.db, items, library, committer.stop_event, &err)
            .err()
            .unwrap_or_else(|| SyncError::from_gphotos(err))
    }
}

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

pub(crate) enum BatchUploadStage<'a> {
    FullUpload,
    Preuploaded(&'a UploadResult),
    Preattached(UploadResult),
    PreattachFailed(SyncError),
}

struct InternalCommitOutput {
    committed_uploaded: usize,
    committed_batches: Vec<(String, i64)>,
    uid_counts: UidUploadFailCounts,
}

/// Attach items a grouped library upload already committed. Confirmed keys
/// were checkpointed before preattach/attach by the shared lifecycle, so no
/// duplicate checkpoint is needed here.
fn attach_preuploaded_batch(
    committer: &BatchCommitter<'_>,
    input: &InternalBatchInput<'_>,
    upload_items: &[UploadItem],
    library_res: &UploadResult,
) -> Result<UploadResult, SyncError> {
    maybe_auto_split_album(
        committer,
        input.album_name,
        &upload_item_years(upload_items),
    )
    .and_then(|()| {
        attach_album(
            committer,
            input.album_name,
            input.batch_num,
            upload_items,
            library_res,
        )
        .map_err(|err| input.attach_error(committer, upload_items, library_res, err))
    })
    .inspect_err(|err| {
        log_album_attach_pending(
            input.results,
            library_res,
            input.album_name,
            &err.to_string(),
        );
    })
}

fn candidate_dedup_key(r: &CandidateResult) -> Option<(String, Option<Vec<u8>>)> {
    if let Some(sha1) = r.sha1.as_deref()
        && !sha1.is_empty()
    {
        return Some((sha1_bytes_to_dedup_key(sha1), None));
    }
    let data = r.data.as_deref()?;
    let (digest, _) = calculate_sha1_hash(data);
    let dk = sha1_bytes_to_dedup_key(&digest);
    Some((dk, Some(digest)))
}

fn release_reservation_for_pid(reservations: &mut [Reservation], pid: &str) {
    for res in reservations.iter_mut() {
        if res.pid() == pid {
            res.release();
        }
    }
}

/// Move already-trashed items to `non_upload`; the caller controls reservation release.
fn move_trashed_matched_to_non_upload(
    db: &SyncDatabase,
    album_name: &str,
    matched: &mut Vec<CandidateResult>,
    non_upload: &mut Vec<CandidateResult>,
) -> Result<(Vec<String>, Vec<String>), SyncError> {
    if matched.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let computed: Vec<Option<(String, Option<Vec<u8>>)>> =
        matched.iter().map(candidate_dedup_key).collect();
    let keys: Vec<&str> = computed
        .iter()
        .filter_map(|opt| opt.as_ref().map(|(dk, _)| dk.as_str()))
        .collect();
    let trashed_notes = db.photos.trashed_notes_for_dedup_keys(&keys)?;
    if trashed_notes.is_empty() {
        let remaining_keys = computed
            .into_iter()
            .filter_map(|opt| opt.map(|(dk, _)| dk))
            .collect();
        return Ok((Vec::new(), remaining_keys));
    }

    let mut kept = Vec::with_capacity(matched.len());
    let mut trashed_pids = Vec::new();
    let mut remaining_keys = Vec::new();
    for (mut cand, key_opt) in matched.drain(..).zip(computed) {
        let trashed_note = match key_opt.as_ref() {
            Some((dk, _)) => trashed_notes.get(dk),
            None => None,
        };
        if let Some(trash_note) = trashed_note {
            let fresh_digest = match key_opt {
                Some((_, fresh_digest)) => fresh_digest,
                None => None,
            };
            trashed_pids.push(cand.cand.pid.clone());
            cand.status = ScreenOutcome::Trashed;
            cand.error.clone_from(trash_note);
            if cand.sha1.is_none() {
                cand.sha1 = fresh_digest;
            }
            cand.data = None;
            cand.displaced.clear();
            non_upload.push(cand);
        } else {
            if let Some((dk, _)) = key_opt {
                remaining_keys.push(dk);
            }
            kept.push(cand);
        }
    }
    *matched = kept;
    if !trashed_pids.is_empty() {
        log_info(
            "commit.batch",
            Some("batch_skipped_already_trashed"),
            &[
                ("album", LogFieldValue::Str(album_name.to_owned())),
                ("trashed", LogFieldValue::Int(trashed_pids.len() as i64)),
            ],
            &format!(
                "Settled {} photo(s) in '{album_name}' as trashed before attach because their SHA-1 dedup key is already trashed in state.sqlite3.",
                trashed_pids.len()
            ),
        );
    }
    Ok((trashed_pids, remaining_keys))
}

pub(super) fn filter_already_trashed_matched(
    db: &SyncDatabase,
    album_name: &str,
    matched: &mut Vec<CandidateResult>,
    non_upload: &mut Vec<CandidateResult>,
    reservations: &mut [Reservation],
) -> Result<(), SyncError> {
    let (trashed_pids, _) =
        move_trashed_matched_to_non_upload(db, album_name, matched, non_upload)?;
    for pid in &trashed_pids {
        release_reservation_for_pid(reservations, pid);
    }
    Ok(())
}

/// Rows settled during a checkpoint are already terminal and must not be counted as failures.
pub(super) fn exclude_checkpointed_trash(
    matched: &mut Vec<CandidateResult>,
    reservations: &mut [Reservation],
    names: &HashMap<String, Option<String>>,
) {
    if names.is_empty() {
        return;
    }
    matched.retain(|r| {
        let trashed = r
            .filename
            .as_ref()
            .is_some_and(|name| names.contains_key(name));
        if trashed {
            release_reservation_for_pid(reservations, &r.cand.pid);
        }
        !trashed
    });
}

/// Attach recovered and newly committed items together, in original order.
fn full_upload_batch(
    committer: &BatchCommitter<'_>,
    input: &InternalBatchInput<'_>,
    matched: &mut Vec<CandidateResult>,
    non_upload: &mut Vec<CandidateResult>,
    reservations: &mut [Reservation],
    upload_items: &[UploadItem],
) -> Result<UploadResult, SyncError> {
    let group = AlbumGroup::new(input.album_name, input.fallback_uid, matched);
    let (
        LibraryCommitOutcome {
            result: mut recovered,
            mut trashed_filenames,
        },
        needs,
    ) = resolve_pending_recovery(committer, &group, upload_items)?;
    let has_recovered = !recovered.media_keys.is_empty();
    if !needs.is_empty() {
        let outcome = upload_to_library_with_checkpoints(
            committer.db,
            committer.gp_client,
            &[group],
            LibraryUploadRequest {
                items: &needs,
                threads: input.threads.max(1),
                max_upload_attempts: 2,
                batch: input.batch_num,
                force_upload: input.force_upload,
                stop_event: committer.stop_event,
                staged: input.staged,
            },
        )?;
        trashed_filenames.extend(outcome.trashed_filenames);
        merge_upload_result(&mut recovered, outcome.result);
    }
    exclude_checkpointed_trash(matched, reservations, &trashed_filenames);
    match attach_album(
        committer,
        input.album_name,
        input.batch_num,
        upload_items,
        &recovered,
    ) {
        Ok(res) => Ok(res),
        Err(err) if google_http_status(&err) == Some(404) && has_recovered => {
            recover_attach_pending_404(
                committer,
                input,
                matched,
                non_upload,
                reservations,
                upload_items,
                &needs,
                &recovered,
            )
        }
        Err(err) => {
            log_attach_pending(&recovered, input.album_name, &err.to_string());
            Err(input.attach_error(committer, upload_items, &recovered, err))
        }
    }
}

fn upload_or_attach_batch_items(
    committer: &BatchCommitter<'_>,
    input: &InternalBatchInput<'_>,
    matched: &mut Vec<CandidateResult>,
    non_upload: &mut Vec<CandidateResult>,
    reservations: &mut [Reservation],
    upload_items: &[UploadItem],
    stage: BatchUploadStage<'_>,
    split_before_upload: bool,
) -> Result<UploadResult, SyncError> {
    if upload_items.is_empty() {
        return Ok(UploadResult::default());
    }
    match stage {
        BatchUploadStage::Preattached(res) => Ok(res),
        BatchUploadStage::PreattachFailed(err) => Err(err),
        BatchUploadStage::Preuploaded(library_res) => {
            attach_preuploaded_batch(committer, input, upload_items, library_res)
        }
        BatchUploadStage::FullUpload => {
            if split_before_upload {
                maybe_auto_split_album(
                    committer,
                    input.album_name,
                    &upload_item_years(upload_items),
                )?;
            }
            full_upload_batch(
                committer,
                input,
                matched,
                non_upload,
                reservations,
                upload_items,
            )
        }
    }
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

fn commit_batch_internal(
    committer: &BatchCommitter<'_>,
    input: &InternalBatchInput<'_>,
    stage: BatchUploadStage<'_>,
    stats: &mut SyncStats,
    reservations: &mut [Reservation],
) -> Result<InternalCommitOutput, SyncError> {
    let phase_last = Instant::now();
    let (mut matched, mut non_upload) = partition_results(input.results);
    // Preattached results may already exclude a concurrently trashed item
    // (its key was settled trashed before preattach); filtering here moves
    // it to `non_upload` so it settles trashed instead of a false failure.
    if matches!(
        stage,
        BatchUploadStage::FullUpload
            | BatchUploadStage::Preuploaded(_)
            | BatchUploadStage::Preattached(_)
    ) {
        filter_already_trashed_matched(
            committer.db,
            input.album_name,
            &mut matched,
            &mut non_upload,
            reservations,
        )?;
    }
    let upload_items = collect_upload_items(&matched);
    let upload_res = upload_or_attach_batch_items(
        committer,
        input,
        &mut matched,
        &mut non_upload,
        reservations,
        &upload_items,
        stage,
        true,
    )?;
    let upload_attach_ms = phase_last.elapsed().as_millis() as i64;

    finish_commit_batch(
        committer,
        input,
        &matched,
        &non_upload,
        &upload_res,
        upload_attach_ms,
        stats,
        reservations,
    )
}

/// Post-upload half of a batch commit: collect/resolve records, persist,
/// retire displaced duplicates, commit reservations, finalize metadata/logs.
/// Runs on the settler thread in group order (see `commit_batch_internal`).
fn finish_commit_batch(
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

/// Upload matched candidates to `album_name`, repair displaced duplicates, and persist atomically.
pub fn commit_batch(
    committer: &BatchCommitter<'_>,
    input: &CommitBatchInput<'_>,
    stats: &mut SyncStats,
    reservations: &mut [Reservation],
) -> Result<(usize, i64), SyncError> {
    let seen_pairs: Vec<(String, String)> = input
        .seen_posts
        .iter()
        .map(|p| (input.uid.to_owned(), p.clone()))
        .collect();
    let post_records_by_uid = [(input.uid, input.post_records)];
    let out = commit_batch_internal(
        committer,
        &InternalBatchInput {
            fallback_uid: input.uid,
            album_name: input.album_name,
            batch_num: input.batch_num,
            seen_posts: &seen_pairs,
            results: input.results,
            post_records_by_uid: &post_records_by_uid,
            threads: input.threads,
            force_upload: input.force_upload,
            staged: input.staged,
            favorite_min_score: input.favorite_min_score,
        },
        BatchUploadStage::FullUpload,
        stats,
        reservations,
    )?;
    let next_batch = out
        .committed_batches
        .iter()
        .find(|(uid, _)| uid == input.uid)
        .map_or(input.batch_num as i64, |(_, b)| *b);
    Ok((out.committed_uploaded, next_batch))
}

pub(crate) type UidUploadFailCounts = HashMap<String, (u64, u64)>;

fn internal_album_input<'a>(input: &'a CommitAlbumBatchInput<'a>) -> InternalBatchInput<'a> {
    InternalBatchInput {
        fallback_uid: "",
        album_name: input.album_name,
        batch_num: input.batch_num,
        seen_posts: input.seen_posts,
        results: input.results,
        post_records_by_uid: &[],
        threads: input.threads,
        force_upload: input.force_upload,
        staged: input.staged,
        favorite_min_score: input.favorite_min_score,
    }
}

pub(crate) fn commit_album_batch_with_stage(
    committer: &BatchCommitter<'_>,
    input: &CommitAlbumBatchInput<'_>,
    stage: BatchUploadStage<'_>,
    stats: &mut SyncStats,
    reservations: &mut [Reservation],
) -> Result<(usize, UidUploadFailCounts), SyncError> {
    let internal = internal_album_input(input);
    let out = commit_batch_internal(committer, &internal, stage, stats, reservations)?;
    Ok((out.committed_uploaded, out.uid_counts))
}

/// Full-upload batch prepared for the split commit path: partition/filter
/// already ran (in seq order, off the settler); only the RPC phase remains
/// for a Phase A worker, then `finish_prepared_album_batch` on the settler.
pub struct PreparedFullUpload {
    pub(crate) matched: Vec<CandidateResult>,
    pub(crate) non_upload: Vec<CandidateResult>,
    pub(crate) upload_items: Vec<UploadItem>,
    pub(crate) trashed_pids: Vec<String>,
    pub(crate) upload_dedup_keys: Vec<String>,
    pub(crate) prep_ms: i64,
}

impl fmt::Debug for PreparedFullUpload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedFullUpload")
            .field("matched_len", &self.matched.len())
            .field("non_upload_len", &self.non_upload.len())
            .field("upload_items_len", &self.upload_items.len())
            .field("trashed_len", &self.trashed_pids.len())
            .field("upload_dedup_keys_len", &self.upload_dedup_keys.len())
            .field("prep_ms", &self.prep_ms)
            .finish()
    }
}

/// Partition + already-trashed filter for the split path. Reservation
/// releases for trashed pids are DEFERRED to `finish_prepared_album_batch`
/// so waiters wake at settle time, exactly as the inline path released them.
/// The filter reads DB state seconds earlier than settle would have; the
/// same check already runs at screening, so this only widens a pre-existing
/// stale-read window by the in-flight window's latency.
pub(crate) fn prepare_single_album_batch(
    committer: &BatchCommitter<'_>,
    input: &CommitAlbumBatchInput<'_>,
) -> Result<PreparedFullUpload, SyncError> {
    let started = Instant::now();
    let internal = internal_album_input(input);
    let (mut matched, mut non_upload) = partition_results(internal.results);
    let (trashed_pids, upload_dedup_keys) = move_trashed_matched_to_non_upload(
        committer.db,
        internal.album_name,
        &mut matched,
        &mut non_upload,
    )?;
    let upload_items = collect_upload_items(&matched);
    // Legacy pre-upload split check (years-aware drift detection); the
    // enqueue is coalesced and repair runs async, so collector-time
    // placement does not change its contract. Finish tail keeps its call.
    if !upload_items.is_empty() {
        maybe_auto_split_album(
            committer,
            internal.album_name,
            &upload_item_years(&upload_items),
        )?;
    }
    Ok(PreparedFullUpload {
        matched,
        non_upload,
        upload_items,
        trashed_pids,
        upload_dedup_keys,
        prep_ms: started.elapsed().as_millis() as i64,
    })
}

/// Run the upload/attach RPC phase for a prepared batch on a Phase A worker
/// (the pre-upload `maybe_auto_split_album` already ran in preparation).
pub(crate) fn run_prepared_album_batch(
    committer: &BatchCommitter<'_>,
    input: &CommitAlbumBatchInput<'_>,
    prep: &mut PreparedFullUpload,
    reservations: &mut [Reservation],
) -> Result<(UploadResult, i64), SyncError> {
    let internal = internal_album_input(input);
    let started = Instant::now();
    let res = upload_or_attach_batch_items(
        committer,
        &internal,
        &mut prep.matched,
        &mut prep.non_upload,
        reservations,
        &prep.upload_items,
        BatchUploadStage::FullUpload,
        false,
    )?;
    Ok((res, started.elapsed().as_millis() as i64))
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

/// Upload matched candidates across one or more UIDs of `album_name` and commit atomically.
pub fn commit_album_batch(
    committer: &BatchCommitter<'_>,
    input: &CommitAlbumBatchInput<'_>,
    stats: &mut SyncStats,
    reservations: &mut [Reservation],
) -> Result<(usize, Vec<(String, i64)>), SyncError> {
    let internal = internal_album_input(input);
    let out = commit_batch_internal(
        committer,
        &internal,
        BatchUploadStage::FullUpload,
        stats,
        reservations,
    )?;
    Ok((out.committed_uploaded, out.committed_batches))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use tempfile::TempDir;
    use w2g_core::constants::ALBUM_SPLIT_THRESHOLD;
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::{PhotoRecord, PostRecord};
    use w2g_gphotos::error::RpcError;
    use w2g_gphotos::rpc::backend::RpcBackend;
    use w2g_gphotos::rpc::protocol::{CommitItem, LibraryPage, ScottyTicket, UploadQuality};
    use w2g_media::phash_index::AlbumHashIndex;

    use crate::models::{Candidate, CandidateResult, ScreenOutcome};

    struct StubBackend;

    impl RpcBackend for StubBackend {
        fn find_remote_media_by_hash(&self, _sha1_hash: &[u8]) -> Result<Option<String>, RpcError> {
            Ok(None)
        }

        fn upload_file(
            &self,
            _data: &[u8],
            _sha_hash_b64: &str,
            _file_size: usize,
        ) -> Result<ScottyTicket, RpcError> {
            Ok(ScottyTicket::default())
        }

        fn commit_upload(
            &self,
            _item: &CommitItem,
            _quality: UploadQuality,
        ) -> Result<String, RpcError> {
            Ok("mk-stub".to_owned())
        }

        fn commit_uploads(
            &self,
            items: &[CommitItem],
            _quality: UploadQuality,
        ) -> Result<Vec<Option<String>>, RpcError> {
            Ok(items.iter().map(|_| Some("mk-stub".to_owned())).collect())
        }

        fn create_album(
            &self,
            _album_name: &str,
            _media_keys: &[String],
        ) -> Result<String, RpcError> {
            Ok("album-stub".to_owned())
        }

        fn add_media_to_album(
            &self,
            _album_media_key: &str,
            _media_keys: &[String],
        ) -> Result<(), RpcError> {
            Ok(())
        }

        fn get_library_state(&self, _sync_token: &str) -> Result<LibraryPage, RpcError> {
            Ok(LibraryPage::default())
        }

        fn get_library_page_init(&self, _resume_token: &str) -> Result<LibraryPage, RpcError> {
            Ok(LibraryPage::default())
        }

        fn set_item_caption(&self, _dedup_key: &str, _caption: &str) -> Result<(), RpcError> {
            Ok(())
        }

        fn set_favorite(&self, _dedup_key: &str, _is_favorite: bool) -> Result<(), RpcError> {
            Ok(())
        }

        fn set_favorites(
            &self,
            _dedup_keys: &[String],
            _is_favorite: bool,
        ) -> Result<(), RpcError> {
            Ok(())
        }

        fn move_remote_media_to_trash(&self, _dedup_keys: &[String]) -> Result<(), RpcError> {
            Ok(())
        }
    }

    #[test]
    fn split_prep_defers_trashed_reservation_release_until_finish() {
        let dir = TempDir::new().unwrap();
        let db = Arc::new(SyncDatabase::open(dir.path().join("state.sqlite3")).unwrap());
        let cand = Candidate::new(
            "post_trash",
            "pid_trash",
            "https://wx1.sinaimg.cn/large/pid_trash.jpg",
        )
        .with_uid("100", 0);
        let mut result = CandidateResult::new(cand, ScreenOutcome::Matched);
        result.filename = Some("u100-ppost_trash-i01.jpg".to_owned());
        result.data = Some(Arc::from(vec![1_u8, 2, 3, 4]));
        result.sha1 = Some(b"hash-trash".to_vec());
        let (dk, _) = candidate_dedup_key(&result).unwrap();

        let mut rec = PhotoRecord::new("pid_trash", "post_trash", PhotoStatus::Trashed);
        rec.dedup_key = Some(dk);
        rec.last_error = Some("trashed note".to_owned());
        db.photos
            .record_batch_sync(
                "100",
                1,
                &["post_trash".to_owned()],
                &[rec],
                Some("Alb"),
                &[PostRecord::new("post_trash")],
            )
            .unwrap();

        let index = AlbumHashIndex::with_defaults("Alb");
        let reservation = index.reserve("pid_trash", Some(12345), Some("100"));
        assert!(
            format!("{reservation:?}").contains("owns: true"),
            "{reservation:?}"
        );

        let gp = GPhotosClient::with_backend("auth=mock", Arc::new(StubBackend));
        let committer = BatchCommitter {
            gp_client: &gp,
            db: &db,
            hash_index: None,
            post_batch: None,
            stop_event: None,
            trash_displaced_duplicates: true,
            split_threshold: ALBUM_SPLIT_THRESHOLD,
            curate_metadata: true,
            selected_album_uids: None,
        };
        let input = CommitAlbumBatchInput {
            album_name: "Alb",
            batch_num: 1,
            seen_posts: &[("100".to_owned(), "post_trash".to_owned())],
            results: std::slice::from_ref(&result),
            threads: 1,
            force_upload: true,
            staged: None,
            favorite_min_score: None,
        };

        let prep = prepare_single_album_batch(&committer, &input).unwrap();
        assert_eq!(prep.trashed_pids, vec!["pid_trash".to_owned()]);
        assert!(prep.upload_items.is_empty());
        assert_eq!(prep.upload_dedup_keys, Vec::<String>::new());
        // Deferred: the reservation still owns its index slot after prep.
        let still = index.reserve("pid_trash", Some(12345), Some("100"));
        assert!(format!("{still:?}").contains("owns: false"), "{still:?}");
        drop(still);

        let upload_res = UploadResult::default();
        let mut stats = SyncStats::default();
        let mut reservations = vec![reservation];
        let (uploaded, _) = finish_prepared_album_batch(
            &committer,
            &input,
            &prep,
            &upload_res,
            1,
            &mut stats,
            &mut reservations,
        )
        .unwrap();
        assert_eq!(uploaded, 0);

        // Released exactly at finish: the slot is free to reserve again.
        let after = index.reserve("pid_trash", Some(12345), Some("100"));
        assert!(format!("{after:?}").contains("owns: true"), "{after:?}");
    }
}
