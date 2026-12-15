//! Google Photos favorites: curation flag for high-scoring photos.

use std::collections::{HashMap, HashSet};

pub use w2g_core::constants::DEFAULT_FAVORITE_MIN_SCORE;
use w2g_core::logging::{LogFieldValue, log_debug, log_info, log_warn};
use w2g_core::pacing::{RETRY_MUTATION, retry};
use w2g_core::shutdown::StopEvent;

use crate::error::{RpcError, google_http_status, is_fatal_google_error, normalize_auth_error};
use crate::metadata::{FavoritePhotoRow, MetadataStore};
use crate::rpc::client::Client;

/// Maximum number of photos sent in a single `SET_FAVORITE` RPC batch.
pub const FAVORITE_BATCH_SIZE: usize = 500;

fn is_http_bad_request(err: &RpcError) -> bool {
    google_http_status(err) == Some(400)
}

fn filter_active_items(
    db: &dyn MetadataStore,
    items: &[(String, String, String)],
) -> Result<Vec<(String, String, String)>, RpcError> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let pairs: Vec<(String, String)> = items
        .iter()
        .map(|(uid, pid, _)| (uid.clone(), pid.clone()))
        .collect();
    let mut active = db.filter_favoritable_photos(&pairs)?;
    let mut filtered = Vec::with_capacity(active.len());
    for (uid, pid, dedup_key) in items {
        if active.remove(&(uid.clone(), pid.clone())) {
            filtered.push((uid.clone(), pid.clone(), dedup_key.clone()));
        }
    }
    Ok(filtered)
}

fn unique_dedup_keys(items: &[(String, String, String)]) -> Vec<String> {
    let mut seen = HashSet::with_capacity(items.len());
    let mut keys = Vec::with_capacity(items.len());
    for (_, _, dk) in items {
        if seen.insert(dk.as_str()) {
            keys.push(dk.clone());
        }
    }
    keys
}

fn favorite_photo(
    gp_client: &Client,
    db: &dyn MetadataStore,
    dedup_key: &str,
    pid: &str,
    uid: &str,
    stop_event: Option<&StopEvent>,
) -> Result<bool, RpcError> {
    if stop_event.is_some_and(StopEvent::is_set) {
        return Ok(false);
    }
    let label = format!("Marking photo {pid} as favorite");
    match retry(
        || gp_client.set_favorite(dedup_key, true),
        RETRY_MUTATION,
        is_fatal_google_error,
        &label,
        stop_event,
        true,
    )
    .map_err(RpcError::from)
    {
        Ok(()) => {
            db.set_photo_favorite(uid, pid, true)?;
            Ok(true)
        }
        Err(err) => {
            if matches!(err, RpcError::Aborted(_)) || stop_event.is_some_and(StopEvent::is_set) {
                return Ok(false);
            }
            let err = normalize_auth_error(err);
            if matches!(err, RpcError::GoogleAuthExpired { .. }) {
                return Err(err);
            }
            if is_http_bad_request(&err)
                && db
                    .filter_favoritable_photos(&[(uid.to_owned(), pid.to_owned())])?
                    .is_empty()
            {
                log_debug(
                    "metadata.favorites",
                    Some("favorite_photo_skipped_retired"),
                    &[("pid", LogFieldValue::from(pid))],
                    &format!(
                        "Skipped favorite for photo {pid}: item is no longer uploaded in state.sqlite3."
                    ),
                );
                return Ok(false);
            }
            log_warn(
                "metadata.favorites",
                Some("favorite_photo_failed"),
                &[
                    ("pid", LogFieldValue::from(pid)),
                    ("error", LogFieldValue::from(err.to_string())),
                ],
                &format!("Could not favorite photo {pid} in Google Photos: {err}"),
            );
            Ok(false)
        }
    }
}

enum BatchFavoriteOutcome {
    Done(usize),
    RetryableError(RpcError),
}

fn send_batched_favorites(
    gp_client: &Client,
    db: &dyn MetadataStore,
    items: &[(String, String, String)],
    stop_event: Option<&StopEvent>,
) -> Result<BatchFavoriteOutcome, RpcError> {
    let dedup_keys = unique_dedup_keys(items);
    let label = format!("Marking {} photos as favorite", items.len());
    match retry(
        || gp_client.set_favorites(&dedup_keys, true),
        RETRY_MUTATION,
        is_fatal_google_error,
        &label,
        stop_event,
        true,
    )
    .map_err(RpcError::from)
    {
        Ok(()) => {
            let pairs: Vec<(String, String)> = items
                .iter()
                .map(|(uid, pid, _)| (uid.clone(), pid.clone()))
                .collect();
            db.set_photos_favorite(&pairs, true)?;
            Ok(BatchFavoriteOutcome::Done(items.len()))
        }
        Err(err) => {
            if matches!(err, RpcError::Aborted(_)) || stop_event.is_some_and(StopEvent::is_set) {
                return Ok(BatchFavoriteOutcome::Done(0));
            }
            let err = normalize_auth_error(err);
            if matches!(err, RpcError::GoogleAuthExpired { .. }) {
                return Err(err);
            }
            Ok(BatchFavoriteOutcome::RetryableError(err))
        }
    }
}

fn favorite_photo_chunk(
    gp_client: &Client,
    db: &dyn MetadataStore,
    items: &[(String, String, String)],
    stop_event: Option<&StopEvent>,
) -> Result<usize, RpcError> {
    if items.is_empty() || stop_event.is_some_and(StopEvent::is_set) {
        return Ok(0);
    }
    let active = filter_active_items(db, items)?;
    if active.is_empty() {
        return Ok(0);
    }
    if active.len() == 1 {
        let (uid, pid, dedup_key) = &active[0];
        return Ok(usize::from(favorite_photo(
            gp_client, db, dedup_key, pid, uid, stop_event,
        )?));
    }

    let first_err = match send_batched_favorites(gp_client, db, &active, stop_event)? {
        BatchFavoriteOutcome::Done(n) => return Ok(n),
        BatchFavoriteOutcome::RetryableError(err) => err,
    };

    let (fallback_items, fallback_err) = if is_http_bad_request(&first_err) {
        let refreshed = filter_active_items(db, &active)?;
        if refreshed.is_empty() {
            log_debug(
                "metadata.favorites",
                Some("favorite_batch_skipped_retired"),
                &[("count", LogFieldValue::from(active.len()))],
                &format!(
                    "Skipped favorite batch of {} photo(s): all items were retired concurrently.",
                    active.len()
                ),
            );
            return Ok(0);
        }
        if refreshed.len() < active.len() {
            if refreshed.len() == 1 {
                let (uid, pid, dedup_key) = &refreshed[0];
                return Ok(usize::from(favorite_photo(
                    gp_client, db, dedup_key, pid, uid, stop_event,
                )?));
            }
            match send_batched_favorites(gp_client, db, &refreshed, stop_event)? {
                BatchFavoriteOutcome::Done(n) => return Ok(n),
                BatchFavoriteOutcome::RetryableError(retry_err) => (refreshed, retry_err),
            }
        } else {
            (active, first_err)
        }
    } else {
        // 5xx/transport/etc: per-item fallback would storm retries per item.
        // Abort this chunk only; items stay unfavorited for a later run.
        log_warn(
            "metadata.favorites",
            Some("favorite_batch_aborted"),
            &[
                ("count", LogFieldValue::from(active.len())),
                ("error", LogFieldValue::from(first_err.to_string())),
            ],
            &format!(
                "Batched favorite call for {} photo(s) failed ({first_err}); aborting chunk instead of per-item fallback.",
                active.len()
            ),
        );
        return Ok(0);
    };

    if !is_http_bad_request(&fallback_err) {
        log_warn(
            "metadata.favorites",
            Some("favorite_batch_aborted"),
            &[
                ("count", LogFieldValue::from(fallback_items.len())),
                ("error", LogFieldValue::from(fallback_err.to_string())),
            ],
            &format!(
                "Refreshed favorite batch for {} photo(s) failed ({fallback_err}); aborting chunk instead of per-item fallback.",
                fallback_items.len()
            ),
        );
        return Ok(0);
    }

    log_debug(
        "metadata.favorites",
        Some("favorite_batch_fallback"),
        &[
            ("count", LogFieldValue::from(fallback_items.len())),
            ("error", LogFieldValue::from(fallback_err.to_string())),
        ],
        &format!(
            "Batched favorite call for {} photo(s) failed ({fallback_err}); falling back to single-item calls.",
            fallback_items.len()
        ),
    );
    let mut count = 0usize;
    for (uid, pid, dedup_key) in &fallback_items {
        if favorite_photo(gp_client, db, dedup_key, pid, uid, stop_event)? {
            count += 1;
        }
    }
    Ok(count)
}

/// Mark `(uid, pid, dedup_key)` items as favorite in Google Photos in batches of up to
/// [`FAVORITE_BATCH_SIZE`], skipping items that are no longer `Uploaded` or already favorited.
pub fn favorite_photos(
    gp_client: &Client,
    db: &dyn MetadataStore,
    items: &[(String, String, String)],
    stop_event: Option<&StopEvent>,
) -> Result<usize, RpcError> {
    if items.is_empty() || stop_event.is_some_and(StopEvent::is_set) {
        return Ok(0);
    }
    let mut marked = 0usize;
    for chunk in items.chunks(FAVORITE_BATCH_SIZE) {
        if stop_event.is_some_and(StopEvent::is_set) {
            break;
        }
        marked += favorite_photo_chunk(gp_client, db, chunk, stop_event)?;
    }
    Ok(marked)
}

/// Mark candidate rows as favorite in Google Photos and persist the flags.
pub fn apply_favorite_rows(
    gp_client: &Client,
    db: &dyn MetadataStore,
    rows: &[FavoritePhotoRow],
    stop_event: Option<&StopEvent>,
) -> Result<usize, RpcError> {
    if rows.is_empty() {
        return Ok(0);
    }
    let mut marked = 0usize;
    for chunk in rows.chunks(FAVORITE_BATCH_SIZE) {
        if stop_event.is_some_and(StopEvent::is_set) {
            break;
        }
        let items: Vec<(String, String, String)> = chunk
            .iter()
            .map(|r| (r.uid.clone(), r.pid.clone(), r.dedup_key.clone()))
            .collect();
        marked += favorite_photo_chunk(gp_client, db, &items, stop_event)?;
    }
    if marked > 0 {
        log_info(
            "metadata.favorites",
            Some("favorites_marked"),
            &[("marked", LogFieldValue::from(marked))],
            &format!("Marked {marked} photo(s) as favorite in Google Photos."),
        );
    }
    Ok(marked)
}

/// Query and mark qualifying high-scoring photos as favorite.
pub fn apply_favorites(
    gp_client: &Client,
    db: &dyn MetadataStore,
    min_score: f64,
    limit: Option<usize>,
    stop_event: Option<&StopEvent>,
    album_min_scores: Option<&HashMap<String, f64>>,
) -> Result<usize, RpcError> {
    let rows = db.get_favorite_candidates(min_score, limit, album_min_scores)?;
    apply_favorite_rows(gp_client, db, &rows, stop_event)
}
