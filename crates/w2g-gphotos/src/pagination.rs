//! Shared JSPB collection pagination and Google Photos RPC retry helpers for archive, trash, and album operations.

use std::collections::HashSet;

use serde_json::Value;
use w2g_core::logging::log_warn;
use w2g_core::pacing::{RETRY_MUTATION, RetryPolicy, retry_with_sleeper, sleep_with_stop};
use w2g_core::shutdown::StopEvent;

use crate::error::{RpcError, is_fatal_google_error};
use crate::search::{DEDUP_KEY_FIELD, decode_jspb_items_and_token};

pub(crate) struct JspbWalkLabels {
    pub log_target: &'static str,
    pub page_subject: &'static str,
    pub repeated_token_event: &'static str,
    pub walk_name: &'static str,
    pub keep_partial_on_stop: bool,
    pub validate_envelope: bool,
}

/// Retry a Google Photos RPC under `policy`, preserving fatal auth failures and stop cancellation.
pub fn retry_google_rpc<T>(
    policy: RetryPolicy,
    label: &str,
    sleep_enabled: bool,
    stop_event: Option<&StopEvent>,
    call: impl FnMut() -> Result<T, RpcError>,
) -> Result<T, RpcError> {
    retry_google_rpc_with(
        policy,
        label,
        stop_event,
        false,
        call,
        is_fatal_google_error,
        |secs, sig: Option<&StopEvent>| sleep_enabled && sleep_with_stop(secs, sig),
    )
}

/// Retry a Google Photos RPC with custom fatal classification, first-attempt policy, and sleeper.
pub(crate) fn retry_google_rpc_with<T, Fat, Sleeper>(
    policy: RetryPolicy,
    label: &str,
    stop_event: Option<&StopEvent>,
    first_attempt_always_runs: bool,
    call: impl FnMut() -> Result<T, RpcError>,
    fatal: Fat,
    sleeper: Sleeper,
) -> Result<T, RpcError>
where
    Fat: FnMut(&RpcError) -> bool,
    Sleeper: FnMut(f64, Option<&StopEvent>) -> bool,
{
    retry_with_sleeper(
        call,
        policy,
        fatal,
        label,
        stop_event,
        first_attempt_always_runs,
        sleeper,
    )
    .map_err(RpcError::from)
}

/// Retry a mutating Google Photos RPC under `RETRY_MUTATION`, preserving auth failures.
pub fn retry_mutation_rpc<T>(
    label: &str,
    sleep_enabled: bool,
    stop_event: Option<&StopEvent>,
    call: impl FnMut() -> Result<T, RpcError>,
) -> Result<T, RpcError> {
    retry_google_rpc(RETRY_MUTATION, label, sleep_enabled, stop_event, call)
}

/// [`retry_mutation_rpc`] for bounded cleanup: the first attempt runs even when a stop is already
/// requested, while backoff sleeps stay cancellable.
pub fn retry_mutation_rpc_finalizing<T>(
    label: &str,
    sleep_enabled: bool,
    stop_event: Option<&StopEvent>,
    call: impl FnMut() -> Result<T, RpcError>,
) -> Result<T, RpcError> {
    retry_google_rpc_with(
        RETRY_MUTATION,
        label,
        stop_event,
        true,
        call,
        is_fatal_google_error,
        |secs, sig: Option<&StopEvent>| sleep_enabled && sleep_with_stop(secs, sig),
    )
}

// A malformed bin page cannot establish that a key was absent from the listing.
// A missing or null item slot and a missing, null or empty terminal cursor
// remain valid. Every actual item must have a usable key; checking raw rows
// (not newly extracted keys) permits pages containing previously seen items.
fn validate_jspb_envelope(payload: &Value, walk_name: &str) -> Result<(), RpcError> {
    let Some(slots) = payload.as_array() else {
        return Err(RpcError::WireDecode(format!(
            "{walk_name} page did not return a JSPB response array."
        )));
    };
    if slots
        .first()
        .is_some_and(|items| !items.is_null() && !items.is_array())
    {
        return Err(RpcError::WireDecode(format!(
            "{walk_name} page did not return a valid JSPB item list."
        )));
    }
    if let Some(items) = slots.first().and_then(Value::as_array)
        && items.iter().any(|item| {
            item.get(DEDUP_KEY_FIELD)
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
        })
    {
        return Err(RpcError::WireDecode(format!(
            "{walk_name} page contained an item without a usable deduplication key."
        )));
    }
    if slots
        .get(1)
        .is_some_and(|token| !token.is_null() && !token.is_string())
    {
        return Err(RpcError::WireDecode(format!(
            "{walk_name} page did not return a valid continuation token."
        )));
    }
    Ok(())
}

pub(crate) fn walk_jspb_dedup_keys(
    labels: &JspbWalkLabels,
    max_pages: usize,
    page_pause_sec: f64,
    stop_event: Option<&StopEvent>,
    mut fetch_page: impl FnMut(Option<&str>) -> Result<Value, RpcError>,
    mut extract_keys: impl FnMut(&[Value], &mut HashSet<String>) -> Vec<String>,
) -> Result<HashSet<String>, RpcError> {
    let mut found = HashSet::new();
    let mut token: Option<String> = None;
    let mut seen_tokens = HashSet::new();
    let sleep_enabled = page_pause_sec > 0.0;

    for page in 0..max_pages {
        if stop_event.is_some_and(StopEvent::is_set)
            || (page > 0 && sleep_enabled && sleep_with_stop(page_pause_sec, stop_event))
        {
            return if labels.keep_partial_on_stop {
                Ok(found)
            } else {
                Err(RpcError::Aborted(format!(
                    "{} walk stopped before all pages were read.",
                    labels.walk_name
                )))
            };
        }
        let payload = retry_mutation_rpc(
            &format!("Google Photos {} page {}", labels.page_subject, page + 1),
            sleep_enabled,
            stop_event,
            || fetch_page(token.as_deref()),
        )?;
        // Validate only after fetching, so a decode error never retries the RPC.
        if labels.validate_envelope {
            validate_jspb_envelope(&payload, labels.walk_name)?;
        }
        let (items, next_token) = decode_jspb_items_and_token(&payload);
        drop(extract_keys(&items, &mut found));
        let Some(nt) = next_token else {
            return Ok(found);
        };
        if !seen_tokens.insert(nt.clone()) {
            let message = format!(
                "{} walk is incomplete: Google Photos repeated a page token.",
                labels.walk_name
            );
            log_warn(
                labels.log_target,
                Some(labels.repeated_token_event),
                &[],
                &message,
            );
            return Err(RpcError::Other(message));
        }
        // A fresh cursor can lead to new keys even after an empty or overlapping page.
        token = Some(nt);
    }

    Err(RpcError::Other(format!(
        "{} walk did not finish within {max_pages} pages.",
        labels.walk_name
    )))
}
