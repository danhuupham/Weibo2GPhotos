//! Google Photos album item pagination, cover updates, and persistent sort-order RPCs.

use std::collections::{HashMap, HashSet};
use std::fmt;

use serde::Serialize;
use serde_json::Value;
use w2g_core::logging::{LogFieldValue, log_warn};
use w2g_core::pacing::{RETRY_COVER, sleep_with_stop};
use w2g_core::shutdown::StopEvent;

use crate::error::{RpcError, normalize_auth_error};
use crate::pagination::{retry_google_rpc, retry_mutation_rpc};
use crate::rpc::client::{ALBUM_BATCH_SIZE, Client};

pub const DEFAULT_MAX_PAGES: usize = 200;

const ITEM_FIELD_COUNT: usize = 4;
const ITEMS_INDEX: usize = 1;
const TOKEN_INDEX: usize = 2;
const ALBUM_INFO_INDEX: usize = 3;
const COVER_INDEX: usize = 40;
const COVER_CONFIRM_ATTEMPTS: usize = 2;
const COVER_CONFIRM_PAUSE_SEC: f64 = 2.0;

/// Supported persistent Google Photos album sort orders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlbumSortOrder {
    #[default]
    NewestFirst,
}

impl AlbumSortOrder {
    /// Canonical config/CLI key for this sort order.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NewestFirst => "newest_first",
        }
    }

    /// Whether `ItemSortCriteria.descending` should be `true`.
    #[must_use]
    pub const fn is_descending(self) -> bool {
        matches!(self, Self::NewestFirst)
    }
}

impl fmt::Display for AlbumSortOrder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One media entry returned by `PhotosGetCollection`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumPhoto {
    pub photo_id: String,
    pub dedup_key: String,
    pub thumbnail_url: String,
}

/// One page of album items: `(items, current_cover_photo_id, next_page_token)`.
pub type AlbumPage = (Vec<AlbumPhoto>, Option<String>, String);

/// Parse album item entries from a `PhotosGetCollection` JSPB response array.
#[must_use]
pub fn parse_collection_items(payload: &[Value]) -> Vec<AlbumPhoto> {
    let Some(entries) = payload.get(ITEMS_INDEX).and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for entry in entries {
        let Some(arr) = entry.as_array() else {
            continue;
        };
        if arr.len() < ITEM_FIELD_COUNT {
            continue;
        }
        let Some(photo_id) = arr[0].as_str() else {
            continue;
        };
        let Some(thumbnail) = arr[1].as_array() else {
            continue;
        };
        let Some(dedup_key) = arr[3].as_str() else {
            continue;
        };
        let thumbnail_url = thumbnail
            .first()
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        items.push(AlbumPhoto {
            photo_id: photo_id.to_owned(),
            dedup_key: dedup_key.to_owned(),
            thumbnail_url,
        });
    }
    items
}

/// Parse the pagination token from a `PhotosGetCollection` JSPB response array.
#[must_use]
pub fn parse_collection_next_token(payload: &[Value]) -> String {
    payload
        .get(TOKEN_INDEX)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

/// Parse the current cover photo id (`arr[3][40]`) from a `PhotosGetCollection` JSPB response.
#[must_use]
pub fn parse_collection_cover(payload: &[Value]) -> Option<String> {
    let info = payload.get(ALBUM_INFO_INDEX)?.as_array()?;
    let cover = info.get(COVER_INDEX)?.as_str()?;
    (!cover.is_empty()).then(|| cover.to_owned())
}

fn collection_payload_array<'a>(payload: &'a Value, album_id: &str) -> Option<&'a Vec<Value>> {
    let Some(arr) = payload.as_array() else {
        log_warn(
            "mobile.collections",
            Some("album_items_empty"),
            &[("album_id", LogFieldValue::from(album_id))],
            &format!("The album {album_id} did not answer with its items."),
        );
        return None;
    };
    Some(arr)
}

/// Read one page of items from `album_id` via `PhotosGetCollection`.
pub fn read_album_page(
    client: &Client,
    album_id: &str,
    token: &str,
) -> Result<Option<AlbumPage>, RpcError> {
    let payload = client.get_collection_page(album_id, token)?;
    let Some(arr) = collection_payload_array(&payload, album_id) else {
        return Ok(None);
    };
    Ok(Some((
        parse_collection_items(arr),
        parse_collection_cover(arr),
        parse_collection_next_token(arr),
    )))
}

/// Repair must not treat an unreadable page or a skipped row as an absent photo.
pub fn read_album_page_for_repair(
    client: &Client,
    album_id: &str,
    token: &str,
) -> Result<AlbumPage, RpcError> {
    let payload = client.get_collection_page(album_id, token)?;
    let incomplete = || RpcError::WireDecode("Incomplete album listing during repair".to_owned());
    let arr = payload.as_array().ok_or_else(incomplete)?;
    let entries = arr
        .get(ITEMS_INDEX)
        .and_then(Value::as_array)
        .ok_or_else(incomplete)?;
    let items = parse_collection_items(arr);
    if items.len() != entries.len()
        || items
            .iter()
            .any(|item| item.photo_id.is_empty() || item.dedup_key.is_empty())
        || arr
            .get(TOKEN_INDEX)
            .is_some_and(|value| !value.is_null() && !value.is_string())
    {
        return Err(incomplete());
    }
    Ok((
        items,
        parse_collection_cover(arr),
        parse_collection_next_token(arr),
    ))
}

/// Map stable photo keys to album-scoped item IDs only after every page has been read.
pub fn collection_members(
    gp_client: &Client,
    album_id: &str,
    first_page: Option<AlbumPage>,
    stop_event: Option<&StopEvent>,
) -> Result<HashMap<String, String>, RpcError> {
    let mut keys = HashMap::new();
    let mut seen_tokens = HashSet::new();
    let check = || {
        if stop_event.is_some_and(StopEvent::is_set) {
            return Err(RpcError::Aborted("Album listing interrupted.".into()));
        }
        Ok(())
    };
    check()?;
    let mut page = match first_page {
        Some(page) => page,
        None => read_album_page_for_repair(gp_client, album_id, "")?,
    };
    loop {
        let (items, _, next) = page;
        for item in items {
            if keys.insert(item.dedup_key, item.photo_id).is_some() {
                return Err(RpcError::WireDecode(
                    "Found duplicate photo key in album listing during repair".to_owned(),
                ));
            }
        }
        if next.is_empty() {
            return Ok(keys);
        }
        check()?;
        if !seen_tokens.insert(next.clone()) {
            return Err(RpcError::WireDecode(
                "Repeated album page token during repair".to_owned(),
            ));
        }
        page = read_album_page_for_repair(gp_client, album_id, &next)?;
    }
}

/// Read only the current cover id (`arr[3][40]`) of `album_id` from the first `PhotosGetCollection` page.
pub fn read_album_cover(client: &Client, album_id: &str) -> Result<Option<String>, RpcError> {
    let payload = client.get_collection_page(album_id, "")?;
    Ok(collection_payload_array(&payload, album_id).and_then(|arr| parse_collection_cover(arr)))
}

/// Paginate `album_id` up to `max_pages` to find the item matching `dedup_key` or `fallback_media_key`.
pub fn find_album_item(
    client: &Client,
    album_id: &str,
    dedup_key: Option<&str>,
    fallback_media_key: &str,
    max_pages: usize,
) -> Result<(Option<AlbumPhoto>, Option<String>), RpcError> {
    find_album_item_with_stop(
        client,
        album_id,
        dedup_key,
        fallback_media_key,
        max_pages,
        None,
    )
}

/// [`find_album_item`] variant that aborts between pages when `stop_event` is set.
///
/// # Errors
/// Returns [`RpcError::Aborted`] when `stop_event` is set before a page fetch.
pub fn find_album_item_with_stop(
    client: &Client,
    album_id: &str,
    dedup_key: Option<&str>,
    fallback_media_key: &str,
    max_pages: usize,
    stop_event: Option<&StopEvent>,
) -> Result<(Option<AlbumPhoto>, Option<String>), RpcError> {
    find_album_item_by_key(
        client,
        album_id,
        dedup_key,
        Some(fallback_media_key),
        max_pages,
        stop_event,
    )
}

/// Read pages for the approved dedup key only. Never select a matching photo ID with a different key.
pub fn find_album_item_by_dedup_with_stop(
    client: &Client,
    album_id: &str,
    dedup_key: &str,
    max_pages: usize,
    stop_event: Option<&StopEvent>,
) -> Result<(Option<AlbumPhoto>, Option<String>), RpcError> {
    if dedup_key.trim().is_empty() {
        return Ok((None, None));
    }
    find_album_item_by_key(
        client,
        album_id,
        Some(dedup_key),
        None,
        max_pages,
        stop_event,
    )
}

fn find_album_item_by_key(
    client: &Client,
    album_id: &str,
    dedup_key: Option<&str>,
    fallback_media_key: Option<&str>,
    max_pages: usize,
    stop_event: Option<&StopEvent>,
) -> Result<(Option<AlbumPhoto>, Option<String>), RpcError> {
    let mut token = String::new();
    let mut cover: Option<String> = None;
    let mut fallback_match: Option<AlbumPhoto> = None;
    let mut seen_tokens: HashSet<String> = HashSet::new();

    for _ in 0..max_pages {
        if stop_event.is_some_and(StopEvent::is_set) {
            return Err(RpcError::Aborted(
                "Album cover search cancelled.".to_owned(),
            ));
        }
        let Some((items, page_cover, next_token)) = read_album_page(client, album_id, &token)?
        else {
            return Ok((fallback_match, cover));
        };
        cover = page_cover;
        for item in &items {
            if let Some(dk) = dedup_key.filter(|s| !s.is_empty())
                && item.dedup_key == dk
                && (fallback_media_key.is_some() || !item.photo_id.trim().is_empty())
            {
                return Ok((Some(item.clone()), cover));
            }
            if fallback_match.is_none() && fallback_media_key == Some(item.photo_id.as_str()) {
                fallback_match = Some(item.clone());
            }
        }
        if items.is_empty() || next_token.is_empty() {
            return Ok((fallback_match, cover));
        }
        if !seen_tokens.insert(next_token.clone()) {
            log_warn(
                "mobile.collections",
                Some("album_pagination_repeated_token"),
                &[("album_id", LogFieldValue::from(album_id))],
                &format!("Stopping album pagination for {album_id}: repeated page token."),
            );
            return Ok((fallback_match, cover));
        }
        token = next_token;
    }

    log_warn(
        "mobile.collections",
        Some("album_pagination_truncated"),
        &[("album_id", LogFieldValue::from(album_id))],
        &format!("The album {album_id} holds more pages than the search reads."),
    );
    Ok((fallback_match, cover))
}

/// Set `item` as the cover of `album_id` via `PhotosSetCollectionCover` under `RETRY_COVER`.
pub fn set_album_cover(
    client: &Client,
    album_id: &str,
    item: &AlbumPhoto,
    sleep_enabled: bool,
) -> Result<bool, RpcError> {
    set_album_cover_with_stop(client, album_id, item, sleep_enabled, None)
}

/// [`set_album_cover`] variant whose retry backoff sleeps abort when `stop_event` is set.
///
/// # Errors
/// Returns [`RpcError::Aborted`] when `stop_event` fires during a retry sleep.
pub fn set_album_cover_with_stop(
    client: &Client,
    album_id: &str,
    item: &AlbumPhoto,
    sleep_enabled: bool,
    stop_event: Option<&StopEvent>,
) -> Result<bool, RpcError> {
    let label = format!("The cover of the album {album_id}");
    let res = retry_google_rpc(RETRY_COVER, &label, sleep_enabled, stop_event, || {
        let val = client.set_collection_cover(
            album_id,
            &item.thumbnail_url,
            &item.photo_id,
            &item.dedup_key,
        )?;
        if val.is_array() {
            Ok(())
        } else {
            Err(RpcError::CoverNotAccepted(format!(
                "The album {album_id} did not accept the new cover."
            )))
        }
    });

    match res {
        Ok(()) => Ok(true),
        Err(RpcError::CoverNotAccepted(_)) => {
            log_warn(
                "mobile.collections",
                Some("cover_not_accepted"),
                &[("album_id", LogFieldValue::from(album_id))],
                &format!("The album {album_id} did not accept the new cover."),
            );
            Ok(false)
        }
        Err(err) => Err(err),
    }
}

/// Poll `PhotosGetCollection` up to `COVER_CONFIRM_ATTEMPTS` to confirm `expected_photo_id` became the album cover.
pub fn confirm_album_cover(
    client: &Client,
    album_id: &str,
    expected_photo_id: &str,
    sleep_enabled: bool,
) -> Result<bool, RpcError> {
    confirm_album_cover_with_stop(client, album_id, expected_photo_id, sleep_enabled, None)
}

/// [`confirm_album_cover`] variant that aborts its confirmation pause when `stop_event` is set.
///
/// # Errors
/// Returns [`RpcError::Aborted`] when `stop_event` is set during a pause.
pub fn confirm_album_cover_with_stop(
    client: &Client,
    album_id: &str,
    expected_photo_id: &str,
    sleep_enabled: bool,
    stop_event: Option<&StopEvent>,
) -> Result<bool, RpcError> {
    for attempt in 0..COVER_CONFIRM_ATTEMPTS {
        if attempt > 0 && sleep_enabled && sleep_with_stop(COVER_CONFIRM_PAUSE_SEC, stop_event) {
            return Err(RpcError::Aborted(
                "Album cover confirmation cancelled.".to_owned(),
            ));
        }
        if let Some(cover) = read_album_cover(client, album_id)?
            && cover == expected_photo_id
        {
            return Ok(true);
        }
    }
    log_warn(
        "mobile.collections",
        Some("cover_confirm_mismatch"),
        &[("album_id", LogFieldValue::from(album_id))],
        &format!("The album {album_id} did not reflect expected cover {expected_photo_id}."),
    );
    Ok(false)
}

/// Apply persistent `sort_order` to each album id via `PhotosReorderCollection`.
pub fn set_album_sort_orders(
    client: &Client,
    album_ids: &[String],
    sort_order: AlbumSortOrder,
    sleep_enabled: bool,
) -> Result<HashSet<String>, RpcError> {
    set_album_sort_orders_with_stop(client, album_ids, sort_order, sleep_enabled, None)
}

/// [`set_album_sort_orders`] variant that aborts between albums or retry sleeps when `stop_event` is set.
///
/// # Errors
/// Returns [`RpcError::Aborted`] when `stop_event` is set, or [`RpcError::GoogleAuthExpired`] on auth expiry.
pub fn set_album_sort_orders_with_stop(
    client: &Client,
    album_ids: &[String],
    sort_order: AlbumSortOrder,
    sleep_enabled: bool,
    stop_event: Option<&StopEvent>,
) -> Result<HashSet<String>, RpcError> {
    let mut updated = HashSet::new();
    let descending = sort_order.is_descending();
    for album_id in album_ids {
        if stop_event.is_some_and(StopEvent::is_set) {
            return Err(RpcError::Aborted("Sort order update cancelled.".to_owned()));
        }
        let label = format!("Setting sort order of album {album_id}");
        let res = retry_mutation_rpc(&label, sleep_enabled, stop_event, || {
            client.reorder_collection_by_timestamp(album_id, descending)
        });
        match res {
            Ok(_) => {
                updated.insert(album_id.clone());
            }
            Err(err) => {
                if matches!(err, RpcError::Aborted(_)) {
                    return Err(err);
                }
                let err = normalize_auth_error(err);
                if matches!(err, RpcError::GoogleAuthExpired { .. }) {
                    return Err(err);
                }
                log_warn(
                    "mobile.collections",
                    Some("sort_order_failed"),
                    &[
                        ("album_id", LogFieldValue::from(album_id.as_str())),
                        ("error", LogFieldValue::from(err.to_string())),
                    ],
                    &format!("Failed to set sort order for album {album_id}: {err}"),
                );
            }
        }
    }
    Ok(updated)
}

/// Outcome of [`remove_items_from_album_by_dedup_keys`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RemoveAlbumItemsReport {
    /// `(dedup_key, album_item_key)` pairs found in the album, in request order.
    pub matched: Vec<(String, String)>,
    /// Requested dedup keys that do not occur in the album.
    pub missing: Vec<String>,
    /// Items actually removed (0 when `dry_run`).
    pub removed: usize,
}

/// Remove the items identified by `dedup_keys` from one album without deleting the
/// photos from the library. Paginates the album via `PhotosGetCollection`, maps each
/// dedup key to its album-scoped item key (`arr[0]`), then calls `PhotosRemoveItems`
/// in `ALBUM_BATCH_SIZE` chunks. With `dry_run` nothing is mutated.
///
/// # Errors
/// Propagates RPC failures (auth expiry and aborts fail fast).
pub fn remove_items_from_album_by_dedup_keys(
    client: &Client,
    album_id: &str,
    dedup_keys: &[String],
    dry_run: bool,
    stop_event: Option<&StopEvent>,
) -> Result<RemoveAlbumItemsReport, RpcError> {
    let targets: HashSet<&str> = dedup_keys.iter().map(String::as_str).collect();
    let mut key_by_dedup: HashMap<String, String> = HashMap::new();
    let mut token = String::new();
    let mut seen_tokens: HashSet<String> = HashSet::new();
    loop {
        if stop_event.is_some_and(StopEvent::is_set) {
            return Err(RpcError::Aborted("Remove items cancelled.".to_owned()));
        }
        let Some((items, _cover, next)) = read_album_page(client, album_id, &token)? else {
            break;
        };
        for item in items {
            if targets.contains(item.dedup_key.as_str()) {
                key_by_dedup.insert(item.dedup_key, item.photo_id);
            }
        }
        if next.is_empty() || !seen_tokens.insert(next.clone()) {
            break;
        }
        token = next;
    }
    let mut report = RemoveAlbumItemsReport::default();
    for dedup_key in dedup_keys {
        match key_by_dedup.get(dedup_key) {
            Some(album_item_key) => {
                report
                    .matched
                    .push((dedup_key.clone(), album_item_key.clone()));
            }
            None => report.missing.push(dedup_key.clone()),
        }
    }
    if dry_run || report.matched.is_empty() {
        return Ok(report);
    }
    let album_item_keys: Vec<String> = report.matched.iter().map(|(_, key)| key.clone()).collect();
    for chunk in album_item_keys.chunks(ALBUM_BATCH_SIZE) {
        let chunk_owned: Vec<String> = chunk.to_vec();
        let label = format!("Removing {} item(s) from album {album_id}", chunk.len());
        retry_mutation_rpc(&label, client.retry_sleeps_enabled(), stop_event, || {
            client.remove_items_from_album(&chunk_owned)
        })?;
        report.removed += chunk.len();
    }
    Ok(report)
}

/// Outcome of [`reconcile_album_titles`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RemoteTitleReconcileReport {
    /// Album ids whose remote title was changed.
    pub renamed: Vec<String>,
    /// Collections already carrying the expected title.
    pub already_matching: usize,
    /// `(album_id, error)` pairs that could not be renamed.
    pub failed: Vec<(String, String)>,
}

/// Make remote album titles match `expected` `(album_id, title)` pairs by renaming
/// only mismatches (looked up via `list_albums`). Idempotent and re-runnable: after a
/// partial local rename, re-running reconciles whatever is left. Auth expiry and
/// aborts fail fast; other per-album failures are collected in the report.
pub fn reconcile_album_titles(
    client: &Client,
    expected: &[(String, String)],
    stop_event: Option<&StopEvent>,
) -> Result<RemoteTitleReconcileReport, RpcError> {
    let mut report = RemoteTitleReconcileReport::default();
    if expected.is_empty() {
        return Ok(report);
    }
    let remote: HashMap<String, String> = client
        .list_albums()?
        .into_iter()
        .map(|album| (album.album_id, album.title))
        .collect();
    for (album_id, title) in expected {
        if album_id.trim().is_empty() {
            continue;
        }
        if remote
            .get(album_id)
            .is_some_and(|remote_title| remote_title == title)
        {
            report.already_matching += 1;
            continue;
        }
        if stop_event.is_some_and(StopEvent::is_set) {
            return Err(RpcError::Aborted("Title reconcile cancelled.".to_owned()));
        }
        let label = format!("Renaming album {album_id} to '{title}'");
        match retry_mutation_rpc(&label, client.retry_sleeps_enabled(), stop_event, || {
            client.rename_album(album_id, title)
        }) {
            Ok(()) => report.renamed.push(album_id.clone()),
            Err(err) => {
                let err = normalize_auth_error(err);
                if matches!(
                    err,
                    RpcError::GoogleAuthExpired { .. } | RpcError::Aborted(_)
                ) {
                    return Err(err);
                }
                log_warn(
                    "mobile.collections",
                    Some("album_rename_failed"),
                    &[
                        ("album_id", LogFieldValue::from(album_id.as_str())),
                        ("error", LogFieldValue::from(err.to_string())),
                    ],
                    &format!("Failed to rename album {album_id} to '{title}': {err}"),
                );
                report.failed.push((album_id.clone(), err.to_string()));
            }
        }
    }
    Ok(report)
}
