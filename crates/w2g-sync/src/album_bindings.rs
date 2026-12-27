//! Local destination preflight and on-demand Google Photos destination verification.

use w2g_core::shutdown::StopEvent;
use w2g_db::SyncDatabase;
use w2g_gphotos::error::{RpcError, is_auth_failure};
use w2g_gphotos::rpc::client::GPhotosClient;

use crate::error::SyncError;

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

/// Read the exact set of routes from one SQLite transaction (including orphan/cross-slot
/// conflicts). The uploader validates and routes from this same snapshot after Stage 2.
pub(crate) fn routing_snapshot(
    db: &SyncDatabase,
    name: &str,
) -> Result<w2g_gphotos::uploader::StoredAlbumRouting, w2g_db::DbError> {
    use w2g_gphotos::uploader::{StoredAlbumRouting, StoredShardTarget};
    let Some(record) = db.albums.run_binding(name)? else {
        return Ok(StoredAlbumRouting::default());
    };
    let conflicting = record.ambiguous();
    Ok(StoredAlbumRouting {
        number: Some(record.number),
        primary: record.primary,
        shards: record
            .shards
            .into_iter()
            .map(|s| StoredShardTarget {
                start_year: s.start_year,
                end_year: s.end_year,
                album_id: s.remote_id,
            })
            .collect(),
        conflicting,
    })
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
    let album = routing_snapshot(db, name)?;
    client.check_planned_album_routing(name, &album)?;
    if album.conflicting
        || album.primary.as_ref().is_none_or(|id| id.trim().is_empty())
        || album.shards.iter().any(|s| s.album_id.trim().is_empty())
    {
        return Err(SyncError::InvalidInput(format!(
            "No valid, unambiguous Google Photos destination is bound to {name:?}. Run album bind before syncing."
        )));
    }
    let slots = album
        .primary
        .as_deref()
        .into_iter()
        .map(|id| (None, id))
        .chain(
            album
                .shards
                .iter()
                .map(|s| (Some(s.start_year), s.album_id.as_str())),
        );
    for (year, id) in slots {
        if stopped() {
            return Err(SyncError::Interrupted(
                "Stopped during Google Photos destination checks.".to_owned(),
            ));
        }
        match client.ensure_album_destination_until(name, year, id, &stopped) {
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
    // Remote reads can block while a binding is replaced. Never stage a byte or
    // publish queued metadata to a replacement that this run did not authorize.
    if routing_snapshot(db, name)? != album {
        return Err(SyncError::InvalidInput(format!(
            "The Google Photos binding for {name:?} changed during verification. Start a new sync."
        )));
    }
    Ok(())
}
