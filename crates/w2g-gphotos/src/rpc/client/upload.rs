use std::collections::{BTreeMap, HashMap};
use std::ops::ControlFlow;
use std::sync::{Condvar, Mutex};

use w2g_core::logging::{LogFieldValue, log_debug, log_warn};
use w2g_core::pacing::{MAX_RETRY_AFTER_SECONDS, RetryErrorInfo, sleep_with_stop};
use w2g_core::shutdown::StopEvent;

use super::{
    COMMIT_BATCH_SIZE, COMMIT_MISMATCH_ERROR_PREFIX, Client, CommitOutcome,
    FALLBACK_COMMIT_WORKERS, StagedUpload, is_ambiguous_batch_commit_error,
    is_transient_batch_commit_error,
};
use crate::dedup::{calculate_sha1_hash, encode_sha1_base64};
use crate::error::{
    RpcError, compact_error, google_http_status, is_auth_failure, redact_error_urls,
};
use crate::pool::run_indexed_pool;
use crate::rpc::protocol::{CommitItem, UploadQuality};
use crate::uploader::UploadItem;

pub(super) const TRANSIENT_COMMIT_STATUSES: [u16; 2] = [409, 429];
const COMMIT_CONFLICT_STATUS: u16 = 409;
const COMMIT_CONFLICT_MAX_RETRIES: usize = 2;
const COMMIT_CONFLICT_BASE_DELAY_SECS: f64 = 2.5;

type AmbiguousCommitResolution = (HashMap<String, String>, Vec<(String, String)>);

impl Client {
    /// Stage a single media payload through optional remote SHA-1 dedup and Scotty raw upload.
    ///
    /// Honors the shared `UploadConcurrencyGate` with dynamic `max_concurrent` and retry priority.
    pub fn stage_single_item(
        &self,
        item: &UploadItem,
        force_upload: bool,
        max_concurrent: usize,
        prioritize: bool,
        stop_event: Option<&StopEvent>,
    ) -> Result<StagedSingleItem, RpcError> {
        let file_size = item.data.len();
        if file_size == 0 {
            return Err(RpcError::Other(format!(
                "Upload item {:?} is empty.",
                item.filename
            )));
        }

        let (hash_bytes, hash_b64) = match item.hash_value.as_deref() {
            Some(bytes) if !bytes.is_empty() => (bytes.to_vec(), encode_sha1_base64(bytes)),
            _ => calculate_sha1_hash(&item.data),
        };

        if !force_upload
            && let Some(remote_key) = self
                .api
                .find_remote_media_by_hash(&hash_bytes)?
                .filter(|k| !k.is_empty())
        {
            return Ok(StagedSingleItem::ExistingKey(remote_key));
        }

        let ticket = {
            let Some(_permit) = self
                .upload_gate
                .acquire(max_concurrent, prioritize, stop_event)
            else {
                return Ok(StagedSingleItem::Aborted);
            };
            self.api
                .upload_file_shared(&item.data, &hash_b64, file_size)?
        };
        Ok(StagedSingleItem::Commit(CommitItem {
            ticket,
            file_name: item.filename.clone(),
            sha1_hash: hash_bytes,
            upload_timestamp: item.timestamp,
            caption: item.caption.clone(),
        }))
    }

    /// Enter retry priority on the shared Scotty upload gate so retry uploads preempt fresh items.
    pub fn enter_upload_retry_priority(&self) -> crate::rpc::gate::UploadRetryGuard<'_> {
        self.upload_gate.enter_retry()
    }

    /// Shared scoped-thread worker pool for Stage 1 Scotty uploads and Stage 2 fallback commits.
    fn run_upload_workers<T: Sync>(
        items: &[T],
        threads: usize,
        stop_event: Option<&StopEvent>,
        item_name: impl Fn(&T) -> &str + Sync,
        process: impl Fn(usize, &T) -> Result<(), RpcError> + Sync,
    ) -> (Vec<(String, String)>, Option<RpcError>) {
        if items.is_empty() {
            return (Vec::new(), None);
        }

        let item_errors: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
        let auth_failure: Mutex<Option<RpcError>> = Mutex::new(None);

        run_indexed_pool(
            items,
            threads,
            || stop_event.is_some_and(StopEvent::is_set),
            |idx, item| {
                let filename = item_name(item);
                let Err(mut err) = process(idx, item) else {
                    return ControlFlow::Continue(());
                };
                redact_error_urls(&mut err);
                let err_text = compact_error(&err);
                log_debug(
                    "rpc.client",
                    Some("item_upload_error"),
                    &[
                        ("file", LogFieldValue::from(filename)),
                        ("error", LogFieldValue::from(err_text.as_str())),
                    ],
                    &format!("Error uploading item {filename}: {err_text}"),
                );
                w2g_core::lock_mutex(&item_errors).push((filename.to_owned(), err_text));
                if is_auth_failure(&err) {
                    let mut af = w2g_core::lock_mutex(&auth_failure);
                    if af.is_none() {
                        *af = Some(err);
                    }
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            },
        );

        let errors = std::mem::take(&mut *w2g_core::lock_mutex(&item_errors));
        log_upload_item_errors(&errors, items.len());
        (errors, w2g_core::lock_mutex(&auth_failure).take())
    }

    /// Upload in-memory media items to Google Photos (Stage 1 + Stage 2).
    pub fn upload(
        &self,
        items: &[UploadItem],
        threads: usize,
        force_upload: bool,
    ) -> Result<HashMap<String, String>, RpcError> {
        self.upload_with_stop_detailed(items, threads, force_upload, None)
            .map(|outcome| outcome.media_keys)
    }

    /// Upload in-memory media items to Google Photos (Stage 1 + Stage 2), returning succeeded keys and per-item errors.
    pub(crate) fn upload_with_stop_detailed(
        &self,
        items: &[UploadItem],
        threads: usize,
        force_upload: bool,
        stop_event: Option<&StopEvent>,
    ) -> Result<CommitOutcome, RpcError> {
        if items.is_empty() {
            return Err(RpcError::Other("No media items to upload.".to_owned()));
        }
        let staged = self.stage_upload_with_mode(items, threads, force_upload, stop_event, true)?;
        self.commit_staged_detailed_with_stop(&staged, threads, stop_event)
    }

    /// Run Stage 1 Scotty uploads (and optional remote hash checks) concurrently across `threads`.
    pub fn stage_upload(
        &self,
        items: &[UploadItem],
        threads: usize,
        force_upload: bool,
        stop_event: Option<&StopEvent>,
    ) -> Result<StagedUpload, RpcError> {
        self.stage_upload_with_mode(items, threads, force_upload, stop_event, false)
    }

    /// Run Stage 1 Scotty uploads with explicit priority mode (`true` preempts background pre-staging).
    fn stage_upload_with_mode(
        &self,
        items: &[UploadItem],
        threads: usize,
        force_upload: bool,
        stop_event: Option<&StopEvent>,
        prioritize: bool,
    ) -> Result<StagedUpload, RpcError> {
        if items.is_empty() {
            return Ok(StagedUpload::default());
        }

        let _priority_guard = prioritize.then(|| self.upload_gate.enter_retry());
        let max_concurrent = threads.max(1);
        let uploaded_items = Mutex::new(HashMap::new());
        let staged_by_index = Mutex::new(BTreeMap::new());

        let (errors, auth_err) = Self::run_upload_workers(
            items,
            threads,
            stop_event,
            |item| item.filename.as_str(),
            |idx, item| {
                match self.stage_single_item(
                    item,
                    force_upload,
                    max_concurrent,
                    prioritize,
                    stop_event,
                )? {
                    StagedSingleItem::ExistingKey(key) => {
                        w2g_core::lock_mutex(&uploaded_items).insert(item.filename.clone(), key);
                    }
                    StagedSingleItem::Commit(staged_commit) => {
                        w2g_core::lock_mutex(&staged_by_index).insert(idx, staged_commit);
                    }
                    StagedSingleItem::Aborted => {}
                }
                Ok(())
            },
        );

        if let Some(err) = auth_err {
            return Err(err);
        }

        let staged_commits = std::mem::take(&mut *w2g_core::lock_mutex(&staged_by_index))
            .into_values()
            .collect();
        Ok(StagedUpload {
            uploaded_items: std::mem::take(&mut *w2g_core::lock_mutex(&uploaded_items)),
            staged_commits,
            item_errors: errors.into_iter().collect(),
        })
    }

    /// Run Stage 2 batch commits for a [`StagedUpload`] and return `filename -> media_key`.
    pub fn commit_staged(
        &self,
        staged: &StagedUpload,
        threads: usize,
    ) -> Result<HashMap<String, String>, RpcError> {
        self.commit_staged_detailed(staged, threads)
            .map(|outcome| outcome.media_keys)
    }

    /// Resolve items from an ambiguous batch-commit reply by checking Google Photos for each SHA-1.
    fn resolve_ambiguous_commits(
        &self,
        chunk: &[CommitItem],
        err: &RpcError,
    ) -> Result<AmbiguousCommitResolution, RpcError> {
        let err_text = compact_error(err);
        log_warn(
            "rpc.client",
            Some("batch_commit_count_mismatch"),
            &[("items", LogFieldValue::from(chunk.len()))],
            &format!(
                "Batch commit for {} item(s) ended ambiguously ({err}); looking up each item by SHA-1 instead of re-committing.",
                chunk.len()
            ),
        );
        let mut resolved = HashMap::new();
        let mut unresolved = Vec::new();
        for item in chunk {
            match self.api.find_remote_media_by_hash(&item.sha1_hash) {
                Ok(Some(key)) if !key.is_empty() => {
                    resolved.insert(item.file_name.clone(), key);
                }
                Ok(_) => unresolved.push((
                    item.file_name.clone(),
                    format!("{COMMIT_MISMATCH_ERROR_PREFIX}{err_text}"),
                )),
                Err(lookup_err) => {
                    if is_auth_failure(&lookup_err) {
                        return Err(lookup_err);
                    }
                    unresolved.push((
                        item.file_name.clone(),
                        format!(
                            "{COMMIT_MISMATCH_ERROR_PREFIX}{err_text}; SHA-1 lookup failed: {}",
                            compact_error(&lookup_err)
                        ),
                    ));
                }
            }
        }
        Ok((resolved, unresolved))
    }

    /// Retry Stage 2 batch commit on HTTP 409 lock contention using the already-staged Scotty
    /// tickets, avoiding redundant Stage 1 re-uploads. Only explicit 409 is retried here:
    /// ambiguous replies (including server/gateway errors) are resolved by the
    /// caller via SHA-1 lookup and never replayed, while other explicit HTTP failures return
    /// to the caller's transient/fallback handling.
    fn commit_chunk_with_conflict_retry(
        &self,
        chunk: &[CommitItem],
        stop_event: Option<&StopEvent>,
    ) -> Result<Vec<Option<String>>, RpcError> {
        let mut attempt = 0usize;
        loop {
            if stop_event.is_some_and(StopEvent::is_set) {
                return Err(RpcError::Aborted(
                    "Stop requested before library commit".into(),
                ));
            }
            match self.api.commit_uploads(chunk, UploadQuality::Original) {
                Ok(keys) => return Ok(keys),
                Err(err) => {
                    let is_conflict = google_http_status(&err) == Some(COMMIT_CONFLICT_STATUS);
                    if !is_conflict
                        || attempt >= COMMIT_CONFLICT_MAX_RETRIES
                        || stop_event.is_some_and(StopEvent::is_set)
                    {
                        return Err(err);
                    }
                    let base_delay = COMMIT_CONFLICT_BASE_DELAY_SECS * f64::from(1u32 << attempt);
                    let delay = match RetryErrorInfo::retry_after(&err) {
                        Some(ra) if ra.is_finite() && ra > 0.0 => {
                            base_delay.max(ra).min(MAX_RETRY_AFTER_SECONDS)
                        }
                        _ => base_delay,
                    };
                    attempt += 1;
                    log_warn(
                        "rpc.client",
                        Some("batch_commit_conflict_retry"),
                        &[
                            ("items", LogFieldValue::from(chunk.len())),
                            ("attempt", LogFieldValue::from(attempt)),
                            (
                                "max_retries",
                                LogFieldValue::from(COMMIT_CONFLICT_MAX_RETRIES),
                            ),
                            ("retry_in_s", LogFieldValue::Float(delay)),
                        ],
                        &format!(
                            "Batch commit for {} item(s) hit HTTP 409 conflict (retry {attempt}/{COMMIT_CONFLICT_MAX_RETRIES}); retrying commit with staged tickets in {delay:.1}s...",
                            chunk.len()
                        ),
                    );
                    if self.retry_sleeps_enabled() && sleep_with_stop(delay, stop_event) {
                        return Err(err);
                    }
                }
            }
        }
    }

    /// Run Stage 2 batch commits for a [`StagedUpload`], returning both succeeded `media_keys` and per-item errors.
    pub fn commit_staged_detailed(
        &self,
        staged: &StagedUpload,
        threads: usize,
    ) -> Result<CommitOutcome, RpcError> {
        self.commit_staged_detailed_with_stop(staged, threads, None)
    }

    /// Run Stage 2 batch commits for a [`StagedUpload`] with optional shutdown cancellation during HTTP 409 retry backoff.
    pub(crate) fn commit_staged_detailed_with_stop(
        &self,
        staged: &StagedUpload,
        threads: usize,
        stop_event: Option<&StopEvent>,
    ) -> Result<CommitOutcome, RpcError> {
        let mut uploaded_items = staged.uploaded_items.clone();
        let staged_commits = &staged.staged_commits;
        if staged_commits.is_empty() {
            return Ok(finalize_commit_outcome(
                uploaded_items,
                staged.item_errors.clone(),
                Vec::new(),
            ));
        }

        let mut newly_committed_count = 0usize;
        let mut rejected_items: Vec<(String, String)> = Vec::new();
        let _priority_guard = self.api.enter_priority_scope();

        for chunk in staged_commits.chunks(COMMIT_BATCH_SIZE) {
            // Preserve previously acknowledged keys; unstarted chunks retain
            // their durable intents and are not provider failures.
            if stop_event.is_some_and(StopEvent::is_set) {
                break;
            }
            match self.commit_chunk_with_conflict_retry(chunk, stop_event) {
                Ok(media_keys) => {
                    newly_committed_count += collect_batch_commit_results(
                        chunk,
                        media_keys,
                        &mut uploaded_items,
                        &mut rejected_items,
                    );
                }
                Err(mut err) => {
                    redact_error_urls(&mut err);
                    if is_auth_failure(&err) {
                        log_warn(
                            "rpc.client",
                            Some("batch_commit_auth_error"),
                            &[("items", LogFieldValue::from(chunk.len()))],
                            &format!("Error committing batch of {} item(s): {err}", chunk.len()),
                        );
                        log_upload_item_errors(&rejected_items, staged_commits.len());
                        if newly_committed_count > 0 {
                            warn_partial_upload_before_auth_failure(newly_committed_count);
                        }
                        return Err(err);
                    }
                    if is_ambiguous_batch_commit_error(&err) {
                        let (resolved, unresolved) = self.resolve_ambiguous_commits(chunk, &err)?;
                        newly_committed_count += resolved.len();
                        uploaded_items.extend(resolved);
                        rejected_items.extend(unresolved);
                        continue;
                    }
                    if is_transient_batch_commit_error(&err) {
                        let err_text = compact_error(&err);
                        for item in chunk {
                            rejected_items.push((item.file_name.clone(), err_text.clone()));
                        }
                        continue;
                    }
                    if let [only_item] = chunk {
                        let err_text = compact_error(&err);
                        log_debug(
                            "rpc.client",
                            Some("item_upload_error"),
                            &[
                                ("file", LogFieldValue::from(only_item.file_name.as_str())),
                                ("error", LogFieldValue::from(err_text.as_str())),
                            ],
                            &format!("Error uploading item {}: {err_text}", only_item.file_name),
                        );
                        rejected_items.push((only_item.file_name.clone(), err_text));
                        continue;
                    }
                    log_warn(
                        "rpc.client",
                        Some("batch_commit_fallback"),
                        &[
                            ("items", LogFieldValue::from(chunk.len())),
                            ("error", LogFieldValue::from(compact_error(&err))),
                        ],
                        &format!(
                            "Batch commit for {} item(s) failed ({}); falling back to binary-split commit.",
                            chunk.len(),
                            compact_error(&err)
                        ),
                    );
                    let fallback_threads = threads.clamp(1, FALLBACK_COMMIT_WORKERS);
                    let (chunk_committed, chunk_auth_err) = self.commit_chunk_binary_split(
                        chunk,
                        fallback_threads,
                        stop_event,
                        &mut rejected_items,
                    );
                    newly_committed_count += chunk_committed.len();
                    uploaded_items.extend(chunk_committed);
                    if let Some(auth_err) = chunk_auth_err {
                        log_upload_item_errors(&rejected_items, staged_commits.len());
                        if newly_committed_count > 0 {
                            warn_partial_upload_before_auth_failure(newly_committed_count);
                        }
                        return Err(auth_err);
                    }
                }
            }
        }

        log_upload_item_errors(&rejected_items, staged_commits.len());
        Ok(finalize_commit_outcome(
            uploaded_items,
            staged.item_errors.clone(),
            rejected_items,
        ))
    }

    /// Commit a failing batch chunk via binary splitting, falling back to `commit_upload` on 1-item leaves.
    pub fn commit_chunk_fallback(
        &self,
        chunk: &[CommitItem],
        threads: usize,
    ) -> (HashMap<String, String>, Option<RpcError>) {
        let mut errors = Vec::new();
        let res = self.commit_chunk_binary_split(chunk, threads, None, &mut errors);
        if !chunk.is_empty() {
            log_upload_item_errors(&errors, chunk.len());
        }
        res
    }

    fn commit_chunk_binary_split(
        &self,
        chunk: &[CommitItem],
        threads: usize,
        stop_event: Option<&StopEvent>,
        rejected_items: &mut Vec<(String, String)>,
    ) -> (HashMap<String, String>, Option<RpcError>) {
        if chunk.is_empty() {
            return (HashMap::new(), None);
        }

        let initial_pending = if chunk.len() == 1 {
            vec![chunk]
        } else {
            let (left, right) = chunk.split_at(chunk.len() / 2);
            vec![right, left]
        };

        let workers = threads.max(1).min(chunk.len());
        let queue = Mutex::new(BinarySplitQueue {
            pending: initial_pending,
            active_workers: 0,
            aborted: false,
            auth_failure: None,
        });
        let cond = Condvar::new();
        let committed = Mutex::new(HashMap::new());
        let item_errors: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    self.run_binary_split_worker(
                        &queue,
                        &cond,
                        &committed,
                        &item_errors,
                        stop_event,
                    );
                });
            }
        });

        let errors = std::mem::take(&mut *w2g_core::lock_mutex(&item_errors));
        rejected_items.extend(errors);
        let auth_err = w2g_core::lock_mutex(&queue).auth_failure.take();
        (
            std::mem::take(&mut *w2g_core::lock_mutex(&committed)),
            auth_err,
        )
    }

    fn run_binary_split_worker(
        &self,
        queue: &Mutex<BinarySplitQueue<'_>>,
        cond: &Condvar,
        committed: &Mutex<HashMap<String, String>>,
        item_errors: &Mutex<Vec<(String, String)>>,
        stop_event: Option<&StopEvent>,
    ) {
        loop {
            let subchunk = {
                let mut state = w2g_core::lock_mutex(queue);
                loop {
                    if state.aborted || stop_event.is_some_and(StopEvent::is_set) {
                        return;
                    }
                    if let Some(next) = state.pending.pop() {
                        state.active_workers += 1;
                        break next;
                    }
                    if state.active_workers == 0 {
                        return;
                    }
                    state = w2g_core::wait_condvar(cond, state);
                }
            };

            let mut work_guard = ActiveWorkGuard {
                queue,
                cond,
                finished: false,
            };
            let outcome = self.process_split_subchunk(subchunk, committed, item_errors, stop_event);
            work_guard.finished = true;

            let mut state = w2g_core::lock_mutex(queue);
            state.active_workers = state.active_workers.saturating_sub(1);
            match outcome {
                SplitOutcome::Split(left, right) if !state.aborted => {
                    state.pending.push(right);
                    state.pending.push(left);
                }
                SplitOutcome::Done | SplitOutcome::Split(..) => {}
                SplitOutcome::AuthFailure(err) => {
                    state.aborted = true;
                    if state.auth_failure.is_none() {
                        state.auth_failure = Some(err);
                    }
                }
            }
            cond.notify_all();
        }
    }

    fn process_split_subchunk<'a>(
        &self,
        subchunk: &'a [CommitItem],
        committed: &Mutex<HashMap<String, String>>,
        item_errors: &Mutex<Vec<(String, String)>>,
        stop_event: Option<&StopEvent>,
    ) -> SplitOutcome<'a> {
        if stop_event.is_some_and(StopEvent::is_set) {
            return SplitOutcome::Done;
        }
        let resolve_ambiguous = |err: &RpcError| -> SplitOutcome<'a> {
            match self.resolve_ambiguous_commits(subchunk, err) {
                Ok((resolved, unresolved)) => {
                    if !resolved.is_empty() {
                        w2g_core::lock_mutex(committed).extend(resolved);
                    }
                    if !unresolved.is_empty() {
                        w2g_core::lock_mutex(item_errors).extend(unresolved);
                    }
                    SplitOutcome::Done
                }
                Err(auth_err) => SplitOutcome::AuthFailure(auth_err),
            }
        };
        if subchunk.len() == 1 {
            let item = &subchunk[0];
            return match self.api.commit_upload(item, UploadQuality::Original) {
                Ok(media_key) => {
                    w2g_core::lock_mutex(committed).insert(item.file_name.clone(), media_key);
                    SplitOutcome::Done
                }
                Err(mut err) => {
                    redact_error_urls(&mut err);
                    if is_ambiguous_batch_commit_error(&err) {
                        return resolve_ambiguous(&err);
                    }
                    let err_text = compact_error(&err);
                    log_debug(
                        "rpc.client",
                        Some("item_upload_error"),
                        &[
                            ("file", LogFieldValue::from(item.file_name.as_str())),
                            ("error", LogFieldValue::from(err_text.as_str())),
                        ],
                        &format!("Error uploading item {}: {err_text}", item.file_name),
                    );
                    w2g_core::lock_mutex(item_errors).push((item.file_name.clone(), err_text));
                    if is_auth_failure(&err) {
                        SplitOutcome::AuthFailure(err)
                    } else {
                        SplitOutcome::Done
                    }
                }
            };
        }

        match self.commit_chunk_with_conflict_retry(subchunk, stop_event) {
            Ok(media_keys) => {
                let mut local_committed = HashMap::new();
                let mut local_rejected = Vec::new();
                collect_batch_commit_results(
                    subchunk,
                    media_keys,
                    &mut local_committed,
                    &mut local_rejected,
                );
                if !local_committed.is_empty() {
                    w2g_core::lock_mutex(committed).extend(local_committed);
                }
                if !local_rejected.is_empty() {
                    w2g_core::lock_mutex(item_errors).extend(local_rejected);
                }
                SplitOutcome::Done
            }
            Err(mut err) => {
                redact_error_urls(&mut err);
                if is_auth_failure(&err) {
                    return SplitOutcome::AuthFailure(err);
                }
                if is_ambiguous_batch_commit_error(&err) {
                    return resolve_ambiguous(&err);
                }
                if is_transient_batch_commit_error(&err) {
                    let err_text = compact_error(&err);
                    let mut errs = w2g_core::lock_mutex(item_errors);
                    for item in subchunk {
                        errs.push((item.file_name.clone(), err_text.clone()));
                    }
                    return SplitOutcome::Done;
                }
                let (left, right) = subchunk.split_at(subchunk.len() / 2);
                SplitOutcome::Split(left, right)
            }
        }
    }
}

/// Outcome of Stage 1 Scotty upload for a single [`UploadItem`].
#[derive(Debug, Clone)]
pub enum StagedSingleItem {
    /// Item already existed remotely under this `media_key` (remote SHA-1 dedup hit).
    ExistingKey(String),
    /// Item bytes were uploaded to Scotty and are ready for Stage 2 batch commit.
    Commit(CommitItem),
    /// Upload stopped before acquiring an upload slot because `stop_event` fired.
    Aborted,
}

fn finalize_commit_outcome(
    uploaded_items: HashMap<String, String>,
    mut item_errors: HashMap<String, String>,
    rejected_items: Vec<(String, String)>,
) -> CommitOutcome {
    for (name, reason) in rejected_items {
        item_errors.entry(name).or_insert(reason);
    }
    item_errors.retain(|name, _| !uploaded_items.contains_key(name));
    CommitOutcome {
        media_keys: uploaded_items,
        item_errors,
    }
}

fn warn_partial_upload_before_auth_failure(committed_count: usize) {
    log_warn(
        "rpc.client",
        Some("partial_upload_auth_failure"),
        &[("committed", LogFieldValue::from(committed_count))],
        &format!(
            "{committed_count} item(s) committed before credential refusal. Resolve their SHA-1 hashes before retrying."
        ),
    );
}

fn log_upload_item_errors(errors: &[(String, String)], total: usize) {
    if errors.is_empty() {
        return;
    }
    if errors.len() == 1 {
        let (filename, reason) = &errors[0];
        log_warn(
            "rpc.client",
            Some("upload_item_failed"),
            &[
                ("file", LogFieldValue::from(filename.as_str())),
                ("reason", LogFieldValue::from(reason.as_str())),
            ],
            &format!("Error uploading item {filename}: {reason}"),
        );
        return;
    }
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for (_, reason) in errors {
        *counts.entry(reason.as_str()).or_insert(0) += 1;
    }
    let mut sorted: Vec<(&str, usize)> = counts.into_iter().collect();
    sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    let summary: String = sorted
        .into_iter()
        .take(3)
        .map(|(reason, cnt)| format!("{cnt}x {reason}"))
        .collect::<Vec<_>>()
        .join("; ");
    let sample: String = errors
        .iter()
        .take(2)
        .map(|(f, _)| f.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    log_warn(
        "rpc.client",
        Some("upload_items_failed"),
        &[
            ("failed", LogFieldValue::from(errors.len())),
            ("total", LogFieldValue::from(total)),
            ("sample", LogFieldValue::from(sample.as_str())),
            ("summary", LogFieldValue::from(summary.as_str())),
        ],
        &format!(
            "Error uploading {}/{total} item(s) (sample: {sample}): {summary}",
            errors.len()
        ),
    );
}

struct BinarySplitQueue<'a> {
    pending: Vec<&'a [CommitItem]>,
    active_workers: usize,
    aborted: bool,
    auth_failure: Option<RpcError>,
}

struct ActiveWorkGuard<'q, 'a> {
    queue: &'q Mutex<BinarySplitQueue<'a>>,
    cond: &'q Condvar,
    finished: bool,
}

impl Drop for ActiveWorkGuard<'_, '_> {
    fn drop(&mut self) {
        if !self.finished
            && let Ok(mut state) = self.queue.lock()
        {
            state.active_workers = state.active_workers.saturating_sub(1);
            state.aborted = true;
            self.cond.notify_all();
        }
    }
}

enum SplitOutcome<'a> {
    Done,
    Split(&'a [CommitItem], &'a [CommitItem]),
    AuthFailure(RpcError),
}

fn collect_batch_commit_results(
    chunk: &[CommitItem],
    media_keys: Vec<Option<String>>,
    uploaded_items: &mut HashMap<String, String>,
    rejected_items: &mut Vec<(String, String)>,
) -> usize {
    let mut newly_committed_count = 0usize;
    for (item, maybe_key) in chunk.iter().zip(media_keys) {
        if let Some(media_key) = maybe_key {
            uploaded_items.insert(item.file_name.clone(), media_key);
            newly_committed_count += 1;
        } else {
            rejected_items.push((
                item.file_name.clone(),
                "File upload rejected by api".to_owned(),
            ));
            log_debug(
                "rpc.client",
                Some("item_upload_rejected"),
                &[("file", LogFieldValue::from(item.file_name.as_str()))],
                &format!(
                    "Error uploading item {}: File upload rejected by api",
                    item.file_name
                ),
            );
        }
    }
    newly_committed_count
}
