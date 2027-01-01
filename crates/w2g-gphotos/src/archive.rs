//! Google Photos archive listing (`PhotosGetUserItems`, source=2) and batch state updates (`PhotosSetArchiveState`).

use std::collections::HashSet;

use serde_json::Value;
use w2g_core::shutdown::StopEvent;

use crate::error::RpcError;
use crate::pagination::{JspbWalkLabels, retry_mutation_rpc, walk_jspb_dedup_keys};
use crate::rpc::client::Client;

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
};

fn item_explicitly_unarchived(arr: &[Value]) -> bool {
    matches!(arr.get(ARCHIVED_FLAG_FIELD), Some(Value::Bool(false)))
        || arr
            .get(ARCHIVED_FLAG_FIELD)
            .and_then(Value::as_i64)
            .is_some_and(|n| n == 0)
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

/// A completed Archive scan, distinguishing deduplicated archived keys from
/// raw rows explicitly marked unarchived (including rows with no key).
#[derive(Debug)]
pub struct ArchiveListing {
    pub dedup_keys: HashSet<String>,
    pub explicitly_unarchived_rows: usize,
}

/// Walk the Google Photos archive via `PhotosGetUserItems` (`sourceCode = 2`).
/// A canceled or malformed walk never returns a partial set of keys.
pub fn list_archive(
    client: &Client,
    max_pages: usize,
    page_pause_sec: f64,
    stop_event: Option<&StopEvent>,
) -> Result<ArchiveListing, RpcError> {
    let mut explicitly_unarchived_rows = 0;
    let dedup_keys = walk_jspb_dedup_keys(
        &ARCHIVE_WALK_LABELS,
        max_pages,
        page_pause_sec,
        stop_event,
        |token| client.get_user_archive_page(token, ARCHIVE_PAGE_SIZE),
        |item| {
            if item
                .as_array()
                .is_some_and(|arr| item_explicitly_unarchived(arr))
            {
                explicitly_unarchived_rows += 1;
                false
            } else {
                true
            }
        },
    )?;
    Ok(ArchiveListing {
        dedup_keys,
        explicitly_unarchived_rows,
    })
}

/// Return the distinct archived deduplication keys from a completed scan.
pub fn list_archive_dedup_keys(
    client: &Client,
    max_pages: usize,
    page_pause_sec: f64,
    stop_event: Option<&StopEvent>,
) -> Result<HashSet<String>, RpcError> {
    Ok(list_archive(client, max_pages, page_pause_sec, stop_event)?.dedup_keys)
}
