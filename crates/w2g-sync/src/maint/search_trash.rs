//! Headless Google Photos search-and-trash, search-and-archive, archive-to-trash, and trash-restore maintenance services via `GP_AUTH_DATA`.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::ops::Range;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use w2g_core::cleanup_notes::is_archive_note;
use w2g_core::config::Settings;
use w2g_core::config_profiles::SearchTrashConfig;
use w2g_core::logging::{
    LogFieldValue, LogLevel, log_debug, log_error, log_info, log_record, log_warn,
};
use w2g_core::pacing::{RETRY_MUTATION, RetryErrorInfo, retry_with_sleeper, sleep_with_stop};
use w2g_core::shutdown::StopEvent;
use w2g_db::{DbAccess, DbError, ReadOnlyDb};
use w2g_gphotos::archive::{ARCHIVE_BATCH_SIZE, set_archive_batch};
use w2g_gphotos::error::{RpcError, compact_error, is_fatal_google_error};
use w2g_gphotos::rpc::client::GPhotosClient;
use w2g_gphotos::search::{
    DEFAULT_MAX_PAGES, RpcBudget, SCOPED_KEYWORD_MAX_PAGES, SearchOptions, SearchSourceKind,
    SearchWalkBlock, SearchWalkReport, collect_search_dedup_keys_with_progress,
};

use super::cleanup_provenance::{self, ARCHIVED_WITHOUT_SOURCE};
use crate::maint::error::{MaintError, split_non_auth_rpc};
pub use crate::maint::search_trash_restore::{
    ArchiveTrashSummary, RestoreReport, archive_to_trash_pass, archive_to_trash_pass_with_sleep,
    restore_trash_pass, restore_trash_pass_with_sleep, restore_trash_report,
    restore_trash_sources_pass, restore_trash_sources_pass_with_sleep,
    restore_trash_sources_report_with_sleep,
};

const TRASH_BATCH_SIZE: usize = 50;
const RPC_BUDGET_FILENAME: &str = ".search_rpc_budget.json";

/// Audit note written on `photos.last_error` when a manually archived photo is trashed.
pub const MANUAL_ARCHIVE_TRASH_NOTE: &str = ARCHIVED_WITHOUT_SOURCE;

/// Overall scan outcome. Completed sources may still contribute to a mixed result.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchScanStatus {
    #[default]
    Complete,
    Deferred,
    Partial,
    Unavailable,
    Stalled,
    Stopped,
}

impl SearchScanStatus {
    #[must_use]
    pub const fn is_complete(self) -> bool {
        matches!(self, Self::Complete)
    }

    /// An explicit stop cancels the whole plan, including previously finished sources.
    #[must_use]
    pub const fn can_apply(self, completed_sources: usize) -> bool {
        self.is_complete() || (completed_sources > 0 && !matches!(self, Self::Stopped))
    }

    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Complete => "required search completed",
            Self::Deferred => "search quota deferred the scan before any source was read",
            Self::Partial => "search quota interrupted the scan after some required pages",
            Self::Unavailable => "one or more configured search sources were unavailable",
            Self::Stalled => "required search pagination stalled",
            Self::Stopped => "search was stopped",
        }
    }

    /// Summarize a blocked plan without overstating the observed candidate count.
    #[must_use]
    pub fn no_mutation_message(self, observed_matches: usize, unavailable: &[String]) -> String {
        let missing = if unavailable.is_empty() {
            String::new()
        } else {
            format!(" Unavailable: {}.", unavailable.join(", "))
        };
        let retry = if matches!(self, Self::Deferred | Self::Partial) {
            " Retry once quota is available. If it keeps happening, configure fewer sources or evaluate them separately."
        } else {
            ""
        };
        format!(
            "{}; no search-driven changes were made. {observed_matches} matches observed in scanned sources.{missing}{retry}",
            self.description(),
        )
    }

    fn from_walk(report: &SearchWalkReport) -> Self {
        match report.blocked {
            Some(SearchWalkBlock::Stopped) => Self::Stopped,
            Some(SearchWalkBlock::Budget) if report.pages_read == 0 => Self::Deferred,
            Some(SearchWalkBlock::Budget) => Self::Partial,
            Some(SearchWalkBlock::Stalled) => Self::Stalled,
            Some(SearchWalkBlock::Unavailable) => Self::Unavailable,
            None if !report.unavailable_collections.is_empty() => Self::Unavailable,
            None => Self::Complete,
        }
    }
}

/// Live observations from a single cleanup job; the total page count is unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchTrashProgress {
    /// One result page was decoded (including optional keyword deepening).
    PageRead,
    /// Counts refer to eligible keys, and successful batches have been recorded locally.
    Applying {
        matched: usize,
        trashed: usize,
        failed: usize,
    },
    /// The independent Archive pass of a scheduled job is starting.
    CheckingArchive,
}

/// Per-source outcome. Different sources can find the same photo; the
/// aggregate plan and mutation totals always count each remote key once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchSourceStatus {
    SkippedScope,
    Unavailable,
    Incomplete,
    ObservedOnly,
    Planned,
}

impl SearchSourceStatus {
    pub const fn description(self) -> &'static str {
        match self {
            Self::SkippedScope => "Skipped: no eligible album scope",
            Self::Unavailable => "Search source unavailable",
            Self::Incomplete => "Search source did not complete",
            Self::ObservedOnly => "Observed only; no changes attempted",
            Self::Planned => "Included in search plan",
        }
    }
}

/// Unique key counts within one configured source. An eligible key may also
/// be eligible under another source. Applied counts keys in successful remote
/// batches after local bookkeeping, not local rows or independently verified items.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchSourceSummary {
    pub kind: SearchSourceKind,
    pub label: String,
    pub status: SearchSourceStatus,
    pub found: usize,
    /// Exact keys with at least one active local upload before this pass applied.
    pub uploaded: usize,
    /// Skipped for lack of a local key when album ownership or an upload is required.
    #[serde(default)]
    pub skipped_untracked: usize,
    /// Trashed locally, with no active uploaded row.
    #[serde(default)]
    pub skipped_local_trashed: usize,
    /// Known locally, but neither uploaded nor trashed.
    #[serde(default)]
    pub skipped_other_status: usize,
    pub excluded: usize,
    pub already_archived: usize,
    pub eligible: usize,
    pub applied: usize,
    pub failed: usize,
    pub not_completed: usize,
}

impl SearchSourceSummary {
    fn new(kind: SearchSourceKind, label: String, status: SearchSourceStatus) -> Self {
        Self {
            kind,
            label,
            status,
            found: 0,
            uploaded: 0,
            skipped_untracked: 0,
            skipped_local_trashed: 0,
            skipped_other_status: 0,
            excluded: 0,
            already_archived: 0,
            eligible: 0,
            applied: 0,
            failed: 0,
            not_completed: 0,
        }
    }

    pub const fn kind_label(&self) -> &'static str {
        match self.kind {
            SearchSourceKind::Keyword => "Keyword",
            SearchSourceKind::Collection => "Collection",
        }
    }
}

/// Summary counters returned by [`search_and_trash_pass`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchTrashSummary {
    pub sources_checked: usize,
    #[serde(default)]
    pub completed_sources: usize,
    pub matched: usize,
    pub trashed: usize,
    pub skipped_excluded: usize,
    /// Distinct observed keys ineligible under every returned source. Legacy
    /// skipped_excluded remains a per-source album-filter count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unique_skipped: Option<usize>,
    pub failed: usize,
    /// Targets not completed because live application stopped; absent for previews and finished applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_completed: Option<NonZeroUsize>,
    #[serde(default)]
    pub status: SearchScanStatus,
    /// Count of required pages actually read; optional deepening is not included.
    #[serde(default)]
    pub required_pages_read: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unavailable_collections: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capped_collections: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_results: Vec<SearchSourceSummary>,
}

impl SearchTrashSummary {
    /// Return `true` when any matched batch failed remotely.
    #[must_use]
    pub const fn has_failures(&self) -> bool {
        self.failed > 0
    }

    /// A successful result requires a complete scan and, if applying, no unfinished work.
    #[must_use]
    pub const fn is_successful(&self) -> bool {
        self.status.is_complete() && self.not_completed.is_none() && !self.has_failures()
    }
}

/// Summary counters returned by [`search_and_archive_pass`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchArchiveSummary {
    pub sources_checked: usize,
    #[serde(default)]
    pub completed_sources: usize,
    pub matched: usize,
    pub archived: usize,
    pub skipped_excluded: usize,
    /// Distinct observed keys ineligible under every returned source. Legacy
    /// skipped_excluded remains a per-source album-filter count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unique_skipped: Option<usize>,
    pub failed: usize,
    /// Targets not completed because live application stopped; absent for previews and finished applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_completed: Option<NonZeroUsize>,
    #[serde(default)]
    pub status: SearchScanStatus,
    /// Count of required pages actually read; optional deepening is not included.
    #[serde(default)]
    pub required_pages_read: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unavailable_collections: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capped_collections: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_results: Vec<SearchSourceSummary>,
}

impl SearchArchiveSummary {
    /// Return `true` when any matched batch failed remotely.
    #[must_use]
    pub const fn has_failures(&self) -> bool {
        self.failed > 0
    }

    /// A successful result requires a complete scan and, if applying, no unfinished work.
    #[must_use]
    pub const fn is_successful(&self) -> bool {
        self.status.is_complete() && self.not_completed.is_none() && !self.has_failures()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SearchAction {
    Trash,
    Archive,
}

/// Format the audit note stored on `photos.last_error` for search-matched trashed items.
#[must_use]
pub fn format_trash_note(source_label: &str) -> String {
    format!("search:{source_label}")
}

/// Format the audit note stored on `photos.last_error` for utility-collection trashed items.
#[must_use]
pub fn format_collection_trash_note(source_label: &str) -> String {
    format!("collection:{source_label}")
}

/// Format the audit note stored on `photos.last_error` for search-matched archived items.
#[must_use]
pub fn format_archive_note(source_label: &str) -> String {
    format!("archive:{source_label}")
}

/// Format the audit note stored on `photos.last_error` for utility-collection archived items.
#[must_use]
pub fn format_collection_archive_note(source_label: &str) -> String {
    format!("archive:collection:{source_label}")
}

/// Return `true` when `settings` configures at least one search keyword or utility collection.
#[must_use]
pub fn has_search_targets(settings: &Settings) -> bool {
    !settings.search_trash.keywords.is_empty() || !settings.search_trash.collections.is_empty()
}

fn budget_path_for(app_home: &Path) -> PathBuf {
    app_home.join(RPC_BUDGET_FILENAME)
}

pub(super) fn resolve_client<'a>(
    gp_client: Option<&'a GPhotosClient>,
    gp_auth_data: &str,
    owned_slot: &'a mut Option<GPhotosClient>,
) -> Result<&'a GPhotosClient, MaintError> {
    if let Some(c) = gp_client {
        return Ok(c);
    }
    let created = GPhotosClient::new(gp_auth_data, "", "", None)?;
    Ok(owned_slot.insert(created))
}

fn chunk_note_map(chunk: &[(String, String)]) -> HashMap<String, String> {
    let mut note_map = HashMap::with_capacity(chunk.len());
    for (k, note) in chunk {
        note_map.insert(k.clone(), note.clone());
    }
    note_map
}

struct SearchSourceMatches {
    report_index: usize,
    kind: SearchSourceKind,
    label: String,
    keys: Vec<String>,
    included_albums: Option<Vec<String>>,
    excluded_albums: Vec<String>,
}

struct BuiltSearchTargets {
    targets: Vec<(String, String)>,
    skipped_excluded: usize,
    source_targets: Vec<Vec<usize>>,
    unique_skipped: usize,
}

fn collect_configured_search_matches(
    settings: &Settings,
    client_ref: &GPhotosClient,
    sleep_enabled: bool,
    stop_event: Option<&StopEvent>,
    action: SearchAction,
    progress: &mut dyn FnMut(SearchTrashProgress),
) -> Result<
    (
        Vec<SearchSourceMatches>,
        SearchWalkReport,
        Vec<SearchSourceSummary>,
    ),
    MaintError,
> {
    let mut budget = RpcBudget::default_at(Some(budget_path_for(&settings.app_home)));
    let config = &settings.search_trash;
    let keyword_scope = |keyword: &str| match action {
        SearchAction::Trash => {
            let (only, except) = config.trash_keyword_albums(keyword);
            (only.map(<[String]>::to_vec), except.to_vec())
        }
        SearchAction::Archive => config.effective_keyword_albums(keyword),
    };
    let (col_inc, col_exc) = match action {
        SearchAction::Trash => (None, Vec::new()),
        SearchAction::Archive => config.effective_collection_albums(),
    };
    let cli_scope = settings
        .search_trash_cli_albums
        .as_ref()
        .filter(|_| action == SearchAction::Trash);
    let eligible = |included: Option<&[String]>, excluded: &[String]| {
        let Some((cli_only, cli_except)) = cli_scope else {
            return SearchTrashConfig::scope_has_eligible_albums(included, excluded);
        };
        // The strict one-run gate requires all owners to satisfy its filters; disjoint
        // explicit include lists cannot overlap even on a shared photo.
        let possible = |name: &String| {
            !excluded.contains(name)
                && !cli_except.contains(name)
                && cli_only
                    .as_ref()
                    .is_none_or(|allowed| allowed.contains(name))
        };
        included
            .or(cli_only.as_deref())
            .is_none_or(|albums| albums.iter().any(possible))
    };
    let mut skipped_sources = Vec::new();
    let mut reports = Vec::new();
    let collections_allowed = eligible(col_inc.as_deref(), &col_exc);
    let collections = if collections_allowed {
        config.collections.as_slice()
    } else {
        skipped_sources.extend(config.collections.iter().map(|c| format!("collection:{c}")));
        &[]
    };

    let mut active_keywords = Vec::new();
    let mut keyword_depths = HashMap::new();
    for kw in config.keywords.keys() {
        let (inc, exc) = keyword_scope(kw);
        let allowed = eligible(inc.as_deref(), &exc);
        reports.push(SearchSourceSummary::new(
            SearchSourceKind::Keyword,
            kw.clone(),
            if allowed {
                SearchSourceStatus::Incomplete
            } else {
                SearchSourceStatus::SkippedScope
            },
        ));
        if !allowed {
            skipped_sources.push(format!("keyword:{kw}"));
            continue;
        }
        if cli_scope.is_some() || inc.is_some() || !exc.is_empty() {
            keyword_depths.insert(kw.clone(), SCOPED_KEYWORD_MAX_PAGES);
        }
        active_keywords.push(kw.clone());
    }

    reports.extend(config.collections.iter().map(|name| {
        SearchSourceSummary::new(
            SearchSourceKind::Collection,
            name.clone(),
            if collections_allowed {
                SearchSourceStatus::Incomplete
            } else {
                SearchSourceStatus::SkippedScope
            },
        )
    }));
    let active_sources = active_keywords.len() + collections.len();
    if !skipped_sources.is_empty() {
        log_warn(
            "maintenance.search_trash",
            Some("search_sources_skipped"),
            &[
                ("skipped", LogFieldValue::from(skipped_sources.len())),
                ("active", LogFieldValue::from(active_sources)),
                ("sources", LogFieldValue::from(skipped_sources.join(", "))),
            ],
            &format!(
                "Skipped {} search source(s) without an eligible album scope ({active_sources} active): {}.",
                skipped_sources.len(),
                skipped_sources.join(", "),
            ),
        );
    }

    let mut matched_by_source = Vec::with_capacity(active_sources);
    let scan = collect_search_dedup_keys_with_progress(
        client_ref,
        &active_keywords,
        collections,
        SearchOptions {
            max_pages: DEFAULT_MAX_PAGES,
            keyword_max_pages: (!keyword_depths.is_empty()).then_some(&keyword_depths),
            budget: Some(&mut budget),
            reserve_calls: 0,
            sleep_enabled,
            stop_event,
        },
        &mut || progress(SearchTrashProgress::PageRead),
        |kind, label, keys| {
            let (included_albums, excluded_albums) = match kind {
                SearchSourceKind::Keyword => keyword_scope(&label),
                SearchSourceKind::Collection => (col_inc.clone(), col_exc.clone()),
            };
            // Utility collections can return the canonical casing/title.
            // Match an as-yet unreported configured source, preserving its label.
            let report_index = reports
                .iter()
                .position(|report| {
                    report.kind == kind
                        && report.status == SearchSourceStatus::Incomplete
                        && match kind {
                            SearchSourceKind::Keyword => report.label == label,
                            SearchSourceKind::Collection => {
                                report.label.trim().to_lowercase() == label.trim().to_lowercase()
                            }
                        }
                })
                .unwrap_or_else(|| {
                    reports.push(SearchSourceSummary::new(
                        kind,
                        label.clone(),
                        SearchSourceStatus::Incomplete,
                    ));
                    reports.len() - 1
                });
            reports[report_index].status = SearchSourceStatus::ObservedOnly;
            matched_by_source.push(SearchSourceMatches {
                report_index,
                kind,
                label,
                keys,
                included_albums,
                excluded_albums,
            });
        },
    )?;

    for report in &mut reports {
        if report.kind == SearchSourceKind::Collection
            && report.status == SearchSourceStatus::Incomplete
            && scan
                .unavailable_collections
                .iter()
                .any(|name| name.trim().to_lowercase() == report.label.trim().to_lowercase())
        {
            report.status = SearchSourceStatus::Unavailable;
        }
    }
    Ok((matched_by_source, scan, reports))
}

fn build_search_targets(
    db: &ReadOnlyDb,
    matched_by_source: Vec<SearchSourceMatches>,
    action: SearchAction,
    cli_scope: Option<&(Option<Vec<String>>, Vec<String>)>,
    reports: &mut [SearchSourceSummary],
) -> Result<BuiltSearchTargets, DbError> {
    let keys: Vec<_> = matched_by_source.iter().flat_map(|s| &s.keys).collect();
    let cli_allowed = cli_scope
        .map(|(only, except)| {
            db.dedup_keys_owned_by_albums(
                &keys.iter().map(|s| s.as_str()).collect(),
                only.as_deref(),
                except,
            )
        })
        .transpose()?;
    let local = db.cleanup_key_matches(&keys)?;
    let uploaded_notes = &local.uploaded_notes;
    let untracked = local.untracked;
    let trashed = local.local_trashed.len();
    let other = local.other_status.len();
    let without_upload = untracked + trashed + other;
    if without_upload > 0 && action == SearchAction::Trash {
        log_info(
            "maintenance.search_trash",
            Some("search_key_matches"),
            &[
                ("untracked", LogFieldValue::from(untracked)),
                ("local_trashed", LogFieldValue::from(trashed)),
                ("other_status", LogFieldValue::from(other)),
            ],
            &format!(
                "Before album filters: {untracked} distinct matches without a local key, {trashed} marked trashed locally, {other} with another local status. Search & Trash uses the Google Photos results."
            ),
        );
    } else if without_upload > 0 {
        log_info(
            "maintenance.search_trash",
            Some("search_key_skips"),
            &[
                ("skipped_untracked", LogFieldValue::from(untracked)),
                ("skipped_local_trashed", LogFieldValue::from(trashed)),
                ("skipped_other_status", LogFieldValue::from(other)),
            ],
            &format!(
                "Skipped {without_upload} distinct search keys before album filters: {untracked} without a matching local key, {trashed} marked trashed locally, {other} with another local status."
            ),
        );
    }
    let mut skipped_excluded = 0;
    let mut targets: Vec<(String, Vec<String>)> = Vec::new();
    let mut target_idx: HashMap<String, usize> = HashMap::new();
    let mut source_targets = vec![Vec::new(); reports.len()];

    for source in matched_by_source {
        let allowed_keys = if source.included_albums.is_some() || !source.excluded_albums.is_empty()
        {
            let candidates = source
                .keys
                .iter()
                .filter(|key| action == SearchAction::Trash || uploaded_notes.contains_key(*key))
                .map(String::as_str)
                .collect();
            Some(match action {
                SearchAction::Trash => db.search_trash_keys_for_keyword(
                    &candidates,
                    source.included_albums.as_deref(),
                    &source.excluded_albums,
                ),
                SearchAction::Archive => db.dedup_keys_owned_by_albums(
                    &candidates,
                    source.included_albums.as_deref(),
                    &source.excluded_albums,
                ),
            }?)
        } else {
            None
        };
        let note = match source.kind {
            SearchSourceKind::Keyword => format_trash_note(&source.label),
            SearchSourceKind::Collection => format_collection_trash_note(&source.label),
        };
        let report = &mut reports[source.report_index];
        // Walker keys are already unique within each source.
        for key in source.keys {
            if key.is_empty() {
                continue;
            }
            report.found += 1;
            // Search is authoritative for Trash. Archive still needs an uploaded row
            // to record provenance, and scoped sources must be able to prove ownership.
            let existing_note = uploaded_notes.get(&key);
            if existing_note.is_some() {
                report.uploaded += 1;
            } else if action == SearchAction::Archive {
                if local.local_trashed.contains(&key) {
                    report.skipped_local_trashed += 1;
                } else if local.other_status.contains(&key) {
                    report.skipped_other_status += 1;
                } else {
                    report.skipped_untracked += 1;
                }
                continue;
            }
            if allowed_keys
                .as_ref()
                .is_some_and(|allowed| !allowed.contains(&key))
                || cli_allowed
                    .as_ref()
                    .is_some_and(|allowed| !allowed.contains(&key))
            {
                if existing_note.is_none()
                    && !local.local_trashed.contains(&key)
                    && !local.other_status.contains(&key)
                {
                    report.skipped_untracked += 1;
                } else {
                    report.excluded += 1;
                    skipped_excluded += 1;
                }
                continue;
            }
            if action == SearchAction::Archive
                && existing_note
                    .and_then(Option::as_deref)
                    .is_some_and(is_archive_note)
            {
                report.already_archived += 1;
                continue;
            }
            report.eligible += 1;
            let idx = if let Some(&idx) = target_idx.get(&key) {
                if !targets[idx].1.contains(&note) {
                    targets[idx].1.push(note.clone());
                }
                idx
            } else {
                let idx = targets.len();
                target_idx.insert(key.clone(), idx);
                targets.push((key, vec![note.clone()]));
                idx
            };
            source_targets[source.report_index].push(idx);
        }
    }
    let unique_skipped = without_upload + uploaded_notes.len() - targets.len();
    let targets = targets
        .into_iter()
        .map(|(key, sources)| {
            let note = match action {
                SearchAction::Trash => cleanup_provenance::trash_note(sources),
                SearchAction::Archive => cleanup_provenance::archive_note(sources),
            };
            (key, note)
        })
        .collect();
    Ok(BuiltSearchTargets {
        targets,
        skipped_excluded,
        source_targets,
        unique_skipped,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BatchOutcome {
    Applied,
    Failed,
}

pub(super) fn execute_key_batches(
    gp_client: &GPhotosClient,
    persist: impl Fn(&HashMap<String, String>) -> Result<usize, DbError>,
    targets: &[(String, String)],
    action: SearchAction,
    stop_event: Option<&StopEvent>,
    sleep_enabled: bool,
    on_batch: &mut dyn FnMut(Range<usize>, BatchOutcome, usize, usize),
) -> Result<(usize, usize), MaintError> {
    if targets.is_empty() {
        return Ok((0, 0));
    }
    let (batch_size, action_label) = match action {
        SearchAction::Trash => (TRASH_BATCH_SIZE, "trash"),
        SearchAction::Archive => (ARCHIVE_BATCH_SIZE, "archive"),
    };
    let mut succeeded = 0usize;
    let mut failed = 0usize;

    for (batch_index, chunk) in targets.chunks(batch_size).enumerate() {
        if stop_event.is_some_and(StopEvent::is_set) {
            break;
        }
        let keys: Vec<String> = chunk.iter().map(|(k, _)| k.clone()).collect();
        let rpc_res = match action {
            SearchAction::Trash => {
                let label = format!("Trashing {} Google Photos item(s)", keys.len());
                retry_with_sleeper(
                    || gp_client.move_remote_media_to_trash(&keys),
                    RETRY_MUTATION,
                    is_fatal_google_error,
                    &label,
                    stop_event,
                    false,
                    |delay, stop| {
                        if sleep_enabled {
                            sleep_with_stop(delay, stop)
                        } else {
                            stop.is_some_and(StopEvent::is_set)
                        }
                    },
                )
                .map_err(RpcError::from)
            }
            SearchAction::Archive => {
                set_archive_batch(gp_client, &keys, true, sleep_enabled, stop_event)
            }
        };
        let outcome = match rpc_res {
            Ok(()) => {
                if let Err(db_err) = persist(&chunk_note_map(chunk)) {
                    log_error(
                        "maintenance.search_trash",
                        Some("search_action_db_persist_failed"),
                        &[
                            ("action", LogFieldValue::from(action_label)),
                            ("persisted", LogFieldValue::from(succeeded)),
                            ("remote_acknowledged", LogFieldValue::from(keys.len())),
                            ("error", LogFieldValue::from(db_err.to_string())),
                        ],
                        &format!(
                            "Remote {action_label} succeeded for {} photo(s) but state.sqlite3 persistence failed; those rows still look unchanged locally.",
                            keys.len()
                        ),
                    );
                    return Err(MaintError::from(db_err).incomplete_apply(action_label, succeeded));
                }
                succeeded += keys.len();
                BatchOutcome::Applied
            }
            Err(RpcError::Aborted(_)) => break,
            Err(err) => {
                let err = split_non_auth_rpc(err).map_err(|cause| {
                    if succeeded > 0 || failed > 0 {
                        cause.incomplete_apply(action_label, succeeded)
                    } else {
                        cause
                    }
                })?;
                let mut fields = vec![
                    ("action", LogFieldValue::from(action_label)),
                    ("targets", LogFieldValue::from(keys.len())),
                    ("batch", LogFieldValue::from(batch_index + 1)),
                    ("error_kind", LogFieldValue::from(err.err_type())),
                ];
                if let Some(status) = err.http_status() {
                    fields.push(("http_status", LogFieldValue::from(i64::from(status))));
                }
                log_warn(
                    "maintenance.search_trash",
                    Some("search_action_batch_failed"),
                    &fields,
                    &format!("{action_label} batch failed: {}", compact_error(&err)),
                );
                failed += keys.len();
                BatchOutcome::Failed
            }
        };
        let start = batch_index * batch_size;
        log_debug(
            "maintenance.search_trash",
            Some("search_action_batch_settled"),
            &[
                ("action", LogFieldValue::from(action_label)),
                ("batch", LogFieldValue::from(batch_index + 1)),
                ("targets", LogFieldValue::from(chunk.len())),
                ("applied", LogFieldValue::from(succeeded)),
                ("failed", LogFieldValue::from(failed)),
            ],
            "Search mutation batch settled.",
        );
        on_batch(start..start + chunk.len(), outcome, succeeded, failed);
    }
    Ok((succeeded, failed))
}

#[derive(Default)]
struct SearchPassCounts {
    sources_checked: usize,
    completed_sources: usize,
    matched: usize,
    applied: usize,
    skipped_excluded: usize,
    unique_skipped: Option<usize>,
    failed: usize,
    not_completed: Option<NonZeroUsize>,
    status: SearchScanStatus,
    required_pages_read: usize,
    unavailable_collections: Vec<String>,
    capped_collections: Vec<String>,
    source_results: Vec<SearchSourceSummary>,
}

impl SearchPassCounts {
    fn trash_summary(self) -> SearchTrashSummary {
        SearchTrashSummary {
            sources_checked: self.sources_checked,
            completed_sources: self.completed_sources,
            matched: self.matched,
            trashed: self.applied,
            skipped_excluded: self.skipped_excluded,
            unique_skipped: self.unique_skipped,
            failed: self.failed,
            not_completed: self.not_completed,
            status: self.status,
            required_pages_read: self.required_pages_read,
            unavailable_collections: self.unavailable_collections,
            capped_collections: self.capped_collections,
            source_results: self.source_results,
        }
    }
}

fn run_search_action_pass(
    settings: &Settings,
    db_path: &Path,
    gp_client: Option<&GPhotosClient>,
    dry_run: bool,
    stop_event: Option<&StopEvent>,
    sleep_enabled: bool,
    action: SearchAction,
    scheduled: bool,
    progress: &mut dyn FnMut(SearchTrashProgress),
) -> Result<SearchPassCounts, MaintError> {
    let db = DbAccess::open_existing(db_path, dry_run)?;
    if !has_search_targets(settings) {
        log_info(
            "maintenance.search_trash",
            None,
            &[],
            "No keywords or collections configured in [search_trash].",
        );
        return Ok(SearchPassCounts::default());
    }

    let action_name = match action {
        SearchAction::Trash => "search-and-trash",
        SearchAction::Archive => "search-and-archive",
    };
    log_info(
        "maintenance.search_trash",
        Some("search_scan_started"),
        &[
            ("action", LogFieldValue::from(action_name)),
            ("scheduled", LogFieldValue::from(scheduled)),
            ("dry_run", LogFieldValue::from(dry_run)),
            (
                "keywords",
                LogFieldValue::from(settings.search_trash.keywords.len()),
            ),
            (
                "collections",
                LogFieldValue::from(settings.search_trash.collections.len()),
            ),
        ],
        &format!(
            "{action_name}: searching {} configured keyword(s) and {} collection(s){}.",
            settings.search_trash.keywords.len(),
            settings.search_trash.collections.len(),
            if dry_run { " (preview)" } else { "" },
        ),
    );
    let mut owned_client = None;
    let client = resolve_client(gp_client, &settings.gp_auth_data, &mut owned_client)?;
    let (collected, scan, mut source_results) = collect_configured_search_matches(
        settings,
        client,
        sleep_enabled,
        stop_event,
        action,
        progress,
    )?;
    let BuiltSearchTargets {
        targets,
        skipped_excluded,
        source_targets,
        unique_skipped,
    } = build_search_targets(
        db.reader(),
        collected,
        action,
        if action == SearchAction::Trash {
            settings.search_trash_cli_albums.as_ref()
        } else {
            None
        },
        &mut source_results,
    )?;
    let sources_checked = scan.sources_checked;
    let mut result = SearchPassCounts {
        sources_checked,
        completed_sources: scan.completed_sources,
        matched: targets.len(),
        skipped_excluded,
        unique_skipped: Some(unique_skipped),
        status: SearchScanStatus::from_walk(&scan),
        required_pages_read: scan.pages_read,
        unavailable_collections: scan.unavailable_collections,
        capped_collections: scan.capped_collections,
        source_results,
        ..SearchPassCounts::default()
    };

    if stop_event.is_some_and(StopEvent::is_set) {
        result.status = SearchScanStatus::Stopped;
    }
    if !result.status.is_complete() {
        log_incomplete_search(&result);
        if !result.status.can_apply(result.completed_sources) {
            log_source_results(&result.source_results, action, dry_run);
            return Ok(result);
        }
    }
    for source in &mut result.source_results {
        if source.status == SearchSourceStatus::ObservedOnly {
            source.status = SearchSourceStatus::Planned;
        }
    }

    let (dry_event, done_event, metric, verb, verb_past) = match action {
        SearchAction::Trash => (
            "search_trash_dry_run",
            "search_trash_done",
            "trashed",
            "trash",
            "Trashed",
        ),
        SearchAction::Archive => (
            "search_archive_dry_run",
            "search_archive_done",
            "archived",
            "archive",
            "Archived",
        ),
    };
    let matched = result.matched;
    let Some(rw_db) = db.writer() else {
        log_info(
            "maintenance.search_trash",
            Some(dry_event),
            &[("matched", LogFieldValue::Int(matched as i64))],
            &format!(
                "[dry-run] Would {verb} {matched} matched photo(s) from {} completed source(s) of {sources_checked} checked ({unique_skipped} distinct observed keys ineligible).",
                result.completed_sources
            ),
        );
        log_source_results(&result.source_results, action, dry_run);
        return Ok(result);
    };
    if targets.is_empty() {
        let message = if sources_checked == 0 {
            "No configured search sources had an eligible album scope; nothing searched.".to_owned()
        } else {
            format!(
                "No eligible photos matched across {} completed source(s).",
                result.completed_sources
            )
        };
        log_info(
            "maintenance.search_trash",
            None,
            &[("sources_checked", LogFieldValue::from(sources_checked))],
            &message,
        );
        log_source_results(&result.source_results, action, dry_run);
        return Ok(result);
    }

    let mut settlements = vec![None; targets.len()];
    progress(SearchTrashProgress::Applying {
        matched,
        trashed: 0,
        failed: 0,
    });
    let applied_result = execute_key_batches(
        client,
        |notes| match action {
            SearchAction::Trash => rw_db.photos.mark_search_matches_trashed(notes),
            SearchAction::Archive => rw_db.photos.mark_archived_notes_by_dedup_keys(notes),
        },
        &targets,
        action,
        stop_event,
        sleep_enabled,
        &mut |range, outcome, trashed, failed| {
            settlements[range].fill(Some(outcome));
            progress(SearchTrashProgress::Applying {
                matched,
                trashed,
                failed,
            });
        },
    );
    for (source, indexes) in result.source_results.iter_mut().zip(source_targets) {
        for index in indexes {
            match settlements[index] {
                Some(BatchOutcome::Applied) => source.applied += 1,
                Some(BatchOutcome::Failed) => source.failed += 1,
                None => source.not_completed += 1,
            }
        }
    }
    log_source_results(&result.source_results, action, dry_run);
    (result.applied, result.failed) = applied_result?;
    // A stopped mutation loop preserves settled batches and leaves the rest unconfirmed.
    result.not_completed = NonZeroUsize::new(matched - result.applied - result.failed);
    log_search_apply_result(done_event, metric, verb_past, &result);
    Ok(result)
}

fn log_source_results(reports: &[SearchSourceSummary], action: SearchAction, dry_run: bool) {
    let metric = match action {
        SearchAction::Trash => "trashed",
        SearchAction::Archive => "archived",
    };
    for report in reports {
        let mut fields = vec![
            ("source_kind", LogFieldValue::from(report.kind_label())),
            ("source", LogFieldValue::from(report.label.as_str())),
            ("status", LogFieldValue::from(report.status.description())),
            ("dry_run", LogFieldValue::from(dry_run)),
        ];
        let mut message = format!(
            "{} {:?}: {}.",
            report.kind_label(),
            report.label,
            report.status.description()
        );
        if matches!(
            report.status,
            SearchSourceStatus::ObservedOnly | SearchSourceStatus::Planned
        ) {
            fields.extend([
                ("found", LogFieldValue::from(report.found)),
                ("uploaded", LogFieldValue::from(report.uploaded)),
                (
                    "skipped_untracked",
                    LogFieldValue::from(report.skipped_untracked),
                ),
                (
                    "skipped_local_trashed",
                    LogFieldValue::from(report.skipped_local_trashed),
                ),
                (
                    "skipped_other_status",
                    LogFieldValue::from(report.skipped_other_status),
                ),
                ("excluded", LogFieldValue::from(report.excluded)),
                (
                    "already_archived",
                    LogFieldValue::from(report.already_archived),
                ),
                ("eligible", LogFieldValue::from(report.eligible)),
            ]);
            message.push_str(&format!(
                " Found {}, active uploads {}; skipped {} without a matching local key, {} marked trashed locally, {} with another local status, {} album-excluded, {} already archived; eligible {}.",
                report.found, report.uploaded, report.skipped_untracked, report.skipped_local_trashed,
                report.skipped_other_status, report.excluded, report.already_archived, report.eligible,
            ));
            if report.status == SearchSourceStatus::Planned && !dry_run {
                fields.extend([
                    (metric, LogFieldValue::from(report.applied)),
                    ("failed", LogFieldValue::from(report.failed)),
                    ("not_completed", LogFieldValue::from(report.not_completed)),
                ]);
                message.push_str(&format!(
                    " {metric} {}, failed {}, not completed {}.",
                    report.applied, report.failed, report.not_completed
                ));
            } else if dry_run {
                message.push_str(" Preview only.");
            }
        }
        let level = if matches!(
            report.status,
            SearchSourceStatus::Unavailable
                | SearchSourceStatus::Incomplete
                | SearchSourceStatus::ObservedOnly
        ) || report.failed > 0
            || report.not_completed > 0
        {
            LogLevel::Warning
        } else {
            LogLevel::Info
        };
        log_record(
            level,
            "maintenance.search_trash",
            Some("search_source_outcome"),
            &fields,
            &message,
            false,
        );
    }
    if reports.len() > 1 {
        log_info(
            "maintenance.search_trash",
            Some("search_source_overlap"),
            &[],
            "Source counts may overlap; unique targets, skips and mutations are deduplicated.",
        );
    }
}

fn log_search_apply_result(
    done_event: &str,
    metric: &str,
    verb_past: &str,
    result: &SearchPassCounts,
) {
    let SearchPassCounts {
        sources_checked,
        matched,
        applied,
        failed,
        not_completed,
        unique_skipped,
        ..
    } = *result;
    let mut fields = vec![
        ("sources_checked", LogFieldValue::from(sources_checked)),
        ("matched", LogFieldValue::from(matched)),
        (metric, LogFieldValue::from(applied)),
        ("failed", LogFieldValue::from(failed)),
    ];
    if let Some(skipped) = unique_skipped {
        fields.push(("unique_skipped", LogFieldValue::from(skipped)));
    }
    let (level, event, message) = if let Some(not_completed) = not_completed {
        fields.push(("not_completed", LogFieldValue::from(not_completed.get())));
        (
            LogLevel::Warning,
            "search_apply_stopped",
            format!(
                "Search apply stopped: {verb_past} {applied} of {matched} matched photo(s); {failed} failed, {not_completed} not completed."
            ),
        )
    } else {
        (
            LogLevel::Info,
            done_event,
            format!("{verb_past} {applied} of {matched} matched photo(s) ({failed} failed)."),
        )
    };
    log_record(
        level,
        "maintenance.search_trash",
        Some(event),
        &fields,
        &message,
        false,
    );
}

fn log_incomplete_search(result: &SearchPassCounts) {
    let message = if result.status.can_apply(result.completed_sources) {
        format!(
            "{}. Only the {} completed source(s) contribute to the plan.",
            result.status.description(),
            result.completed_sources
        )
    } else {
        result
            .status
            .no_mutation_message(result.matched, &result.unavailable_collections)
    };
    log_warn(
        "maintenance.search_trash",
        Some("required_search_incomplete"),
        &[(
            "observed_matches",
            LogFieldValue::Int(result.matched as i64),
        )],
        &message,
    );
}

/// Walk configured keywords and collections via `GP_AUTH_DATA`, and trash matching library photos.
pub fn search_and_trash_pass(
    settings: &Settings,
    db_path: &Path,
    gp_client: Option<&GPhotosClient>,
    dry_run: bool,
    stop_event: Option<&StopEvent>,
) -> Result<SearchTrashSummary, MaintError> {
    search_and_trash_pass_with_sleep(settings, db_path, gp_client, dry_run, stop_event, true)
}

/// Sleep-configurable variant of [`search_and_trash_pass`] (for deterministic tests).
pub fn search_and_trash_pass_with_sleep(
    settings: &Settings,
    db_path: &Path,
    gp_client: Option<&GPhotosClient>,
    dry_run: bool,
    stop_event: Option<&StopEvent>,
    sleep_enabled: bool,
) -> Result<SearchTrashSummary, MaintError> {
    search_and_trash_pass_with_progress(
        settings,
        db_path,
        gp_client,
        dry_run,
        stop_event,
        sleep_enabled,
        &mut |_| {},
    )
}

/// Run the same pass and observe search pages and committed batch results.
pub fn search_and_trash_pass_with_progress(
    settings: &Settings,
    db_path: &Path,
    gp_client: Option<&GPhotosClient>,
    dry_run: bool,
    stop_event: Option<&StopEvent>,
    sleep_enabled: bool,
    progress: &mut dyn FnMut(SearchTrashProgress),
) -> Result<SearchTrashSummary, MaintError> {
    run_search_action_pass(
        settings,
        db_path,
        gp_client,
        dry_run,
        stop_event,
        sleep_enabled,
        SearchAction::Trash,
        false,
        progress,
    )
    .map(SearchPassCounts::trash_summary)
}

/// Walk configured keywords and collections via `GP_AUTH_DATA`, and archive matching library photos for review.
pub fn search_and_archive_pass(
    settings: &Settings,
    db_path: &Path,
    gp_client: Option<&GPhotosClient>,
    dry_run: bool,
    stop_event: Option<&StopEvent>,
) -> Result<SearchArchiveSummary, MaintError> {
    search_and_archive_pass_with_sleep(settings, db_path, gp_client, dry_run, stop_event, true)
}

/// Sleep-configurable variant of [`search_and_archive_pass`] (for deterministic tests).
pub fn search_and_archive_pass_with_sleep(
    settings: &Settings,
    db_path: &Path,
    gp_client: Option<&GPhotosClient>,
    dry_run: bool,
    stop_event: Option<&StopEvent>,
    sleep_enabled: bool,
) -> Result<SearchArchiveSummary, MaintError> {
    let counts = run_search_action_pass(
        settings,
        db_path,
        gp_client,
        dry_run,
        stop_event,
        sleep_enabled,
        SearchAction::Archive,
        false,
        &mut |_| {},
    )?;
    Ok(SearchArchiveSummary {
        sources_checked: counts.sources_checked,
        completed_sources: counts.completed_sources,
        matched: counts.matched,
        archived: counts.applied,
        skipped_excluded: counts.skipped_excluded,
        unique_skipped: counts.unique_skipped,
        failed: counts.failed,
        not_completed: counts.not_completed,
        status: counts.status,
        required_pages_read: counts.required_pages_read,
        unavailable_collections: counts.unavailable_collections,
        capped_collections: counts.capped_collections,
        source_results: counts.source_results,
    })
}

/// Combined scheduled result: counters stay zero for any step not explicitly requested.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoTrashSummary {
    pub search: SearchTrashSummary,
    pub archive: ArchiveTrashSummary,
}

impl AutoTrashSummary {
    #[must_use]
    pub const fn has_failures(&self) -> bool {
        !self.search.is_successful() || self.archive.has_failures()
    }
}

/// Run the configured scheduled cleanup passes (`SearchAndTrash`, `ArchiveToTrash`, or `Both`).
pub fn auto_trash_pass(
    settings: &Settings,
    db_path: &Path,
    gp_client: Option<&GPhotosClient>,
    stop_event: Option<&StopEvent>,
) -> Result<AutoTrashSummary, MaintError> {
    auto_trash_pass_with_sleep(settings, db_path, gp_client, stop_event, true)
}

/// Sleep-configurable variant of [`auto_trash_pass`] (for deterministic tests).
pub fn auto_trash_pass_with_sleep(
    settings: &Settings,
    db_path: &Path,
    gp_client: Option<&GPhotosClient>,
    stop_event: Option<&StopEvent>,
    sleep_enabled: bool,
) -> Result<AutoTrashSummary, MaintError> {
    auto_trash_pass_with_progress(
        settings,
        db_path,
        gp_client,
        stop_event,
        sleep_enabled,
        &mut |_| {},
    )
}

/// Run the same pass and observe search pages and committed batch results.
pub fn auto_trash_pass_with_progress(
    settings: &Settings,
    db_path: &Path,
    gp_client: Option<&GPhotosClient>,
    stop_event: Option<&StopEvent>,
    sleep_enabled: bool,
    progress: &mut dyn FnMut(SearchTrashProgress),
) -> Result<AutoTrashSummary, MaintError> {
    let Some(mode) = settings.search_trash.effective_scheduled_cleanup() else {
        return Ok(AutoTrashSummary::default());
    };
    if stop_event.is_some_and(StopEvent::is_set) {
        return Err(MaintError::ScheduledCleanupStoppedBeforeScan);
    }
    let mut owned_client = None;
    let client = resolve_client(gp_client, &settings.gp_auth_data, &mut owned_client)?;
    let search = if mode.includes_search() {
        run_search_action_pass(
            settings,
            db_path,
            Some(client),
            false,
            stop_event,
            sleep_enabled,
            SearchAction::Trash,
            true,
            progress,
        )?
        .trash_summary()
    } else {
        SearchTrashSummary::default()
    };
    let archive = if mode.includes_archive() {
        if stop_event.is_some_and(StopEvent::is_set) {
            ArchiveTrashSummary::stopped_scan()
        } else {
            progress(SearchTrashProgress::CheckingArchive);
            archive_to_trash_pass_with_sleep(
                &settings.gp_auth_data,
                db_path,
                Some(client),
                false,
                stop_event,
                sleep_enabled,
            )
            .map_err(|cause| {
                if search.trashed > 0 || search.failed > 0 {
                    cause.incomplete_apply(
                        "Scheduled Search and Archive cleanup (Search pass)",
                        search.trashed,
                    )
                } else {
                    cause
                }
            })?
        }
    } else {
        ArchiveTrashSummary::default()
    };
    Ok(AutoTrashSummary { search, archive })
}
