//! Local destination preflight and on-demand Google Photos destination verification.

use w2g_core::logging::{LogFieldValue, log_warn};
use w2g_core::shutdown::StopEvent;
use w2g_db::SyncDatabase;
use w2g_gphotos::error::{RpcError, is_auth_failure};
use w2g_gphotos::rpc::client::GPhotosClient;

use crate::error::SyncError;

pub(super) struct DestinationPlan {
    pub albums: Vec<(String, Vec<String>)>,
    pub blocked: Vec<String>,
}

impl DestinationPlan {
    /// Validate saved bindings locally without contacting Google Photos.
    ///
    /// Remote readability is checked later, when an album first has work.
    pub(super) fn prepare(
        albums: &[(String, Vec<String>)],
        db: &SyncDatabase,
        dry_run: bool,
        stop: &StopEvent,
    ) -> Result<Self, SyncError> {
        if dry_run {
            return Ok(Self {
                albums: albums.to_vec(),
                blocked: Vec::new(),
            });
        }

        let mut allowed = Vec::with_capacity(albums.len());
        let mut blocked = Vec::new();
        for (name, uids) in albums {
            match validate_local_binding(db, name, stop) {
                Ok(()) => allowed.push((name.clone(), uids.clone())),
                Err(err) if stop.is_set() => return Err(err),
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

/// Validate one saved album binding against local state only.
fn validate_local_binding(
    db: &SyncDatabase,
    name: &str,
    stop: &StopEvent,
) -> Result<(), SyncError> {
    for (year, id) in saved_album_ids(db, name)? {
        if stop.is_set() {
            return Err(SyncError::Interrupted(
                "Stopped during Google Photos destination checks.".to_owned(),
            ));
        }
        validate_local_id(db, name, year, &id)?;
    }
    Ok(())
}

fn saved_album_ids(db: &SyncDatabase, name: &str) -> Result<Vec<(Option<i32>, String)>, SyncError> {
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
    Ok(ids)
}

fn validate_local_id(
    db: &SyncDatabase,
    name: &str,
    year: Option<i32>,
    id: &str,
) -> Result<(), SyncError> {
    if id.trim().is_empty() {
        return Err(SyncError::InvalidInput(format!(
            "The Google Photos destination for {name:?} has an empty album ID. Run album bind before syncing."
        )));
    }
    if let Some(owner) = db
        .albums
        .conflicting_album_binding(id, Some((name, year)))?
    {
        return Err(SyncError::InvalidInput(format!(
            "Google Photos album ID {id:?} for {name:?} is also bound to {owner:?}. Use album bind to assign distinct destinations."
        )));
    }
    Ok(())
}

/// Verify the exact saved primary and shard IDs for `name` before its first remote write.
///
/// The client caches successful checks for the run and coalesces concurrent callers.
pub(crate) fn ensure_album_verified(
    db: &SyncDatabase,
    client: &GPhotosClient,
    name: &str,
    stop: &StopEvent,
) -> Result<(), SyncError> {
    ensure_album_verified_until(db, client, name, || stop.is_set())
}

/// Verify a backlog destination until either sync or its worker is stopped.
pub(crate) fn ensure_album_verified_until(
    db: &SyncDatabase,
    client: &GPhotosClient,
    name: &str,
    stopped: impl Fn() -> bool,
) -> Result<(), SyncError> {
    for (year, id) in saved_album_ids(db, name)? {
        if stopped() {
            return Err(SyncError::Interrupted(
                "Stopped during Google Photos destination checks.".to_owned(),
            ));
        }
        validate_local_id(db, name, year, &id)?;
        match client.ensure_album_destination_until(name, year, &id, &stopped) {
            Ok(()) => {}
            Err(err) if is_auth_failure(&err) => return Err(SyncError::from_gphotos(err)),
            Err(RpcError::Aborted(message)) => return Err(SyncError::Interrupted(message)),
            Err(err) => {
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
        }
    }
    Ok(())
}
