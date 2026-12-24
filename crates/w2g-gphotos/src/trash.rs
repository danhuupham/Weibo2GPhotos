//! Google Photos bin (trash) listing (`PhotosGetUserTrash`) and restore (`PhotosDeleteItems`).

use std::collections::HashSet;

use w2g_core::shutdown::StopEvent;

use crate::error::RpcError;
use crate::pagination::{JspbWalkLabels, retry_mutation_rpc, walk_jspb_dedup_keys};
use crate::rpc::client::Client;
use crate::search::extract_jspb_dedup_keys;

pub const RESTORE_BATCH_SIZE: usize = 50;
pub const MAX_TRASH_PAGES: usize = 2_000;
pub const DEFAULT_PAGE_PAUSE_SEC: f64 = 0.2;

const TRASH_WALK_LABELS: JspbWalkLabels = JspbWalkLabels {
    log_target: "mobile.trash",
    page_subject: "bin",
    repeated_token_event: "trash_repeated_token",
    walk_name: "Trash",
    keep_partial_on_stop: true,
    validate_envelope: true,
};

/// Walk the Google Photos bin via `PhotosGetUserTrash` and return every item's deduplication key.
pub fn list_trash_dedup_keys(
    client: &Client,
    max_pages: usize,
    page_pause_sec: f64,
    stop_event: Option<&StopEvent>,
) -> Result<HashSet<String>, RpcError> {
    walk_jspb_dedup_keys(
        &TRASH_WALK_LABELS,
        max_pages,
        page_pause_sec,
        stop_event,
        |token| client.get_user_trash_page(token),
        extract_jspb_dedup_keys,
    )
}

/// Restore one batch of deduplication keys from the Google Photos bin via `PhotosDeleteItems`.
pub fn restore_trash_batch(
    client: &Client,
    dedup_keys: &[String],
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
    retry_mutation_rpc(
        &format!("Restoring {} Google Photos trash item(s)", batch.len()),
        sleep_enabled,
        stop_event,
        || client.restore_remote_media_from_trash(&batch),
    )
}
