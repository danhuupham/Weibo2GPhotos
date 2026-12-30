use std::collections::HashSet;

use w2g_core::logging::{LogFieldValue, log_debug, log_warn};
use w2g_core::pacing::{RETRY_SEARCH, sleep_with_stop};
use w2g_core::shutdown::StopEvent;

use super::{
    COLLECTION_PAGE_LIMIT, DEEPEN_MAX_EXTRA_PAGES, DEFAULT_COLLECTION_MAX_PAGES, RpcBudget,
    SEARCH_KEYWORD_GAP_SEC, SEARCH_PAGE_GAP_SEC, SEARCH_PAGE_SIZE, SearchOptions, SearchPurpose,
    SearchSourceKind, SearchWalkBlock, SearchWalkReport, decode_jspb_items_and_token,
    decode_proto_search_page, encode_collection_search_request_from_filter,
    extract_jspb_dedup_keys,
};
use crate::error::{RpcError, compact_error, is_auth_failure};
use crate::pagination::retry_google_rpc;
use crate::rpc::client::Client;
use crate::rpc::search_proto::{
    SearchQuerySpec, SearchSortOrder, encode_search_items_jspb_request,
};

pub(super) fn consume_budget(
    budget: &mut Option<&mut RpcBudget>,
    reserve: usize,
) -> Result<(), RpcError> {
    let Some(b) = budget.as_deref_mut() else {
        return Ok(());
    };
    if b.try_consume_reserving(reserve) {
        return Ok(());
    }
    if b.lock_failed {
        // The lock warning was already emitted by try_consume_reserving; do not re-lock via used().
        return Err(RpcError::Other(
            "Search RPC budget unavailable: could not acquire the cross-process budget lock."
                .to_owned(),
        ));
    }
    let used = b.used();
    let limit = b.limit;
    if reserve > 0 && used < limit {
        return Err(RpcError::SearchBudgetExhausted(format!(
            "Search RPC budget reached reserve floor ({used}/{limit} calls used, {reserve} reserved)."
        )));
    }
    Err(RpcError::SearchBudgetExhausted(format!(
        "Search RPC budget exhausted ({used}/{limit} calls in the 45-minute window)."
    )))
}

fn budget_has_room(budget: &mut Option<&mut RpcBudget>) -> Option<(usize, usize)> {
    let b = budget.as_deref_mut()?;
    if b.has_room() {
        None
    } else {
        Some((b.used(), b.limit))
    }
}

fn run_search_call<T>(
    budget: &mut Option<&mut RpcBudget>,
    reserve: usize,
    sleep_enabled: bool,
    stop_event: Option<&StopEvent>,
    label: &str,
    mut call: impl FnMut() -> Result<T, RpcError>,
) -> Result<T, RpcError> {
    retry_google_rpc(RETRY_SEARCH, label, sleep_enabled, stop_event, || {
        consume_budget(budget, reserve)?;
        call()
    })
}

/// Failed reads can be isolated, but authentication, caller errors and local
/// failures are never converted into permission to apply a partial plan.
fn recoverable_read_failure(error: &RpcError) -> Option<SearchWalkBlock> {
    match error {
        RpcError::HttpStatus { status: 429, .. } => Some(SearchWalkBlock::Budget),
        RpcError::WireDecode(_) | RpcError::Transport { .. } | RpcError::HttpStatus { .. }
            if !is_auth_failure(error) =>
        {
            Some(SearchWalkBlock::Unavailable)
        }
        _ => None,
    }
}

/// Outcome of one continuation-page fetch for a keyword result class.
enum PageOutcome {
    Proceed,
    Halt(SearchWalkBlock),
}

/// Resumable pagination state for one keyword result class (`sort_order`).
struct KeywordClassCursor {
    sort_order: SearchSortOrder,
    page_token: Option<String>,
    previous_token: Option<String>,
    class_seen: HashSet<String>,
    done: bool,
    pages_fetched: usize,
}

impl KeywordClassCursor {
    fn new(sort_order: SearchSortOrder) -> Self {
        Self {
            sort_order,
            page_token: None,
            previous_token: None,
            class_seen: HashSet::new(),
            done: false,
            pages_fetched: 0,
        }
    }
}

/// Accumulated keys and per-class cursors for one keyword source.
struct KeywordWalkState {
    keyword: String,
    seen: HashSet<String>,
    keys: Vec<String>,
    cursors: Vec<KeywordClassCursor>,
    /// A standalone keyword callback must not receive the failed keyword.
    emit: bool,
}

impl KeywordWalkState {
    fn new(keyword: String) -> Self {
        Self {
            keyword,
            seen: HashSet::new(),
            keys: Vec::new(),
            cursors: SearchSortOrder::ALL
                .into_iter()
                .map(KeywordClassCursor::new)
                .collect(),
            emit: true,
        }
    }
}

/// Whether a keyword page fetch belongs to the required scan or optional deepening.
#[derive(Clone, Copy)]
enum KeywordPageMode {
    Required { more_required: bool },
    OptionalDeepen { reserve_calls: usize },
}

/// Fetch one page for `cursor`, unioning new keys into `seen`/`keys`.
fn fetch_keyword_page(
    client: &Client,
    keyword: &str,
    cursor: &mut KeywordClassCursor,
    seen: &mut HashSet<String>,
    keys: &mut Vec<String>,
    mode: KeywordPageMode,
    options: &mut SearchOptions<'_>,
    on_page: &mut dyn FnMut(),
) -> Result<PageOutcome, RpcError> {
    let (required_more, reserve_calls) = match mode {
        KeywordPageMode::Required { more_required } => (more_required, 0),
        KeywordPageMode::OptionalDeepen { reserve_calls } => (false, reserve_calls),
    };
    if options.stop_event.is_some_and(StopEvent::is_set) {
        return Ok(PageOutcome::Halt(SearchWalkBlock::Stopped));
    }
    if cursor.pages_fetched > 0
        && options.sleep_enabled
        && sleep_with_stop(SEARCH_PAGE_GAP_SEC, options.stop_event)
    {
        return Ok(PageOutcome::Halt(SearchWalkBlock::Stopped));
    }
    let source = cursor.sort_order.code();
    let args = encode_search_items_jspb_request(
        &SearchQuerySpec::Text(keyword.to_owned()),
        cursor.sort_order,
        SEARCH_PAGE_SIZE,
        cursor.page_token.as_deref(),
    );
    let payload = match run_search_call(
        &mut options.budget,
        reserve_calls,
        options.sleep_enabled,
        options.stop_event,
        &format!("Google Photos search {keyword:?}"),
        || client.search_items_jspb(&args),
    ) {
        Ok(p) => p,
        Err(RpcError::SearchBudgetExhausted(msg)) => {
            if reserve_calls > 0 {
                log_debug(
                    "mobile.search",
                    Some("search_deepen_reserve_reached"),
                    &[
                        ("keyword", LogFieldValue::from(keyword)),
                        ("class", LogFieldValue::from(source)),
                        ("reserve", LogFieldValue::from(reserve_calls)),
                    ],
                    &format!(
                        "Stopping optional keyword deepening during {keyword:?} (class {source}): {msg}"
                    ),
                );
            } else {
                log_warn(
                    "mobile.search",
                    Some("search_budget_exhausted"),
                    &[
                        ("keyword", LogFieldValue::from(keyword)),
                        ("class", LogFieldValue::from(source)),
                    ],
                    &format!(
                        "Search RPC budget exhausted during {keyword:?} (class {source}); stopping the search walk."
                    ),
                );
            }
            return Ok(PageOutcome::Halt(SearchWalkBlock::Budget));
        }
        Err(RpcError::Aborted(_)) => return Ok(PageOutcome::Halt(SearchWalkBlock::Stopped)),
        Err(err) => return Err(err),
    };
    if !payload.is_array() {
        return Err(RpcError::WireDecode(
            "Keyword search did not return a JSPB response array".to_owned(),
        ));
    }
    cursor.pages_fetched += 1;
    let (items, next_tok) = decode_jspb_items_and_token(&payload);
    on_page();
    cursor.page_token = next_tok;
    let class_new = extract_jspb_dedup_keys(&items, &mut cursor.class_seen);
    let class_new_empty = class_new.is_empty();
    for k in class_new {
        if seen.insert(k.clone()) {
            keys.push(k);
        }
    }
    log_debug(
        "mobile.search",
        Some("search_page"),
        &[
            ("keyword", LogFieldValue::from(keyword)),
            ("class", LogFieldValue::from(source)),
            ("items", LogFieldValue::from(items.len())),
        ],
        &format!(
            "Search {keyword:?} (class {source}): {} item(s).",
            items.len()
        ),
    );

    let Some(tok) = cursor.page_token.clone() else {
        cursor.done = true;
        return Ok(PageOutcome::Proceed);
    };
    if cursor.previous_token.as_deref() == Some(tok.as_str()) {
        cursor.done = true;
        log_warn(
            "mobile.search",
            Some("search_repeated_token"),
            &[
                ("keyword", LogFieldValue::from(keyword)),
                ("class", LogFieldValue::from(source)),
            ],
            &format!("Search {keyword:?} (class {source}) kept the same page token; stopping."),
        );
        return Ok(PageOutcome::Halt(SearchWalkBlock::Stalled));
    }
    if !required_more && (items.is_empty() || class_new_empty) {
        cursor.done = true;
    } else {
        cursor.previous_token = Some(tok);
    }
    Ok(PageOutcome::Proceed)
}

/// Guaranteed phase: walk every keyword up to its configured page cap, in order.
/// Pushes finished or partially read keywords into `states` and returns the interruption, if any.
fn walk_keywords_guaranteed(
    client: &Client,
    keywords: &[String],
    options: &mut SearchOptions<'_>,
    states: &mut Vec<KeywordWalkState>,
    on_page: &mut dyn FnMut(),
) -> Result<Option<SearchWalkBlock>, RpcError> {
    for (index, keyword) in keywords.iter().enumerate() {
        if options.stop_event.is_some_and(StopEvent::is_set) {
            return Ok(Some(SearchWalkBlock::Stopped));
        }
        if let Some((used, limit)) = budget_has_room(&mut options.budget) {
            log_warn(
                "mobile.search",
                Some("search_budget_exhausted"),
                &[
                    ("used", LogFieldValue::from(used)),
                    ("limit", LogFieldValue::from(limit)),
                    ("keyword", LogFieldValue::from(keyword.as_str())),
                ],
                &format!(
                    "Search RPC budget exhausted ({used}/{limit} calls in the 45-minute window); stopping before {keyword:?}."
                ),
            );
            return Ok(Some(SearchWalkBlock::Budget));
        }
        if index > 0
            && options.sleep_enabled
            && sleep_with_stop(SEARCH_KEYWORD_GAP_SEC, options.stop_event)
        {
            return Ok(Some(SearchWalkBlock::Stopped));
        }

        let depth = options
            .keyword_max_pages
            .and_then(|m| m.get(keyword).copied())
            .unwrap_or(options.max_pages);
        let mut state = KeywordWalkState::new(keyword.clone());
        let mut halted = None;
        for ci in 0..state.cursors.len() {
            for page in 0..depth {
                match fetch_keyword_page(
                    client,
                    keyword,
                    &mut state.cursors[ci],
                    &mut state.seen,
                    &mut state.keys,
                    KeywordPageMode::Required {
                        more_required: page + 1 < depth,
                    },
                    options,
                    on_page,
                ) {
                    Err(error) => {
                        state.emit = false;
                        states.push(state);
                        return Err(error);
                    }
                    Ok(PageOutcome::Proceed) => {
                        if state.cursors[ci].done {
                            break;
                        }
                    }
                    Ok(PageOutcome::Halt(SearchWalkBlock::Stalled)) if page + 1 == depth => break,
                    Ok(PageOutcome::Halt(reason)) => {
                        halted = Some(reason);
                        break;
                    }
                }
            }
            if halted.is_some() {
                break;
            }
        }
        states.push(state);
        if halted.is_some() {
            return Ok(halted);
        }
    }
    Ok(None)
}

/// Deepen phase: spend leftover budget on continuation pages left pending by the
/// guaranteed caps, one page per unfinished result class in round-robin order.
fn deepen_keywords(
    client: &Client,
    states: &mut [KeywordWalkState],
    options: &mut SearchOptions<'_>,
    purpose: SearchPurpose,
    on_page: &mut dyn FnMut(),
) -> Result<Option<SearchWalkBlock>, RpcError> {
    for _round in 0..DEEPEN_MAX_EXTRA_PAGES {
        let mut fetched_any = false;
        for state in states.iter_mut() {
            let keyword = state.keyword.clone();
            for cursor in &mut state.cursors {
                if cursor.done {
                    continue;
                }
                let reserve_calls = options.reserve_calls;
                let reserve_hit = match options.budget.as_deref_mut() {
                    Some(budget) => budget.remaining() <= reserve_calls,
                    None => true,
                };
                if reserve_hit {
                    return Ok(None);
                }
                fetched_any = true;
                let outcome = fetch_keyword_page(
                    client,
                    &keyword,
                    cursor,
                    &mut state.seen,
                    &mut state.keys,
                    KeywordPageMode::OptionalDeepen { reserve_calls },
                    options,
                    on_page,
                );
                match outcome {
                    Ok(PageOutcome::Proceed | PageOutcome::Halt(SearchWalkBlock::Stalled)) => {}
                    Ok(PageOutcome::Halt(SearchWalkBlock::Stopped)) => {
                        return Ok(Some(SearchWalkBlock::Stopped));
                    }
                    Ok(PageOutcome::Halt(_)) => return Ok(None),
                    Err(err)
                        if purpose == SearchPurpose::Cleanup
                            && recoverable_read_failure(&err).is_some() =>
                    {
                        log_warn(
                            "mobile.search",
                            Some("optional_search_ended"),
                            &[("keyword", LogFieldValue::from(keyword.as_str()))],
                            &format!(
                                "Optional search ended early; keeping completed results. {}",
                                compact_error(&err)
                            ),
                        );
                        return Ok(None);
                    }
                    Err(err) => {
                        state.emit = false;
                        return Err(err);
                    }
                }
            }
        }
        if !fetched_any {
            break;
        }
    }
    Ok(None)
}

/// Walk `keywords` via `PhotosSearchItems` (JSPB) and yield `(keyword, dedup_keys)` via `on_result`.
///
/// After the guaranteed per-keyword page caps, any leftover search budget is spent
/// deepening pending result classes round-robin (up to `DEEPEN_MAX_EXTRA_PAGES`
/// extra pages per class) so the pass uses the full budget window. Keywords whose
/// guaranteed walk finished (or halted) are yielded once, in order, with all keys.
pub fn collect_keyword_dedup_keys<F>(
    client: &Client,
    keywords: &[String],
    options: SearchOptions<'_>,
    mut on_result: F,
) -> Result<SearchWalkReport, RpcError>
where
    F: FnMut(String, Vec<String>),
{
    collect_search_sources(
        client,
        keywords,
        &[],
        options,
        SearchPurpose::KeywordCallback,
        &mut || {},
        |_, label, keys| {
            on_result(label, keys);
        },
    )
}

/// Complete the keyword group and each collection independently before optional deepening.
/// Emit only finished sources, or observed keywords for diagnostics if no scan completed.
pub fn collect_search_dedup_keys(
    client: &Client,
    keywords: &[String],
    collections: &[String],
    options: SearchOptions<'_>,
    on_result: impl FnMut(SearchSourceKind, String, Vec<String>),
) -> Result<SearchWalkReport, RpcError> {
    collect_search_dedup_keys_with_progress(
        client,
        keywords,
        collections,
        options,
        &mut || {},
        on_result,
    )
}

/// Same search; notify once per successfully decoded keyword or collection result page.
pub fn collect_search_dedup_keys_with_progress(
    client: &Client,
    keywords: &[String],
    collections: &[String],
    options: SearchOptions<'_>,
    on_page: &mut dyn FnMut(),
    on_result: impl FnMut(SearchSourceKind, String, Vec<String>),
) -> Result<SearchWalkReport, RpcError> {
    collect_search_sources(
        client,
        keywords,
        collections,
        options,
        SearchPurpose::Cleanup,
        on_page,
        on_result,
    )
}

fn collect_search_sources(
    client: &Client,
    keywords: &[String],
    collections: &[String],
    mut options: SearchOptions<'_>,
    purpose: SearchPurpose,
    on_page: &mut dyn FnMut(),
    mut on_result: impl FnMut(SearchSourceKind, String, Vec<String>),
) -> Result<SearchWalkReport, RpcError> {
    let mut states: Vec<KeywordWalkState> = Vec::new();
    let mut collection_results = Vec::new();
    let required = walk_keywords_guaranteed(client, keywords, &mut options, &mut states, on_page);
    states.retain(|state| state.cursors.iter().any(|class| class.pages_fetched != 0));
    let pages_read = states
        .iter()
        .flat_map(|state| &state.cursors)
        .map(|class| class.pages_fetched)
        .sum();
    let required = required.or_else(|err| {
        if purpose == SearchPurpose::Cleanup
            && let Some(reason) = recoverable_read_failure(&err)
            && (reason == SearchWalkBlock::Budget || !collections.is_empty())
        {
            log_warn(
                "mobile.search",
                Some("required_keyword_read_failed"),
                &[],
                &format!(
                    "Required keyword group did not finish. {}",
                    compact_error(&err)
                ),
            );
            Ok(Some(reason))
        } else {
            Err(err)
        }
    });
    let result = required.and_then(|blocked| {
        let mut report = SearchWalkReport {
            pages_read,
            blocked,
            sources_checked: states.len(),
            completed_sources: if blocked.is_none() { states.len() } else { 0 },
            ..SearchWalkReport::default()
        };
        for name in collections {
            if !report.can_continue() {
                break;
            }
            let mut collection = SearchWalkReport::default();
            match walk_collection(
                client,
                name,
                DEFAULT_COLLECTION_MAX_PAGES,
                &mut options,
                &mut collection,
                on_page,
            ) {
                Ok(Some(result)) if collection.completed_sources > 0 => {
                    collection_results.push(result);
                }
                Ok(_) => {}
                Err(err) => {
                    let Some(reason) = recoverable_read_failure(&err) else {
                        return Err(err);
                    };
                    let label = name.to_owned();
                    log_warn(
                        "mobile.search",
                        Some("collection_read_failed"),
                        &[("collection", LogFieldValue::from(label.as_str()))],
                        &format!(
                            "Could not read collection {label:?}. {}",
                            compact_error(&err)
                        ),
                    );
                    if reason == SearchWalkBlock::Unavailable {
                        collection.unavailable_collections.push(label);
                    } else {
                        collection.blocked = Some(reason);
                    }
                }
            }
            report.merge(collection);
        }
        // Observations from an unfinished keyword group must never join an actionable plan.
        if blocked.is_some() && !collection_results.is_empty() {
            states.clear();
        }
        if blocked.is_none()
            && report.can_continue()
            && let Some(reason) =
                deepen_keywords(client, &mut states, &mut options, purpose, on_page)?
        {
            report.blocked = Some(reason);
        }
        Ok(report)
    });
    for state in states {
        if state.emit {
            on_result(SearchSourceKind::Keyword, state.keyword, state.keys);
        }
    }
    for (label, keys) in collection_results {
        on_result(SearchSourceKind::Collection, label, keys);
    }
    result
}

fn walk_collection(
    client: &Client,
    name: &str,
    max_pages: usize,
    options: &mut SearchOptions<'_>,
    report: &mut SearchWalkReport,
    on_page: &mut dyn FnMut(),
) -> Result<Option<(String, Vec<String>)>, RpcError> {
    if options.stop_event.is_some_and(StopEvent::is_set) {
        report.blocked = Some(SearchWalkBlock::Stopped);
        return Ok(None);
    }
    if let Some((used, limit)) = budget_has_room(&mut options.budget) {
        let hint = format!("'{name}'");
        log_warn(
            "mobile.search",
            Some("collection_budget_exhausted"),
            &[
                ("used", LogFieldValue::from(used)),
                ("limit", LogFieldValue::from(limit)),
                ("collection", LogFieldValue::from(hint.as_str())),
            ],
            &format!(
                "Search RPC budget exhausted ({used}/{limit} calls in the 45-minute window) before {hint}."
            ),
        );
        report.blocked = Some(SearchWalkBlock::Budget);
        return Ok(None);
    }
    let Some((label, filter_bytes)) = client.resolve_named_collection_filter(name)? else {
        let hint = format!("'{name}'");
        log_warn(
            "mobile.search",
            Some("collection_not_found"),
            &[("collection", LogFieldValue::from(hint.as_str()))],
            &format!(
                "Utility collection {hint} was not found in Google Photos clusters; skipping."
            ),
        );
        report.unavailable_collections.push(name.to_owned());
        return Ok(None);
    };
    let keys = walk_collection_pages(
        client,
        &label,
        &filter_bytes,
        max_pages,
        options,
        report,
        on_page,
    )?;
    report.completed_sources = usize::from(report.blocked.is_none());
    Ok(Some((label, keys)))
}

fn walk_collection_pages(
    client: &Client,
    label: &str,
    filter_bytes: &[u8],
    max_pages: usize,
    options: &mut SearchOptions<'_>,
    report: &mut SearchWalkReport,
    on_page: &mut dyn FnMut(),
) -> Result<Vec<String>, RpcError> {
    let hint = format!("'{label}'");
    let mut seen = HashSet::new();
    let mut seen_tokens = HashSet::new();
    let mut keys = Vec::new();
    let mut token: Option<String> = None;
    let mut non_empty_pages = 0usize;

    while non_empty_pages < max_pages {
        if options.stop_event.is_some_and(StopEvent::is_set) {
            report.blocked = Some(SearchWalkBlock::Stopped);
            break;
        }
        if report.pages_read > 0
            && options.sleep_enabled
            && sleep_with_stop(SEARCH_PAGE_GAP_SEC, options.stop_event)
        {
            report.blocked = Some(SearchWalkBlock::Stopped);
            break;
        }
        let req_bytes =
            encode_collection_search_request_from_filter(filter_bytes, token.as_deref())?;
        let body = match run_search_call(
            &mut options.budget,
            0,
            options.sleep_enabled,
            options.stop_event,
            &format!("Google Photos collection {hint}"),
            || client.search_items_proto(&req_bytes),
        ) {
            Ok(b) => b,
            Err(RpcError::HttpStatus { status: 429, .. }) => {
                log_warn(
                    "mobile.search",
                    Some("collection_rate_limited"),
                    &[("pages", LogFieldValue::from(report.pages_read))],
                    &format!(
                        "Google Photos throttled collection {hint}. Stopping search requests."
                    ),
                );
                report.blocked = Some(SearchWalkBlock::Budget);
                break;
            }
            Err(RpcError::SearchBudgetExhausted(_)) => {
                log_warn(
                    "mobile.search",
                    Some("collection_budget_exhausted"),
                    &[
                        ("collection", LogFieldValue::from(hint.as_str())),
                        ("pages", LogFieldValue::from(report.pages_read)),
                        ("non_empty_pages", LogFieldValue::from(non_empty_pages)),
                    ],
                    &format!(
                        "Search RPC budget exhausted after {} page(s) of collection {hint} ({non_empty_pages} non-empty).",
                        report.pages_read
                    ),
                );
                report.blocked = Some(SearchWalkBlock::Budget);
                break;
            }
            Err(RpcError::Aborted(_)) => {
                report.blocked = Some(SearchWalkBlock::Stopped);
                break;
            }
            Err(err) => return Err(err),
        };

        let (page_keys, next_tok) = decode_proto_search_page(&body)?;
        on_page();
        report.sources_checked = 1;
        report.pages_read += 1;
        if !page_keys.is_empty() {
            non_empty_pages += 1;
            keys.extend(page_keys.into_iter().filter(|key| seen.insert(key.clone())));
        }
        token = next_tok;

        let Some(ref tok) = token else {
            break;
        };
        if !seen_tokens.insert(tok.clone()) {
            if non_empty_pages < max_pages {
                report.blocked = Some(SearchWalkBlock::Stalled);
            }
            log_warn(
                "mobile.search",
                Some("collection_repeated_token"),
                &[("collection", LogFieldValue::from(hint.as_str()))],
                &format!("The collection {hint} repeated a page token; stopping."),
            );
            break;
        }
        if report.pages_read >= COLLECTION_PAGE_LIMIT {
            if options.stop_event.is_some_and(StopEvent::is_set) {
                report.blocked = Some(SearchWalkBlock::Stopped);
                break;
            }
            log_warn(
                "mobile.search",
                Some("collection_page_limit"),
                &[
                    ("collection", LogFieldValue::from(hint.as_str())),
                    ("pages", LogFieldValue::from(report.pages_read)),
                ],
                &format!(
                    "Collection {hint} reached its {COLLECTION_PAGE_LIMIT}-page limit with more results to check."
                ),
            );
            report.capped_collections.push(label.to_owned());
            break;
        }
    }

    Ok(keys)
}

/// Walk selected utility collections via binary Protobuf `PhotosSearchItems`.
pub fn collect_collection_dedup_keys<F>(
    client: &Client,
    names: &[String],
    mut options: SearchOptions<'_>,
    mut on_result: F,
) -> Result<SearchWalkReport, RpcError>
where
    F: FnMut(String, Vec<String>),
{
    let mut report = SearchWalkReport::default();
    let effective_max = if options.max_pages == 0 {
        DEFAULT_COLLECTION_MAX_PAGES
    } else {
        options.max_pages
    };
    for name in names {
        let mut collection = SearchWalkReport::default();
        if let Some((label, keys)) = walk_collection(
            client,
            name,
            effective_max,
            &mut options,
            &mut collection,
            &mut || {},
        )? && collection.pages_read != 0
        {
            on_result(label, keys);
        }
        report.merge(collection);
        if report.blocked.is_some() {
            break;
        }
    }
    Ok(report)
}
