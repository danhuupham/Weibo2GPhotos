//! Google Photos archive listing (`PhotosGetUserItems`, source=2) and batch state updates (`PhotosSetArchiveState`).

use std::collections::HashSet;

use serde_json::Value;
use w2g_core::shutdown::StopEvent;

use crate::error::RpcError;
use crate::pagination::{JspbWalkLabels, retry_mutation_rpc, walk_jspb_dedup_keys};
use crate::rpc::client::Client;
use crate::search::DEDUP_KEY_FIELD;

pub const ARCHIVE_BATCH_SIZE: usize = 50;
pub const ARCHIVE_PAGE_SIZE: usize = 500;
pub const MAX_ARCHIVE_PAGES: usize = 500;
const ARCHIVED_FLAG_FIELD: usize = 13;

const ARCHIVE_WALK_LABELS: JspbWalkLabels = JspbWalkLabels {
    log_target: "mobile.archive",
    page_subject: "archive",
    repeated_token_event: "archive_repeated_token",
    walk_name: "Archive",
    keep_partial_on_stop: false,
    validate_envelope: false,
};

fn item_explicitly_unarchived(arr: &[Value]) -> bool {
    matches!(arr.get(ARCHIVED_FLAG_FIELD), Some(Value::Bool(false)))
        || arr
            .get(ARCHIVED_FLAG_FIELD)
            .and_then(Value::as_i64)
            .is_some_and(|n| n == 0)
}

fn extract_archive_page_dedup_keys(items: &[Value], seen: &mut HashSet<String>) -> Vec<String> {
    let mut keys = Vec::new();
    for item in items {
        let Some(arr) = item.as_array() else {
            continue;
        };
        if item_explicitly_unarchived(arr) {
            continue;
        }
        let Some(dk) = arr
            .get(DEDUP_KEY_FIELD)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if seen.insert(dk.to_owned()) {
            keys.push(dk.to_owned());
        }
    }
    keys
}

/// Archive (`is_archived = true`) or unarchive (`false`) one batch of deduplication keys via `PhotosSetArchiveState`.
pub fn set_archive_batch(
    client: &Client,
    dedup_keys: &[String],
    is_archived: bool,
    sleep_enabled: bool,
    stop_event: Option<&StopEvent>,
) -> Result<(), RpcError> {
    let batch: Vec<String> = dedup_keys
        .iter()
        .filter(|k| !k.is_empty())
        .cloned()
        .collect();
    if batch.is_empty() {
        return Ok(());
    }
    let verb = if is_archived {
        "Archiving"
    } else {
        "Unarchiving"
    };
    retry_mutation_rpc(
        &format!("{verb} {} Google Photos item(s)", batch.len()),
        sleep_enabled,
        stop_event,
        || client.set_archived(&batch, is_archived),
    )
}

/// Walk the Google Photos archive via `PhotosGetUserItems` (`sourceCode = 2`).
/// A canceled walk returns `RpcError::Aborted`, never a partial set of keys.
pub fn list_archive_dedup_keys(
    client: &Client,
    max_pages: usize,
    page_pause_sec: f64,
    stop_event: Option<&StopEvent>,
) -> Result<HashSet<String>, RpcError> {
    walk_jspb_dedup_keys(
        &ARCHIVE_WALK_LABELS,
        max_pages,
        page_pause_sec,
        stop_event,
        |token| client.get_user_archive_page(token, ARCHIVE_PAGE_SIZE),
        extract_archive_page_dedup_keys,
    )
}
