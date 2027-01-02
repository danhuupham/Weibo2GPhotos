use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

use super::ConfigError;

/// The passes that can actually run. Archive alone is possible when Search has no sources.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduledCleanup {
    #[default]
    SearchAndTrash,
    ArchiveToTrash,
    Both,
}

impl ScheduledCleanup {
    #[must_use]
    pub const fn with_archive(include: bool) -> Self {
        if include {
            Self::Both
        } else {
            Self::SearchAndTrash
        }
    }

    fn deserialize_schedule<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        // Legacy archive-only schedules now include Search, like the checkbox in Studio.
        Self::deserialize(deserializer).map(|mode| Self::with_archive(mode.includes_archive()))
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SearchAndTrash => "search_and_trash",
            Self::ArchiveToTrash => "archive_to_trash",
            Self::Both => "both",
        }
    }

    #[must_use]
    pub const fn includes_search(self) -> bool {
        matches!(self, Self::SearchAndTrash | Self::Both)
    }

    #[must_use]
    pub const fn includes_archive(self) -> bool {
        matches!(self, Self::ArchiveToTrash | Self::Both)
    }
}

/// Summary of configured Search & Trash sources and their resolved album scopes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchScopeSummary {
    pub configured_sources: usize,
    pub active_sources: usize,
    pub skipped_sources: usize,
    /// Active scheduled sources that run without any album filter.
    pub unrestricted_search_sources: usize,
    pub restricted_albums: bool,
}

/// A keyword matches all albums unless it specifies its own filters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum KeywordScope {
    All,
    #[serde(untagged)]
    Filtered {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        only: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        except: Vec<String>,
    },
}

/// `[search_trash]` Google Photos cleanup sources, album filters, and scheduled cleanup mode.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SearchTrashConfig {
    #[serde(deserialize_with = "ScheduledCleanup::deserialize_schedule")]
    pub scheduled_cleanup: ScheduledCleanup,
    /// Accept both old permission keys, but never persist or enforce them.
    #[serde(
        rename = "scheduled_search_allow_all_albums",
        skip_serializing,
        deserialize_with = "ignore_legacy_permission"
    )]
    pub legacy_search_permission: (),
    #[serde(
        rename = "scheduled_archive_allow_all_albums",
        skip_serializing,
        deserialize_with = "ignore_legacy_permission"
    )]
    pub legacy_archive_permission: (),
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_albums: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclude_albums: Vec<String>,
    pub collections: Vec<String>,
    /// Search order matters when the shared RPC budget runs low.
    pub keywords: IndexMap<String, KeywordScope>,
}

pub(super) fn ignore_legacy_permission<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<(), D::Error> {
    bool::deserialize(deserializer).map(|_| ())
}

impl SearchTrashConfig {
    /// Intersect includes and combine exclusions from the shared and per-query album filters.
    #[must_use]
    pub fn effective_keyword_albums(&self, keyword: &str) -> (Option<Vec<String>>, Vec<String>) {
        let Some(KeywordScope::Filtered { only, except }) = self.keywords.get(keyword) else {
            return self.effective_collection_albums();
        };
        let included = match (&self.include_albums, only) {
            (global, None) => global.clone(),
            (None, Some(list)) => Some(list.clone()),
            (Some(global), Some(list)) => {
                let allow: HashSet<&str> = list.iter().map(|album| album.trim()).collect();
                Some(
                    global
                        .iter()
                        .filter(|a| allow.contains(a.trim()))
                        .cloned()
                        .collect(),
                )
            }
        };
        let mut excluded = Vec::new();
        let mut seen = HashSet::new();
        for album in self.exclude_albums.iter().chain(except) {
            if seen.insert(album.as_str()) {
                excluded.push(album.clone());
            }
        }
        (included, excluded)
    }

    /// Resolve `(included_albums, excluded_albums)` for utility collections from pass-wide rules.
    #[must_use]
    pub fn effective_collection_albums(&self) -> (Option<Vec<String>>, Vec<String>) {
        (self.include_albums.clone(), self.exclude_albums.clone())
    }

    /// Return `true` when `(included, excluded)` can match at least one album.
    ///
    /// An unfiltered Trash source covers all Google Photos results; filters require known owners.
    /// An explicit empty list (`Some(&[])`) matches nothing and never widens.
    #[must_use]
    pub fn scope_has_eligible_albums(included: Option<&[String]>, excluded: &[String]) -> bool {
        included.is_none_or(|albums| {
            albums.iter().map(|album| album.trim()).any(|album| {
                !album.is_empty() && !excluded.iter().any(|excluded| excluded.trim() == album)
            })
        })
    }

    /// Search & Trash uses the keyword's own selection, never the old shared filters.
    #[must_use]
    pub fn trash_keyword_albums(&self, keyword: &str) -> (Option<&[String]>, &[String]) {
        match self.keywords.get(keyword) {
            Some(KeywordScope::Filtered {
                only: Some(only), ..
            }) => (Some(only), &[]),
            Some(KeywordScope::Filtered { only: None, except }) => (None, except),
            _ => (None, &[]),
        }
    }

    /// Collections always search all of Google Photos. An empty keyword selection matches nothing.
    #[must_use]
    pub fn search_scope_summary(&self) -> SearchScopeSummary {
        let mut summary = SearchScopeSummary::default();
        let mut count_source = |included: Option<&[String]>, excluded: &[String]| {
            summary.configured_sources += 1;
            if Self::scope_has_eligible_albums(included, excluded) {
                summary.active_sources += 1;
                if included.is_none() && excluded.iter().all(|album| album.trim().is_empty()) {
                    summary.unrestricted_search_sources += 1;
                }
            }
        };

        let mut seen_cols = HashSet::new();
        for name in self
            .collections
            .iter()
            .filter_map(|s| super::collection_choice(s))
        {
            if seen_cols.insert(name) {
                count_source(None, &[]);
            }
        }

        for keyword in self.keywords.keys() {
            let (inc, exc) = self.trash_keyword_albums(keyword);
            count_source(inc, exc);
        }

        summary.skipped_sources = summary.configured_sources - summary.active_sources;
        summary.restricted_albums = summary.active_sources > summary.unrestricted_search_sources;
        summary
    }

    #[must_use]
    pub fn has_scheduled_search_targets(&self) -> bool {
        self.search_scope_summary().active_sources > 0
    }

    #[must_use]
    pub fn has_scheduled_targets(&self) -> bool {
        self.effective_scheduled_cleanup().is_some()
    }

    /// Which cleanup passes have eligible targets in a validated configuration.
    #[must_use]
    pub fn effective_scheduled_cleanup(&self) -> Option<ScheduledCleanup> {
        match (
            self.has_scheduled_search_targets(),
            self.scheduled_cleanup.includes_archive(),
        ) {
            (true, true) => Some(ScheduledCleanup::Both),
            (true, false) => Some(ScheduledCleanup::SearchAndTrash),
            (false, true) => Some(ScheduledCleanup::ArchiveToTrash),
            (false, false) => None,
        }
    }
}

/// Return `true` when `query` contains an unquoted leading `-term` negation token (which triggers `HTTP 500` on `PhotosSearchItems`).
#[must_use]
pub fn has_unquoted_minus_token(query: &str) -> bool {
    let mut chars = query.chars().peekable();
    let mut in_quotes = false;
    let mut at_boundary = true;
    while let Some(ch) = chars.next() {
        if ch == '\\' && in_quotes {
            let _ = chars.next();
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            at_boundary = false;
            continue;
        }
        if !in_quotes
            && at_boundary
            && ch == '-'
            && chars.peek().is_some_and(|next| !next.is_whitespace())
        {
            return true;
        }
        at_boundary = !in_quotes && ch.is_whitespace();
    }
    false
}

fn dedup_trimmed_strings(raw_items: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in raw_items {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

/// Return canonical titles once, in selection order.
pub fn selected_collections(entries: &[String]) -> Result<Vec<String>, ConfigError> {
    let mut selected = Vec::new();
    for raw in entries {
        let choice = super::collection_choice(raw)
            .ok_or_else(|| ConfigError::Validation(super::UNSUPPORTED_COLLECTION.into()))?;
        if !selected.iter().any(|s| s == choice) {
            selected.push(choice.to_owned());
        }
    }

    Ok(selected)
}

pub(super) fn validate_search_trash_section(
    search: &SearchTrashConfig,
) -> Result<SearchTrashConfig, ConfigError> {
    let mut keywords = IndexMap::new();
    for (raw, scope) in &search.keywords {
        let query = raw.trim();
        if query.is_empty() || query.chars().any(char::is_control) {
            return Err(ConfigError::Validation(
                "Each search_trash keyword must be a non-empty, single-line query.".to_owned(),
            ));
        }
        if has_unquoted_minus_token(query) {
            return Err(ConfigError::Validation(format!(
                "search_trash keyword '{query}' contains an unquoted '-term' negation, which triggers HTTP 500 on Google Photos. Use an 'except' album list instead."
            )));
        }
        let scope = match scope {
            KeywordScope::All => KeywordScope::All,
            KeywordScope::Filtered { only, except } => {
                let only = only.as_deref().map(dedup_trimmed_strings);
                let except = dedup_trimmed_strings(except);
                if only.is_none() && except.is_empty() {
                    return Err(ConfigError::Validation(format!(
                        "Set 'only' or list albums in 'except' for '{query}'. Use 'all' to search without an album filter."
                    )));
                }
                KeywordScope::Filtered { only, except }
            }
        };
        if keywords.insert(query.to_owned(), scope).is_some() {
            return Err(ConfigError::Validation(format!(
                "Duplicate search_trash keyword '{query}' after trimming whitespace. Define each query once."
            )));
        }
    }

    Ok(SearchTrashConfig {
        scheduled_cleanup: ScheduledCleanup::with_archive(
            search.scheduled_cleanup.includes_archive(),
        ),
        legacy_search_permission: (),
        legacy_archive_permission: (),
        include_albums: search.include_albums.as_deref().map(dedup_trimmed_strings),
        exclude_albums: dedup_trimmed_strings(&search.exclude_albums),
        collections: selected_collections(&search.collections)?,
        keywords,
    })
}
