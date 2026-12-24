//! Google Photos `PhotosSearchItems` search client, utility `/documents/...` codec, and rolling RPC budget.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use percent_encoding::percent_decode_str;
use prost::Message;
use serde_json::Value;
use url::Url;
use w2g_core::logging::{LogFieldValue, log_debug, log_warn};
use w2g_core::pacing::{RETRY_SEARCH, sleep_with_stop};
use w2g_core::paths::write_json_compact_atomic;
use w2g_core::shutdown::StopEvent;

use crate::error::{RpcError, compact_error, is_auth_failure};
use crate::pagination::retry_google_rpc;
use crate::proto::{ProtoReader, ProtoWriter, WireKind, decode_lossy_utf8, map_decode};
use crate::rpc::client::Client;
pub use crate::rpc::search_proto::{
    AutoCompleteCategory, AutoCompleteQuerySpec, SearchItemOwnership, SearchPredicateSpec,
    SearchQuerySpec, SearchSortOrder, encode_search_autocomplete_jspb_request,
    encode_search_items_jspb_request, encode_search_items_proto_request, encode_search_query_jspb,
    encode_search_query_proto,
};

pub const SEARCH_RPC_LIMIT: usize = 55;
pub const SEARCH_RPC_WINDOW_SEC: f64 = 45.0 * 60.0;
pub const DEFAULT_MAX_PAGES: usize = 1;
pub const SCOPED_KEYWORD_MAX_PAGES: usize = 5;
pub const DEFAULT_COLLECTION_MAX_PAGES: usize = 1;
/// Total pages per collection, including empty pages with a fresh cursor.
pub const COLLECTION_PAGE_LIMIT: usize = 5;
/// Extra continuation pages per keyword result class fetched with leftover
/// search budget after the configured per-keyword caps complete.
pub const DEEPEN_MAX_EXTRA_PAGES: usize = 10;
pub const SEARCH_KEYWORD_GAP_SEC: f64 = 5.0;
pub const SEARCH_PAGE_GAP_SEC: f64 = 2.0;
pub const DEDUP_KEY_FIELD: usize = 3;
pub const SEARCH_PAGE_SIZE: i32 = 100;

const MIN_COLLECTION_PROTO_LEN: usize = 3;
const NEXT_PROTO_TAGS: [u8; 3] = [0x12, 0x18, 0x22];
pub const MAX_COLLECTION_TITLE_LEN: usize = 80;

const BUDGET_LOCK_ATTEMPTS: usize = 250;
const BUDGET_LOCK_SLEEP: Duration = Duration::from_millis(10);

static BUDGET_FILE_MUTEX: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

struct BudgetLockGuard(File);

impl Drop for BudgetLockGuard {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn try_acquire_budget_lock(state_path: &Path) -> Option<BudgetLockGuard> {
    let lock_path = state_path.with_extension("lock");
    for _ in 0..BUDGET_LOCK_ATTEMPTS {
        let file = match OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
        {
            Ok(file) => file,
            Err(err) if err.kind() == ErrorKind::PermissionDenied => {
                // Retry; the timeout warning below covers persistent permission failures.
                thread::sleep(BUDGET_LOCK_SLEEP);
                continue;
            }
            Err(err) => {
                log_warn(
                    "mobile.search",
                    Some("budget_lock_open_failed"),
                    &[
                        ("path", LogFieldValue::from(lock_path.display().to_string())),
                        ("error", LogFieldValue::from(err.to_string())),
                    ],
                    &format!(
                        "Cannot open search RPC budget lock {}: {err}",
                        lock_path.display()
                    ),
                );
                return None;
            }
        };
        match file.try_lock() {
            Ok(()) => return Some(BudgetLockGuard(file)),
            Err(TryLockError::WouldBlock) => {
                drop(file);
                thread::sleep(BUDGET_LOCK_SLEEP);
            }
            Err(TryLockError::Error(err)) => {
                log_warn(
                    "mobile.search",
                    Some("budget_lock_failed"),
                    &[
                        ("path", LogFieldValue::from(lock_path.display().to_string())),
                        ("error", LogFieldValue::from(err.to_string())),
                    ],
                    &format!(
                        "Failed to lock search RPC budget file {}: {err}",
                        lock_path.display()
                    ),
                );
                return None;
            }
        }
    }
    log_warn(
        "mobile.search",
        Some("budget_lock_timeout"),
        &[("path", LogFieldValue::from(lock_path.display().to_string()))],
        "Timed out waiting for search RPC budget lock; refusing to consume a budget slot.",
    );
    None
}

/// Run `f` under the cross-process budget lock; return `None` when the lock cannot be acquired.
fn with_budget_file_lock<R>(state_path: &Path, f: impl FnOnce() -> R) -> Option<R> {
    let _proc_guard = w2g_core::lock_mutex(&BUDGET_FILE_MUTEX);
    let parent_ok = state_path
        .parent()
        .is_none_or(|p| p.as_os_str().is_empty() || p.exists());
    if !parent_ok {
        // No state file can be persisted at this path; keep the existing in-memory-only behavior.
        return Some(f());
    }
    let _file_guard = try_acquire_budget_lock(state_path)?;
    Some(f())
}

pub type ClockFn = Arc<dyn Fn() -> f64 + Send + Sync>;

fn system_clock() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

/// Rolling-window counter keeping search RPC calls under Google Photos' 60-call / 45-min ceiling.
pub struct RpcBudget {
    pub limit: usize,
    pub window_sec: f64,
    pub exhausted: bool,
    /// Set by `try_consume` when the cross-process budget lock could not be acquired.
    pub lock_failed: bool,
    state_path: Option<PathBuf>,
    clock: ClockFn,
    timestamps: Vec<f64>,
}

impl std::fmt::Debug for RpcBudget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RpcBudget")
            .field("limit", &self.limit)
            .field("window_sec", &self.window_sec)
            .field("exhausted", &self.exhausted)
            .field("lock_failed", &self.lock_failed)
            .field("state_path", &self.state_path)
            .field("timestamps_len", &self.timestamps.len())
            .finish_non_exhaustive()
    }
}

impl RpcBudget {
    /// Construct a rolling budget counter optionally backed by `state_path`.
    pub fn new(
        limit: usize,
        window_sec: f64,
        state_path: Option<PathBuf>,
        clock: Option<ClockFn>,
    ) -> Self {
        let clock_fn = clock.unwrap_or_else(|| Arc::new(system_clock));
        let timestamps = state_path.as_deref().map_or_default(Self::load_from_path);
        Self {
            limit,
            window_sec,
            exhausted: false,
            lock_failed: false,
            state_path,
            clock: clock_fn,
            timestamps,
        }
    }

    /// Construct a rolling budget counter with the default 55-call / 45-minute limit.
    #[must_use]
    pub fn default_at(state_path: Option<PathBuf>) -> Self {
        Self::new(SEARCH_RPC_LIMIT, SEARCH_RPC_WINDOW_SEC, state_path, None)
    }

    fn load_from_path(path: &Path) -> Vec<f64> {
        let Ok(text) = fs::read_to_string(path) else {
            return Vec::new();
        };
        serde_json::from_str::<Vec<f64>>(&text).unwrap_or_default()
    }

    fn save(&self) {
        let Some(path) = &self.state_path else {
            return;
        };
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
            && !parent.exists()
        {
            return;
        }
        if let Err(err) = write_json_compact_atomic(path, &self.timestamps) {
            log_debug(
                "mobile.search",
                Some("budget_save_failed"),
                &[
                    ("path", LogFieldValue::from(path.display().to_string())),
                    ("error", LogFieldValue::from(err.to_string())),
                ],
                &format!(
                    "Could not persist search RPC budget to {}: {err}",
                    path.display()
                ),
            );
        }
    }

    fn prune(&mut self, now: f64) {
        let cutoff = now - self.window_sec;
        self.timestamps.retain(|&ts| ts > cutoff);
    }

    /// Return the number of active calls recorded within the rolling window.
    pub fn used(&mut self) -> usize {
        let now = (self.clock)();
        if let Some(path) = self.state_path.clone() {
            let _ = with_budget_file_lock(&path, || {
                if path.exists() {
                    self.timestamps = Self::load_from_path(&path);
                }
            });
        }
        self.prune(now);
        self.timestamps.len()
    }

    /// Return the remaining call quota in the current rolling window.
    pub fn remaining(&mut self) -> usize {
        self.limit.saturating_sub(self.used())
    }

    /// Return `true` when at least one RPC call remains in the rolling window.
    pub fn has_room(&mut self) -> bool {
        if self.remaining() > 0 {
            true
        } else {
            self.exhausted = true;
            false
        }
    }

    fn try_record_slot(
        timestamps: &mut Vec<f64>,
        now: f64,
        window_sec: f64,
        limit: usize,
        reserve: usize,
        exhausted: &mut bool,
    ) -> bool {
        let cutoff = now - window_sec;
        timestamps.retain(|&ts| ts > cutoff);
        if timestamps.len() >= limit {
            *exhausted = true;
            return false;
        }
        if timestamps.len() >= limit.saturating_sub(reserve) {
            return false;
        }
        timestamps.push(now);
        true
    }

    /// Reserve one call slot in the rolling window and persist, or mark exhausted.
    pub fn try_consume(&mut self) -> bool {
        self.try_consume_reserving(0)
    }

    /// Reserve one call slot only if at least `reserve` slots remain untouched afterward.
    ///
    /// Enforces the reserve floor inside the cross-process budget file lock so retries and
    /// concurrent processes cannot spend into reserved slots. Marks `exhausted` only when
    /// the overall window `limit` is reached.
    pub fn try_consume_reserving(&mut self, reserve: usize) -> bool {
        let now = (self.clock)();
        let window_sec = self.window_sec;
        let limit = self.limit;
        self.lock_failed = false;
        if let Some(path) = self.state_path.clone() {
            // Fail closed: without the cross-process lock another instance may consume the same slot.
            let Some(consumed) = with_budget_file_lock(&path, || {
                if path.exists() {
                    self.timestamps = Self::load_from_path(&path);
                }
                if !Self::try_record_slot(
                    &mut self.timestamps,
                    now,
                    window_sec,
                    limit,
                    reserve,
                    &mut self.exhausted,
                ) {
                    return false;
                }
                self.save();
                true
            }) else {
                self.lock_failed = true;
                return false;
            };
            return consumed;
        }
        Self::try_record_slot(
            &mut self.timestamps,
            now,
            window_sec,
            limit,
            reserve,
            &mut self.exhausted,
        )
    }
}

/// Configuration for keyword and utility-collection search walks.
#[derive(Debug)]
pub struct SearchOptions<'a> {
    pub max_pages: usize,
    pub keyword_max_pages: Option<&'a HashMap<String, usize>>,
    pub budget: Option<&'a mut RpcBudget>,
    /// Budget calls the deepen phase must leave untouched for later phases
    /// (the guaranteed phase ignores this reserve). `0` disables the reserve.
    pub reserve_calls: usize,
    pub sleep_enabled: bool,
    pub stop_event: Option<&'a StopEvent>,
}

#[derive(Clone, PartialEq, Message)]
struct CollectionUrlTokenWire {
    #[prost(bytes = "vec", repeated, tag = "4")]
    filters: Vec<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
struct ProtoSearchItemWire {
    #[prost(bytes = "vec", repeated, tag = "4")]
    dedup_keys: Vec<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
struct ProtoSearchPageWire {
    #[prost(message, repeated, tag = "1")]
    items: Vec<ProtoSearchItemWire>,
    #[prost(bytes = "vec", repeated, tag = "2")]
    next_tokens: Vec<Vec<u8>>,
}

fn percent_decode_collection_token(raw_tok: &str) -> String {
    percent_decode_str(raw_tok).decode_utf8_lossy().into_owned()
}

fn decode_collection_proto_bytes(url_str: &str) -> Result<Vec<u8>, RpcError> {
    let parsed = Url::parse(url_str)
        .map_err(|err| RpcError::Other(format!("Invalid collection URL {url_str:?}: {err}")))?;
    let Some((_, tail)) = parsed.path().split_once("/documents/") else {
        return Err(RpcError::Other(format!(
            "Collection URL is missing '/documents/': {url_str}"
        )));
    };
    let raw_tok = tail.split('/').next().unwrap_or("");
    let token = percent_decode_collection_token(raw_tok);
    let unpadded = token.trim_end_matches('=');
    if unpadded.is_empty() {
        return Err(RpcError::Other(format!(
            "Collection URL has an empty '/documents/' token: {url_str}"
        )));
    }
    URL_SAFE_NO_PAD
        .decode(unpadded.as_bytes())
        .map_err(|err| RpcError::Other(format!("Invalid base64url in collection URL: {err}")))
}

/// Extract the human-readable title embedded in a `/documents/...` utility collection URL, if present.
#[must_use]
pub fn collection_title_from_url(url_str: &str) -> Option<String> {
    let raw = decode_collection_proto_bytes(url_str).ok()?;
    if raw.len() < MIN_COLLECTION_PROTO_LEN {
        return None;
    }
    let mut reader = ProtoReader::new(&raw);
    let start = reader.remaining();
    let (field, wire) = reader.read_tag().ok()??;
    if field != 1 || wire != WireKind::Bytes {
        return None;
    }
    let title_bytes = reader.read_bytes().ok()?;
    // Canonical encoding only: single-byte tag + single-byte length.
    if start - reader.remaining() != 2 + title_bytes.len()
        || title_bytes.is_empty()
        || title_bytes.len() > MAX_COLLECTION_TITLE_LEN
    {
        return None;
    }
    let end = raw.len() - reader.remaining();
    if end < raw.len() && !NEXT_PROTO_TAGS.contains(&raw[end]) {
        return None;
    }
    let title = std::str::from_utf8(title_bytes).ok()?;
    if !title.chars().all(|c| !c.is_control()) {
        return None;
    }
    Some(title.to_owned())
}

/// Return the unquoted audit label for a `/documents/...` URL or plain collection name.
#[must_use]
pub fn collection_label_from_url(url_str: &str) -> String {
    collection_title_from_url(url_str).unwrap_or_else(|| url_str.trim().to_owned())
}

/// Return a quoted human-readable hint (`'<title>'`) for a `/documents/...` URL or plain collection name.
#[must_use]
pub fn collection_url_hint(url_str: &str) -> String {
    let label = collection_label_from_url(url_str);
    if label.is_empty() {
        url_str.to_owned()
    } else {
        format!("'{label}'")
    }
}

/// Extract the `field 4` filter descriptor bytes from a `/documents/...` URL token.
pub fn extract_collection_filter_from_url(url_str: &str) -> Result<Vec<u8>, RpcError> {
    let raw = decode_collection_proto_bytes(url_str)?;
    let parsed = map_decode(CollectionUrlTokenWire::decode(raw.as_slice()))?;
    parsed
        .filters
        .into_iter()
        .rev()
        .find(|bytes| !bytes.is_empty())
        .ok_or_else(|| {
            RpcError::Other(format!(
                "Collection URL is missing filter descriptor: {url_str}"
            ))
        })
}

/// Encode a binary-Protobuf `PhotosSearchItems` request from a utility-collection filter descriptor and optional resume token.
pub fn encode_collection_search_request_from_filter(
    filter_bytes: &[u8],
    page_token: Option<&str>,
) -> Result<Vec<u8>, RpcError> {
    if filter_bytes.is_empty() {
        return Err(RpcError::Other(
            "Collection search filter descriptor cannot be empty".to_owned(),
        ));
    }
    // Preserve exact `[8, 3]` wire field order expected by Google Photos and integration tests.
    let mut writer = ProtoWriter::with_capacity(filter_bytes.len() + 32);
    writer.write_bytes(8, filter_bytes)?;
    if let Some(tok) = page_token.filter(|s| !s.is_empty()) {
        writer.write_str(3, tok)?;
    }
    Ok(writer.into_bytes())
}

/// Decode a binary-Protobuf `PhotosSearchItems` response page into `(dedup_keys, next_token)`.
///
/// Rejects non-empty wire pages whose rows contain no usable deduplication keys so
/// malformed or schema-drifted responses are not mistaken for a truly empty page.
pub fn decode_proto_search_page(body: &[u8]) -> Result<(Vec<String>, Option<String>), RpcError> {
    let page = map_decode(ProtoSearchPageWire::decode(body))?;
    let raw_items = page.items.len();
    let keys: Vec<String> = page
        .items
        .into_iter()
        .filter_map(|item| {
            item.dedup_keys
                .into_iter()
                .next()
                .map(|raw| decode_lossy_utf8(&raw))
                .filter(|dk| !dk.is_empty())
        })
        .collect();
    if raw_items > 0 && keys.is_empty() {
        return Err(RpcError::WireDecode(format!(
            "Collection search page returned {raw_items} item(s) without usable dedup keys"
        )));
    }
    let next_token = page
        .next_tokens
        .into_iter()
        .rev()
        .map(|raw| decode_lossy_utf8(&raw))
        .find(|tok| !tok.is_empty());
    Ok((keys, next_token))
}

/// Split a JSPB `PhotosSearchItems` or `PhotosGetUserTrash` response into `(items, next_token)`.
#[must_use]
pub fn decode_jspb_items_and_token(payload: &Value) -> (Vec<Value>, Option<String>) {
    let Some(arr) = payload.as_array() else {
        return (Vec::new(), None);
    };
    let items = arr
        .first()
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let next_token = arr
        .get(1)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    (items, next_token)
}

/// Extract unseen deduplication keys (`item[3]`) from JSPB search or trash result entries.
pub fn extract_jspb_dedup_keys(items: &[Value], seen: &mut HashSet<String>) -> Vec<String> {
    let mut keys = Vec::new();
    for item in items {
        let Some(arr) = item.as_array() else {
            continue;
        };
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

fn consume_budget(budget: &mut Option<&mut RpcBudget>, reserve: usize) -> Result<(), RpcError> {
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

/// Why the required portion of a search could not reach its planned boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SearchWalkBlock {
    Unavailable,
    Stalled,
    Budget,
    Stopped,
}

/// Outcome of the required scan. Optional deepening is not included in its page count.
#[derive(Debug, Default)]
pub struct SearchWalkReport {
    pub pages_read: usize,
    /// Sources with at least one decoded page, including interrupted scans.
    pub sources_checked: usize,
    /// Sources whose results can be used even if another scan was interrupted.
    pub completed_sources: usize,
    pub blocked: Option<SearchWalkBlock>,
    pub unavailable_collections: Vec<String>,
    pub capped_collections: Vec<String>,
}

impl SearchWalkReport {
    pub fn merge(&mut self, other: Self) {
        self.pages_read += other.pages_read;
        self.sources_checked += other.sources_checked;
        self.completed_sources += other.completed_sources;
        self.blocked = self.blocked.max(other.blocked);
        self.unavailable_collections
            .extend(other.unavailable_collections);
        self.capped_collections.extend(other.capped_collections);
    }

    fn can_continue(&self) -> bool {
        !matches!(
            self.blocked,
            Some(SearchWalkBlock::Budget | SearchWalkBlock::Stopped)
        )
    }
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchPurpose {
    Cleanup,
    KeywordCallback,
}

/// Deepen phase: spend leftover budget on continuation pages left pending by the
/// guaranteed caps, one page per unfinished result class in round-robin order.
fn deepen_keywords(
    client: &Client,
    states: &mut [KeywordWalkState],
    options: &mut SearchOptions<'_>,
    purpose: SearchPurpose,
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
        |_, label, keys| {
            on_result(label, keys);
        },
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchSourceKind {
    Keyword,
    Collection,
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
    collect_search_sources(
        client,
        keywords,
        collections,
        options,
        SearchPurpose::Cleanup,
        on_result,
    )
}

fn collect_search_sources(
    client: &Client,
    keywords: &[String],
    collections: &[String],
    mut options: SearchOptions<'_>,
    purpose: SearchPurpose,
    mut on_result: impl FnMut(SearchSourceKind, String, Vec<String>),
) -> Result<SearchWalkReport, RpcError> {
    let mut states: Vec<KeywordWalkState> = Vec::new();
    let mut collection_results = Vec::new();
    let required = walk_keywords_guaranteed(client, keywords, &mut options, &mut states);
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
        for url in collections {
            if !report.can_continue() {
                break;
            }
            let mut collection = SearchWalkReport::default();
            match walk_collection_url(
                client,
                url,
                DEFAULT_COLLECTION_MAX_PAGES,
                &mut options,
                &mut collection,
            ) {
                Ok(Some(result)) if collection.completed_sources > 0 => {
                    collection_results.push(result);
                }
                Ok(_) => {}
                Err(err) => {
                    let Some(reason) = recoverable_read_failure(&err) else {
                        return Err(err);
                    };
                    let label = collection_label_from_url(url);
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
            && let Some(reason) = deepen_keywords(client, &mut states, &mut options, purpose)?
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

fn resolve_collection_source(
    client: &Client,
    url: &str,
) -> Result<Option<(String, Vec<u8>)>, RpcError> {
    let is_documents_url =
        (url.starts_with("https://") || url.starts_with("http://")) && url.contains("/documents/");
    if is_documents_url {
        Ok(Some((
            collection_label_from_url(url),
            extract_collection_filter_from_url(url)?,
        )))
    } else {
        client.resolve_named_collection_filter(url)
    }
}

fn walk_collection_url(
    client: &Client,
    url: &str,
    max_pages: usize,
    options: &mut SearchOptions<'_>,
    report: &mut SearchWalkReport,
) -> Result<Option<(String, Vec<String>)>, RpcError> {
    if options.stop_event.is_some_and(StopEvent::is_set) {
        report.blocked = Some(SearchWalkBlock::Stopped);
        return Ok(None);
    }
    if let Some((used, limit)) = budget_has_room(&mut options.budget) {
        let hint = collection_url_hint(url);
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
    let Some((label, filter_bytes)) = resolve_collection_source(client, url)? else {
        let hint = collection_url_hint(url);
        log_warn(
            "mobile.search",
            Some("collection_not_found"),
            &[("collection", LogFieldValue::from(hint.as_str()))],
            &format!(
                "Utility collection {hint} was not found in Google Photos clusters; skipping."
            ),
        );
        report
            .unavailable_collections
            .push(collection_label_from_url(url));
        return Ok(None);
    };
    let keys = walk_collection_pages(client, &label, &filter_bytes, max_pages, options, report)?;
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

/// Walk utility collections (plain names or `/documents/...` URLs) via binary Protobuf `PhotosSearchItems`.
pub fn collect_collection_dedup_keys<F>(
    client: &Client,
    urls: &[String],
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
    for url in urls {
        let mut collection = SearchWalkReport::default();
        if let Some((label, keys)) =
            walk_collection_url(client, url, effective_max, &mut options, &mut collection)?
            && collection.pages_read != 0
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

#[cfg(test)]
mod tests {
    use std::fs::{self, OpenOptions};
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use tempfile::tempdir;

    use super::{
        RpcBudget, consume_budget, decode_collection_proto_bytes,
        extract_collection_filter_from_url, percent_decode_collection_token,
    };
    use crate::proto::ProtoWriter;

    #[test]
    fn collection_token_percent_decode_preserves_plus_without_corrupting_to_space() {
        assert_eq!(percent_decode_collection_token("abc+def%3D"), "abc+def=");
        assert_eq!(percent_decode_collection_token("abc%2Bdef"), "abc+def");

        // In base64url decode, '+' (byte 43) must be reported as invalid byte 43, not space (32).
        let err = decode_collection_proto_bytes("https://photos.google.com/documents/abc+def")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("43"),
            "expected invalid byte 43 ('+'), got: {err}"
        );
        assert!(
            !err.contains("32"),
            "token '+' was corrupted into space (byte 32): {err}"
        );

        // Percent-encoded base64url padding (%3D) and URL-safe chars (%2D / %5F) decode cleanly.
        let mut w = ProtoWriter::new();
        w.write_str(1, "Receipts").unwrap();
        w.write_message(4, |m| m.write_bytes(1, &[0xFB, 0xFF, 0xFE]))
            .unwrap();
        let b64 = URL_SAFE_NO_PAD.encode(w.into_bytes());
        assert!(b64.contains('-') || b64.contains('_'));
        let pct_encoded = b64.replace('-', "%2D").replace('_', "%5F");
        let url = format!("https://photos.google.com/documents/{pct_encoded}%3D%3D");
        let filter = extract_collection_filter_from_url(&url).unwrap();
        assert_eq!(filter, [0x0A, 0x03, 0xFB, 0xFF, 0xFE]);
    }

    #[test]
    fn budget_file_lock_recovers_stale_lockfile_immediately_and_waits_for_active_lock() {
        let dir = tempdir().unwrap();
        let budget_path = dir.path().join(".search_rpc_budget.json");
        let lock_path = budget_path.with_extension("lock");

        // Leftover unheld `.lock` file from a crashed process must not stall for 5s.
        fs::write(&lock_path, b"").unwrap();
        let start = Instant::now();
        let clock: Arc<dyn Fn() -> f64 + Send + Sync> = Arc::new(|| 2_000.0);
        let mut budget = RpcBudget::new(
            5,
            2700.0,
            Some(budget_path.clone()),
            Some(Arc::clone(&clock)),
        );
        assert!(budget.try_consume());
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "leftover unheld lockfile caused unexpected delay: {:?}",
            start.elapsed()
        );
        let probe = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap();
        probe
            .try_lock()
            .expect("OS budget lock must be released after try_consume");
        let _ = probe.unlock();
        drop(probe);
        let saved = fs::read_to_string(&budget_path).unwrap();
        assert_eq!(saved, "[2000.0]");

        // Active OS lock held by another handle blocks until unlocked, then succeeds cleanly.
        let held = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        held.try_lock().unwrap();
        let releaser = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            let _ = held.unlock();
            drop(held);
        });
        assert!(budget.try_consume());
        releaser.join().unwrap();
        assert_eq!(budget.used(), 2);
        let probe2 = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap();
        probe2
            .try_lock()
            .expect("OS budget lock must be released after contended try_consume");
        let _ = probe2.unlock();
        drop(probe2);

        // Non-existent parent directory is never created by `RpcBudget::save`.
        let missing_dir = dir.path().join("does-not-exist");
        let missing_path = missing_dir.join(".search_rpc_budget.json");
        let mut uncreated = RpcBudget::new(5, 2700.0, Some(missing_path), Some(clock));
        assert!(uncreated.try_consume());
        assert!(!missing_dir.exists());
    }

    #[test]
    fn budget_try_consume_fails_closed_when_lock_cannot_be_acquired() {
        let dir = tempdir().unwrap();
        // NUL bytes make the lock path un-openable on both Windows and Unix, so no cross-process
        // lock can be held and the budget must refuse to spend a slot.
        let state_path = dir.path().join("w2g\0bad.json");
        let clock: Arc<dyn Fn() -> f64 + Send + Sync> = Arc::new(|| 1_000.0);
        let mut budget = RpcBudget::new(5, 2700.0, Some(state_path), Some(clock));
        assert!(!budget.try_consume());
        assert!(budget.lock_failed);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn budget_lock_failure_is_reported_distinctly_from_limit_exhaustion() {
        let dir = tempdir().unwrap();
        let state_path = dir.path().join("w2g\0budget.json");
        let clock: Arc<dyn Fn() -> f64 + Send + Sync> = Arc::new(|| 1_000.0);
        let mut budget = RpcBudget::new(5, 2700.0, Some(state_path), Some(clock));

        let err = consume_budget(&mut Some(&mut budget), 0).unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("cross-process budget lock"),
            "unexpected message: {message}"
        );
        assert!(
            !message.contains("exhausted"),
            "lock failure must not be reported as quota exhaustion: {message}"
        );
        assert!(budget.lock_failed);
    }

    #[test]
    fn budget_try_consume_reserving_enforces_floor_under_file_lock_without_marking_exhausted() {
        let dir = tempdir().unwrap();
        let state_path = dir.path().join(".search_rpc_budget.json");
        let clock: Arc<dyn Fn() -> f64 + Send + Sync> = Arc::new(|| 5_000.0);
        let mut budget_a = RpcBudget::new(
            5,
            2700.0,
            Some(state_path.clone()),
            Some(Arc::clone(&clock)),
        );
        let mut budget_b = RpcBudget::new(5, 2700.0, Some(state_path), Some(clock));

        // With 5 slots and reserve=4, only 1 spare slot can be consumed; retries or peers
        // seeing the same file must stop at the floor without marking the overall budget exhausted.
        assert!(budget_a.try_consume_reserving(4));
        assert_eq!(budget_a.used(), 1);
        assert_eq!(budget_a.remaining(), 4);
        assert!(!budget_a.exhausted);

        assert!(!budget_a.try_consume_reserving(4));
        assert!(!budget_a.exhausted);
        assert!(!budget_b.try_consume_reserving(4));
        assert!(!budget_b.exhausted);
        assert_eq!(budget_b.remaining(), 4);

        // Required consumers (`reserve = 0`) can still spend all 4 reserved slots.
        for _ in 0..4 {
            assert!(budget_b.try_consume());
        }
        assert_eq!(budget_b.remaining(), 0);
        assert!(!budget_b.try_consume());
        assert!(budget_b.exhausted);
    }
}
