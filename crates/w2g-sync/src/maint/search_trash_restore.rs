//! Archive-to-trash and bin-restore maintenance passes re-exported through [`crate::maint::search_trash`].

use std::collections::{BTreeSet, HashSet};
use std::num::NonZeroUsize;
use std::path::Path;

use serde::{Deserialize, Serialize};
use w2g_core::logging::{LogFieldValue, LogLevel, log_error, log_info, log_record, log_warn};
use w2g_core::shutdown::StopEvent;
use w2g_db::{DbAccess, DbError, ReadOnlyDb, SyncDatabase};
use w2g_gphotos::archive::{MAX_ARCHIVE_PAGES, list_archive};
use w2g_gphotos::error::RpcError;
use w2g_gphotos::rpc::client::GPhotosClient;
use w2g_gphotos::trash::{
    DEFAULT_PAGE_PAUSE_SEC, MAX_TRASH_PAGES, RESTORE_BATCH_SIZE, list_trash_dedup_keys,
    restore_trash_batch,
};

use super::cleanup_provenance::{trash_note_from_archive, trash_sources};
use crate::maint::error::MaintError;
use crate::maint::search_trash::{
    MANUAL_ARCHIVE_TRASH_NOTE, SearchAction, execute_key_batches, format_collection_trash_note,
    format_trash_note, resolve_client,
};

/// Summary counters returned by [`archive_to_trash_pass`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveTrashSummary {
    pub archived_remote: usize,
    /// Raw listing rows explicitly marked unarchived; not part of archived_remote.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub explicitly_unarchived_rows: usize,
    pub matched_uploaded: usize,
    /// Archived keys without an exact local deduplication-key match.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skipped_untracked: usize,
    /// Archived keys represented only by non-uploaded, non-trashed rows.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skipped_not_uploaded: usize,
    /// Archived keys already marked trashed locally, with no uploaded row.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skipped_local_trashed: usize,
    pub trashed: usize,
    pub failed: usize,
    /// Matched targets not completed or confirmed before the live apply stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_completed: Option<NonZeroUsize>,
    /// The Archive listing did not finish, so no Archive mutation plan was made.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub scan_stopped: bool,
}

const fn is_zero(value: &usize) -> bool {
    *value == 0
}

impl ArchiveTrashSummary {
    pub const SCAN_STOPPED_MESSAGE: &str =
        "Archive scan stopped before completion; no Archive changes were made.";

    /// Return `true` when the scan or apply did not complete successfully.
    #[must_use]
    pub const fn has_failures(&self) -> bool {
        self.scan_stopped || self.failed > 0 || self.not_completed.is_some()
    }

    pub(super) fn stopped_scan() -> Self {
        log_warn(
            "maintenance.search_trash",
            Some("archive_scan_stopped"),
            &[],
            Self::SCAN_STOPPED_MESSAGE,
        );
        Self {
            scan_stopped: true,
            ..Self::default()
        }
    }

    fn scan_fields(&self) -> [(&'static str, LogFieldValue); 6] {
        [
            ("archived_remote", LogFieldValue::from(self.archived_remote)),
            (
                "explicitly_unarchived_rows",
                LogFieldValue::from(self.explicitly_unarchived_rows),
            ),
            (
                "matched_uploaded",
                LogFieldValue::from(self.matched_uploaded),
            ),
            (
                "skipped_untracked",
                LogFieldValue::from(self.skipped_untracked),
            ),
            (
                "skipped_not_uploaded",
                LogFieldValue::from(self.skipped_not_uploaded),
            ),
            (
                "skipped_local_trashed",
                LogFieldValue::from(self.skipped_local_trashed),
            ),
        ]
    }

    fn append_skipped_reasons(&self, message: &mut String) {
        if self.explicitly_unarchived_rows > 0 {
            message.push_str(&format!(
                " Ignored {} row(s) explicitly marked unarchived.",
                self.explicitly_unarchived_rows
            ));
        }
        if self.skipped_untracked + self.skipped_not_uploaded + self.skipped_local_trashed > 0 {
            message.push_str(&format!(
                " Skipped: {} without a matching local dedup key, {} not uploaded locally, {} already marked trashed locally.",
                self.skipped_untracked, self.skipped_not_uploaded, self.skipped_local_trashed
            ));
        }
    }

    fn record_apply_outcome(&mut self, trashed: usize, failed: usize) {
        self.trashed = trashed;
        self.failed = failed;
        self.not_completed = NonZeroUsize::new(self.matched_uploaded - trashed - failed);

        let mut fields = self.scan_fields().to_vec();
        fields.extend([
            ("trashed", LogFieldValue::from(trashed)),
            ("failed", LogFieldValue::from(failed)),
        ]);
        let (level, event, mut message) = if let Some(not_completed) = self.not_completed {
            fields.push(("not_completed", LogFieldValue::from(not_completed.get())));
            (
                LogLevel::Warning,
                "archive_trash_stopped",
                format!(
                    "Archive-to-Trash stopped: trashed {trashed} of {} uploaded archive photo(s); {failed} failed, {not_completed} not completed.",
                    self.matched_uploaded
                ),
            )
        } else {
            (
                LogLevel::Info,
                "archive_trash_done",
                format!(
                    "Trashed {trashed} of {} uploaded archive photo(s) ({} total in Google Photos archive, {failed} failed).",
                    self.matched_uploaded, self.archived_remote
                ),
            )
        };
        self.append_skipped_reasons(&mut message);
        log_record(
            level,
            "maintenance.search_trash",
            Some(event),
            &fields,
            &message,
            false,
        );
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

    fn list<T>(
        &mut self,
        list_fn: impl FnOnce(&GPhotosClient, f64, Option<&StopEvent>) -> Result<T, RpcError>,
    ) -> Result<Option<T>, MaintError> {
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
    fn on_stopped(&self, prepared: &Self::Prepared) -> Result<Self::Summary, MaintError>;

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
        return spec.on_stopped(&prepared);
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
        let Some(listing) =
            client.list(|c, pause, stop| list_archive(c, MAX_ARCHIVE_PAGES, pause, stop))?
        else {
            return Ok(Err(ArchiveTrashSummary::stopped_scan()));
        };
        let mut summary = ArchiveTrashSummary {
            archived_remote: listing.dedup_keys.len(),
            explicitly_unarchived_rows: listing.explicitly_unarchived_rows,
            ..ArchiveTrashSummary::default()
        };
        if listing.dedup_keys.is_empty() {
            let mut message =
                "No archived keys returned by the Google Photos Archive listing.".to_owned();
            summary.append_skipped_reasons(&mut message);
            log_info(
                "maintenance.search_trash",
                None,
                &summary.scan_fields(),
                &message,
            );
            return Ok(Err(summary));
        }

        let mut sorted_keys: Vec<String> = listing.dedup_keys.into_iter().collect();
        sorted_keys.sort();
        let matches = db.archive_key_matches(&sorted_keys)?;
        summary.skipped_untracked = matches.skipped_untracked;
        summary.skipped_not_uploaded = matches.skipped_not_uploaded;
        summary.skipped_local_trashed = matches.skipped_local_trashed;
        let targets: Vec<(String, String)> = sorted_keys
            .into_iter()
            .filter_map(|key| {
                matches
                    .uploaded_notes
                    .get(&key)
                    .map(|note| (key, trash_note_from_archive(note.as_deref())))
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
        let mut message = format!(
            "[dry-run] Would trash {} uploaded photo(s) from {} Google Photos archive item(s).",
            summary.matched_uploaded, summary.archived_remote
        );
        summary.append_skipped_reasons(&mut message);
        log_info(
            "maintenance.search_trash",
            Some("archive_trash_dry_run"),
            &summary.scan_fields(),
            &message,
        );
        summary.clone()
    }

    fn on_empty(&self, prepared: &Self::Prepared) -> Self::Summary {
        let summary = &prepared.summary;
        let mut message = format!(
            "No uploaded state.sqlite3 photos found among {} Google Photos archive item(s).",
            summary.archived_remote
        );
        summary.append_skipped_reasons(&mut message);
        log_info(
            "maintenance.search_trash",
            None,
            &summary.scan_fields(),
            &message,
        );
        summary.clone()
    }

    fn on_stopped(&self, prepared: &Self::Prepared) -> Result<Self::Summary, MaintError> {
        let mut summary = prepared.summary.clone();
        summary.record_apply_outcome(0, 0);
        Ok(summary)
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
            |notes| rw_db.photos.mark_trashed_by_dedup_keys(notes),
            &prepared.targets,
            SearchAction::Trash,
            stop_event,
            sleep_enabled,
            &mut |_, _, _, _| {},
        )?;
        summary.record_apply_outcome(trashed, failed);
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

/// A finished bulk Trash restore, separating unique remote keys from local aliases.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RestoreReport {
    /// Distinct locally trashed keys selected by the requested provenance.
    pub candidate_keys: usize,
    /// Candidates not listed in a completed bin scan; not proof of permanent deletion.
    /// Absent when no bin scan was necessary (no candidates or local-only preview).
    pub not_listed_keys: Option<usize>,
    /// Restore requests accepted by Google Photos, without per-photo confirmation.
    pub accepted_batches: usize,
    pub accepted_keys: usize,
    /// Local trashed rows updated by accepted batches, including aliases of the same key.
    pub updated_rows: usize,
}

impl RestoreReport {
    /// Historical count returned to existing callers: unique local candidates in a
    /// dry run, local alias rows updated in a live run.
    #[must_use]
    pub const fn legacy_count(self, dry_run: bool) -> usize {
        if dry_run {
            self.candidate_keys
        } else {
            self.updated_rows
        }
    }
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

fn collect_restore_candidates(
    db: &ReadOnlyDb,
    sources: &[String],
) -> Result<BTreeSet<String>, DbError> {
    let mut exact_sources = HashSet::new();
    let mut archive_sources = HashSet::new();
    for source in sources {
        if source.starts_with("collection:") || source.starts_with("search:") {
            exact_sources.insert(source.clone());
        } else {
            let targets = if source.eq_ignore_ascii_case(MANUAL_ARCHIVE_TRASH_NOTE) {
                &mut archive_sources
            } else {
                &mut exact_sources
            };
            targets.insert(format_collection_trash_note(source));
            targets.insert(format_trash_note(source));
        }
    }

    let mut candidates = BTreeSet::new();
    let mut fallback_archive = BTreeSet::new();
    let mut found_archive_source = false;
    for (key, note) in db.trashed_key_notes()? {
        if note == MANUAL_ARCHIVE_TRASH_NOTE && !archive_sources.is_empty() {
            fallback_archive.insert(key);
            continue;
        }
        let recorded = trash_sources(&note);
        let archive_match = recorded
            .iter()
            .any(|source| archive_sources.contains(source));
        found_archive_source |= archive_match;
        if archive_match || recorded.iter().any(|source| exact_sources.contains(source)) {
            candidates.insert(key);
        }
    }
    if !found_archive_source {
        candidates.extend(fallback_archive);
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

/// Restore one source and report distinct candidates, accepted requests and local updates.
pub fn restore_trash_report(
    gp_auth_data: &str,
    db_path: &Path,
    gp_client: Option<&GPhotosClient>,
    keyword: &str,
    dry_run: bool,
    stop_event: Option<&StopEvent>,
) -> Result<RestoreReport, MaintError> {
    restore_trash_sources_report_with_sleep(
        gp_auth_data,
        db_path,
        gp_client,
        &[keyword.to_owned()],
        dry_run,
        stop_event,
        true,
    )
}

struct RestoreTrashPrepared {
    candidates: BTreeSet<String>,
    label: String,
}

struct RestoreTrashPass<'a> {
    normalized: &'a [String],
}

impl TrashPassSpec for RestoreTrashPass<'_> {
    type Prepared = RestoreTrashPrepared;
    type Summary = RestoreReport;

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
            return Ok(Err(RestoreReport::default()));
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
                "[dry-run] Found {} unique candidate key(s) in state.sqlite3 for {}. Google Photos Trash was not checked.",
                prepared.candidates.len(),
                prepared.label
            ),
        );
        RestoreReport {
            candidate_keys: prepared.candidates.len(),
            ..RestoreReport::default()
        }
    }

    fn on_empty(&self, _prepared: &Self::Prepared) -> Self::Summary {
        RestoreReport::default()
    }

    fn on_stopped(&self, _prepared: &Self::Prepared) -> Result<Self::Summary, MaintError> {
        Err(MaintError::RestoreStoppedBeforeApply)
    }

    fn execute(
        &self,
        rw_db: &SyncDatabase,
        client: &mut PassClient<'_>,
        prepared: Self::Prepared,
    ) -> Result<Self::Summary, MaintError> {
        let Some(bin_keys) =
            client.list(|c, pause, stop| list_trash_dedup_keys(c, MAX_TRASH_PAGES, pause, stop))?
        else {
            return Err(MaintError::RestoreStoppedBeforeApply);
        };
        // A stopped bin walk may return keys from only the pages already seen.
        if client.stop_event.is_some_and(StopEvent::is_set) {
            return Err(MaintError::RestoreStoppedBeforeApply);
        }

        let candidate_keys = prepared.candidates.len();
        let to_restore: Vec<String> = prepared
            .candidates
            .into_iter()
            .filter(|key| bin_keys.contains(key))
            .collect();
        let not_listed_keys = candidate_keys - to_restore.len();
        let mut report = RestoreReport {
            candidate_keys,
            not_listed_keys: Some(not_listed_keys),
            ..RestoreReport::default()
        };
        if to_restore.is_empty() {
            log_info(
                "maintenance.search_trash",
                None,
                &[],
                &format!(
                    "None of the {candidate_keys} candidate keys for {} were listed in the completed Google Photos Trash scan. No restore requests were sent; permanent deletion was not established.",
                    prepared.label
                ),
            );
            return Ok(report);
        }

        let sleep_enabled = client.sleep_enabled;
        let stop_event = client.stop_event;
        let client_ref = client.client()?;
        for (index, chunk) in to_restore.chunks(RESTORE_BATCH_SIZE).enumerate() {
            if stop_event.is_some_and(StopEvent::is_set) {
                return Err(if index == 0 {
                    MaintError::RestoreStoppedBeforeApply
                } else {
                    MaintError::RestoreApplyInterrupted {
                        persisted: report.updated_rows,
                    }
                });
            }
            match restore_trash_batch(client_ref, chunk, sleep_enabled, stop_event) {
                Ok(()) => {
                    report.accepted_batches += 1;
                    report.accepted_keys += chunk.len();
                    match rw_db.photos.restore_trashed_by_dedup_keys_any_note(chunk) {
                        Ok(count) => report.updated_rows += count,
                        Err(db_err) => {
                            log_error(
                                "maintenance.search_trash",
                                Some("restore_db_persist_failed"),
                                &[
                                    ("action", LogFieldValue::from("restore")),
                                    ("persisted", LogFieldValue::from(report.updated_rows)),
                                    ("remote_acknowledged", LogFieldValue::from(chunk.len())),
                                    ("error", LogFieldValue::from(db_err.to_string())),
                                ],
                                &format!(
                                    "Google Photos accepted the restore batch for {} key(s) but state.sqlite3 persistence failed; those rows still look trashed locally.",
                                    chunk.len()
                                ),
                            );
                            return Err(MaintError::from(db_err)
                                .incomplete_apply("Restore", report.updated_rows));
                        }
                    }
                }
                Err(RpcError::Aborted(_)) => {
                    // The RPC may have started. Zero persisted rows does not prove no remote changes.
                    return Err(MaintError::RestoreApplyInterrupted {
                        persisted: report.updated_rows,
                    });
                }
                Err(err) => {
                    return Err(
                        MaintError::from(err).incomplete_apply("Restore", report.updated_rows)
                    );
                }
            }
        }
        log_info(
            "maintenance.search_trash",
            Some("restore_trash_done"),
            &[
                ("restored", LogFieldValue::from(report.updated_rows)),
                ("candidate_keys", LogFieldValue::from(candidate_keys)),
                ("not_listed_keys", LogFieldValue::from(not_listed_keys)),
                (
                    "accepted_batches",
                    LogFieldValue::from(report.accepted_batches),
                ),
                ("accepted_keys", LogFieldValue::from(report.accepted_keys)),
            ],
            &format!(
                "Restore for {}: {candidate_keys} candidate key(s), {not_listed_keys} not listed in the completed Trash scan; accepted {} batch(es) for {} unique key(s), updated {} local row(s). Individual photos were not confirmed.",
                prepared.label, report.accepted_batches, report.accepted_keys, report.updated_rows
            ),
        );
        Ok(report)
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
    restore_trash_sources_report_with_sleep(
        gp_auth_data,
        db_path,
        gp_client,
        sources,
        dry_run,
        stop_event,
        sleep_enabled,
    )
    .map(|report| report.legacy_count(dry_run))
}

/// Restore sources in one bin walk, or preview the distinct local candidates without RPCs.
pub fn restore_trash_sources_report_with_sleep(
    gp_auth_data: &str,
    db_path: &Path,
    gp_client: Option<&GPhotosClient>,
    sources: &[String],
    dry_run: bool,
    stop_event: Option<&StopEvent>,
    sleep_enabled: bool,
) -> Result<RestoreReport, MaintError> {
    let normalized = normalize_restore_sources(sources);
    if normalized.is_empty() {
        log_info(
            "maintenance.search_trash",
            None,
            &[],
            "No restore sources specified.",
        );
        return Ok(RestoreReport::default());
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
