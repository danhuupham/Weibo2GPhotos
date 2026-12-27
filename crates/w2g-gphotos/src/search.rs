//! Google Photos `PhotosSearchItems` search client, utility `/documents/...` codec, and rolling RPC budget.

mod budget;
mod collection_codec;
#[cfg(test)]
mod tests;
mod walker;

use std::collections::HashMap;

use w2g_core::shutdown::StopEvent;

pub use crate::rpc::search_proto::{
    AutoCompleteCategory, AutoCompleteQuerySpec, SearchItemOwnership, SearchPredicateSpec,
    SearchQuerySpec, SearchSortOrder, encode_search_autocomplete_jspb_request,
    encode_search_items_jspb_request, encode_search_items_proto_request, encode_search_query_jspb,
    encode_search_query_proto,
};
pub use budget::{ClockFn, RpcBudget};
pub use collection_codec::{
    MAX_COLLECTION_TITLE_LEN, collection_label_from_url, collection_title_from_url,
    collection_url_hint, decode_jspb_items_and_token, decode_proto_search_page,
    encode_collection_search_request_from_filter, extract_collection_filter_from_url,
    extract_jspb_dedup_keys,
};
pub use walker::{
    collect_collection_dedup_keys, collect_keyword_dedup_keys, collect_search_dedup_keys,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchPurpose {
    Cleanup,
    KeywordCallback,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchSourceKind {
    Keyword,
    Collection,
}
