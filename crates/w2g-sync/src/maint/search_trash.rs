//! Headless Google Photos search-and-trash, search-and-archive, archive-to-trash, and trash-restore maintenance services via `GP_AUTH_DATA`.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use w2g_core::cleanup_notes::is_archive_note;
use w2g_core::config::Settings;
use w2g_core::config_profiles::SearchTrashConfig;
use w2g_core::logging::{LogFieldValue, LogLevel, log_error, log_info, log_record, log_warn};
use w2g_core::pacing::{RETRY_MUTATION, retry_with_sleeper, sleep_with_stop};
use w2g_core::shutdown::StopEvent;
use w2g_db::{DbAccess, DbError, ReadOnlyDb, SyncDatabase};
use w2g_gphotos::archive::{ARCHIVE_BATCH_SIZE, set_archive_batch};
use w2g_gphotos::error::{RpcError, is_fatal_google_error};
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

/// Summary counters returned by [`search_and_trash_pass`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchTrashSummary {
    pub sources_checked: usize,
    #[serde(default)]
    pub completed_sources: usize,
    pub matched: usize,
    pub trashed: usize,
    pub skipped_excluded: usize,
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
    kind: SearchSourceKind,
    label: String,
    keys: Vec<String>,
    included_albums: Option<Vec<String>>,
    excluded_albums: Vec<String>,
}

struct BuiltSearchTargets {
    targets: Vec<(String, String)>,
    skipped_excluded: usize,
}

fn collect_configured_search_matches(
    settings: &Settings,
    client_ref: &GPhotosClient,
    sleep_enabled: bool,
    stop_event: Option<&StopEvent>,
    scheduled: bool,
    progress: &mut dyn FnMut(SearchTrashProgress),
) -> Result<(Vec<SearchSourceMatches>, SearchWalkReport), MaintError> {
    let mut budget = RpcBudget::default_at(Some(budget_path_for(&settings.app_home)));
    let config = &settings.search_trash;
    let eligible = |included: Option<&[String]>, excluded: &[String]| {
        if scheduled {
            config.permits_scheduled_scope(included, excluded)
        } else {
            SearchTrashConfig::scope_has_eligible_albums(included, excluded)
        }
    };
    let (col_inc, col_exc) = config.effective_collection_albums();
    let mut skipped_sources = Vec::new();
    let collections = if eligible(col_inc.as_deref(), &col_exc) {
        config.collections.as_slice()
    } else {
        skipped_sources.extend(config.collections.iter().map(|c| format!("collection:{c}")));
        &[]
    };

    let mut active_keywords = Vec::new();
    let mut keyword_depths = HashMap::new();
    for kw in config.keywords.keys() {
        let (inc, exc) = config.effective_keyword_albums(kw);
        if !eligible(inc.as_deref(), &exc) {
            skipped_sources.push(format!("keyword:{kw}"));
            continue;
        }
        if inc.is_some() || !exc.is_empty() {
            keyword_depths.insert(kw.clone(), SCOPED_KEYWORD_MAX_PAGES);
        }
        active_keywords.push(kw.clone());
    }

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
                SearchSourceKind::Keyword => config.effective_keyword_albums(&label),
                SearchSourceKind::Collection => (col_inc.clone(), col_exc.clone()),
            };
            matched_by_source.push(SearchSourceMatches {
                kind,
                label,
                keys,
                included_albums,
                excluded_albums,
            });
        },
    )?;

    Ok((matched_by_source, scan))
}

fn build_search_targets(
    db: &ReadOnlyDb,
    matched_by_source: Vec<SearchSourceMatches>,
    action: SearchAction,
) -> Result<BuiltSearchTargets, DbError> {
    let mut all_candidate_keys = Vec::new();
    let mut seen_lookup = HashSet::new();
    for source in &matched_by_source {
        for key in &source.keys {
            if !key.is_empty() && seen_lookup.insert(key.clone()) {
                all_candidate_keys.push(key.clone());
            }
        }
    }
    let uploaded_notes = db.uploaded_notes_for_dedup_keys(&all_candidate_keys)?;

    let mut filtered_sources = Vec::with_capacity(matched_by_source.len());
    let mut skipped_excluded = 0usize;

    for source in matched_by_source {
        let allowed_keys = if source.included_albums.is_some() || !source.excluded_albums.is_empty()
        {
            let candidates = source
                .keys
                .iter()
                .filter(|key| uploaded_notes.contains_key(*key))
                .map(String::as_str)
                .collect();
            Some(db.dedup_keys_owned_by_albums(
                &candidates,
                source.included_albums.as_deref(),
                &source.excluded_albums,
            )?)
        } else {
            None
        };
        let note = match source.kind {
            SearchSourceKind::Keyword => format_trash_note(&source.label),
            SearchSourceKind::Collection => format_collection_trash_note(&source.label),
        };
        let mut kept = Vec::new();
        for key in source.keys {
            if key.is_empty() {
                continue;
            }
            if let Some(ref allowed) = allowed_keys
                && !allowed.contains(&key)
            {
                if uploaded_notes.contains_key(&key) {
                    skipped_excluded += 1;
                }
                continue;
            }
            kept.push(key);
        }
        filtered_sources.push((note, kept));
    }

    let mut targets: Vec<(String, Vec<String>)> = Vec::new();
    let mut target_idx: HashMap<String, usize> = HashMap::new();
    for (note, keys) in filtered_sources {
        for key in keys {
            let eligible = match (action, uploaded_notes.get(&key)) {
                (SearchAction::Trash, Some(_)) => true,
                (SearchAction::Archive, Some(existing_note)) => {
                    !existing_note.as_deref().is_some_and(is_archive_note)
                }
                (_, None) => false,
            };
            if !eligible {
                continue;
            }
            if let Some(&idx) = target_idx.get(&key) {
                if !targets[idx].1.contains(&note) {
                    targets[idx].1.push(note.clone());
                }
            } else {
                target_idx.insert(key.clone(), targets.len());
                targets.push((key, vec![note.clone()]));
            }
        }
    }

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
    })
}

pub(super) fn execute_key_batches(
    gp_client: &GPhotosClient,
    db: &SyncDatabase,
    targets: &[(String, String)],
    action: SearchAction,
    stop_event: Option<&StopEvent>,
    sleep_enabled: bool,
    on_batch: &mut dyn FnMut(usize, usize),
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

    on_batch(succeeded, failed);
    for chunk in targets.chunks(batch_size) {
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
        match rpc_res {
            Ok(()) => {
                let note_map = chunk_note_map(chunk);
                let persist_res = match action {
                    SearchAction::Trash => db.photos.mark_trashed_by_dedup_keys(&note_map),
                    SearchAction::Archive => db.photos.mark_archived_notes_by_dedup_keys(&note_map),
                };
                if let Err(db_err) = persist_res {
                    log_error(
                        "maintenance.search_trash",
                        Some("search_action_db_persist_failed"),
                        &[
                            ("action", LogFieldValue::from(action_label)),
                            ("persisted", LogFieldValue::from(succeeded)),
                            ("remote_keys", LogFieldValue::from(keys.join(", "))),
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
                log_warn(
                    "maintenance.search_trash",
                    None,
                    &[],
                    &format!("{action_label} batch failed: {err}"),
                );
                failed += keys.len();
            }
        }
        on_batch(succeeded, failed);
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
    failed: usize,
    not_completed: Option<NonZeroUsize>,
    status: SearchScanStatus,
    required_pages_read: usize,
    unavailable_collections: Vec<String>,
    capped_collections: Vec<String>,
}

impl SearchPassCounts {
    fn trash_summary(self) -> SearchTrashSummary {
        SearchTrashSummary {
            sources_checked: self.sources_checked,
            completed_sources: self.completed_sources,
            matched: self.matched,
            trashed: self.applied,
            skipped_excluded: self.skipped_excluded,
            failed: self.failed,
            not_completed: self.not_completed,
            status: self.status,
            required_pages_read: self.required_pages_read,
            unavailable_collections: self.unavailable_collections,
            capped_collections: self.capped_collections,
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

    let mut owned_client = None;
    let client = resolve_client(gp_client, &settings.gp_auth_data, &mut owned_client)?;
    let (collected, scan) = collect_configured_search_matches(
        settings,
        client,
        sleep_enabled,
        stop_event,
        scheduled,
        progress,
    )?;
    let BuiltSearchTargets {
        targets,
        skipped_excluded,
    } = build_search_targets(db.reader(), collected, action)?;
    let sources_checked = scan.sources_checked;
    let mut result = SearchPassCounts {
        sources_checked,
        completed_sources: scan.completed_sources,
        matched: targets.len(),
        skipped_excluded,
        status: SearchScanStatus::from_walk(&scan),
        required_pages_read: scan.pages_read,
        unavailable_collections: scan.unavailable_collections,
        capped_collections: scan.capped_collections,
        ..SearchPassCounts::default()
    };

    if stop_event.is_some_and(StopEvent::is_set) {
        result.status = SearchScanStatus::Stopped;
    }
    if !result.status.is_complete() {
        log_incomplete_search(&result);
        if !result.status.can_apply(result.completed_sources) {
            return Ok(result);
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
                "[dry-run] Would {verb} {matched} matched photo(s) from {} completed source(s) of {sources_checked} checked (skipped {skipped_excluded} excluded).",
                result.completed_sources
            ),
        );
        return Ok(result);
    };
    if targets.is_empty() {
        let message = if sources_checked == 0 {
            "No configured search sources had an eligible album scope; nothing searched.".to_owned()
        } else {
            format!(
                "No eligible tracked photos matched across {} completed source(s).",
                result.completed_sources
            )
        };
        log_info(
            "maintenance.search_trash",
            None,
            &[("sources_checked", LogFieldValue::from(sources_checked))],
            &message,
        );
        return Ok(result);
    }

    (result.applied, result.failed) = execute_key_batches(
        client,
        rw_db,
        &targets,
        action,
        stop_event,
        sleep_enabled,
        &mut |trashed, failed| {
            progress(SearchTrashProgress::Applying {
                matched,
                trashed,
                failed,
            })
        },
    )?;
    // A stopped mutation loop preserves settled batches and leaves the rest unconfirmed.
    result.not_completed = NonZeroUsize::new(matched - result.applied - result.failed);
    log_search_apply_result(done_event, metric, verb_past, &result);
    Ok(result)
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
        ..
    } = *result;
    let mut fields = vec![
        ("sources_checked", LogFieldValue::from(sources_checked)),
        ("matched", LogFieldValue::from(matched)),
        (metric, LogFieldValue::from(applied)),
        ("failed", LogFieldValue::from(failed)),
    ];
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
        failed: counts.failed,
        not_completed: counts.not_completed,
        status: counts.status,
        required_pages_read: counts.required_pages_read,
        unavailable_collections: counts.unavailable_collections,
        capped_collections: counts.capped_collections,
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
