use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use w2g_core::logging::{LogFieldValue, log_warn};
use w2g_core::shutdown::StopEvent;

use super::{ALBUM_BATCH_SIZE, ALBUM_ITEM_LIMIT, AlbumTitleCatalog, Client};
use crate::error::{RpcError, normalize_auth_error};
use crate::rpc::protocol::AlbumItem;
use crate::uploader::StoredAlbumRouting;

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
pub(super) struct AlbumBindingRun {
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
        self.read_album_destination(album_id, false).map(drop)
    }

    /// Observe the first collection page without retry or token replay. Return its cover photo ID
    /// if supplied. Success proves readability only, not write access or arbitrary membership.
    pub fn inspect_album_destination(&self, album_id: &str) -> Result<Option<String>, RpcError> {
        self.read_album_destination(album_id, true)
    }

    fn read_album_destination(
        &self,
        album_id: &str,
        observe_only: bool,
    ) -> Result<Option<String>, RpcError> {
        if album_id.trim().is_empty() {
            return Err(RpcError::AlbumBindingBlocked(
                "The Google Photos album ID is empty.".to_owned(),
            ));
        }
        let payload = if observe_only {
            self.api.observe_collection(album_id)
        } else {
            self.get_collection_page(album_id, "")
        }
        .map_err(normalize_auth_error)?;
        let items = payload.get(1);
        if items.is_some_and(serde_json::Value::is_array)
            || (items.is_none_or(serde_json::Value::is_null)
                && payload
                    .get(3)
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|info| !info.is_empty()))
        {
            return Ok(payload
                .as_array()
                .and_then(|arr| crate::collections::parse_collection_cover(arr))
                .filter(|id| !observe_only || !id.trim().is_empty()));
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
