//! Google Photos batch upload orchestration, album deduplication, and dead-id recovery.
//!
//! Key items: `UploadItem`, `stage_batch_upload`, `BatchUploadRequest`, `AlbumStore`.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

use w2g_core::datetime::{display_year_from_unix_secs, format_album_shard_title};
use w2g_core::logging::{LogFieldValue, log_debug, log_error, log_info, log_warn};
use w2g_core::pacing::{RETRY_MUTATION, RETRY_UPLOAD, sleep_with_stop};
use w2g_core::shutdown::StopEvent;

use crate::collections::{AlbumSortOrder, collection_members};
use crate::dedup::{calculate_sha1_hash, sha1_bytes_to_dedup_key};
use crate::error::{
    RpcError, compact_error, google_http_status, is_auth_failure, is_fatal_google_error,
    normalize_auth_error, redact_error_urls,
};
use crate::pagination::{retry_google_rpc_with, retry_mutation_rpc};
use crate::rpc::client::{
    ALBUM_BATCH_SIZE, ALBUM_ITEM_LIMIT, COLLECTION_PAUSE_LIMIT, COMMIT_MISMATCH_ERROR_PREFIX,
    Client, CommitOutcome, StagedSingleItem, StagedUpload,
};

const DEAD_ALBUM_STATUSES: [u16; 2] = [400, 403];

/// One in-memory media payload ready to upload to Google Photos.
#[derive(Clone)]
pub struct UploadItem {
    pub filename: String,
    pub data: Arc<[u8]>,
    pub timestamp: Option<i64>,
    pub hash_value: Option<Vec<u8>>,
    pub caption: Option<String>,
}

impl UploadItem {
    /// Construct an upload item, converting `data` into a shared `Arc<[u8]>`.
    #[must_use]
    pub fn new(
        filename: impl Into<String>,
        data: impl Into<Arc<[u8]>>,
        timestamp: Option<i64>,
        hash_value: Option<Vec<u8>>,
        caption: Option<String>,
    ) -> Self {
        Self {
            filename: filename.into(),
            data: data.into(),
            timestamp,
            hash_value,
            caption,
        }
    }

    /// Key of the bytes sent to Stage 1, also used for durable commit recovery.
    #[must_use]
    pub fn dedup_key(&self) -> String {
        match self.hash_value.as_deref() {
            Some(bytes) if !bytes.is_empty() => sha1_bytes_to_dedup_key(bytes),
            _ => sha1_bytes_to_dedup_key(&calculate_sha1_hash(&self.data).0),
        }
    }
}

impl fmt::Debug for UploadItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UploadItem")
            .field("filename", &self.filename)
            .field("data_len", &self.data.len())
            .field("timestamp", &self.timestamp)
            .finish_non_exhaustive()
    }
}

/// Result of a batch upload to Google Photos.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UploadResult {
    pub count: usize,
    pub filenames: HashSet<String>,
    pub media_keys: HashMap<String, String>,
    pub dedup_keys: HashMap<String, String>,
    pub item_errors: HashMap<String, String>,
}

/// Failure of a batch upload that keeps the library commit result when only the album attach failed.
#[derive(Debug, thiserror::Error)]
pub enum BatchUploadError {
    /// The library commit itself failed; no media keys were committed.
    #[error("{0}")]
    Library(#[source] RpcError),
    /// The library commit succeeded but attaching the committed items to the album failed.
    #[error("Attaching committed upload to album failed: {source}")]
    AttachFailed {
        /// Committed library upload result with valid `media_keys` and `dedup_keys`.
        committed: Box<UploadResult>,
        /// Album attach error.
        #[source]
        source: RpcError,
    },
}

/// Concurrency used on retry attempts (`attempt > 1`) so remaining large files get more bandwidth.
#[must_use]
pub fn retry_upload_concurrency(concurrency: usize) -> usize {
    (concurrency / 2).clamp(1, 4)
}

/// One stored overflow shard target for routing older photos during batch upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredShardTarget {
    pub start_year: i32,
    pub end_year: i32,
    pub album_id: String,
}

/// Single routing snapshot consumed by attachment. An ordinary sync must match its pinned
/// local number, complete non-conflicting year ranges and Google Photos IDs.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct StoredAlbumRouting {
    pub number: Option<u32>,
    pub primary: Option<String>,
    pub shards: Vec<StoredShardTarget>,
    pub conflicting: bool,
}

impl StoredAlbumRouting {
    pub(crate) fn remote_id(&self, start: Option<i32>) -> Option<&str> {
        match start {
            None => self.primary.as_deref(),
            Some(year) => self
                .shards
                .iter()
                .find(|s| s.start_year == year)
                .map(|s| s.album_id.as_str()),
        }
    }
}

/// Posts sharing a dedup key in one album, including confirmed upload checkpoints.
#[derive(Debug, Default)]
pub struct StoredRepost {
    pub media_keys: Vec<String>,
    pub years: Vec<i32>,
}

/// Persistence interface for reading and updating Google Photos album IDs.
pub trait AlbumStore: Send + Sync {
    fn get_album_id(&self, album_name: &str) -> Result<Option<String>, RpcError>;
    fn set_album_id(&self, album_name: &str, album_id: &str) -> Result<(), RpcError>;
    fn mark_sorted(&self, _album_name: &str) -> Result<(), RpcError> {
        Ok(())
    }
    fn get_album_shards(&self, _album_name: &str) -> Result<Vec<StoredShardTarget>, RpcError> {
        Ok(Vec::new())
    }
    /// Standalone callers need no local number. A planned run requires an atomic inventory,
    /// so stores used by ordinary sync must override this method.
    fn routing_snapshot(&self, name: &str) -> Result<StoredAlbumRouting, RpcError> {
        Ok(StoredAlbumRouting {
            primary: self.get_album_id(name)?,
            shards: self.get_album_shards(name)?,
            ..Default::default()
        })
    }
    fn reposts(
        &self,
        _album_name: &str,
        _media_keys: &[String],
        _dedup_keys: &[&str],
    ) -> Result<HashMap<String, StoredRepost>, RpcError> {
        Ok(HashMap::new())
    }
    /// Return only keys whose previous membership can be removed in this run.
    /// A store without ownership information does not grant removal authority.
    fn authorized_repost_removals(
        &self,
        _album_name: &str,
        _keys: &HashSet<&str>,
    ) -> Result<HashSet<String>, RpcError> {
        Ok(HashSet::new())
    }
    fn set_album_shard_id(
        &self,
        _album_name: &str,
        _start_year: i32,
        _end_year: i32,
        _album_id: &str,
        _sort_synced: bool,
    ) -> Result<(), RpcError> {
        Ok(())
    }
    fn mark_shard_sorted(&self, _album_name: &str, _start_year: i32) -> Result<(), RpcError> {
        Ok(())
    }
    /// Tracked physical item count (and dirty flag) for one collection album id.
    /// `None` means untracked; attach then applies no pause guard for it.
    fn physical_state(&self, _album_id: &str) -> Result<(Option<i64>, bool), RpcError> {
        Ok((None, false))
    }
    /// Adjust a tracked physical count; `mark_dirty` records intent before an add RPC.
    fn bump_physical(
        &self,
        _album_id: &str,
        _delta: i64,
        _mark_dirty: bool,
    ) -> Result<(), RpcError> {
        Ok(())
    }
    /// Set a tracked physical count outright (reconciliation after reading a collection).
    fn set_physical(&self, _album_id: &str, _count: i64, _dirty: bool) -> Result<(), RpcError> {
        Ok(())
    }
}

/// One batch whose Stage 1 Scotty uploads finished ahead of Stage 2 commit.
#[derive(Debug, Clone)]
pub struct StagedBatch {
    pub staged: StagedUpload,
    pub started_at: Instant,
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

/// Request parameters for attaching already-committed items to one album via [`attach_uploaded_items_to_album`].
#[derive(Clone, Copy)]
pub struct AttachAlbumRequest<'a> {
    pub items: &'a [UploadItem],
    pub album_name: &'a str,
    pub db: &'a dyn AlbumStore,
    pub batch: usize,
    pub stop_event: Option<&'a StopEvent>,
    pub started_at: Instant,
}

impl fmt::Debug for AttachAlbumRequest<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AttachAlbumRequest")
            .field("items_len", &self.items.len())
            .field("album_name", &self.album_name)
            .field("batch", &self.batch)
            .finish_non_exhaustive()
    }
}

/// Request parameters for [`upload_batch_to_album`].
#[derive(Clone, Copy)]
pub struct BatchUploadRequest<'a> {
    pub items: &'a [UploadItem],
    pub album_name: &'a str,
    pub db: &'a dyn AlbumStore,
    pub threads: usize,
    pub max_upload_attempts: usize,
    pub batch: usize,
    pub force_upload: bool,
    pub stop_event: Option<&'a StopEvent>,
    pub staged: Option<&'a StagedBatch>,
}

impl fmt::Debug for BatchUploadRequest<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BatchUploadRequest")
            .field("items_len", &self.items.len())
            .field("album_name", &self.album_name)
            .field("threads", &self.threads)
            .field("max_upload_attempts", &self.max_upload_attempts)
            .field("batch", &self.batch)
            .field("force_upload", &self.force_upload)
            .finish_non_exhaustive()
    }
}

/// Run Stage 1 Scotty upload for a single item, redacting URLs and normalizing auth failures.
pub fn stage_one_upload(
    gp_client: &Client,
    item: &UploadItem,
    max_concurrent: usize,
    force_upload: bool,
    prioritize: bool,
    stop_event: Option<&StopEvent>,
) -> Result<StagedSingleItem, RpcError> {
    gp_client
        .stage_single_item(item, force_upload, max_concurrent, prioritize, stop_event)
        .map_err(|mut err| {
            redact_error_urls(&mut err);
            normalize_auth_error(err)
        })
}

/// Run Stage 1 Scotty uploads for `items_to_upload`, normalizing auth failures.
pub fn stage_batch_upload(
    gp_client: &Client,
    items_to_upload: &[UploadItem],
    threads: usize,
    force_upload: bool,
    stop_event: Option<&StopEvent>,
) -> Result<StagedBatch, RpcError> {
    let started_at = Instant::now();
    let staged = gp_client
        .stage_upload(items_to_upload, threads, force_upload, stop_event)
        .map_err(normalize_auth_error)?;
    Ok(StagedBatch { staged, started_at })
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

fn warn_split_album(album_name: &str, created_keys: &[String]) {
    let overflow: String = created_keys[1..]
        .iter()
        .enumerate()
        .map(|(i, key)| format!("'{album_name} {}' (id {key})", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    log_warn(
        "uploader",
        Some("album_split"),
        &[
            ("album", LogFieldValue::from(album_name)),
            ("parts", LogFieldValue::from(created_keys.len())),
        ],
        &format!(
            "Album '{album_name}' exceeded the Google Photos item limit and was split into {} albums; tracking only '{album_name} 1' (id {}). Untracked overflow album(s): {overflow}.",
            created_keys.len(),
            created_keys[0]
        ),
    );
}

enum TargetSlot<'a> {
    Primary {
        album_name: &'a str,
        db: &'a dyn AlbumStore,
    },
    Shard {
        logical_album: &'a str,
        start_year: i32,
        end_year: i32,
        shard_title: String,
        db: &'a dyn AlbumStore,
    },
}

impl TargetSlot<'_> {
    fn remote_title(&self) -> &str {
        match self {
            Self::Primary { album_name, .. } => album_name,
            Self::Shard { shard_title, .. } => shard_title.as_str(),
        }
    }

    fn store(&self) -> &dyn AlbumStore {
        match self {
            Self::Primary { db, .. } | Self::Shard { db, .. } => *db,
        }
    }

    fn save_album_id(&self, album_id: &str) -> Result<(), RpcError> {
        match self {
            Self::Primary { album_name, db } => db.set_album_id(album_name, album_id),
            Self::Shard {
                logical_album,
                start_year,
                end_year,
                db,
                ..
            } => db.set_album_shard_id(logical_album, *start_year, *end_year, album_id, false),
        }
    }

    fn mark_sorted(&self) -> Result<(), RpcError> {
        match self {
            Self::Primary { album_name, db } => db.mark_sorted(album_name),
            Self::Shard {
                logical_album,
                start_year,
                db,
                ..
            } => db.mark_shard_sorted(logical_album, *start_year),
        }
    }
}

fn attach_to_slot_retried(
    gp_client: &Client,
    slot: &TargetSlot<'_>,
    media_keys: &[String],
    album_id: &str,
    stop_event: Option<&StopEvent>,
) -> Result<(), RpcError> {
    let album_name = slot.remote_title();
    let label = format!("Attaching items to album '{album_name}'");

    retry_google_rpc_with(
        RETRY_MUTATION,
        &label,
        stop_event,
        true,
        || {
            log_debug(
                "uploader",
                Some("album_attach"),
                &[
                    ("album", LogFieldValue::from(album_name)),
                    ("album_id", LogFieldValue::from(album_id)),
                    ("items", LogFieldValue::from(media_keys.len())),
                ],
                &format!(
                    "Adding {} items to existing album '{album_name}' ({album_id})...",
                    media_keys.len()
                ),
            );
            if let Err(error) = gp_client.add_to_existing_album(media_keys, album_id) {
                let err = normalize_auth_error(error);
                if is_auth_failure(&err) {
                    return Err(err);
                }
                let status = google_http_status(&err);
                // 404 can mean a pending photo is gone rather than the album. Only
                // permit photo-level recovery if the exact destination remains readable.
                if status == Some(404) {
                    match gp_client.verify_album_destination(album_id) {
                        Ok(()) => return Err(err),
                        Err(check) if is_auth_failure(&check) => return Err(check),
                        Err(_) => {}
                    }
                } else if !status.is_some_and(|status| DEAD_ALBUM_STATUSES.contains(&status)) {
                    return Err(err);
                }
                return Err(RpcError::AlbumBindingBlocked(format!(
                    "Google Photos refused the saved destination for {album_name:?} ({album_id}). Its binding was not changed. Check access or use album bind to choose a replacement."
                )));
            }
            Ok(())
        },
        |err| is_fatal_google_error(err) || google_http_status(err) == Some(404),
        |delay, stop| sleep_for_client(gp_client, delay, stop),
    )
}

fn create_or_adopt_album(
    gp_client: &Client,
    album_name: &str,
    media_keys: &[String],
    stop_event: Option<&StopEvent>,
) -> Result<(String, bool), RpcError> {
    let attempt = AtomicUsize::new(0);
    let label = format!("Creating album '{album_name}'");
    let unconfirmed_flag = AtomicBool::new(false);

    retry_google_rpc_with(
        RETRY_MUTATION,
        &label,
        stop_event,
        true,
        || {
            unconfirmed_flag.store(false, Ordering::SeqCst);
            let cur = attempt.fetch_add(1, Ordering::SeqCst);
            let proactive_refresh = cur > 0;
            if let Some(adopted) = gp_client.find_album_id(album_name, proactive_refresh)? {
                log_info(
                    "uploader",
                    Some("album_adopted"),
                    &[
                        ("album", LogFieldValue::from(album_name)),
                        ("album_id", LogFieldValue::from(adopted.as_str())),
                    ],
                    &format!(
                        "Adopting existing album '{album_name}' ({adopted}) instead of creating a duplicate."
                    ),
                );
                return Ok((adopted, true));
            }

            log_info(
                "uploader",
                Some("album_creating"),
                &[
                    ("album", LogFieldValue::from(album_name)),
                    ("items", LogFieldValue::from(media_keys.len())),
                ],
                &format!(
                    "Creating new album '{album_name}' with {} items...",
                    media_keys.len()
                ),
            );
            let created_keys = match gp_client.add_to_album(media_keys, album_name) {
                Ok(keys) => keys,
                Err(err) => {
                    let err = normalize_auth_error(err);
                    if is_fatal_google_error(&err) {
                        return Err(err);
                    }
                    if let Some(adopted) = gp_client.find_album_id(album_name, true)? {
                        log_warn(
                            "uploader",
                            Some("album_adopted_after_error"),
                            &[
                                ("album", LogFieldValue::from(album_name)),
                                ("album_id", LogFieldValue::from(adopted.as_str())),
                            ],
                            &format!(
                                "Album '{album_name}' was not confirmed created ({err}); adopting the existing album {adopted} instead of creating a duplicate."
                            ),
                        );
                        return Ok((adopted, true));
                    }
                    return Err(err);
                }
            };
            if created_keys.is_empty() {
                unconfirmed_flag.store(true, Ordering::SeqCst);
                return Err(RpcError::Other(format!(
                    "Google Photos returned no album id for the new album '{album_name}'"
                )));
            }
            if created_keys.len() > 1 {
                warn_split_album(album_name, &created_keys);
            }
            gp_client.remember_remote_album(album_name, &created_keys[0]);
            Ok((created_keys[0].clone(), false))
        },
        |err| is_fatal_google_error(err) || unconfirmed_flag.load(Ordering::SeqCst),
        |delay, stop| sleep_for_client(gp_client, delay, stop),
    )
}

fn apply_newest_first_sort_order_slot(
    gp_client: &Client,
    slot: &TargetSlot<'_>,
    album_id: &str,
    stop_event: Option<&StopEvent>,
) {
    let album_name = slot.remote_title();
    let label = format!("Setting sort order of album '{album_name}' ({album_id})");
    let res = retry_google_rpc_with(
        RETRY_MUTATION,
        &label,
        stop_event,
        true,
        || {
            gp_client.reorder_collection_by_timestamp(
                album_id,
                AlbumSortOrder::NewestFirst.is_descending(),
            )
        },
        is_fatal_google_error,
        |delay, stop| sleep_for_client(gp_client, delay, stop),
    );
    match res {
        Ok(_) => {
            if let Err(err) = slot.mark_sorted() {
                log_warn(
                    "uploader",
                    Some("sort_order_mark_failed"),
                    &[
                        ("album", LogFieldValue::from(album_name)),
                        ("album_id", LogFieldValue::from(album_id)),
                        ("error", LogFieldValue::from(err.to_string())),
                    ],
                    &format!(
                        "Set sort order for album '{album_name}' ({album_id}) but failed to record sort_synced: {err}"
                    ),
                );
            } else {
                log_info(
                    "uploader",
                    Some("album_sort_order_set"),
                    &[
                        ("album", LogFieldValue::from(album_name)),
                        ("album_id", LogFieldValue::from(album_id)),
                        (
                            "sort_order",
                            LogFieldValue::from(AlbumSortOrder::NewestFirst.as_str()),
                        ),
                    ],
                    &format!(
                        "Set album '{album_name}' ({album_id}) sort order to {}.",
                        AlbumSortOrder::NewestFirst
                    ),
                );
            }
        }
        Err(err) => {
            log_warn(
                "uploader",
                Some("sort_order_failed"),
                &[
                    ("album", LogFieldValue::from(album_name)),
                    ("album_id", LogFieldValue::from(album_id)),
                    ("error", LogFieldValue::from(err.to_string())),
                ],
                &format!("Failed to set sort order for album '{album_name}' ({album_id}): {err}"),
            );
        }
    }
}

/// Pause guard + overcount-biased physical bump before an add RPC to `album_id`:
/// the tracked count is incremented (and marked dirty) before the RPC so a crash
/// can never under-count, and attach pauses the collection at the pause limit
/// instead of pushing past Google's hard per-album ceiling.
/// Returns the exact tracked count before the bump when it was clean (`Some`),
/// so a successful attach can clear the dirty flag with the exact new count.
fn guard_and_bump_collection(
    slot: &TargetSlot<'_>,
    album_id: &str,
    incoming: usize,
) -> Result<Option<i64>, RpcError> {
    let db = slot.store();
    let (count, dirty) = db.physical_state(album_id)?;
    if count.is_some_and(|tracked| tracked >= COLLECTION_PAUSE_LIMIT) {
        let album_name = slot.remote_title();
        log_warn(
            "uploader",
            Some("collection_paused"),
            &[
                ("album", LogFieldValue::from(album_name)),
                ("album_id", LogFieldValue::from(album_id)),
                (
                    "physical_count",
                    LogFieldValue::from(count.unwrap_or_default()),
                ),
            ],
            &format!(
                "Album '{album_name}' collection {album_id} is paused at its physical limit; items stay pending until shard repair frees space."
            ),
        );
        return Err(RpcError::Other(format!(
            "collection {album_id} paused at physical limit {COLLECTION_PAUSE_LIMIT}"
        )));
    }
    db.bump_physical(album_id, i64::try_from(incoming).unwrap_or(i64::MAX), true)?;
    Ok(match (count, dirty) {
        (Some(tracked), false) => Some(tracked),
        _ => None,
    })
}

fn confirm_physical_count(slot: &TargetSlot<'_>, album_id: &str, before: i64, added: usize) {
    let total = before.saturating_add(i64::try_from(added).unwrap_or(i64::MAX));
    if let Err(err) = slot.store().set_physical(album_id, total, false) {
        log_warn(
            "uploader.attach",
            Some("physical_count_confirm_failed"),
            &[
                ("album_id", LogFieldValue::Str(album_id.to_owned())),
                ("error", LogFieldValue::Str(err.to_string())),
            ],
            &format!("Failed to confirm physical count for album {album_id}: {err}"),
        );
    }
}

fn attach_to_slot(
    gp_client: &Client,
    slot: &TargetSlot<'_>,
    stored_album_id: Option<&str>,
    media_keys: &[String],
    stop_event: Option<&StopEvent>,
) -> Result<(), RpcError> {
    let (local_album, shard_start) = match slot {
        TargetSlot::Primary { album_name, .. } => (*album_name, None),
        TargetSlot::Shard {
            logical_album,
            start_year,
            ..
        } => (*logical_album, Some(*start_year)),
    };
    gp_client.check_album_binding(local_album, shard_start, stored_album_id)?;
    if let Some(stored_id) = stored_album_id.filter(|s| !s.is_empty()) {
        let exact_before = guard_and_bump_collection(slot, stored_id, media_keys.len())?;
        attach_to_slot_retried(gp_client, slot, media_keys, stored_id, stop_event)?;
        if let Some(before) = exact_before {
            // The bump was the only uncertainty: confirm the exact count clean.
            confirm_physical_count(slot, stored_id, before, media_keys.len());
        }
        return Ok(());
    }

    let remote_name = slot.remote_title();
    let (album_id, append_needed) =
        create_or_adopt_album(gp_client, remote_name, media_keys, stop_event)?;
    if append_needed {
        let exact_before = guard_and_bump_collection(slot, &album_id, media_keys.len())?;
        attach_to_slot_retried(gp_client, slot, media_keys, &album_id, stop_event)?;
        if let Some(before) = exact_before {
            confirm_physical_count(slot, &album_id, before, media_keys.len());
        }
    } else {
        // Fresh album already holds exactly these keys (or a dirty-marked superset
        // when Google split internally); record the count for the pause guard.
        let known = i64::try_from(media_keys.len()).unwrap_or(i64::MAX);
        slot.store()
            .set_physical(&album_id, known, known > 20_000)?;
    }
    slot.save_album_id(&album_id)?;
    if !append_needed {
        apply_newest_first_sort_order_slot(gp_client, slot, &album_id, stop_event);
    }
    Ok(())
}

fn log_attach_timing(album: &str, items: usize, started: Instant, detail: String) {
    log_info(
        "uploader.attach",
        Some("attach_timing"),
        &[
            ("album", LogFieldValue::Str(album.to_owned())),
            ("items", LogFieldValue::from(items)),
            (
                "duration_ms",
                LogFieldValue::Int(
                    i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX),
                ),
            ),
            ("detail", LogFieldValue::Str(detail)),
        ],
        &format!("Attach timing for '{album}': {items} item(s)."),
    );
}

#[derive(Default)]
struct ShardBatch {
    add: Vec<String>,
    reposts: HashMap<String, String>,
    remove: HashSet<String>,
}

// A collection read or detach 404 must never trigger the stale-photo reupload path.
fn membership_error(err: RpcError) -> RpcError {
    if google_http_status(&err) == Some(404) {
        RpcError::AlbumBindingBlocked(format!("Cannot reconcile shard membership: {err}"))
    } else {
        err
    }
}

fn read_members(
    client: &Client,
    req: &AttachAlbumRequest<'_>,
    id: &str,
) -> Result<HashMap<String, String>, RpcError> {
    let members = collection_members(client, id, None, req.stop_event).map_err(membership_error)?;
    req.db
        .set_physical(id, i64::try_from(members.len()).unwrap_or(i64::MAX), false)?;
    Ok(members)
}

fn attach_shard_batch(
    client: &Client,
    req: &AttachAlbumRequest<'_>,
    slot: &TargetSlot<'_>,
    id: Option<&str>,
    batch: &mut ShardBatch,
) -> Result<(), RpcError> {
    if batch.reposts.is_empty() {
        return attach_to_slot(client, slot, id, &batch.add, req.stop_event);
    }
    let id =
        id.ok_or_else(|| RpcError::AlbumBindingBlocked("Missing repost destination.".into()))?;
    let members = read_members(client, req, id)?;
    batch.reposts.retain(|key, _| !members.contains_key(key));
    batch.add.extend(batch.reposts.values().cloned());
    if batch.add.is_empty() {
        return Ok(());
    }
    if members.len() + batch.add.len() > ALBUM_ITEM_LIMIT {
        return Err(RpcError::Other(
            "No room to attach reposts before removing old memberships.".into(),
        ));
    }
    attach_to_slot(client, slot, Some(id), &batch.add, req.stop_event)?;
    if !batch.reposts.is_empty() {
        req.db.bump_physical(id, 0, true)?;
        let confirmed = read_members(client, req, id)?;
        if batch.reposts.keys().any(|key| !confirmed.contains_key(key)) {
            return Err(RpcError::Other(
                "Unconfirmed repost destination. No removals sent.".into(),
            ));
        }
    }
    Ok(())
}

fn detach_reposts(
    client: &Client,
    req: &AttachAlbumRequest<'_>,
    id: &str,
    keys: &HashSet<String>,
) -> Result<(), RpcError> {
    let members = read_members(client, req, id)?;
    let pending: Vec<_> = keys
        .iter()
        .filter(|key| members.contains_key(*key))
        .collect();
    let mut removed = HashSet::new();
    for chunk in pending.chunks(ALBUM_BATCH_SIZE) {
        let requested = chunk.iter().map(|key| key.as_str()).collect();
        // Recheck after the destination has been confirmed and before each mutation,
        // including a retry. A newly known alias must not expand removal authority.
        retry_mutation_rpc(
            "Detaching reposts from previous shards",
            client.retry_sleeps_enabled(),
            req.stop_event,
            || {
                let allowed = req
                    .db
                    .authorized_repost_removals(req.album_name, &requested)?;
                let ids: Vec<_> = allowed
                    .iter()
                    .filter_map(|key| members.get(key).cloned())
                    .collect();
                if ids.is_empty() {
                    return Ok(());
                }
                if client.has_album_binding_run() {
                    let routing = req.db.routing_snapshot(req.album_name)?;
                    client.check_planned_album_routing(req.album_name, &routing)?;
                }
                req.db.bump_physical(id, 0, true)?;
                client.remove_items_from_album(&ids)?;
                removed.extend(allowed);
                Ok(())
            },
        )
        .map_err(membership_error)?;
    }
    // Re-read even for an empty successful set: a failed commit reply may have
    // changed membership before ownership was rechecked on retry.
    if !pending.is_empty() {
        let after = read_members(client, req, id)?;
        if removed.iter().any(|key| after.contains_key(key)) {
            return Err(RpcError::Other(
                "Repost still present in previous shard.".into(),
            ));
        }
    }
    Ok(())
}

fn plan_shard_batches(
    req: &AttachAlbumRequest<'_>,
    shards: &[StoredShardTarget],
    all_upload_results: &HashMap<String, String>,
    dedup_keys: &HashMap<String, String>,
    media_keys: &[String],
) -> Result<Vec<ShardBatch>, RpcError> {
    // The final bucket is the primary, including gaps outside saved year ranges.
    let target = |year| {
        shards
            .iter()
            .position(|s| (s.start_year..=s.end_year).contains(&year))
            .unwrap_or(shards.len())
    };
    let mut batches: Vec<_> = (0..=shards.len()).map(|_| ShardBatch::default()).collect();
    let mut newest = HashMap::new();
    for item in req.items {
        if let Some(mk) = all_upload_results.get(&item.filename) {
            let timestamp = newest.entry(mk).or_insert(item.timestamp);
            *timestamp = (*timestamp).max(item.timestamp);
        }
    }
    let dedups: Vec<_> = dedup_keys.values().map(String::as_str).collect();
    let reposts = req.db.reposts(req.album_name, media_keys, &dedups)?;
    let keys = reposts.keys().map(String::as_str).collect();
    let authorized = req.db.authorized_repost_removals(req.album_name, &keys)?;
    for (dk, post) in reposts {
        let mut years = post.years;
        let mut current = None;
        for mk in post.media_keys {
            if let Some(ts) = newest.remove(&mk) {
                years.extend(ts.and_then(display_year_from_unix_secs));
                current = Some(mk);
            }
        }
        let Some(mk) = current else { continue };
        let dest = years.iter().copied().max().map_or(shards.len(), target);
        if authorized.contains(&dk) {
            for src in years.into_iter().map(target).filter(|&idx| idx != dest) {
                batches[src].remove.insert(dk.clone());
            }
        }
        // The canonical destination is independent of removal permission:
        // attach the selected photo there and leave any protected memberships intact.
        batches[dest].reposts.insert(dk, mk);
    }
    for mk in media_keys {
        if let Some(ts) = newest.remove(mk) {
            let dest = ts
                .and_then(display_year_from_unix_secs)
                .map_or(shards.len(), target);
            batches[dest].add.push(mk.clone());
        }
    }
    Ok(batches)
}

fn attach_batch_routing_shards(
    gp_client: &Client,
    req: &AttachAlbumRequest<'_>,
    all_upload_results: &HashMap<String, String>,
    dedup_keys: &HashMap<String, String>,
    media_keys: &[String],
) -> Result<(), RpcError> {
    let routing = req.db.routing_snapshot(req.album_name)?;
    gp_client.check_planned_album_routing(req.album_name, &routing)?;
    let StoredAlbumRouting {
        primary, shards, ..
    } = routing;
    if shards.is_empty() {
        let started = Instant::now();
        let slot = TargetSlot::Primary {
            album_name: req.album_name,
            db: req.db,
        };
        let res = attach_to_slot(
            gp_client,
            &slot,
            primary.as_deref(),
            media_keys,
            req.stop_event,
        );
        let elapsed_ms = started.elapsed().as_millis();
        log_attach_timing(
            req.album_name,
            media_keys.len(),
            started,
            format!("primary:{elapsed_ms}ms"),
        );
        return res;
    }

    let mut batches = plan_shard_batches(req, &shards, all_upload_results, dedup_keys, media_keys)?;

    let album_id = |idx: usize| {
        shards
            .get(idx)
            .map_or(primary.as_deref(), |s| Some(s.album_id.as_str()))
    };
    for (idx, batch) in batches.iter().enumerate() {
        if !batch.reposts.is_empty() || !batch.remove.is_empty() {
            let start = shards.get(idx).map(|s| s.start_year);
            let id = album_id(idx).filter(|s| !s.is_empty()).ok_or_else(|| {
                RpcError::AlbumBindingBlocked("Missing album binding for a repost.".into())
            })?;
            gp_client.check_album_binding(req.album_name, start, Some(id))?;
        }
    }
    let attach_started = Instant::now();
    let mut segments = Vec::new();
    for (idx, batch) in batches.iter_mut().enumerate() {
        if batch.add.is_empty() && batch.reposts.is_empty() {
            continue;
        }
        let slot = match shards.get(idx) {
            Some(s) => TargetSlot::Shard {
                logical_album: req.album_name,
                start_year: s.start_year,
                end_year: s.end_year,
                shard_title: format_album_shard_title(req.album_name, s.start_year, s.end_year),
                db: req.db,
            },
            None => TargetSlot::Primary {
                album_name: req.album_name,
                db: req.db,
            },
        };
        let started = Instant::now();
        let res = attach_shard_batch(gp_client, req, &slot, album_id(idx), batch);
        segments.push(format!(
            "{}:{}ms/{}",
            slot.remote_title(),
            started.elapsed().as_millis(),
            batch.add.len()
        ));
        if let Err(err) = res {
            log_attach_timing(
                req.album_name,
                media_keys.len(),
                attach_started,
                segments.join(","),
            );
            return Err(err);
        }
    }
    // All destinations must be confirmed before the first scoped detach.
    for (idx, batch) in batches.iter().enumerate() {
        if !batch.remove.is_empty()
            && let Some(id) = album_id(idx)
        {
            detach_reposts(gp_client, req, id, &batch.remove)?;
        }
    }
    log_attach_timing(
        req.album_name,
        media_keys.len(),
        attach_started,
        segments.join(","),
    );
    Ok(())
}

fn log_batch_upload_summary(
    batch: usize,
    album_name: &str,
    uploaded_count: usize,
    total_count: usize,
    elapsed_secs: f64,
    stopped: bool,
) {
    let batch_prefix = if batch > 0 {
        format!("Batch {batch}: ")
    } else {
        String::new()
    };
    log_debug(
        "uploader",
        Some("batch_upload_summary"),
        &[
            ("batch", LogFieldValue::from(batch)),
            ("album", LogFieldValue::from(album_name)),
            ("uploaded", LogFieldValue::from(uploaded_count)),
            ("total", LogFieldValue::from(total_count)),
        ],
        &format!(
            "{batch_prefix}Uploaded {uploaded_count}/{total_count} items to album '{album_name}' in {elapsed_secs:.1}s."
        ),
    );
    if uploaded_count < total_count && !stopped {
        log_warn(
            "uploader",
            Some("batch_upload_partial"),
            &[
                ("batch", LogFieldValue::from(batch)),
                ("album", LogFieldValue::from(album_name)),
                ("uploaded", LogFieldValue::from(uploaded_count)),
                ("total", LogFieldValue::from(total_count)),
            ],
            &format!(
                "{batch_prefix}Only {uploaded_count} of {total_count} item(s) reached album '{album_name}'; the remaining photo(s) stay pending and are uploaded by the next run."
            ),
        );
    }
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

/// Attach one album's subset of items from `library_res` to `req.album_name` (routing year shards).
pub fn attach_uploaded_items_to_album(
    gp_client: &Client,
    req: AttachAlbumRequest<'_>,
    library_res: &UploadResult,
) -> Result<UploadResult, RpcError> {
    if req.items.is_empty() {
        return Ok(UploadResult::default());
    }

    let mut album_media_keys = HashMap::new();
    let mut album_dedup_keys = HashMap::new();
    let mut album_item_errors = HashMap::new();
    let mut ordered_media_keys = Vec::new();
    let mut successful_filenames = HashSet::new();

    for item in req.items {
        if let Some(mk) = library_res.media_keys.get(&item.filename) {
            ordered_media_keys.push(mk.clone());
            album_media_keys.insert(item.filename.clone(), mk.clone());
            successful_filenames.insert(item.filename.clone());
            if let Some(dk) = library_res.dedup_keys.get(&item.filename) {
                album_dedup_keys.insert(item.filename.clone(), dk.clone());
            }
        } else if let Some(err_text) = library_res.item_errors.get(&item.filename) {
            album_item_errors.insert(item.filename.clone(), err_text.clone());
        }
    }

    if ordered_media_keys.is_empty() {
        return Ok(UploadResult {
            item_errors: album_item_errors,
            ..UploadResult::default()
        });
    }

    let _priority_guard = gp_client.api.enter_priority_scope();
    // Serialize attach routing against shard repair for this logical album: the
    // repair's DB swap + shell deletion must never interleave with an attach that
    // read the previous shard routing.
    let album_lock = gp_client.album_lock(req.album_name);
    let lock_started = Instant::now();
    let lock_result = Client::lock_album_stop_aware(&album_lock, req.stop_event);
    let lock_wait_ms = i64::try_from(lock_started.elapsed().as_millis()).unwrap_or(i64::MAX);
    if lock_wait_ms > 1_000 {
        log_warn(
            "uploader.attach",
            Some("album_lock_wait"),
            &[
                ("album", LogFieldValue::Str(req.album_name.to_owned())),
                ("wait_ms", LogFieldValue::Int(lock_wait_ms)),
            ],
            &format!(
                "Waited {lock_wait_ms}ms for album lock of '{}'.",
                req.album_name
            ),
        );
    }
    let Some(_album_guard) = lock_result else {
        return Err(RpcError::Other(
            "Album attach aborted while waiting for the album lock.".to_owned(),
        ));
    };
    attach_batch_routing_shards(
        gp_client,
        &req,
        &album_media_keys,
        &album_dedup_keys,
        &ordered_media_keys,
    )?;
    log_batch_upload_summary(
        req.batch,
        req.album_name,
        ordered_media_keys.len(),
        req.items.len(),
        req.started_at.elapsed().as_secs_f64(),
        req.stop_event.is_some_and(StopEvent::is_set),
    );

    Ok(UploadResult {
        count: ordered_media_keys.len(),
        filenames: successful_filenames,
        media_keys: album_media_keys,
        dedup_keys: album_dedup_keys,
        item_errors: album_item_errors,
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
