use std::collections::{HashMap, HashSet};
use std::fmt;
use std::time::Instant;

use w2g_core::logging::{LogFieldValue, log_error, log_info, log_warn};
use w2g_core::pacing::{RETRY_UPLOAD, sleep_with_stop};
use w2g_core::shutdown::StopEvent;

use super::{
    AttachAlbumRequest, BatchUploadError, BatchUploadRequest, StagedBatch, UploadItem,
    UploadResult, attach_uploaded_items_to_album,
};
use crate::error::{RpcError, compact_error, normalize_auth_error};
use crate::rpc::client::{COMMIT_MISMATCH_ERROR_PREFIX, Client, CommitOutcome};

/// Concurrency used on retry attempts (`attempt > 1`) so remaining large files get more bandwidth.
#[must_use]
pub fn retry_upload_concurrency(concurrency: usize) -> usize {
    (concurrency / 2).clamp(1, 4)
}

/// Request parameters for library-only Stage 1 + Stage 2 upload via [`upload_items_to_library`].
#[derive(Clone, Copy)]
pub struct LibraryUploadRequest<'a> {
    pub items: &'a [UploadItem],
    pub threads: usize,
    pub max_upload_attempts: usize,
    pub batch: usize,
    pub force_upload: bool,
    pub stop_event: Option<&'a StopEvent>,
    pub staged: Option<&'a StagedBatch>,
}

impl fmt::Debug for LibraryUploadRequest<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LibraryUploadRequest")
            .field("items_len", &self.items.len())
            .field("threads", &self.threads)
            .field("max_upload_attempts", &self.max_upload_attempts)
            .field("batch", &self.batch)
            .field("force_upload", &self.force_upload)
            .finish_non_exhaustive()
    }
}

/// Sleep for `delay` seconds honoring `stop_event`, or check `stop_event` immediately when retry sleeps are disabled.
#[must_use]
pub fn sleep_for_client(gp_client: &Client, delay: f64, stop_event: Option<&StopEvent>) -> bool {
    if gp_client.retry_sleeps_enabled() {
        sleep_with_stop(delay, stop_event)
    } else {
        stop_event.is_some_and(StopEvent::is_set)
    }
}

fn wait_before_retry(
    gp_client: &Client,
    delay: f64,
    attempt: usize,
    max_attempts: usize,
    uploaded_count: usize,
    stop_event: Option<&StopEvent>,
) -> bool {
    if sleep_for_client(gp_client, delay, stop_event) {
        log_info(
            "uploader",
            Some("upload_retry_aborted"),
            &[
                ("attempt", LogFieldValue::from(attempt)),
                ("max_attempts", LogFieldValue::from(max_attempts)),
                ("uploaded", LogFieldValue::from(uploaded_count)),
            ],
            &format!(
                "Graceful shutdown during upload retry backoff (attempt {attempt}/{max_attempts}); keeping the {uploaded_count} photo(s) already uploaded."
            ),
        );
        return true;
    }
    false
}

fn dispatch_upload_attempt(
    gp_client: &Client,
    req: &LibraryUploadRequest<'_>,
    attempt: usize,
    pending_indices: &[usize],
) -> Result<CommitOutcome, RpcError> {
    if attempt == 1
        && let Some(st) = req.staged
    {
        return gp_client.commit_staged_detailed_with_stop(&st.staged, req.threads, req.stop_event);
    }
    let is_retry = attempt > 1;
    let threads = if is_retry {
        retry_upload_concurrency(req.threads)
    } else {
        req.threads
    };
    if pending_indices.len() == req.items.len() {
        return gp_client.upload_with_stop_detailed(
            req.items,
            threads,
            req.force_upload,
            req.stop_event,
        );
    }
    let subset: Vec<UploadItem> = pending_indices
        .iter()
        .map(|&idx| req.items[idx].clone())
        .collect();
    gp_client.upload_with_stop_detailed(&subset, threads, req.force_upload, req.stop_event)
}

fn merge_attempt_outcome(
    outcome: CommitOutcome,
    all_upload_results: &mut HashMap<String, String>,
    all_item_errors: &mut HashMap<String, String>,
) {
    for (name, key) in outcome.media_keys {
        if !key.is_empty() {
            all_item_errors.remove(&name);
            all_upload_results.insert(name, key);
        }
    }
    for (name, reason) in outcome.item_errors {
        if !all_upload_results.contains_key(&name) {
            all_item_errors.insert(name, reason);
        }
    }
}

fn log_auth_partial_commit(batch: usize, uploaded: usize, total: usize) {
    log_warn(
        "uploader",
        Some("upload_auth_expired"),
        &[
            ("batch", LogFieldValue::from(batch)),
            ("uploaded", LogFieldValue::from(uploaded)),
            ("total", LogFieldValue::from(total)),
        ],
        &format!(
            "Upload batch {batch} stopped on expired credentials after {uploaded} of {total} item(s); committed keys are kept in the outcome so they persist instead of re-uploading."
        ),
    );
}

fn upload_items_with_retry(
    gp_client: &Client,
    req: &LibraryUploadRequest<'_>,
) -> Result<CommitOutcome, RpcError> {
    let max_upload_attempts = req.max_upload_attempts.max(1);
    let mut all_upload_results: HashMap<String, String> = HashMap::new();
    let mut all_item_errors: HashMap<String, String> = HashMap::new();
    let mut pending_indices: Vec<usize> = (0..req.items.len()).collect();

    for attempt in 1..=max_upload_attempts {
        if pending_indices.is_empty() {
            break;
        }
        match dispatch_upload_attempt(gp_client, req, attempt, &pending_indices) {
            Ok(outcome) => {
                merge_attempt_outcome(outcome, &mut all_upload_results, &mut all_item_errors);
                // An unresolved commit may have landed. A forced retry would skip dedup.
                pending_indices.retain(|&idx| {
                    let name = &req.items[idx].filename;
                    !all_upload_results.contains_key(name)
                        && !all_item_errors
                            .get(name)
                            .is_some_and(|e| e.starts_with(COMMIT_MISMATCH_ERROR_PREFIX))
                });

                if pending_indices.is_empty()
                    || attempt == max_upload_attempts
                    || req.stop_event.is_some_and(StopEvent::is_set)
                {
                    break;
                }

                let retry_delay = RETRY_UPLOAD.delay_for(attempt);
                log_warn(
                    "uploader",
                    Some("upload_partial_retry"),
                    &[
                        ("failed", LogFieldValue::from(pending_indices.len())),
                        ("attempt", LogFieldValue::from(attempt)),
                        ("max_attempts", LogFieldValue::from(max_upload_attempts)),
                    ],
                    &format!(
                        "Upload batch had {} failed items (attempt {attempt}/{max_upload_attempts}). Retrying in {retry_delay:.0}s...",
                        pending_indices.len()
                    ),
                );
                if wait_before_retry(
                    gp_client,
                    retry_delay,
                    attempt,
                    max_upload_attempts,
                    all_upload_results.len(),
                    req.stop_event,
                ) {
                    break;
                }
            }
            Err(err) => {
                let err = normalize_auth_error(err);
                if matches!(err, RpcError::GoogleAuthExpired { .. }) {
                    if !all_upload_results.is_empty() {
                        log_auth_partial_commit(
                            req.batch,
                            all_upload_results.len(),
                            req.items.len(),
                        );
                    }
                    if all_upload_results.is_empty() {
                        return Err(err);
                    }
                    // Partial commit already landed remotely: keep those keys
                    // in the outcome (pending items carry the auth error)
                    // instead of discarding them and duplicating on re-run.
                    let err_text = compact_error(&err);
                    for &idx in &pending_indices {
                        let name = &req.items[idx].filename;
                        if !all_upload_results.contains_key(name) {
                            all_item_errors.insert(name.clone(), err_text.clone());
                        }
                    }
                    break;
                }
                if attempt == max_upload_attempts {
                    let err_text = compact_error(&err);
                    for &idx in &pending_indices {
                        all_item_errors.insert(req.items[idx].filename.clone(), err_text.clone());
                    }
                    log_error(
                        "uploader",
                        Some("upload_failed"),
                        &[
                            ("attempt", LogFieldValue::from(attempt)),
                            ("max_attempts", LogFieldValue::from(max_upload_attempts)),
                            ("error", LogFieldValue::from(err.to_string())),
                        ],
                        &format!("Upload attempt {attempt}/{max_upload_attempts} failed: {err}"),
                    );
                    break;
                }
                let retry_delay = RETRY_UPLOAD.delay_for(attempt);
                log_warn(
                    "uploader",
                    Some("upload_attempt_retry"),
                    &[
                        ("attempt", LogFieldValue::from(attempt)),
                        ("max_attempts", LogFieldValue::from(max_upload_attempts)),
                        ("error", LogFieldValue::from(err.to_string())),
                    ],
                    &format!(
                        "Upload attempt {attempt}/{max_upload_attempts} failed: {err}. Retrying in {retry_delay:.0}s..."
                    ),
                );
                if wait_before_retry(
                    gp_client,
                    retry_delay,
                    attempt,
                    max_upload_attempts,
                    all_upload_results.len(),
                    req.stop_event,
                ) {
                    break;
                }
            }
        }
    }

    Ok(CommitOutcome {
        media_keys: all_upload_results,
        item_errors: all_item_errors,
    })
}

/// Derive the Google Photos dedup key of every uploaded photo.
pub fn dedup_keys_for(
    items: &[UploadItem],
    successful_filenames: &HashSet<String>,
) -> Result<HashMap<String, String>, RpcError> {
    let mut dedup_keys = HashMap::new();
    for item in items {
        if !successful_filenames.contains(&item.filename) {
            continue;
        }
        dedup_keys.insert(item.filename.clone(), item.dedup_key());
    }
    Ok(dedup_keys)
}

/// Upload items (Stage 1 Scotty + Stage 2 library commit) without attaching them to any album yet.
pub fn upload_items_to_library(
    gp_client: &Client,
    req: LibraryUploadRequest<'_>,
) -> Result<UploadResult, RpcError> {
    if req.items.is_empty() {
        return Ok(UploadResult::default());
    }

    let _priority_guard = gp_client.api.enter_priority_scope();
    let outcome = upload_items_with_retry(gp_client, &req)?;
    let successful_filenames: HashSet<String> = outcome.media_keys.keys().cloned().collect();
    let dedup_keys = dedup_keys_for(req.items, &successful_filenames)?;

    Ok(UploadResult {
        count: outcome.media_keys.len(),
        filenames: successful_filenames,
        media_keys: outcome.media_keys,
        dedup_keys,
        item_errors: outcome.item_errors,
    })
}

/// Upload a batch of verified in-memory items with retry and attach them to the target album.
///
/// On an album-attach failure after the library commit, use [`upload_batch_to_album_detailed`]
/// to recover the committed `media_keys`/`dedup_keys` instead of re-uploading them.
pub fn upload_batch_to_album(
    gp_client: &Client,
    req: BatchUploadRequest<'_>,
) -> Result<UploadResult, RpcError> {
    upload_batch_to_album_detailed(gp_client, req).map_err(|err| match err {
        BatchUploadError::Library(err) | BatchUploadError::AttachFailed { source: err, .. } => err,
    })
}

/// Upload a batch and attach it to the target album, preserving the committed library result when the attach fails.
pub fn upload_batch_to_album_detailed(
    gp_client: &Client,
    req: BatchUploadRequest<'_>,
) -> Result<UploadResult, BatchUploadError> {
    if req.items.is_empty() {
        return Ok(UploadResult::default());
    }

    let start_time = req.staged.map_or_else(Instant::now, |s| s.started_at);
    let _priority_guard = gp_client.api.enter_priority_scope();
    let lib_res = upload_items_to_library(
        gp_client,
        LibraryUploadRequest {
            items: req.items,
            threads: req.threads,
            max_upload_attempts: req.max_upload_attempts,
            batch: req.batch,
            force_upload: req.force_upload,
            stop_event: req.stop_event,
            staged: req.staged,
        },
    )
    .map_err(BatchUploadError::Library)?;

    attach_uploaded_items_to_album(
        gp_client,
        AttachAlbumRequest {
            items: req.items,
            album_name: req.album_name,
            db: req.db,
            batch: req.batch,
            stop_event: req.stop_event,
            started_at: start_time,
        },
        &lib_res,
    )
    .map_err(|source| BatchUploadError::AttachFailed {
        committed: Box::new(lib_res),
        source,
    })
}
