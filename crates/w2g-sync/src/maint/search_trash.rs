//! Headless Google Photos search-and-trash, search-and-archive, archive-to-trash, and trash-restore maintenance services via `GP_AUTH_DATA`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use w2g_core::config::Settings;
use w2g_core::logging::{LogFieldValue, log_error, log_info, log_warn};
use w2g_core::pacing::{RETRY_MUTATION, retry_with_sleeper, sleep_with_stop};
use w2g_core::shutdown::StopEvent;
use w2g_db::{DbAccess, DbError, ReadOnlyDb, SyncDatabase};
use w2g_gphotos::archive::{ARCHIVE_BATCH_SIZE, set_archive_batch};
use w2g_gphotos::error::{RpcError, is_fatal_google_error};
use w2g_gphotos::rpc::client::GPhotosClient;
use w2g_gphotos::search::{
    DEFAULT_COLLECTION_MAX_PAGES, DEFAULT_MAX_PAGES, RpcBudget, SCOPED_KEYWORD_MAX_PAGES,
    SearchOptions, collect_collection_dedup_keys, collect_keyword_dedup_keys,
};

use crate::maint::error::{MaintError, split_non_auth_rpc};
pub use crate::maint::search_trash_restore::{
    ArchiveTrashSummary, archive_to_trash_pass, archive_to_trash_pass_with_sleep,
    restore_trash_pass, restore_trash_pass_with_sleep, restore_trash_sources_pass,
    restore_trash_sources_pass_with_sleep,
};

const TRASH_BATCH_SIZE: usize = 50;
const RPC_BUDGET_FILENAME: &str = ".search_rpc_budget.json";

/// Audit note written on `photos.last_error` when a manually archived photo is trashed.
pub const MANUAL_ARCHIVE_TRASH_NOTE: &str = "archive";

/// Summary counters returned by [`search_and_trash_pass`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchTrashSummary {
    pub sources_checked: usize,
    pub matched: usize,
    pub trashed: usize,
    pub skipped_excluded: usize,
    pub failed: usize,
}

impl SearchTrashSummary {
    /// Return `true` when any matched batch failed remotely.
    #[must_use]
    pub const fn has_failures(&self) -> bool {
        self.failed > 0
    }
}

/// Summary counters returned by [`search_and_archive_pass`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchArchiveSummary {
    pub sources_checked: usize,
    pub matched: usize,
    pub archived: usize,
    pub skipped_excluded: usize,
    pub failed: usize,
}

impl SearchArchiveSummary {
    /// Return `true` when any matched batch failed remotely.
    #[must_use]
    pub const fn has_failures(&self) -> bool {
        self.failed > 0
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchSourceKind {
    Keyword,
    Collection,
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
    sources_checked: usize,
    skipped_excluded: usize,
}

fn scope_has_eligible_albums(included: Option<&[String]>, excluded: &[String]) -> bool {
    included.is_none_or(|inc| inc.iter().any(|album| !excluded.contains(album)))
}

fn collect_configured_search_matches(
    settings: &Settings,
    client_ref: &GPhotosClient,
    sleep_enabled: bool,
    stop_event: Option<&StopEvent>,
) -> Result<Vec<SearchSourceMatches>, MaintError> {
    let mut budget = RpcBudget::default_at(Some(budget_path_for(&settings.app_home)));
    let (col_inc, col_exc) = settings.search_trash.effective_collection_albums();
    let collections_eligible = !settings.search_trash.collections.is_empty()
        && scope_has_eligible_albums(col_inc.as_deref(), &col_exc);
    // Keyword deepening must leave the collections' guaranteed pages funded.
    let keyword_reserve = if collections_eligible {
        settings.search_trash.collections.len() * DEFAULT_COLLECTION_MAX_PAGES
    } else {
        0
    };
    let mut matched_by_source: Vec<SearchSourceMatches> = Vec::new();

    let mut active_keywords = Vec::new();
    let mut keyword_depths = HashMap::new();
    for kw in &settings.search_trash.keywords {
        let (inc, exc) = settings.search_trash.effective_keyword_albums(kw);
        if !scope_has_eligible_albums(inc.as_deref(), &exc) {
            continue;
        }
        if inc.is_some() || !exc.is_empty() {
            keyword_depths.insert(kw.clone(), SCOPED_KEYWORD_MAX_PAGES);
        }
        active_keywords.push(kw.clone());
    }

    if !active_keywords.is_empty() {
        collect_keyword_dedup_keys(
            client_ref,
            &active_keywords,
            SearchOptions {
                max_pages: DEFAULT_MAX_PAGES,
                keyword_max_pages: (!keyword_depths.is_empty()).then_some(&keyword_depths),
                budget: Some(&mut budget),
                reserve_calls: keyword_reserve,
                sleep_enabled,
                stop_event,
            },
            |kw, keys| {
                let (included_albums, excluded_albums) =
                    settings.search_trash.effective_keyword_albums(&kw);
                matched_by_source.push(SearchSourceMatches {
                    kind: SearchSourceKind::Keyword,
                    label: kw,
                    keys,
                    included_albums,
                    excluded_albums,
                });
            },
        )?;
    }

    if collections_eligible && !stop_event.is_some_and(StopEvent::is_set) {
        collect_collection_dedup_keys(
            client_ref,
            &settings.search_trash.collections,
            SearchOptions {
                max_pages: DEFAULT_COLLECTION_MAX_PAGES,
                keyword_max_pages: None,
                budget: Some(&mut budget),
                reserve_calls: 0,
                sleep_enabled,
                stop_event,
            },
            |label, keys| {
                matched_by_source.push(SearchSourceMatches {
                    kind: SearchSourceKind::Collection,
                    label,
                    keys,
                    included_albums: col_inc.clone(),
                    excluded_albums: col_exc.clone(),
                });
            },
        )?;
    }

    Ok(matched_by_source)
}

fn format_source_note(action: SearchAction, kind: SearchSourceKind, label: &str) -> String {
    match (action, kind) {
        (SearchAction::Trash, SearchSourceKind::Keyword) => format_trash_note(label),
        (SearchAction::Trash, SearchSourceKind::Collection) => format_collection_trash_note(label),
        (SearchAction::Archive, SearchSourceKind::Keyword) => format_archive_note(label),
        (SearchAction::Archive, SearchSourceKind::Collection) => {
            format_collection_archive_note(label)
        }
    }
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
    let mut sources_checked = 0usize;
    let mut skipped_excluded = 0usize;

    for source in matched_by_source {
        sources_checked += 1;
        let included_keys: Option<HashSet<String>> = source
            .included_albums
            .as_ref()
            .map(|albums| db.dedup_keys_for_albums(albums))
            .transpose()?;
        let excluded_keys: HashSet<String> = if source.excluded_albums.is_empty() {
            HashSet::new()
        } else {
            db.dedup_keys_for_albums(&source.excluded_albums)?
        };
        let note = format_source_note(action, source.kind, &source.label);
        let mut kept = Vec::new();
        for key in source.keys {
            if key.is_empty() {
                continue;
            }
            if excluded_keys.contains(&key) {
                skipped_excluded += 1;
                continue;
            }
            if let Some(ref inc_set) = included_keys
                && !inc_set.contains(&key)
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

    let mut targets: Vec<(String, String)> = Vec::new();
    let mut target_idx: HashMap<String, usize> = HashMap::new();
    for (note, keys) in filtered_sources {
        for key in keys {
            let eligible = match (action, uploaded_notes.get(&key)) {
                (SearchAction::Trash, Some(_)) => true,
                (SearchAction::Archive, Some(existing_note)) => !existing_note
                    .as_deref()
                    .is_some_and(|s| s.starts_with("archive:")),
                (_, None) => false,
            };
            if !eligible {
                continue;
            }
            if let Some(&idx) = target_idx.get(&key) {
                if !targets[idx].1.split(", ").any(|part| part == note) {
                    targets[idx].1.push_str(", ");
                    targets[idx].1.push_str(&note);
                }
            } else {
                target_idx.insert(key.clone(), targets.len());
                targets.push((key, note.clone()));
            }
        }
    }

    Ok(BuiltSearchTargets {
        targets,
        sources_checked,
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
) -> Result<(usize, usize), MaintError> {
    if targets.is_empty() {
        return Ok((0, 0));
    }
    let batch_size = match action {
        SearchAction::Trash => TRASH_BATCH_SIZE,
        SearchAction::Archive => ARCHIVE_BATCH_SIZE,
    };
    let mut succeeded = 0usize;
    let mut failed = 0usize;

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
                    let action_label = match action {
                        SearchAction::Trash => "trash",
                        SearchAction::Archive => "archive",
                    };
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
                    return Err(MaintError::from(db_err));
                }
                succeeded += keys.len();
            }
            Err(RpcError::Aborted(_)) => break,
            Err(err) => {
                let err = split_non_auth_rpc(err)?;
                let action_label = match action {
                    SearchAction::Trash => "Trash",
                    SearchAction::Archive => "Search-and-archive",
                };
                log_warn(
                    "maintenance.search_trash",
                    None,
                    &[],
                    &format!("{action_label} batch failed: {err}"),
                );
                failed += keys.len();
            }
        }
    }
    Ok((succeeded, failed))
}

struct SearchPassCounts {
    sources_checked: usize,
    matched: usize,
    applied: usize,
    skipped_excluded: usize,
    failed: usize,
}

fn run_search_action_pass(
    settings: &Settings,
    db_path: &Path,
    gp_client: Option<&GPhotosClient>,
    dry_run: bool,
    stop_event: Option<&StopEvent>,
    sleep_enabled: bool,
    action: SearchAction,
) -> Result<SearchPassCounts, MaintError> {
    let db = DbAccess::open_existing(db_path, dry_run)?;
    if !has_search_targets(settings) {
        log_info(
            "maintenance.search_trash",
            None,
            &[],
            "No search_keywords or search_collections configured; nothing to do.",
        );
        return Ok(SearchPassCounts {
            sources_checked: 0,
            matched: 0,
            applied: 0,
            skipped_excluded: 0,
            failed: 0,
        });
    }

    let mut owned_client = None;
    let client_ref = resolve_client(gp_client, &settings.gp_auth_data, &mut owned_client)?;
    let matched_by_source =
        collect_configured_search_matches(settings, client_ref, sleep_enabled, stop_event)?;
    let BuiltSearchTargets {
        targets,
        sources_checked,
        skipped_excluded,
    } = build_search_targets(db.reader(), matched_by_source, action)?;
    let matched = targets.len();

    let Some(rw_db) = db.writer() else {
        let (event, verb) = match action {
            SearchAction::Trash => ("search_trash_dry_run", "trash"),
            SearchAction::Archive => ("search_archive_dry_run", "archive"),
        };
        log_info(
            "maintenance.search_trash",
            Some(event),
            &[("matched", LogFieldValue::Int(matched as i64))],
            &format!(
                "[dry-run] Would {verb} {matched} matched photo(s) across {sources_checked} source(s) (skipped {skipped_excluded} excluded)."
            ),
        );
        return Ok(SearchPassCounts {
            sources_checked,
            matched,
            applied: 0,
            skipped_excluded,
            failed: 0,
        });
    };

    if targets.is_empty() {
        let qualifier = match action {
            SearchAction::Trash => "uploaded",
            SearchAction::Archive => "unarchived uploaded",
        };
        log_info(
            "maintenance.search_trash",
            None,
            &[],
            &format!("No {qualifier} library photos matched the configured search sources."),
        );
        return Ok(SearchPassCounts {
            sources_checked,
            matched,
            applied: 0,
            skipped_excluded,
            failed: 0,
        });
    }

    if stop_event.is_some_and(StopEvent::is_set) {
        return Ok(SearchPassCounts {
            sources_checked,
            matched,
            applied: 0,
            skipped_excluded,
            failed: 0,
        });
    }

    let (applied, failed) = execute_key_batches(
        client_ref,
        rw_db,
        &targets,
        action,
        stop_event,
        sleep_enabled,
    )?;

    let (event, metric, verb_past) = match action {
        SearchAction::Trash => ("search_trash_done", "trashed", "Trashed"),
        SearchAction::Archive => ("search_archive_done", "archived", "Archived"),
    };
    log_info(
        "maintenance.search_trash",
        Some(event),
        &[
            ("matched", LogFieldValue::Int(matched as i64)),
            (metric, LogFieldValue::Int(applied as i64)),
            ("failed", LogFieldValue::Int(failed as i64)),
        ],
        &format!("{verb_past} {applied} of {matched} matched photo(s) ({failed} failed)."),
    );
    Ok(SearchPassCounts {
        sources_checked,
        matched,
        applied,
        skipped_excluded,
        failed,
    })
}

/// Walk configured `search_keywords` and `search_collections` via `GP_AUTH_DATA`, and trash matching library photos.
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
    let counts = run_search_action_pass(
        settings,
        db_path,
        gp_client,
        dry_run,
        stop_event,
        sleep_enabled,
        SearchAction::Trash,
    )?;
    Ok(SearchTrashSummary {
        sources_checked: counts.sources_checked,
        matched: counts.matched,
        trashed: counts.applied,
        skipped_excluded: counts.skipped_excluded,
        failed: counts.failed,
    })
}

/// Walk configured `search_keywords` and `search_collections` via `GP_AUTH_DATA`, and archive matching library photos for review.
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
    )?;
    Ok(SearchArchiveSummary {
        sources_checked: counts.sources_checked,
        matched: counts.matched,
        archived: counts.applied,
        skipped_excluded: counts.skipped_excluded,
        failed: counts.failed,
    })
}

/// Combined summary returned by [`auto_trash_pass`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoTrashSummary {
    pub search: SearchTrashSummary,
    pub archive: ArchiveTrashSummary,
}

impl AutoTrashSummary {
    /// Return `true` when either the search-and-trash or archive-to-trash phase had batch failures.
    #[must_use]
    pub const fn has_failures(&self) -> bool {
        self.search.has_failures() || self.archive.has_failures()
    }
}

/// Run [`search_and_trash_pass`] followed immediately by [`archive_to_trash_pass`] on one shared client.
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
    if !has_search_targets(settings)
        && gp_client.is_none()
        && settings.gp_auth_data.trim().is_empty()
    {
        return Ok(AutoTrashSummary::default());
    }

    let mut owned_client = None;
    let client_ref = resolve_client(gp_client, &settings.gp_auth_data, &mut owned_client)?;
    let search = search_and_trash_pass_with_sleep(
        settings,
        db_path,
        Some(client_ref),
        false,
        stop_event,
        sleep_enabled,
    )?;
    if stop_event.is_some_and(StopEvent::is_set) {
        return Ok(AutoTrashSummary {
            search,
            archive: ArchiveTrashSummary::default(),
        });
    }
    let archive = archive_to_trash_pass_with_sleep(
        &settings.gp_auth_data,
        db_path,
        Some(client_ref),
        false,
        stop_event,
        sleep_enabled,
    )?;
    Ok(AutoTrashSummary { search, archive })
}
