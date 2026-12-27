use std::collections::{HashMap, HashSet};
use std::fmt;
use std::time::Instant;

use w2g_core::datetime::{display_year_from_unix_secs, format_album_shard_title};
use w2g_core::logging::{LogFieldValue, log_debug, log_info, log_warn};
use w2g_core::shutdown::StopEvent;

use super::recovery::{TargetSlot, attach_to_slot};
use super::{AlbumStore, StoredAlbumRouting, StoredShardTarget, UploadItem, UploadResult};
use crate::collections::collection_members;
use crate::error::{RpcError, google_http_status};
use crate::pagination::retry_mutation_rpc;
use crate::rpc::client::{ALBUM_BATCH_SIZE, ALBUM_ITEM_LIMIT, Client};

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
