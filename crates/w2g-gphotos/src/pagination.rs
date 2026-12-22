//! Shared JSPB collection pagination and Google Photos RPC retry helpers for archive, trash, and album operations.

use std::collections::HashSet;

use serde_json::Value;
use w2g_core::logging::log_warn;
use w2g_core::pacing::{RETRY_MUTATION, RetryPolicy, retry_with_sleeper, sleep_with_stop};
use w2g_core::shutdown::StopEvent;

use crate::error::{RpcError, is_fatal_google_error};
use crate::search::decode_jspb_items_and_token;

pub(crate) struct JspbWalkLabels {
    pub log_target: &'static str,
    pub page_subject: &'static str,
    pub repeated_token_event: &'static str,
    pub walk_name: &'static str,
    pub keep_partial_on_stop: bool,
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
        |secs, sig: Option<&StopEvent>| {
            if sleep_enabled {
                sleep_with_stop(secs, sig)
            } else {
                false
            }
        },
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
        |secs, sig: Option<&StopEvent>| {
            if sleep_enabled {
                sleep_with_stop(secs, sig)
            } else {
                false
            }
        },
    )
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
