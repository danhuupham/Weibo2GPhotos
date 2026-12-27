//! Google Photos captions: concurrent `set_caption` application and library `dedup_key` backfill.
//!
//! Newly uploaded items send captions natively in Stage 2 `COMMIT_UPLOAD` (field `20` -> Description),
//! while repair passes send single-item `set_caption` RPCs concurrently across `CAPTION_WORKERS` threads.

use std::ops::ControlFlow;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use w2g_core::logging::{LogFieldValue, log_info, log_warn};
use w2g_core::pacing::RETRY_MUTATION;
use w2g_core::shutdown::StopEvent;

use crate::error::{RpcError, is_fatal_google_error, normalize_auth_error};
use crate::metadata::MetadataStore;
use crate::pagination::retry_google_rpc_with;
use crate::pool::run_indexed_pool;
use crate::rpc::client::Client;

pub const CAPTION_WORKERS: usize = 6;
pub const CAPTION_SYNC_CHUNK: usize = 100;

/// One uploaded photo paired with its already-formatted Google Photos caption text.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PreparedCaption {
    pub uid: String,
    pub pid: String,
    pub dedup_key: String,
    pub caption: String,
}

enum RpcOutcome {
    Applied,
    Failed,
    Skipped,
}

fn wait_either_stop(seconds: f64, primary: Option<&StopEvent>, secondary: &StopEvent) -> bool {
    if primary.is_some_and(StopEvent::is_set) || secondary.is_set() {
        return true;
    }
    let dur = Duration::from_secs_f64(seconds.max(0.0));
    if let Some(p) = primary {
        let deadline = Instant::now() + dur;
        loop {
            if p.is_set() || secondary.is_set() {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let step = (deadline - now).min(Duration::from_millis(50));
            if p.wait_timeout(step) || secondary.is_set() {
                return true;
            }
        }
    }
    secondary.wait_timeout(dur)
}

fn send_caption_rpc(
    gp_client: &Client,
    entry: &PreparedCaption,
    stop_event: Option<&StopEvent>,
    auth_stop: &StopEvent,
) -> Result<RpcOutcome, RpcError> {
    if stop_event.is_some_and(StopEvent::is_set) || auth_stop.is_set() {
        return Ok(RpcOutcome::Skipped);
    }
    let label = format!("Setting the Google Photos caption of photo {}", entry.pid);
    match retry_google_rpc_with(
        RETRY_MUTATION,
        &label,
        stop_event,
        true,
        || gp_client.set_caption(&entry.dedup_key, &entry.caption),
        is_fatal_google_error,
        |secs, primary| {
            if !gp_client.retry_sleeps_enabled() {
                return primary.is_some_and(StopEvent::is_set) || auth_stop.is_set();
            }
            wait_either_stop(secs, primary, auth_stop)
        },
    ) {
        Ok(()) => Ok(RpcOutcome::Applied),
        Err(err) => {
            let err = normalize_auth_error(err);
            if matches!(err, RpcError::GoogleAuthExpired { .. }) {
                return Err(err);
            }
            if stop_event.is_some_and(StopEvent::is_set) || auth_stop.is_set() {
                return Ok(RpcOutcome::Skipped);
            }
            log_warn(
                "metadata.captions",
                Some("set_caption_failed"),
                &[
                    ("pid", LogFieldValue::from(entry.pid.as_str())),
                    ("error", LogFieldValue::from(err.to_string())),
                ],
                &format!(
                    "Could not set the Google Photos caption of photo {}: {err}",
                    entry.pid
                ),
            );
            Ok(RpcOutcome::Failed)
        }
    }
}

fn flush_caption_outcomes(
    db: &dyn MetadataStore,
    applied: &[PreparedCaption],
    failed: &[PreparedCaption],
) -> Result<(), RpcError> {
    if !applied.is_empty() {
        let keys: Vec<(String, String)> = applied
            .iter()
            .map(|e| (e.uid.clone(), e.pid.clone()))
            .collect();
        db.mark_captions_applied(&keys)?;
    }
    if !failed.is_empty() {
        let keys: Vec<(String, String)> = failed
            .iter()
            .map(|e| (e.uid.clone(), e.pid.clone()))
            .collect();
        db.mark_captions_failed(&keys)?;
    }
    Ok(())
}

fn apply_caption_chunk(
    gp_client: &Client,
    db: &dyn MetadataStore,
    chunk: &[PreparedCaption],
    workers: usize,
    stop_event: Option<&StopEvent>,
) -> Result<usize, RpcError> {
    if chunk.is_empty() || stop_event.is_some_and(StopEvent::is_set) {
        return Ok(0);
    }
    let auth_stop = StopEvent::new();
    let max_workers = workers.max(1).min(chunk.len());
    let applied_lock: Mutex<Vec<PreparedCaption>> = Mutex::new(Vec::new());
    let failed_lock: Mutex<Vec<PreparedCaption>> = Mutex::new(Vec::new());
    let auth_error_lock: Mutex<Option<RpcError>> = Mutex::new(None);

    run_indexed_pool(
        chunk,
        max_workers,
        || stop_event.is_some_and(StopEvent::is_set) || auth_stop.is_set(),
        |_idx, entry| match send_caption_rpc(gp_client, entry, stop_event, &auth_stop) {
            Ok(RpcOutcome::Applied) => {
                w2g_core::lock_mutex(&applied_lock).push(entry.clone());
                ControlFlow::Continue(())
            }
            Ok(RpcOutcome::Failed) => {
                w2g_core::lock_mutex(&failed_lock).push(entry.clone());
                ControlFlow::Continue(())
            }
            Ok(RpcOutcome::Skipped) => ControlFlow::Continue(()),
            Err(err) => {
                auth_stop.set();
                let mut slot = w2g_core::lock_mutex(&auth_error_lock);
                if slot.is_none() {
                    *slot = Some(err);
                }
                ControlFlow::Break(())
            }
        },
    );

    let applied = std::mem::take(&mut *w2g_core::lock_mutex(&applied_lock));
    let failed = std::mem::take(&mut *w2g_core::lock_mutex(&failed_lock));
    flush_caption_outcomes(db, &applied, &failed)?;
    let auth_err = std::mem::take(&mut *w2g_core::lock_mutex(&auth_error_lock));
    if let Some(err) = auth_err {
        return Err(err);
    }
    Ok(applied.len())
}

/// Apply pre-formatted Google Photos captions concurrently across `workers` threads.
///
/// Empty captions are marked applied directly in `db` without RPC traffic; items with empty
/// `dedup_key` are skipped.
pub fn apply_prepared_captions(
    gp_client: &Client,
    db: &dyn MetadataStore,
    items: &[PreparedCaption],
    workers: usize,
    stop_event: Option<&StopEvent>,
    chunk_size: usize,
    mut on_progress: Option<&mut dyn FnMut(usize, usize)>,
) -> Result<usize, RpcError> {
    if items.is_empty() || stop_event.is_some_and(StopEvent::is_set) {
        return Ok(0);
    }

    let mut empty_items: Vec<(String, String)> = Vec::new();
    let mut non_empty: Vec<PreparedCaption> = Vec::new();
    for item in items {
        if item.dedup_key.is_empty() {
            continue;
        }
        if item.caption.is_empty() {
            empty_items.push((item.uid.clone(), item.pid.clone()));
        } else {
            non_empty.push(item.clone());
        }
    }

    if !empty_items.is_empty() {
        db.mark_captions_applied(&empty_items)?;
    }
    if non_empty.is_empty() {
        if let Some(cb) = on_progress.as_mut() {
            cb(items.len(), 0);
        }
        return Ok(0);
    }

    let checked_base = items.len().saturating_sub(non_empty.len());
    let effective_workers = if workers == 0 {
        CAPTION_WORKERS
    } else {
        workers
    };
    let effective_chunk = if chunk_size == 0 {
        CAPTION_SYNC_CHUNK
    } else {
        chunk_size.max(1)
    };
    let mut applied_total = 0usize;

    for start in (0..non_empty.len()).step_by(effective_chunk) {
        if stop_event.is_some_and(StopEvent::is_set) {
            break;
        }
        let end = (start + effective_chunk).min(non_empty.len());
        applied_total += apply_caption_chunk(
            gp_client,
            db,
            &non_empty[start..end],
            effective_workers,
            stop_event,
        )?;
        if let Some(cb) = on_progress.as_mut() {
            cb(checked_base + end, applied_total);
        }
    }

    Ok(applied_total)
}

/// Recover missing dedup keys for uploaded photos by reading library state.
pub fn backfill_dedup_keys(
    gp_client: &Client,
    db: &dyn MetadataStore,
    limit: usize,
    max_pages: usize,
) -> Result<usize, RpcError> {
    let photos = db.get_photos_missing_dedup_key(limit)?;
    backfill_selected_dedup_keys(gp_client, db, photos, max_pages)
}

/// Resolve just the authorized local rows; an empty input never scans the library.
pub fn backfill_selected_dedup_keys(
    gp_client: &Client,
    db: &dyn MetadataStore,
    photos: Vec<crate::metadata::MissingDedupPhotoRow>,
    max_pages: usize,
) -> Result<usize, RpcError> {
    if photos.is_empty() {
        return Ok(0);
    }
    log_info(
        "metadata.captions",
        Some("backfill_dedup_start"),
        &[("photos", LogFieldValue::from(photos.len()))],
        &format!(
            "Recovering the dedup key of {} uploaded photo(s)...",
            photos.len()
        ),
    );
    let keys = match gp_client.list_library_dedup_keys(max_pages) {
        Ok(k) => k,
        Err(err) => {
            let err = normalize_auth_error(err);
            if matches!(err, RpcError::GoogleAuthExpired { .. }) {
                return Err(err);
            }
            log_warn(
                "metadata.captions",
                Some("backfill_dedup_failed"),
                &[("error", LogFieldValue::from(err.to_string()))],
                &format!("Could not read the library for the dedup keys: {err}"),
            );
            return Ok(0);
        }
    };

    let matched: Vec<(String, String, String)> = photos
        .into_iter()
        .filter_map(|photo| {
            keys.get(&photo.filename)
                .map(|dk| (photo.uid, photo.pid, dk.clone()))
        })
        .collect();
    let updated = matched.len();
    if !matched.is_empty() {
        db.set_photos_dedup_keys(&matched)?;
    }
    if updated > 0 {
        log_info(
            "metadata.captions",
            Some("backfill_dedup_done"),
            &[("updated", LogFieldValue::from(updated))],
            &format!("Recovered the dedup key of {updated} photo(s)."),
        );
    } else {
        log_info(
            "metadata.captions",
            Some("backfill_dedup_empty"),
            &[],
            "No dedup key could be recovered from the library yet.",
        );
    }
    Ok(updated)
}
