//! High-level Google Photos RPC client: two-stage uploads, library pagination, albums, and metadata.
//!
//! Key items: `Client`, `StagedUpload`, `CommitOutcome`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::ControlFlow;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use url::form_urlencoded;
use w2g_core::logging::{LogFieldValue, log_debug, log_info, log_warn};
use w2g_core::pacing::{MAX_RETRY_AFTER_SECONDS, RetryErrorInfo, sleep_with_stop};
use w2g_core::shutdown::StopEvent;

use crate::dedup::{calculate_sha1_hash, encode_sha1_base64};
use crate::error::{
    RpcError, compact_error, google_http_status, is_auth_failure, normalize_auth_error,
    redact_error_urls,
};
use crate::pool::run_indexed_pool;
pub use crate::rpc::backend::RpcBackend;
use crate::rpc::gate::UploadConcurrencyGate;
use crate::rpc::protocol::{AlbumItem, CommitItem, DocumentCluster, LibraryPage, UploadQuality};
use crate::rpc::transport::{DEFAULT_TIMEOUT_SECS, RpcApi, parse_language};
use crate::uploader::StoredAlbumRouting;
pub use crate::uploader::UploadItem;

pub const ALBUM_ITEM_LIMIT: usize = 20_000;
pub const ALBUM_BATCH_SIZE: usize = 500;
/// Physical per-collection count at which attach pauses for that collection
/// (`ALBUM_ITEM_LIMIT - ALBUM_BATCH_SIZE`, one full chunk of headroom).
pub const COLLECTION_PAUSE_LIMIT: i64 = 19_500;
pub const COMMIT_BATCH_SIZE: usize = 50;
pub const FALLBACK_COMMIT_WORKERS: usize = 4;
/// Marks errors for items an ambiguous Stage 2 commit reply (count mismatch, undecodable
/// body, server/gateway error, or lost transport reply) could not resolve by SHA-1 lookup; they are not re-staged
/// in this run.
pub const COMMIT_MISMATCH_ERROR_PREFIX: &str = "commit-count-mismatch:";
const TRANSIENT_COMMIT_STATUSES: [u16; 2] = [409, 429];
const COMMIT_CONFLICT_STATUS: u16 = 409;
const COMMIT_CONFLICT_MAX_RETRIES: usize = 2;
const COMMIT_CONFLICT_BASE_DELAY_SECS: f64 = 2.5;

/// Result of Stage 1 Scotty uploads waiting for Stage 2 library commit.
#[derive(Debug, Clone, Default)]
pub struct StagedUpload {
    pub uploaded_items: HashMap<String, String>,
    pub staged_commits: Vec<CommitItem>,
    pub item_errors: HashMap<String, String>,
}

/// Detailed Stage 2 commit result mapping succeeded filenames to media keys and failed filenames to reasons.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommitOutcome {
    pub media_keys: HashMap<String, String>,
    pub item_errors: HashMap<String, String>,
}

/// Return `true` when the commit reply is ambiguous (the server may already have
/// committed before an internal/gateway failure, or its reply was lost,
/// undecodable or inconsistent): resolve by SHA-1 instead of re-committing.
#[must_use]
pub fn is_ambiguous_batch_commit_error(err: &RpcError) -> bool {
    matches!(
        err,
        RpcError::WireDecode(_)
            | RpcError::Transport { .. }
            | RpcError::BatchCommitCountMismatch { .. }
    ) || matches!(google_http_status(err), Some(500 | 502..=504))
}

/// Only explicit lock contention and throttling are eligible for ordinary
/// retries. A server/gateway failure may follow an accepted mutation.
#[must_use]
pub fn is_transient_batch_commit_error(err: &RpcError) -> bool {
    google_http_status(err).is_some_and(|status| TRANSIENT_COMMIT_STATUSES.contains(&status))
}

// A catalog entry with no ID represents multiple distinct albums with the exact title.
type AlbumTitleCatalog = HashMap<String, Option<String>>;

/// High-level Google Photos client.
pub struct Client {
    pub auth_data: String,
    pub language: String,
    pub timeout_secs: u64,
    pub api: Arc<dyn RpcBackend>,
    retry_sleeps_enabled: bool,
    upload_gate: UploadConcurrencyGate,
    remote_albums_cache: Mutex<Option<AlbumTitleCatalog>>,
    verified_album_bindings: Mutex<Option<AlbumBindingRun>>,
    album_binding_cv: Condvar,
    cluster_filters_cache: Mutex<Option<HashMap<String, DocumentCluster>>>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("auth_data", &"<redacted>")
            .field("language", &self.language)
            .field("timeout_secs", &self.timeout_secs)
            .finish_non_exhaustive()
    }
}

pub type GPhotosClient = Client;

type AmbiguousCommitResolution = (HashMap<String, String>, Vec<(String, String)>);

fn remember_album_title(catalog: &mut AlbumTitleCatalog, title: String, album_id: String) {
    catalog
        .entry(title)
        .and_modify(|known| {
            if known.as_deref() != Some(album_id.as_str()) {
                *known = None;
            }
        })
        .or_insert(Some(album_id));
}

fn album_id_in_catalog(
    catalog: &AlbumTitleCatalog,
    title: &str,
) -> Result<Option<String>, RpcError> {
    match catalog.get(title) {
        Some(None) => Err(RpcError::AmbiguousAlbumTitle {
            title: title.to_owned(),
        }),
        Some(Some(id)) => Ok(Some(id.clone())),
        None => Ok(None),
    }
}

/// Exact remote IDs verified for a live run, keyed by local album and optional shard start year.
pub type VerifiedAlbumBindings = HashMap<(String, Option<i32>), String>;

/// IDs supplied by the local run plan. None have been remotely verified.
pub type PlannedAlbumBindings = HashMap<String, StoredAlbumRouting>;

type AlbumBindingKey = (String, Option<i32>);
/// Each slot pins its first ID before the network request. An empty result is an active flight.
struct AlbumSlot {
    id: String,
    result: Option<Result<(), RpcError>>,
}

#[derive(Default)]
struct AlbumBindingRun {
    planned: Option<PlannedAlbumBindings>,
    generation: Arc<()>,
    slots: HashMap<AlbumBindingKey, AlbumSlot>,
}

/// Holds a live run's attachment guard until its workers finish.
#[derive(Debug)]
pub struct AlbumBindingGuard<'a>(&'a Client);

impl Drop for AlbumBindingGuard<'_> {
    fn drop(&mut self) {
        let mut state = w2g_core::lock_mutex(&self.0.verified_album_bindings);
        *state = None;
        drop(state);
        self.0.album_binding_cv.notify_all();
    }
}

/// Wake waiters even if the verifier panics; never publish into a later run.
struct AlbumVerificationFlight<'a> {
    client: &'a Client,
    generation: Arc<()>,
    binding: AlbumBindingKey,
    settled: bool,
}

impl AlbumVerificationFlight<'_> {
    fn finish(mut self, result: Result<(), RpcError>) -> Result<(), RpcError> {
        self.settled = true;
        self.publish(result)
    }

    fn publish(&self, result: Result<(), RpcError>) -> Result<(), RpcError> {
        let mut state = w2g_core::lock_mutex(&self.client.verified_album_bindings);
        let slot = state
            .as_mut()
            .filter(|run| Arc::ptr_eq(&run.generation, &self.generation))
            .and_then(|run| run.slots.get_mut(&self.binding))
            .ok_or_else(binding_run_ended)?;
        slot.result = Some(result.clone());
        drop(state);
        self.client.album_binding_cv.notify_all();
        result
    }
}

impl Drop for AlbumVerificationFlight<'_> {
    fn drop(&mut self) {
        if !self.settled {
            let _ = self.publish(Err(RpcError::Aborted(
                "Destination verification did not finish.".to_owned(),
            )));
        }
    }
}

fn binding_run_ended() -> RpcError {
    RpcError::Aborted("The destination verification run ended.".to_owned())
}

impl Client {
    /// Construct a client from `auth_data`.
    pub fn new(
        auth_data: &str,
        proxy: &str,
        language: &str,
        timeout_secs: Option<u64>,
    ) -> Result<Self, RpcError> {
        let resolved_auth = resolve_auth_data(auth_data)?;
        let lang = if language.is_empty() {
            let parsed = parse_language(&resolved_auth);
            if parsed.is_empty() {
                "en_US".to_owned()
            } else {
                parsed
            }
        } else {
            language.to_owned()
        };
        let timeout = timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS);
        log_info(
            "rpc.client",
            Some("client_init"),
            &[("lang", LogFieldValue::from(lang.as_str()))],
            &format!("Language: {lang}"),
        );
        let api = Arc::new(RpcApi::new(&resolved_auth, proxy, &lang, timeout)?);
        Ok(Self {
            auth_data: resolved_auth,
            language: lang,
            timeout_secs: timeout,
            api,
            retry_sleeps_enabled: true,
            upload_gate: UploadConcurrencyGate::default(),
            remote_albums_cache: Mutex::new(None),
            verified_album_bindings: Mutex::new(None),
            album_binding_cv: Condvar::new(),
            cluster_filters_cache: Mutex::new(None),
        })
    }

    /// Construct a client backed by a custom [`RpcBackend`] (for tests).
    #[must_use]
    pub fn with_backend(auth_data: &str, backend: Arc<dyn RpcBackend>) -> Self {
        let lang = {
            let parsed = parse_language(auth_data);
            if parsed.is_empty() {
                "en_US".to_owned()
            } else {
                parsed
            }
        };
        Self {
            auth_data: auth_data.to_owned(),
            language: lang,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            api: backend,
            retry_sleeps_enabled: true,
            upload_gate: UploadConcurrencyGate::default(),
            remote_albums_cache: Mutex::new(None),
            verified_album_bindings: Mutex::new(None),
            album_binding_cv: Condvar::new(),
            cluster_filters_cache: Mutex::new(None),
        }
    }

    /// Enable or disable real retry backoff sleeps on this client (for deterministic tests).
    #[must_use]
    pub const fn with_retry_sleeps(mut self, enabled: bool) -> Self {
        self.retry_sleeps_enabled = enabled;
        self
    }

    /// Return whether retry helpers using this client should sleep between attempts.
    #[must_use]
    pub const fn retry_sleeps_enabled(&self) -> bool {
        self.retry_sleeps_enabled
    }

    /// Lock serializing attach routing and shard repair for one logical album.
    /// Callers lock it (via `w2g_core::lock_mutex`) for the whole attach/repair so a
    /// repair's DB swap + shell deletion can never race an attach that read the old
    /// shard routing. Keyed by logical album name (stable across primary rebuilds)
    /// and process-global: sync and repair workers use different `Client` instances
    /// in the same process and must still exclude each other.
    pub fn album_lock(&self, album_name: &str) -> Arc<Mutex<()>> {
        static ALBUM_LOCKS: std::sync::OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> =
            std::sync::OnceLock::new();
        let locks = ALBUM_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
        let mut locks = w2g_core::lock_mutex(locks);
        let entry = locks
            .entry(album_name.to_owned())
            .or_insert_with(|| Arc::new(Mutex::new(())));
        Arc::clone(entry)
    }

    /// Lock `lock` (a per-album attach/repair mutex), polling `stop_event` so a
    /// shutdown cannot hang behind a long-running holder such as a shard repair.
    /// Returns `None` when the stop event fires first. A `None` stop event polls
    /// indefinitely, matching plain `lock_mutex` behavior for live callers. A
    /// poisoned mutex falls through to `w2g_core::lock_mutex`, which applies the
    /// workspace fatal-invariant policy.
    pub fn lock_album_stop_aware<'a>(
        lock: &'a Mutex<()>,
        stop_event: Option<&StopEvent>,
    ) -> Option<std::sync::MutexGuard<'a, ()>> {
        loop {
            match lock.try_lock() {
                Ok(guard) => return Some(guard),
                Err(std::sync::TryLockError::WouldBlock) => {
                    if stop_event.is_some_and(StopEvent::is_set) {
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(std::sync::TryLockError::Poisoned(_)) => {
                    return Some(w2g_core::lock_mutex(lock));
                }
            }
        }
    }

    /// Check an exact Google Photos album ID using a read-only collection request.
    ///
    /// This verifies readability, not ongoing write permission on a shared album.
    pub fn verify_album_destination(&self, album_id: &str) -> Result<(), RpcError> {
        if album_id.trim().is_empty() {
            return Err(RpcError::AlbumBindingBlocked(
                "The Google Photos album ID is empty.".to_owned(),
            ));
        }
        let payload = self
            .get_collection_page(album_id, "")
            .map_err(normalize_auth_error)?;
        let items = payload.get(1);
        if items.is_some_and(serde_json::Value::is_array)
            || (items.is_none_or(serde_json::Value::is_null)
                && payload
                    .get(3)
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|info| !info.is_empty()))
        {
            return Ok(());
        }
        Err(RpcError::WireDecode(
            "Google Photos did not return album data for this ID".to_owned(),
        ))
    }

    /// Start a run-scoped destination verification session with no pre-verified IDs.
    pub fn begin_album_bindings(&self) -> Result<AlbumBindingGuard<'_>, RpcError> {
        self.install_album_bindings(VerifiedAlbumBindings::new(), None)
    }

    /// Pin the locally planned IDs without trusting their remote readability.
    /// First use still performs the normal read-only remote check for every relevant slot.
    pub fn begin_planned_album_bindings(
        &self,
        planned: PlannedAlbumBindings,
    ) -> Result<AlbumBindingGuard<'_>, RpcError> {
        self.install_album_bindings(VerifiedAlbumBindings::new(), Some(planned))
    }

    /// Reject slot additions, removals or replacements since the execution plan was resolved.
    pub fn check_planned_album_routing(
        &self,
        album: &str,
        routing: &StoredAlbumRouting,
    ) -> Result<(), RpcError> {
        let current = w2g_core::lock_mutex(&self.verified_album_bindings);
        let Some(planned) = current.as_ref().and_then(|run| run.planned.as_ref()) else {
            return Ok(());
        };
        if !routing.conflicting && routing.number.is_some() && planned.get(album) == Some(routing) {
            return Ok(());
        }
        Err(RpcError::AlbumBindingBlocked(format!(
            "The Google Photos binding for {album:?} changed after sync planning. Refresh the plan and start a new sync."
        )))
    }

    /// Restrict attachments to the exact preflight IDs for this run.
    ///
    /// Unlike a lazy run, this seeds the verified set directly; callers can still
    /// extend it later through [`Self::ensure_album_destination`].
    pub fn enforce_album_bindings(
        &self,
        bindings: VerifiedAlbumBindings,
    ) -> Result<AlbumBindingGuard<'_>, RpcError> {
        self.install_album_bindings(bindings, None)
    }

    fn install_album_bindings(
        &self,
        bindings: VerifiedAlbumBindings,
        planned: Option<PlannedAlbumBindings>,
    ) -> Result<AlbumBindingGuard<'_>, RpcError> {
        let mut current = w2g_core::lock_mutex(&self.verified_album_bindings);
        if current.is_some() {
            return Err(RpcError::AlbumBindingBlocked(
                "A destination-verified run is already using this Google Photos client.".to_owned(),
            ));
        }
        *current = Some(AlbumBindingRun {
            planned,
            slots: bindings
                .into_iter()
                .map(|(key, id)| {
                    (
                        key,
                        AlbumSlot {
                            id,
                            result: Some(Ok(())),
                        },
                    )
                })
                .collect(),
            ..AlbumBindingRun::default()
        });
        Ok(AlbumBindingGuard(self))
    }

    /// Return `true` when a live run installed destination verification on this client.
    #[must_use]
    pub fn has_album_binding_run(&self) -> bool {
        w2g_core::lock_mutex(&self.verified_album_bindings).is_some()
    }

    /// Verify one exact saved destination on first use in this run.
    ///
    /// Concurrent callers for the same `(album, shard, ID)` share one network request.
    /// Successes and failures are cached until the [`AlbumBindingGuard`] is dropped.
    pub fn ensure_album_destination(
        &self,
        local_album: &str,
        shard_start: Option<i32>,
        album_id: &str,
        stop_event: Option<&StopEvent>,
    ) -> Result<(), RpcError> {
        self.ensure_album_destination_until(local_album, shard_start, album_id, || {
            stop_event.is_some_and(StopEvent::is_set)
        })
    }

    /// Like [`Self::ensure_album_destination`], with cancellation from the caller's run and worker.
    pub fn ensure_album_destination_until(
        &self,
        local_album: &str,
        shard_start: Option<i32>,
        album_id: &str,
        stopped: impl Fn() -> bool,
    ) -> Result<(), RpcError> {
        if album_id.trim().is_empty() {
            return Err(RpcError::AlbumBindingBlocked(
                "The Google Photos album ID is empty.".to_owned(),
            ));
        }
        let binding: AlbumBindingKey = (local_album.to_owned(), shard_start);
        let mut state = w2g_core::lock_mutex(&self.verified_album_bindings);
        let Some(initial) = state.as_ref() else {
            drop(state);
            return self.verify_album_destination(album_id);
        };
        let generation = Arc::clone(&initial.generation);
        loop {
            if stopped() {
                return Err(RpcError::Aborted(
                    "Stopped during Google Photos destination checks.".to_owned(),
                ));
            }
            let run = state
                .as_mut()
                .filter(|run| Arc::ptr_eq(&run.generation, &generation))
                .ok_or_else(binding_run_ended)?;
            if let Some(planned) = &run.planned
                && planned
                    .get(local_album)
                    .and_then(|slots| slots.remote_id(shard_start))
                    != Some(album_id)
            {
                return Err(RpcError::AlbumBindingBlocked(format!(
                    "The Google Photos slot for {local_album:?} no longer matches the sync plan."
                )));
            }
            if let Some(slot) = run.slots.get(&binding) {
                if slot.id != album_id {
                    return Err(RpcError::AlbumBindingBlocked(format!(
                        "The Google Photos binding for {local_album:?} changed from {:?} to {album_id:?} after this run started. Start a new sync to use the current binding.",
                        slot.id
                    )));
                }
                if let Some(result) = &slot.result {
                    return result.clone();
                }
                (state, _) = w2g_core::wait_condvar_timeout(
                    &self.album_binding_cv,
                    state,
                    Duration::from_millis(200),
                );
                continue;
            }
            run.slots.insert(
                binding.clone(),
                AlbumSlot {
                    id: album_id.to_owned(),
                    result: None,
                },
            );
            drop(state);
            let flight = AlbumVerificationFlight {
                client: self,
                generation,
                binding,
                settled: false,
            };
            return flight.finish(self.verify_album_destination(album_id));
        }
    }

    pub(crate) fn check_album_binding(
        &self,
        local_album: &str,
        shard_start: Option<i32>,
        album_id: Option<&str>,
    ) -> Result<(), RpcError> {
        let current = w2g_core::lock_mutex(&self.verified_album_bindings);
        let Some(run) = current.as_ref() else {
            return Ok(());
        };
        let Some(album_id) = album_id.filter(|id| !id.is_empty()) else {
            return Err(RpcError::AlbumBindingBlocked(format!(
                "No Google Photos destination is bound to {local_album:?}. Run album bind before syncing."
            )));
        };
        match run
            .slots
            .get(&(local_album.to_owned(), shard_start))
            .filter(|slot| matches!(slot.result, Some(Ok(()))))
            .map(|slot| slot.id.as_str())
        {
            Some(verified) if verified == album_id => Ok(()),
            Some(_) => Err(RpcError::AlbumBindingBlocked(format!(
                "The Google Photos binding for {local_album:?} changed after verification. Start a new sync to use the current binding."
            ))),
            None => Err(RpcError::AlbumBindingBlocked(format!(
                "The Google Photos destination for {local_album:?} was not verified before attachment."
            ))),
        }
    }

    /// Resolve only titles that identify exactly one remote album.
    pub(crate) fn find_album_id(
        &self,
        album_name: &str,
        refresh: bool,
    ) -> Result<Option<String>, RpcError> {
        if !refresh && let Some(catalog) = w2g_core::lock_mutex(&self.remote_albums_cache).as_ref()
        {
            return album_id_in_catalog(catalog, album_name);
        }

        // A failed listing is never "album missing": creating in that case could
        // create a duplicate album.
        let mut catalog = AlbumTitleCatalog::new();
        for album in self.list_albums().map_err(normalize_auth_error)? {
            remember_album_title(&mut catalog, album.title, album.album_id);
        }
        let found = album_id_in_catalog(&catalog, album_name);
        *w2g_core::lock_mutex(&self.remote_albums_cache) = Some(catalog);
        found
    }

    /// Record a known album in an already-loaded catalog without hiding conflicts.
    pub fn remember_remote_album(&self, album_name: &str, album_id: &str) {
        if let Some(catalog) = w2g_core::lock_mutex(&self.remote_albums_cache).as_mut() {
            remember_album_title(catalog, album_name.to_owned(), album_id.to_owned());
        }
    }

    /// Resolve a plain utility collection name to its canonical title and `field 8` filter bytes.
    pub fn resolve_named_collection_filter(
        &self,
        name: &str,
    ) -> Result<Option<(String, Vec<u8>)>, RpcError> {
        let key = name.trim().to_lowercase();
        if key.is_empty() {
            return Ok(None);
        }
        if key == "screenshots & recordings" {
            let filter = crate::rpc::protocol::encode_special_category_filter(14)?;
            return Ok(Some(("Screenshots & recordings".to_owned(), filter)));
        }
        {
            let guard = w2g_core::lock_mutex(&self.cluster_filters_cache);
            if let Some(map) = guard.as_ref() {
                return Ok(map
                    .get(&key)
                    .map(|c| (c.title.clone(), c.filter_bytes.clone())));
            }
        }
        let fetched = self.api.get_document_cluster_filters()?;
        let found = fetched
            .get(&key)
            .map(|c| (c.title.clone(), c.filter_bytes.clone()));
        let mut guard = w2g_core::lock_mutex(&self.cluster_filters_cache);
        *guard = Some(fetched);
        Ok(found)
    }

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

    pub fn set_caption(&self, dedup_key: &str, caption: &str) -> Result<(), RpcError> {
        self.api.set_item_caption(dedup_key, caption)
    }

    pub fn set_favorite(&self, dedup_key: &str, is_favorite: bool) -> Result<(), RpcError> {
        self.api.set_favorite(dedup_key, is_favorite)
    }

    pub fn set_favorites(&self, dedup_keys: &[String], is_favorite: bool) -> Result<(), RpcError> {
        if dedup_keys.is_empty() {
            return Ok(());
        }
        for batch in dedup_keys.chunks(ALBUM_BATCH_SIZE) {
            self.api.set_favorites(batch, is_favorite)?;
        }
        Ok(())
    }

    pub fn move_remote_media_to_trash(&self, dedup_keys: &[String]) -> Result<(), RpcError> {
        self.api.move_remote_media_to_trash(dedup_keys)
    }

    pub fn search_items_jspb(
        &self,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, RpcError> {
        self.api.search_items_jspb(args)
    }

    pub fn search_items_proto(&self, proto_bytes: &[u8]) -> Result<Vec<u8>, RpcError> {
        self.api.search_items_proto(proto_bytes)
    }

    pub fn get_user_trash_page(
        &self,
        page_token: Option<&str>,
    ) -> Result<serde_json::Value, RpcError> {
        self.api.get_user_trash_page(page_token)
    }

    pub fn restore_remote_media_from_trash(&self, dedup_keys: &[String]) -> Result<(), RpcError> {
        self.api.restore_remote_media_from_trash(dedup_keys)
    }

    /// Archive (`is_archived = true`) or unarchive (`false`) media items by deduplication keys.
    pub fn set_archived(&self, dedup_keys: &[String], is_archived: bool) -> Result<(), RpcError> {
        if dedup_keys.is_empty() {
            return Ok(());
        }
        let _guard = self.api.enter_priority_scope();
        self.api.set_archived(dedup_keys, is_archived)
    }

    /// Read one page of archived Google Photos items via `PhotosGetUserItems` (`sourceCode = 2`).
    pub fn get_user_archive_page(
        &self,
        page_token: Option<&str>,
        page_size: usize,
    ) -> Result<serde_json::Value, RpcError> {
        self.api.get_user_archive_page(page_token, page_size)
    }

    pub fn get_collection_page(
        &self,
        album_id: &str,
        page_token: &str,
    ) -> Result<serde_json::Value, RpcError> {
        self.api.get_collection_page(album_id, page_token)
    }

    pub fn set_collection_cover(
        &self,
        album_id: &str,
        thumbnail_url: &str,
        photo_id: &str,
        dedup_key: &str,
    ) -> Result<serde_json::Value, RpcError> {
        self.api
            .set_collection_cover(album_id, thumbnail_url, photo_id, dedup_key)
    }

    pub fn reorder_collection_by_timestamp(
        &self,
        album_id: &str,
        descending: bool,
    ) -> Result<serde_json::Value, RpcError> {
        self.api
            .reorder_collection_by_timestamp(album_id, descending)
    }

    pub fn remove_collections(&self, album_ids: &[String]) -> Result<(), RpcError> {
        self.api.remove_collections(album_ids)
    }

    /// Remove items from their album(s) by album-scoped item key (`arr[0]` of
    /// `PhotosGetCollection` rows). Photos survive in the library.
    pub fn remove_items_from_album(&self, album_item_keys: &[String]) -> Result<(), RpcError> {
        self.api.remove_items_from_album(album_item_keys)
    }

    /// Rename an album remotely by its album id/key. Idempotent.
    pub fn rename_album(&self, album_key: &str, new_name: &str) -> Result<(), RpcError> {
        self.api.rename_album(album_key, new_name)
    }

    fn iter_library_pages(
        &self,
        max_pages: usize,
        mut visitor: impl FnMut(usize, &LibraryPage) -> Result<bool, RpcError>,
    ) -> Result<(), RpcError> {
        let first = self.api.get_library_state("")?;
        if !visitor(0, &first)? {
            return Ok(());
        }
        let mut resume_token = first.resume_token;
        let mut seen_tokens: HashSet<String> = HashSet::new();
        let mut pages = 0usize;
        while !resume_token.is_empty() && (max_pages == 0 || pages < max_pages) {
            if !seen_tokens.insert(resume_token.clone()) {
                log_warn(
                    "rpc.client",
                    Some("library_pagination_stopped"),
                    &[],
                    "Stopping library pagination: repeated resume token encountered.",
                );
                break;
            }
            pages += 1;
            let page = self.api.get_library_page_init(&resume_token)?;
            if !visitor(pages, &page)? {
                break;
            }
            resume_token = page.resume_token;
        }
        Ok(())
    }

    /// Return every album of the Google Photos library.
    pub fn list_albums(&self) -> Result<Vec<AlbumItem>, RpcError> {
        let mut albums = Vec::new();
        self.iter_library_pages(0, |index, page| {
            if index > 0 && page.albums.is_empty() {
                return Ok(false);
            }
            albums.extend(page.albums.iter().cloned());
            Ok(true)
        })?;
        Ok(albums)
    }

    /// Resolve a mobile `media_key` from a 20-byte SHA-1 `dedup_key` via `FIND_REMOTE_MEDIA`.
    pub fn find_remote_media_by_dedup_key(
        &self,
        dedup_key: &str,
    ) -> Result<Option<String>, RpcError> {
        let Some(sha1) = crate::dedup::dedup_key_to_sha1_bytes(dedup_key) else {
            return Ok(None);
        };
        self.api
            .find_remote_media_by_hash(&sha1)
            .map(|opt| opt.filter(|k| !k.is_empty()))
    }

    /// Return `{file_name: dedup_key}` for library items up to `max_pages` init pages (0 = unlimited).
    pub fn list_library_dedup_keys(
        &self,
        max_pages: usize,
    ) -> Result<HashMap<String, String>, RpcError> {
        let mut keys = HashMap::new();
        self.iter_library_pages(max_pages, |_index, page| {
            for item in &page.items {
                if !item.file_name.is_empty() && !item.dedup_key.is_empty() {
                    keys.entry(item.file_name.clone())
                        .or_insert_with(|| item.dedup_key.clone());
                }
            }
            Ok(true)
        })?;
        Ok(keys)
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

    /// Create one or more albums (splitting above `ALBUM_ITEM_LIMIT = 20000`) and return created album IDs.
    pub fn add_to_album(
        &self,
        media_keys: &[String],
        album_name: &str,
    ) -> Result<Vec<String>, RpcError> {
        if media_keys.is_empty() {
            return Err(RpcError::Other("No media keys to add to album.".to_owned()));
        }
        if media_keys.len() > ALBUM_ITEM_LIMIT {
            log_warn(
                "rpc.client",
                Some("album_split_needed"),
                &[
                    ("items", LogFieldValue::from(media_keys.len())),
                    ("limit", LogFieldValue::from(ALBUM_ITEM_LIMIT)),
                ],
                &format!(
                    "{} items exceed the album limit of {ALBUM_ITEM_LIMIT}. They will be split into multiple albums.",
                    media_keys.len()
                ),
            );
        }

        let mut album_keys = Vec::new();
        let multi = media_keys.len() > ALBUM_ITEM_LIMIT;
        for (idx, album_batch) in media_keys.chunks(ALBUM_ITEM_LIMIT).enumerate() {
            let current_album_name = if multi {
                format!("{album_name} {}", idx + 1)
            } else {
                album_name.to_owned()
            };
            let split_at = album_batch.len().min(ALBUM_BATCH_SIZE);
            let (first_batch, rest) = album_batch.split_at(split_at);
            let current_album_key = self.api.create_album(&current_album_name, first_batch)?;
            album_keys.push(current_album_key.clone());
            self.add_media_batches(&current_album_key, rest)?;
        }
        Ok(album_keys)
    }

    /// Append `media_keys` to an existing album in chunks of `ALBUM_BATCH_SIZE`.
    pub fn add_to_existing_album(
        &self,
        media_keys: &[String],
        album_id: &str,
    ) -> Result<String, RpcError> {
        if media_keys.is_empty() {
            log_warn(
                "rpc.client",
                Some("empty_album_attach"),
                &[("album_id", LogFieldValue::from(album_id))],
                &format!("No media keys to add to album {album_id}, skipping."),
            );
            return Ok(album_id.to_owned());
        }
        if media_keys.len() > ALBUM_ITEM_LIMIT {
            log_warn(
                "rpc.client",
                Some("album_limit_exceeded"),
                &[
                    ("items", LogFieldValue::from(media_keys.len())),
                    ("limit", LogFieldValue::from(ALBUM_ITEM_LIMIT)),
                ],
                &format!(
                    "{} items exceed the album limit of {ALBUM_ITEM_LIMIT}. The api may reject items past the limit.",
                    media_keys.len()
                ),
            );
        }
        self.add_media_batches(album_id, media_keys)?;
        Ok(album_id.to_owned())
    }

    fn add_media_batches(
        &self,
        album_media_key: &str,
        media_keys: &[String],
    ) -> Result<(), RpcError> {
        let _guard = self.api.enter_priority_scope();
        for batch in media_keys.chunks(ALBUM_BATCH_SIZE) {
            self.api.add_media_to_album(album_media_key, batch)?;
        }
        Ok(())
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

fn resolve_auth_data(auth_data: &str) -> Result<String, RpcError> {
    if !auth_data.trim().is_empty() {
        return Ok(auth_data.to_owned());
    }
    Err(RpcError::InvalidAuthData(
        "`GP_AUTH_DATA` is not configured. Save it in Settings -> Accounts or run `weibo2gphotos auth set gp-auth`."
            .to_owned(),
    ))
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

/// Helper to build a `GP_AUTH_DATA` query string from pairs (for testing).
#[must_use]
pub fn encode_auth_pairs(pairs: &[(&str, &str)]) -> String {
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        serializer.append_pair(k, v);
    }
    serializer.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_auth_data_rejects_empty_and_whitespace_values() {
        assert!(matches!(
            resolve_auth_data(""),
            Err(RpcError::InvalidAuthData(_))
        ));
        assert!(matches!(
            resolve_auth_data("   "),
            Err(RpcError::InvalidAuthData(_))
        ));
        assert_eq!(
            resolve_auth_data("Token=explicit").ok(),
            Some("Token=explicit".to_owned())
        );
    }

    #[test]
    fn stop_aware_album_lock_returns_none_when_stop_fires_first() {
        let lock = Mutex::new(());
        let stop = StopEvent::new();
        let held = w2g_core::lock_mutex(&lock);
        stop.set();
        assert!(Client::lock_album_stop_aware(&lock, Some(&stop)).is_none());
        drop(held);
        assert!(Client::lock_album_stop_aware(&lock, Some(&stop)).is_some());
    }
}
