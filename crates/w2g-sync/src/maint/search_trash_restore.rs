//! Archive-to-trash and bin-restore maintenance passes re-exported through [`crate::maint::search_trash`].

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use w2g_core::logging::{LogFieldValue, log_error, log_info};
use w2g_core::shutdown::StopEvent;
use w2g_db::{DbAccess, DbError, ReadOnlyDb, SyncDatabase};
use w2g_gphotos::archive::{MAX_ARCHIVE_PAGES, list_archive_dedup_keys};
use w2g_gphotos::error::RpcError;
use w2g_gphotos::rpc::client::GPhotosClient;
use w2g_gphotos::trash::{
    DEFAULT_PAGE_PAUSE_SEC, MAX_TRASH_PAGES, RESTORE_BATCH_SIZE, list_trash_dedup_keys,
    restore_trash_batch,
};

use crate::maint::error::MaintError;
use crate::maint::search_trash::{
    MANUAL_ARCHIVE_TRASH_NOTE, SearchAction, execute_key_batches, format_collection_trash_note,
    format_trash_note, resolve_client,
};

/// Summary counters returned by [`archive_to_trash_pass`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveTrashSummary {
    pub archived_remote: usize,
    pub matched_uploaded: usize,
    pub trashed: usize,
    pub failed: usize,
}

impl ArchiveTrashSummary {
    /// Return `true` when any archive-to-trash batch failed remotely.
    #[must_use]
    pub const fn has_failures(&self) -> bool {
        self.failed > 0
    }
}

fn trash_note_for_archived_row(existing_note: Option<&str>) -> String {
    let Some(raw) = existing_note else {
        return MANUAL_ARCHIVE_TRASH_NOTE.to_owned();
    };
    let mut mapped = Vec::new();
    for part in raw.split(", ").map(str::trim) {
        let note = if let Some(col) = part.strip_prefix("archive:collection:")
            && !col.is_empty()
        {
            format_collection_trash_note(col)
        } else if let Some(src) = part.strip_prefix("archive:")
            && !src.is_empty()
        {
            format_trash_note(src)
        } else {
            continue;
        };
        if !mapped.contains(&note) {
            mapped.push(note);
        }
    }
    if mapped.is_empty() {
        MANUAL_ARCHIVE_TRASH_NOTE.to_owned()
    } else {
        mapped.join(", ")
    }
}

struct PassClient<'a> {
    gp_client: Option<&'a GPhotosClient>,
    gp_auth_data: &'a str,
    sleep_enabled: bool,
    stop_event: Option<&'a StopEvent>,
    owned: Option<GPhotosClient>,
}

impl<'a> PassClient<'a> {
    const fn new(
        gp_client: Option<&'a GPhotosClient>,
        gp_auth_data: &'a str,
        sleep_enabled: bool,
        stop_event: Option<&'a StopEvent>,
    ) -> Self {
        Self {
            gp_client,
            gp_auth_data,
            sleep_enabled,
            stop_event,
            owned: None,
        }
    }

    fn client(&mut self) -> Result<&GPhotosClient, MaintError> {
        if let Some(ref c) = self.owned {
            return Ok(c);
        }
        resolve_client(self.gp_client, self.gp_auth_data, &mut self.owned)
    }

    fn list_keys(
        &mut self,
        list_fn: impl FnOnce(
            &GPhotosClient,
            f64,
            Option<&StopEvent>,
        ) -> Result<HashSet<String>, RpcError>,
    ) -> Result<Option<HashSet<String>>, MaintError> {
        let pause_sec = if self.sleep_enabled {
            DEFAULT_PAGE_PAUSE_SEC
        } else {
            0.0
        };
        let stop_event = self.stop_event;
        let client_ref = self.client()?;
        match list_fn(client_ref, pause_sec, stop_event) {
            Ok(keys) => Ok(Some(keys)),
            Err(RpcError::Aborted(_)) => Ok(None),
            Err(err) => Err(err.into()),
        }
    }
}

trait TrashPassSpec {
    type Prepared;
    type Summary;

    fn prepare(
        &self,
        db: &ReadOnlyDb,
        client: &mut PassClient<'_>,
    ) -> Result<Result<Self::Prepared, Self::Summary>, MaintError>;

    fn is_empty(&self, prepared: &Self::Prepared) -> bool;
    fn on_dry_run(&self, prepared: &Self::Prepared) -> Self::Summary;
    fn on_empty(&self, prepared: &Self::Prepared) -> Self::Summary;
    fn on_stopped(&self, prepared: &Self::Prepared) -> Self::Summary;

    fn execute(
        &self,
        rw_db: &SyncDatabase,
        client: &mut PassClient<'_>,
        prepared: Self::Prepared,
    ) -> Result<Self::Summary, MaintError>;
}

fn run_trash_pass<P: TrashPassSpec>(
    db_path: &Path,
    dry_run: bool,
    client: &mut PassClient<'_>,
    spec: &P,
) -> Result<P::Summary, MaintError> {
    let db = DbAccess::open_existing(db_path, dry_run)?;
    let prepared = match spec.prepare(db.reader(), client)? {
        Ok(item) => item,
        Err(summary) => return Ok(summary),
    };
    let Some(rw_db) = db.writer() else {
        return Ok(spec.on_dry_run(&prepared));
    };
    if spec.is_empty(&prepared) {
        return Ok(spec.on_empty(&prepared));
    }
    if client.stop_event.is_some_and(StopEvent::is_set) {
        return Ok(spec.on_stopped(&prepared));
    }
    spec.execute(rw_db, client, prepared)
}

struct ArchiveTrashPrepared {
    summary: ArchiveTrashSummary,
    targets: Vec<(String, String)>,
}

struct ArchiveTrashPass;

impl TrashPassSpec for ArchiveTrashPass {
    type Prepared = ArchiveTrashPrepared;
    type Summary = ArchiveTrashSummary;

    fn prepare(
        &self,
        db: &ReadOnlyDb,
        client: &mut PassClient<'_>,
    ) -> Result<Result<Self::Prepared, Self::Summary>, MaintError> {
        let Some(archived_keys) = client.list_keys(|c, pause, stop| {
            list_archive_dedup_keys(c, MAX_ARCHIVE_PAGES, pause, stop)
        })?
        else {
            return Ok(Err(ArchiveTrashSummary::default()));
        };
        let mut summary = ArchiveTrashSummary {
            archived_remote: archived_keys.len(),
            ..ArchiveTrashSummary::default()
        };
        if archived_keys.is_empty() {
            log_info(
                "maintenance.search_trash",
                None,
                &[],
                "Google Photos archive is empty.",
            );
            return Ok(Err(summary));
        }

        let mut sorted_keys: Vec<String> = archived_keys.into_iter().collect();
        sorted_keys.sort();
        let uploaded_notes = db.uploaded_notes_for_dedup_keys(&sorted_keys)?;
        let targets: Vec<(String, String)> = sorted_keys
            .into_iter()
            .filter_map(|key| {
                uploaded_notes
                    .get(&key)
                    .map(|note| (key, trash_note_for_archived_row(note.as_deref())))
            })
            .collect();
        summary.matched_uploaded = targets.len();
        Ok(Ok(ArchiveTrashPrepared { summary, targets }))
    }

    fn is_empty(&self, prepared: &Self::Prepared) -> bool {
        prepared.targets.is_empty()
    }

    fn on_dry_run(&self, prepared: &Self::Prepared) -> Self::Summary {
        let summary = &prepared.summary;
        log_info(
            "maintenance.search_trash",
            Some("archive_trash_dry_run"),
            &[
                (
                    "archived_remote",
                    LogFieldValue::Int(summary.archived_remote as i64),
                ),
                (
                    "matched_uploaded",
                    LogFieldValue::Int(summary.matched_uploaded as i64),
                ),
            ],
            &format!(
                "[dry-run] Would trash {} uploaded photo(s) from {} Google Photos archive item(s).",
                summary.matched_uploaded, summary.archived_remote
            ),
        );
        summary.clone()
    }

    fn on_empty(&self, prepared: &Self::Prepared) -> Self::Summary {
        let summary = &prepared.summary;
        log_info(
            "maintenance.search_trash",
            None,
            &[],
            &format!(
                "No uploaded state.sqlite3 photos found among {} Google Photos archive item(s).",
                summary.archived_remote
            ),
        );
        summary.clone()
    }

    fn on_stopped(&self, prepared: &Self::Prepared) -> Self::Summary {
        prepared.summary.clone()
    }

    fn execute(
        &self,
        rw_db: &SyncDatabase,
        client: &mut PassClient<'_>,
        prepared: Self::Prepared,
    ) -> Result<Self::Summary, MaintError> {
        let sleep_enabled = client.sleep_enabled;
        let stop_event = client.stop_event;
        let client_ref = client.client()?;
        let mut summary = prepared.summary;
        let (trashed, failed) = execute_key_batches(
            client_ref,
            rw_db,
            &prepared.targets,
            SearchAction::Trash,
            stop_event,
            sleep_enabled,
        )?;
        summary.trashed = trashed;
        summary.failed = failed;

        log_info(
            "maintenance.search_trash",
            Some("archive_trash_done"),
            &[
                (
                    "archived_remote",
                    LogFieldValue::Int(summary.archived_remote as i64),
                ),
                (
                    "matched_uploaded",
                    LogFieldValue::Int(summary.matched_uploaded as i64),
                ),
                ("trashed", LogFieldValue::Int(summary.trashed as i64)),
                ("failed", LogFieldValue::Int(summary.failed as i64)),
            ],
            &format!(
                "Trashed {} of {} uploaded archive photo(s) ({} total in Google Photos archive, {} failed).",
                summary.trashed, summary.matched_uploaded, summary.archived_remote, summary.failed
            ),
        );
        Ok(summary)
    }
}

/// Enumerate Google Photos Archive items via `GP_AUTH_DATA`, move matching uploaded rows to trash, and mark `state.sqlite3` `trashed`.
pub fn archive_to_trash_pass(
    gp_auth_data: &str,
    db_path: &Path,
    gp_client: Option<&GPhotosClient>,
    dry_run: bool,
    stop_event: Option<&StopEvent>,
) -> Result<ArchiveTrashSummary, MaintError> {
    archive_to_trash_pass_with_sleep(gp_auth_data, db_path, gp_client, dry_run, stop_event, true)
}

/// Sleep-configurable variant of [`archive_to_trash_pass`] (for deterministic tests).
pub fn archive_to_trash_pass_with_sleep(
    gp_auth_data: &str,
    db_path: &Path,
    gp_client: Option<&GPhotosClient>,
    dry_run: bool,
    stop_event: Option<&StopEvent>,
    sleep_enabled: bool,
) -> Result<ArchiveTrashSummary, MaintError> {
    let mut client = PassClient::new(gp_client, gp_auth_data, sleep_enabled, stop_event);
    run_trash_pass(db_path, dry_run, &mut client, &ArchiveTrashPass)
}

fn normalize_restore_sources(sources: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in sources {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

fn record_restore_note_keys(
    db: &ReadOnlyDb,
    note: &str,
    seen_notes: &mut HashSet<String>,
    candidates: &mut BTreeMap<String, Vec<String>>,
) -> Result<usize, DbError> {
    if !seen_notes.insert(note.to_owned()) {
        return Ok(0);
    }
    let keys = db.trashed_dedup_keys_with_note(note)?;
    if keys.is_empty() {
        return Ok(0);
    }
    log_info(
        "maintenance.search_trash",
        None,
        &[],
        &format!(
            "Matched {} trashed photo(s) under note '{note}'.",
            keys.len()
        ),
    );
    let count = keys.len();
    for key in keys {
        let notes = candidates.entry(key).or_default();
        if !notes.iter().any(|existing| existing == note) {
            notes.push(note.to_owned());
        }
    }
    Ok(count)
}

fn collect_restore_candidates(
    db: &ReadOnlyDb,
    sources: &[String],
) -> Result<BTreeMap<String, Vec<String>>, DbError> {
    let mut seen_notes = HashSet::new();
    let mut candidates = BTreeMap::new();
    for source in sources {
        let primary_notes = if source.starts_with("collection:") || source.starts_with("search:") {
            vec![source.clone()]
        } else {
            vec![
                format_collection_trash_note(source),
                format_trash_note(source),
            ]
        };
        let mut matched_for_source = 0usize;
        for note in &primary_notes {
            matched_for_source +=
                record_restore_note_keys(db, note, &mut seen_notes, &mut candidates)?;
        }
        if matched_for_source == 0 && source.eq_ignore_ascii_case(MANUAL_ARCHIVE_TRASH_NOTE) {
            record_restore_note_keys(
                db,
                MANUAL_ARCHIVE_TRASH_NOTE,
                &mut seen_notes,
                &mut candidates,
            )?;
        }
    }
    Ok(candidates)
}

fn format_sources_label(sources: &[String]) -> String {
    if sources.len() == 1 {
        format!("'{}'", sources[0])
    } else {
        format!("{} source(s)", sources.len())
    }
}

/// Restore photos previously trashed under `search:{keyword}` (or `archive` for manually archived rows) from Google Photos bin + DB.
pub fn restore_trash_pass(
    gp_auth_data: &str,
    db_path: &Path,
    gp_client: Option<&GPhotosClient>,
    keyword: &str,
    dry_run: bool,
    stop_event: Option<&StopEvent>,
) -> Result<usize, MaintError> {
    restore_trash_pass_with_sleep(
        gp_auth_data,
        db_path,
        gp_client,
        keyword,
        dry_run,
        stop_event,
        true,
    )
}

/// Sleep-configurable variant of [`restore_trash_pass`] (for deterministic tests).
pub fn restore_trash_pass_with_sleep(
    gp_auth_data: &str,
    db_path: &Path,
    gp_client: Option<&GPhotosClient>,
    keyword: &str,
    dry_run: bool,
    stop_event: Option<&StopEvent>,
    sleep_enabled: bool,
) -> Result<usize, MaintError> {
    restore_trash_sources_pass_with_sleep(
        gp_auth_data,
        db_path,
        gp_client,
        &[keyword.to_owned()],
        dry_run,
        stop_event,
        sleep_enabled,
    )
}

/// Restore photos previously trashed for one or more keywords/collections in a single Google Photos bin walk.
pub fn restore_trash_sources_pass(
    gp_auth_data: &str,
    db_path: &Path,
    gp_client: Option<&GPhotosClient>,
    sources: &[String],
    dry_run: bool,
    stop_event: Option<&StopEvent>,
) -> Result<usize, MaintError> {
    restore_trash_sources_pass_with_sleep(
        gp_auth_data,
        db_path,
        gp_client,
        sources,
        dry_run,
        stop_event,
        true,
    )
}

struct RestoreTrashPrepared {
    candidates: BTreeMap<String, Vec<String>>,
    label: String,
}

struct RestoreTrashPass<'a> {
    normalized: &'a [String],
}

impl TrashPassSpec for RestoreTrashPass<'_> {
    type Prepared = RestoreTrashPrepared;
    type Summary = usize;

    fn prepare(
        &self,
        db: &ReadOnlyDb,
        _client: &mut PassClient<'_>,
    ) -> Result<Result<Self::Prepared, Self::Summary>, MaintError> {
        let candidates = collect_restore_candidates(db, self.normalized)?;
        let label = format_sources_label(self.normalized);
        if candidates.is_empty() {
            log_info(
                "maintenance.search_trash",
                None,
                &[],
                &format!("No trashed database entries recorded for {label}."),
            );
            return Ok(Err(0));
        }
        Ok(Ok(RestoreTrashPrepared { candidates, label }))
    }

    fn is_empty(&self, _prepared: &Self::Prepared) -> bool {
        false
    }

    fn on_dry_run(&self, prepared: &Self::Prepared) -> Self::Summary {
        log_info(
            "maintenance.search_trash",
            None,
            &[],
            &format!(
                "[dry-run] Found {} candidate photo(s) in state.sqlite3 for {}.",
                prepared.candidates.len(),
                prepared.label
            ),
        );
        prepared.candidates.len()
    }

    fn on_empty(&self, _prepared: &Self::Prepared) -> Self::Summary {
        0
    }

    fn on_stopped(&self, _prepared: &Self::Prepared) -> Self::Summary {
        0
    }

    fn execute(
        &self,
        rw_db: &SyncDatabase,
        client: &mut PassClient<'_>,
        prepared: Self::Prepared,
    ) -> Result<Self::Summary, MaintError> {
        let Some(bin_keys) = client
            .list_keys(|c, pause, stop| list_trash_dedup_keys(c, MAX_TRASH_PAGES, pause, stop))?
        else {
            return Ok(0);
        };

        let to_restore: Vec<(String, Vec<String>)> = prepared
            .candidates
            .into_iter()
            .filter(|(k, _)| bin_keys.contains(k))
            .collect();
        if to_restore.is_empty() {
            log_info(
                "maintenance.search_trash",
                None,
                &[],
                &format!(
                    "None of the candidate keys for {} remain in Google Photos bin.",
                    prepared.label
                ),
            );
            return Ok(0);
        }

        let sleep_enabled = client.sleep_enabled;
        let stop_event = client.stop_event;
        let client_ref = client.client()?;
        let mut updated = 0usize;
        for chunk in to_restore.chunks(RESTORE_BATCH_SIZE) {
            if stop_event.is_some_and(StopEvent::is_set) {
                break;
            }
            let batch_keys: Vec<String> = chunk.iter().map(|(k, _)| k.clone()).collect();
            match restore_trash_batch(client_ref, &batch_keys, sleep_enabled, stop_event) {
                Ok(()) => {
                    let mut by_note: BTreeMap<&str, Vec<String>> = BTreeMap::new();
                    for (k, notes) in chunk {
                        for note in notes {
                            by_note.entry(note.as_str()).or_default().push(k.clone());
                        }
                    }
                    for (note, note_keys) in by_note {
                        match rw_db.photos.restore_trashed_by_dedup_keys(&note_keys, note) {
                            Ok(count) => updated += count,
                            Err(db_err) => {
                                log_error(
                                    "maintenance.search_trash",
                                    Some("restore_db_persist_failed"),
                                    &[
                                        ("action", LogFieldValue::from("restore")),
                                        ("persisted", LogFieldValue::from(updated)),
                                        ("remote_keys", LogFieldValue::from(batch_keys.join(", "))),
                                        ("error", LogFieldValue::from(db_err.to_string())),
                                    ],
                                    &format!(
                                        "Google Photos restored {} item(s) but state.sqlite3 persistence failed; those rows still look trashed locally.",
                                        batch_keys.len()
                                    ),
                                );
                                return Err(MaintError::from(db_err));
                            }
                        }
                    }
                }
                Err(RpcError::Aborted(_)) => break,
                Err(err) => return Err(err.into()),
            }
        }
        log_info(
            "maintenance.search_trash",
            Some("restore_trash_done"),
            &[("restored", LogFieldValue::Int(updated as i64))],
            &format!("Restored {updated} photo(s) for {}.", prepared.label),
        );
        Ok(updated)
    }
}

/// Sleep-configurable variant of [`restore_trash_sources_pass`] (for deterministic tests).
pub fn restore_trash_sources_pass_with_sleep(
    gp_auth_data: &str,
    db_path: &Path,
    gp_client: Option<&GPhotosClient>,
    sources: &[String],
    dry_run: bool,
    stop_event: Option<&StopEvent>,
    sleep_enabled: bool,
) -> Result<usize, MaintError> {
    let normalized = normalize_restore_sources(sources);
    if normalized.is_empty() {
        log_info(
            "maintenance.search_trash",
            None,
            &[],
            "No restore sources specified.",
        );
        return Ok(0);
    }

    let mut client = PassClient::new(gp_client, gp_auth_data, sleep_enabled, stop_event);
    run_trash_pass(
        db_path,
        dry_run,
        &mut client,
        &RestoreTrashPass {
            normalized: &normalized,
        },
    )
}
