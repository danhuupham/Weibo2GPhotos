//! Startup displaced-trash, caption, and favorite backlog snapshot drained during idle periods.

use std::collections::HashSet;

use w2g_core::logging::{LogFieldValue, log_info, log_warn};
use w2g_core::models::FavoritePhotoRow;
use w2g_core::shutdown::StopEvent;
use w2g_db::core::SyncDatabase;
use w2g_gphotos::error::{RpcError, as_auth_expired_error, is_auth_failure};
use w2g_gphotos::metadata::captions::CAPTION_WORKERS;
use w2g_gphotos::metadata::favorites::apply_favorite_rows;
use w2g_gphotos::rpc::client::GPhotosClient;

use super::{SharedControl, WorkerConfig, is_stopping};
use crate::album_bindings::ensure_album_verified_until;
use crate::commit::caption_format::{CaptionEntry, apply_captions_for_photos};
use crate::commit::metadata::DbMetadataStore;
use crate::dedup::retire::{TrashTarget, trash_displaced_targets};
use crate::error::SyncError;

/// Number of startup caption backlog items processed per idle slice between live batches.
pub const STARTUP_CAPTION_SLICE: usize = 50;

/// Pre-captured startup displaced-trash, caption, and favorite backlog snapshots drained when idle.
#[derive(Debug, Clone, Default)]
pub struct StartupMetadataBacklog {
    pub displaced_trash: Vec<TrashTarget>,
    pub captions: Vec<CaptionEntry>,
    pub favorites: Vec<FavoritePhotoRow>,
}

impl StartupMetadataBacklog {
    /// Return `true` when there are no pending displaced trashes, captions, or favorites.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.displaced_trash.is_empty() && self.captions.is_empty() && self.favorites.is_empty()
    }
}

pub(crate) struct StartupDrainState {
    displaced_trash: Vec<TrashTarget>,
    captions: Vec<CaptionEntry>,
    caption_offset: usize,
    captions_applied: usize,
    favorites: Vec<FavoritePhotoRow>,
    destinations_gated: bool,
}

/// Whether one backlog unit may touch its destination.
enum DestinationGate {
    /// Only these albums were verified for this run.
    Verified(HashSet<String>),
    Auth(RpcError),
    Stopped,
}

impl DestinationGate {
    fn keeps(&self, album: Option<&str>) -> bool {
        match self {
            Self::Verified(verified) => album.is_some_and(|name| verified.contains(name)),
            Self::Auth(_) | Self::Stopped => false,
        }
    }
}

enum GateOutcome {
    Ready,
    Auth(RpcError),
    Stopped,
}

fn auth_rpc_error(err: SyncError) -> RpcError {
    match err {
        SyncError::GoogleAuthExpired(message) => RpcError::GoogleAuthExpired {
            message,
            status_code: Some(401),
        },
        other => RpcError::Other(other.to_string()),
    }
}

impl StartupDrainState {
    pub(crate) fn new(backlog: Option<StartupMetadataBacklog>) -> Self {
        let Some(b) = backlog else {
            return Self {
                displaced_trash: Vec::new(),
                captions: Vec::new(),
                caption_offset: 0,
                captions_applied: 0,
                favorites: Vec::new(),
                destinations_gated: true,
            };
        };
        if !b.displaced_trash.is_empty() {
            log_info(
                "post_batch.backlog",
                Some("startup_displaced_trash_drain"),
                &[("queued", LogFieldValue::Int(b.displaced_trash.len() as i64))],
                &format!(
                    "Retrying {} pending displaced Google Photos trash item(s) in the background.",
                    b.displaced_trash.len()
                ),
            );
        }
        if !b.captions.is_empty() {
            log_info(
                "post_batch.backlog",
                Some("startup_captions_drain"),
                &[("queued", LogFieldValue::Int(b.captions.len() as i64))],
                &format!(
                    "Draining {} missing Google Photos caption(s) in the background.",
                    b.captions.len()
                ),
            );
        }
        Self {
            displaced_trash: b.displaced_trash,
            captions: b.captions,
            caption_offset: 0,
            captions_applied: 0,
            favorites: b.favorites,
            destinations_gated: false,
        }
    }

    pub(crate) const fn has_pending(&self) -> bool {
        !self.displaced_trash.is_empty()
            || self.caption_offset < self.captions.len()
            || !self.favorites.is_empty()
    }

    fn clear(&mut self) {
        self.displaced_trash.clear();
        self.captions.clear();
        self.caption_offset = 0;
        self.favorites.clear();
    }

    /// Verify the destinations of the whole backlog once before its first mutation.
    ///
    /// Successful checks are shared with the sync's on-demand verifier. Without an
    /// installed run guard (legacy callers and dry runs) no extra remote check happens.
    fn gate_destinations(&mut self, cfg: &WorkerConfig, shared: &SharedControl) -> GateOutcome {
        let db = &cfg.db;
        if !cfg.gp_client.has_album_binding_run() {
            return GateOutcome::Ready;
        }
        let mut uid_albums = match db.albums.uid_to_album_map() {
            Ok(map) => map,
            Err(err) => {
                log_warn(
                    "post_batch.backlog",
                    None,
                    &[],
                    &format!("Could not resolve startup backlog albums: {err}"),
                );
                self.clear();
                return GateOutcome::Ready;
            }
        };
        let backlog_uids: HashSet<&str> = self
            .displaced_trash
            .iter()
            .map(|target| target.uid.as_str())
            .chain(self.captions.iter().map(|entry| entry.uid.as_str()))
            .chain(self.favorites.iter().map(|row| row.uid.as_str()))
            .collect();
        for uid in backlog_uids {
            if uid_albums.contains_key(uid) {
                continue;
            }
            match db.albums.album_name_for_uid(uid) {
                Ok(Some(name)) => {
                    uid_albums.insert(uid.to_owned(), name);
                }
                Ok(None) => {}
                Err(err) => log_warn(
                    "post_batch.backlog",
                    None,
                    &[("uid", LogFieldValue::from(uid))],
                    &format!(
                        "Could not resolve the album of UID {uid} for startup maintenance: {err}"
                    ),
                ),
            }
        }

        let mut albums: Vec<String> = Vec::new();
        for target in &self.displaced_trash {
            if let Some(name) = uid_albums.get(&target.uid) {
                albums.push(name.clone());
            }
        }
        for entry in &self.captions {
            if let Some(name) = uid_albums.get(&entry.uid) {
                albums.push(name.clone());
            }
        }
        for row in &self.favorites {
            if let Some(name) = row
                .album_name
                .clone()
                .or_else(|| uid_albums.get(&row.uid).cloned())
            {
                albums.push(name);
            }
        }

        // A shared library item may also be tracked by an album with no backlog
        // item of its own; verify those owners too or the shared key is dropped forever.
        let keys: HashSet<&str> = self
            .displaced_trash
            .iter()
            .map(|target| target.dedup_key.as_str())
            .chain(self.captions.iter().map(|entry| entry.dedup_key.as_str()))
            .chain(self.favorites.iter().map(|row| row.dedup_key.as_str()))
            .filter(|key| !key.is_empty())
            .collect();
        match db.photos.dedup_key_owner_albums(&keys) {
            Ok(owners) => albums.extend(owners),
            Err(err) => log_warn(
                "post_batch.backlog",
                None,
                &[],
                &format!("Could not resolve startup backlog owners: {err}"),
            ),
        }

        let gate = Self::gate_albums(cfg, shared, albums);
        match &gate {
            DestinationGate::Auth(err) => return GateOutcome::Auth(err.clone()),
            DestinationGate::Stopped => return GateOutcome::Stopped,
            DestinationGate::Verified(_) => {}
        }
        self.displaced_trash
            .retain(|target| gate.keeps(uid_albums.get(&target.uid).map(String::as_str)));
        self.captions
            .retain(|entry| gate.keeps(uid_albums.get(&entry.uid).map(String::as_str)));
        self.favorites.retain(|row| {
            gate.keeps(
                row.album_name
                    .as_deref()
                    .or_else(|| uid_albums.get(&row.uid).map(String::as_str)),
            )
        });
        self.restrict_shared_owners(db, &gate);
        GateOutcome::Ready
    }

    /// Drop items whose dedup key is also tracked by an album outside the verified set.
    fn restrict_shared_owners(&mut self, db: &SyncDatabase, gate: &DestinationGate) {
        let DestinationGate::Verified(verified) = gate else {
            return;
        };
        let keys: HashSet<&str> = self
            .displaced_trash
            .iter()
            .map(|target| target.dedup_key.as_str())
            .chain(self.captions.iter().map(|entry| entry.dedup_key.as_str()))
            .chain(self.favorites.iter().map(|row| row.dedup_key.as_str()))
            .collect();
        if keys.is_empty() {
            return;
        }
        let included: Vec<String> = verified.iter().cloned().collect();
        let owned = match db
            .photos
            .dedup_keys_owned_by_albums(&keys, Some(&included), &[])
        {
            Ok(owned) => owned,
            Err(err) => {
                log_warn(
                    "post_batch.backlog",
                    None,
                    &[],
                    &format!("Could not check startup backlog ownership: {err}"),
                );
                self.clear();
                return;
            }
        };
        self.displaced_trash
            .retain(|target| owned.contains(&target.dedup_key));
        self.captions
            .retain(|entry| owned.contains(&entry.dedup_key));
        self.favorites.retain(|row| owned.contains(&row.dedup_key));
    }

    fn gate_albums(
        cfg: &WorkerConfig,
        shared: &SharedControl,
        albums: impl IntoIterator<Item = String>,
    ) -> DestinationGate {
        let mut pending: Vec<String> = albums.into_iter().collect();
        pending.sort();
        pending.dedup();
        let mut verified = HashSet::new();
        for album in pending {
            match ensure_album_verified_until(&cfg.db, &cfg.gp_client, &album, || {
                shared.should_abort() || is_stopping(cfg)
            }) {
                Ok(()) => {
                    verified.insert(album);
                }
                Err(err) if err.is_google_auth_expired() => {
                    return DestinationGate::Auth(auth_rpc_error(err));
                }
                Err(SyncError::Interrupted(_)) => return DestinationGate::Stopped,
                Err(err) => {
                    log_warn(
                        "post_batch.backlog",
                        Some("startup_destination_blocked"),
                        &[("album", LogFieldValue::from(album.as_str()))],
                        &format!(
                            "Skipping startup maintenance for '{album}': its Google Photos destination could not be verified: {err}"
                        ),
                    );
                    w2g_core::lock_mutex(&shared.blocked_destinations).push(err.to_string());
                }
            }
        }
        DestinationGate::Verified(verified)
    }

    /// Apply one caption slice; `Some(fatal)` when a slice was handled.
    fn drain_captions(
        &mut self,
        gp_client: &GPhotosClient,
        db: &SyncDatabase,
        stop_event: Option<&StopEvent>,
        on_auth_error: &mut impl FnMut(RpcError),
    ) -> Option<bool> {
        if self.caption_offset >= self.captions.len() {
            return None;
        }
        let end = (self.caption_offset + STARTUP_CAPTION_SLICE).min(self.captions.len());
        let slice = &self.captions[self.caption_offset..end];
        self.caption_offset = end;
        if !slice.is_empty() {
            let meta_store = DbMetadataStore(db);
            match apply_captions_for_photos(
                gp_client,
                &meta_store,
                slice,
                stop_event,
                CAPTION_WORKERS,
            ) {
                Ok(n) => self.captions_applied += n,
                Err(err) if is_auth_failure(&err) => {
                    on_auth_error(as_auth_expired_error(err));
                    self.clear();
                    return Some(true);
                }
                Err(err) => {
                    log_warn(
                        "post_batch.backlog",
                        None,
                        &[],
                        &format!("Background startup caption repair failed: {err}"),
                    );
                    self.captions.clear();
                    self.caption_offset = 0;
                    return Some(false);
                }
            }
        }
        if self.caption_offset >= self.captions.len() {
            log_info(
                "post_batch.backlog",
                Some("startup_captions_done"),
                &[
                    ("applied", LogFieldValue::Int(self.captions_applied as i64)),
                    ("total", LogFieldValue::Int(self.captions.len() as i64)),
                ],
                &format!(
                    "Applied {} of {} missing Google Photos caption(s).",
                    self.captions_applied,
                    self.captions.len()
                ),
            );
            self.captions.clear();
            self.caption_offset = 0;
        }
        Some(false)
    }

    /// Execute one bounded backlog slice, returning `true` if a fatal auth error was hit.
    pub(super) fn step(&mut self, cfg: &WorkerConfig, shared: &SharedControl) -> bool {
        let gp_client = &cfg.gp_client;
        let db = &cfg.db;
        let stop_event = cfg.stop_event.as_ref().or(cfg.force_event.as_ref());
        let mut on_auth_error = |err| shared.record_auth_error(cfg, &err);
        if !self.destinations_gated {
            match self.gate_destinations(cfg, shared) {
                GateOutcome::Ready => self.destinations_gated = true,
                GateOutcome::Auth(err) => {
                    on_auth_error(err);
                    self.clear();
                    return true;
                }
                GateOutcome::Stopped => return false,
            }
        }

        // A slow read can finish after close() times out. Do not start a write
        // or mark a row applied when the coordinator no longer owns the work.
        if shared.should_abort() || is_stopping(cfg) {
            return false;
        }
        if !self.displaced_trash.is_empty() {
            let targets = std::mem::take(&mut self.displaced_trash);
            let total = targets.len();
            match trash_displaced_targets(
                gp_client,
                db,
                &targets,
                "startup displaced retry",
                "Displaced photo retry",
                stop_event,
            ) {
                Ok(trashed) => {
                    if trashed > 0 {
                        log_info(
                            "post_batch.backlog",
                            Some("startup_displaced_trash_done"),
                            &[
                                ("trashed", LogFieldValue::Int(trashed as i64)),
                                ("total", LogFieldValue::Int(total as i64)),
                            ],
                            &format!(
                                "Trashed {trashed} of {total} pending displaced Google Photos item(s)."
                            ),
                        );
                    }
                    return false;
                }
                Err(SyncError::GoogleAuthExpired(msg)) => {
                    on_auth_error(RpcError::GoogleAuthExpired {
                        message: msg,
                        status_code: Some(401),
                    });
                    self.clear();
                    return true;
                }
                Err(err) => {
                    log_warn(
                        "post_batch.backlog",
                        None,
                        &[],
                        &format!("Background startup displaced-trash retry failed: {err}"),
                    );
                    return false;
                }
            }
        }

        if let Some(fatal) = self.drain_captions(gp_client, db, stop_event, &mut on_auth_error) {
            return fatal;
        }

        let meta_store = DbMetadataStore(db);
        if !self.favorites.is_empty() {
            let favs = std::mem::take(&mut self.favorites);
            if let Err(err) = apply_favorite_rows(gp_client, &meta_store, &favs, stop_event) {
                if is_auth_failure(&err) {
                    on_auth_error(as_auth_expired_error(err));
                    self.clear();
                    return true;
                }
                log_warn(
                    "post_batch.backlog",
                    None,
                    &[],
                    &format!("Background startup favorite repair failed: {err}"),
                );
            }
        }
        false
    }
}
