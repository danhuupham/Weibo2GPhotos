//! Per-run read-only preflight for exact Google Photos destination bindings.

use w2g_core::logging::{LogFieldValue, log_warn};
use w2g_core::shutdown::StopEvent;
use w2g_db::SyncDatabase;
use w2g_gphotos::error::{RpcError, is_auth_failure};
use w2g_gphotos::rpc::client::{GPhotosClient, VerifiedAlbumBindings};

use crate::error::SyncError;

pub(super) struct DestinationPlan {
    pub albums: Vec<(String, Vec<String>)>,
    pub bindings: Option<VerifiedAlbumBindings>,
    pub blocked: Vec<String>,
}

impl DestinationPlan {
    pub(super) fn prepare(
        albums: &[(String, Vec<String>)],
        db: &SyncDatabase,
        client: &GPhotosClient,
        dry_run: bool,
        stop: &StopEvent,
    ) -> Result<Self, SyncError> {
        if dry_run || albums.is_empty() {
            return Ok(Self {
                albums: albums.to_vec(),
                bindings: None,
                blocked: Vec::new(),
            });
        }

        let mut allowed = Vec::with_capacity(albums.len());
        let mut blocked = Vec::new();
        let mut bindings = VerifiedAlbumBindings::new();
        for (name, uids) in albums {
            match verify_one_album(name, db, client, stop) {
                Ok(ids) => {
                    allowed.push((name.clone(), uids.clone()));
                    bindings.extend(ids);
                }
                Err(err) if err.is_google_auth_expired() || stop.is_set() => return Err(err),
                Err(err) => {
                    log_warn(
                        "sync_run",
                        Some("album_binding_blocked"),
                        &[("album", LogFieldValue::from(name.as_str()))],
                        &err.to_string(),
                    );
                    blocked.push(err.to_string());
                }
            }
        }
        Ok(Self {
            albums: allowed,
            bindings: Some(bindings),
            blocked,
        })
    }
}

pub(super) fn blocked_destination_result(blocked: &[String]) -> Result<(), SyncError> {
    if blocked.is_empty() {
        Ok(())
    } else {
        Err(SyncError::InvalidInput(format!(
            "Sync skipped destinations that could not be verified: {}",
            blocked.join("; ")
        )))
    }
}

fn verify_one_album(
    name: &str,
    db: &SyncDatabase,
    client: &GPhotosClient,
    stop: &StopEvent,
) -> Result<VerifiedAlbumBindings, SyncError> {
    let primary = db.albums.get_album_id(name)?.ok_or_else(|| {
        SyncError::InvalidInput(format!(
            "No Google Photos destination is bound to {name:?}. Run album bind before syncing."
        ))
    })?;
    let mut ids = vec![(None, primary)];
    ids.extend(
        db.albums
            .get_album_shards(name)?
            .into_iter()
            .map(|s| (Some(s.start_year), s.album_id)),
    );
    let mut bindings = VerifiedAlbumBindings::new();
    for (year, id) in ids {
        if stop.is_set() {
            return Err(SyncError::Interrupted(
                "Stopped during Google Photos destination checks.".to_owned(),
            ));
        }
        if let Some(owner) = db
            .albums
            .conflicting_album_binding(&id, Some((name, year)))?
        {
            return Err(SyncError::InvalidInput(format!(
                "Google Photos album ID {id:?} for {name:?} is also bound to {owner:?}. Use album bind to assign distinct destinations."
            )));
        }
        if let Err(err) = client.verify_album_destination(&id) {
            if is_auth_failure(&err) {
                return Err(SyncError::from_gphotos(err));
            }
            let target = year.map_or_else(
                || "primary album".to_owned(),
                |year| format!("shard starting in {year}"),
            );
            return Err(SyncError::from_gphotos(RpcError::AlbumBindingBlocked(
                format!(
                    "Cannot verify the Google Photos {target} for {name:?} ({id}): {err}. Check access or use album bind. The saved ID was not changed."
                ),
            )));
        }
        bindings.insert((name.to_owned(), year), id);
    }
    Ok(bindings)
}
