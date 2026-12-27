//! Headless manual photo actions (trash, archive, unarchive, restore) shared by Desktop Studio and CLI.

mod preview;

pub use preview::{PhotoCleanupPreview, apply_photo_cleanup_preview, preview_photo_cleanup};

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use w2g_core::cleanup_notes::{MANUAL_ARCHIVE_PREFIX, TRASH_SOURCES_PREFIX};
use w2g_core::logging::{LogFieldValue, log_error, log_info, log_warn};
use w2g_core::shutdown::StopEvent;
use w2g_db::{DbAccess, DbError, PhotoDetail, ReadOnlyDb, SyncDatabase};
use w2g_gphotos::archive::set_archive_batch;
use w2g_gphotos::error::RpcError;
use w2g_gphotos::retry_mutation_rpc;
use w2g_gphotos::rpc::client::GPhotosClient;
use w2g_gphotos::trash::restore_trash_batch;

use super::search_trash::resolve_client;
use crate::maint::error::{MaintError, split_non_auth_rpc};

pub const MANUAL_TRASH_NOTE: &str = "manual";
pub const MANUAL_ARCHIVE_NOTE: &str = MANUAL_ARCHIVE_PREFIX;
pub const PHOTO_ACTION_BATCH_SIZE: usize = 50;

/// Supported remote + database lifecycle mutations for selected library photos.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhotoActionKind {
    Trash,
    Archive,
    Unarchive,
    Restore,
}

impl PhotoActionKind {
    /// Return the canonical `snake_case` action identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trash => "trash",
            Self::Archive => "archive",
            Self::Unarchive => "unarchive",
            Self::Restore => "restore",
        }
    }

    /// Return a human-readable display verb for UI controls and banners.
    #[must_use]
    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Trash => "Trash",
            Self::Archive => "Archive",
            Self::Unarchive => "Unarchive",
            Self::Restore => "Restore",
        }
    }
}

/// Target selection inputs resolved against `state.sqlite3`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PhotoTargetSpec {
    pub targets: Vec<(String, String)>,
    pub pids: Vec<String>,
    pub post_ids: Vec<String>,
    pub uid_filter: Option<String>,
}

impl PhotoTargetSpec {
    /// Return `true` when no explicit `(uid, pid)` targets, PIDs, or post IDs were provided.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.targets.is_empty() && self.pids.is_empty() && self.post_ids.is_empty()
    }
}

/// Per-item execution outcome emitted in [`PhotoActionSummary`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhotoActionOutcome {
    Applied,
    DryRunEligible,
    Skipped,
    Failed,
}

/// Detailed outcome for one resolved or unresolved photo target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhotoActionItemResult {
    pub uid: Option<String>,
    pub pid: Option<String>,
    pub post_id: Option<String>,
    pub album: Option<String>,
    pub previous_status: Option<String>,
    pub status: Option<String>,
    pub dedup_key: Option<String>,
    pub outcome: PhotoActionOutcome,
    pub reason: Option<String>,
}

/// Aggregate result returned by [`apply_photo_action_pass`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhotoActionSummary {
    pub action: PhotoActionKind,
    pub dry_run: bool,
    pub note: Option<String>,
    pub requested: usize,
    pub eligible: usize,
    pub applied: usize,
    pub skipped: usize,
    pub failed: usize,
    pub items: Vec<PhotoActionItemResult>,
}

impl PhotoActionSummary {
    /// Return `true` when any requested target failed to resolve or execute remotely.
    #[must_use]
    pub const fn has_failures(&self) -> bool {
        self.failed > 0
    }

    /// Return `true` when a preview found no failures or a live action completed every eligible item.
    #[must_use]
    pub const fn is_successful(&self) -> bool {
        !self.has_failures() && (self.dry_run || self.applied == self.eligible)
    }
}

fn normalize_action_note(action: PhotoActionKind, raw_note: Option<&str>) -> Option<String> {
    let custom = raw_note.map(str::trim).filter(|s| !s.is_empty());
    match action {
        PhotoActionKind::Trash => Some(match custom {
            Some(note)
                if note.starts_with("search:")
                    || note.starts_with("collection:")
                    || note.starts_with(TRASH_SOURCES_PREFIX)
                    || note == "archive" =>
            {
                format!("manual:{note}")
            }
            Some(note) => note.to_owned(),
            None => MANUAL_TRASH_NOTE.to_owned(),
        }),
        PhotoActionKind::Archive => Some(match custom {
            Some(n) if n.starts_with(MANUAL_ARCHIVE_PREFIX) => n.to_owned(),
            Some(n) => {
                let label = n.strip_prefix("archive:").unwrap_or(n);
                format!("{MANUAL_ARCHIVE_PREFIX}{label}")
            }
            None => MANUAL_ARCHIVE_NOTE.to_owned(),
        }),
        PhotoActionKind::Unarchive | PhotoActionKind::Restore => None,
    }
}

fn failed_item(
    uid: Option<String>,
    pid: Option<String>,
    post_id: Option<String>,
    reason: impl Into<String>,
) -> PhotoActionItemResult {
    PhotoActionItemResult {
        uid,
        pid,
        post_id,
        album: None,
        previous_status: None,
        status: None,
        dedup_key: None,
        outcome: PhotoActionOutcome::Failed,
        reason: Some(reason.into()),
    }
}

fn item_from_detail(
    detail: &PhotoDetail,
    outcome: PhotoActionOutcome,
    status: Option<String>,
    reason: Option<String>,
) -> PhotoActionItemResult {
    PhotoActionItemResult {
        uid: Some(detail.item.uid.clone()),
        pid: Some(detail.item.pid.clone()),
        post_id: Some(detail.item.post_id.clone()),
        album: detail.item.album_name.clone(),
        previous_status: Some(detail.item.status.clone()),
        status,
        dedup_key: detail.dedup_key.clone(),
        outcome,
        reason,
    }
}

fn push_unique_target(
    seen: &mut HashSet<(String, String)>,
    out: &mut Vec<(String, String)>,
    uid: String,
    pid: String,
) {
    let key = (uid, pid);
    if seen.insert(key.clone()) {
        out.push(key);
    }
}

fn resolve_target_pairs(
    db: &ReadOnlyDb,
    spec: &PhotoTargetSpec,
    failures: &mut Vec<PhotoActionItemResult>,
) -> Result<Vec<(String, String)>, DbError> {
    let uid_scope = spec
        .uid_filter
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut seen = HashSet::new();
    let mut resolved = Vec::new();

    for (raw_uid, raw_pid) in &spec.targets {
        let u = raw_uid.trim();
        let p = raw_pid.trim();
        if u.is_empty() || p.is_empty() {
            failures.push(failed_item(
                (!u.is_empty()).then(|| u.to_owned()),
                (!p.is_empty()).then(|| p.to_owned()),
                None,
                "invalid_target",
            ));
            continue;
        }
        push_unique_target(&mut seen, &mut resolved, u.to_owned(), p.to_owned());
    }

    for raw_pid in &spec.pids {
        let p = raw_pid.trim();
        if p.is_empty() {
            continue;
        }
        if let Some(u) = uid_scope {
            push_unique_target(&mut seen, &mut resolved, u.to_owned(), p.to_owned());
            continue;
        }
        let uids = db.query_photo_uids_by_pid(p)?;
        match uids.as_slice() {
            [] => failures.push(failed_item(None, Some(p.to_owned()), None, "not_found")),
            [only_uid] => {
                push_unique_target(&mut seen, &mut resolved, only_uid.clone(), p.to_owned());
            }
            many => failures.push(failed_item(
                None,
                Some(p.to_owned()),
                None,
                format!(
                    "ambiguous_pid: matches UIDs {}; pass --uid or --target UID:PID",
                    many.join(", ")
                ),
            )),
        }
    }

    for raw_post in &spec.post_ids {
        let post = raw_post.trim();
        if post.is_empty() {
            continue;
        }
        let keys = db.query_photo_keys_by_post_id(uid_scope, post)?;
        if keys.is_empty() {
            failures.push(failed_item(
                uid_scope.map(ToOwned::to_owned),
                None,
                Some(post.to_owned()),
                "post_not_found",
            ));
        } else {
            for (u, p) in keys {
                push_unique_target(&mut seen, &mut resolved, u, p);
            }
        }
    }

    Ok(resolved)
}

fn check_eligibility(action: PhotoActionKind, detail: &PhotoDetail) -> Result<String, String> {
    let st = detail.item.status.as_str();
    match action {
        PhotoActionKind::Trash => {
            if st == "trashed" {
                return Err("already_trashed".to_owned());
            }
            if st != "uploaded" {
                return Err(format!("not_uploaded (status={st})"));
            }
        }
        PhotoActionKind::Archive | PhotoActionKind::Unarchive => {
            if st != "uploaded" {
                return Err(format!("not_uploaded (status={st})"));
            }
        }
        PhotoActionKind::Restore => {
            if st == "uploaded" {
                return Err("already_uploaded".to_owned());
            }
            if st != "trashed" {
                return Err(format!("not_trashed (status={st})"));
            }
        }
    }
    let dk = detail
        .dedup_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing_dedup_key".to_owned())?;
    Ok(dk.to_owned())
}

#[derive(Debug, PartialEq, Eq)]
struct PreparedItems {
    items: Vec<PhotoActionItemResult>,
    eligible_groups: Vec<(String, Vec<usize>)>,
    eligible_count: usize,
}

fn prepare_items(
    db: &ReadOnlyDb,
    action: PhotoActionKind,
    spec: &PhotoTargetSpec,
    dry_run: bool,
) -> Result<PreparedItems, DbError> {
    let mut items = Vec::new();
    let pairs = resolve_target_pairs(db, spec, &mut items)?;
    let mut eligible_groups: Vec<(String, Vec<usize>)> = Vec::new();
    let mut group_pos: HashMap<String, usize> = HashMap::new();
    let mut eligible_count = 0_usize;

    for (uid, pid) in pairs {
        let Some(detail) = db.query_photo_detail(&uid, &pid)? else {
            items.push(failed_item(Some(uid), Some(pid), None, "not_found"));
            continue;
        };
        match check_eligibility(action, &detail) {
            Ok(dk) => {
                eligible_count += 1;
                let idx = items.len();
                let outcome = if dry_run {
                    PhotoActionOutcome::DryRunEligible
                } else {
                    PhotoActionOutcome::Skipped
                };
                items.push(item_from_detail(
                    &detail,
                    outcome,
                    Some(detail.item.status.clone()),
                    None,
                ));
                if let Some(&pos) = group_pos.get(&dk) {
                    eligible_groups[pos].1.push(idx);
                } else {
                    group_pos.insert(dk.clone(), eligible_groups.len());
                    eligible_groups.push((dk, vec![idx]));
                }
            }
            Err(reason) => {
                items.push(item_from_detail(
                    &detail,
                    PhotoActionOutcome::Skipped,
                    Some(detail.item.status.clone()),
                    Some(reason),
                ));
            }
        }
    }

    Ok(PreparedItems {
        items,
        eligible_groups,
        eligible_count,
    })
}

fn execute_rpc_chunk(
    client: &GPhotosClient,
    action: PhotoActionKind,
    keys: &[String],
    sleep_enabled: bool,
    stop_event: Option<&StopEvent>,
) -> Result<(), RpcError> {
    match action {
        PhotoActionKind::Trash => {
            let label = format!("Trashing {} Google Photos item(s)", keys.len());
            retry_mutation_rpc(&label, sleep_enabled, stop_event, || {
                client.move_remote_media_to_trash(keys)
            })
        }
        PhotoActionKind::Archive => {
            set_archive_batch(client, keys, true, sleep_enabled, stop_event)
        }
        PhotoActionKind::Unarchive => {
            set_archive_batch(client, keys, false, sleep_enabled, stop_event)
        }
        PhotoActionKind::Restore => restore_trash_batch(client, keys, sleep_enabled, stop_event),
    }
}

fn apply_db_chunk(
    rw_db: &SyncDatabase,
    action: PhotoActionKind,
    keys: &[String],
    effective_note: Option<&str>,
) -> Result<(), DbError> {
    match action {
        PhotoActionKind::Trash => {
            let note = effective_note.unwrap_or(MANUAL_TRASH_NOTE).to_owned();
            let note_map: HashMap<String, String> =
                keys.iter().map(|k| (k.clone(), note.clone())).collect();
            let _ = rw_db.photos.mark_trashed_by_dedup_keys(&note_map)?;
        }
        PhotoActionKind::Archive => {
            let note = effective_note.unwrap_or(MANUAL_ARCHIVE_NOTE).to_owned();
            let note_map: HashMap<String, String> =
                keys.iter().map(|k| (k.clone(), note.clone())).collect();
            let _ = rw_db.photos.mark_archived_notes_by_dedup_keys(&note_map)?;
        }
        PhotoActionKind::Unarchive => {
            let _ = rw_db.photos.clear_archived_notes_by_dedup_keys(keys)?;
        }
        PhotoActionKind::Restore => {
            let _ = rw_db.photos.restore_trashed_by_dedup_keys_any_note(keys)?;
        }
    }
    Ok(())
}

fn mark_groups_aborted(groups: &[(String, Vec<usize>)], items: &mut [PhotoActionItemResult]) {
    for (_, indices) in groups {
        for &idx in indices {
            items[idx].outcome = PhotoActionOutcome::Skipped;
            items[idx].reason = Some("aborted".to_owned());
        }
    }
}

fn execute_live_groups(
    rw_db: &SyncDatabase,
    client: &GPhotosClient,
    action: PhotoActionKind,
    effective_note: Option<&str>,
    prepared: &mut PreparedItems,
    stop_event: Option<&StopEvent>,
    sleep_enabled: bool,
) -> Result<(), MaintError> {
    let mut offset = 0_usize;
    let mut persisted = 0_usize;
    while offset < prepared.eligible_groups.len() {
        if stop_event.is_some_and(StopEvent::is_set) {
            mark_groups_aborted(&prepared.eligible_groups[offset..], &mut prepared.items);
            break;
        }
        let end = (offset + PHOTO_ACTION_BATCH_SIZE).min(prepared.eligible_groups.len());
        let chunk = &prepared.eligible_groups[offset..end];
        let keys: Vec<String> = chunk.iter().map(|(k, _)| k.clone()).collect();
        match execute_rpc_chunk(client, action, &keys, sleep_enabled, stop_event) {
            Ok(()) => {
                let remote_keys = keys.join(", ");
                if let Err(db_err) = apply_db_chunk(rw_db, action, &keys, effective_note) {
                    log_error(
                        "maintenance.photo_actions",
                        Some("photo_action_db_persist_failed"),
                        &[
                            ("action", LogFieldValue::from(action.as_str())),
                            ("persisted", LogFieldValue::from(persisted)),
                            ("remote_keys", LogFieldValue::from(remote_keys)),
                            ("error", LogFieldValue::from(db_err.to_string())),
                        ],
                        &format!(
                            "Remote {} succeeded for {} photo(s) but state.sqlite3 persistence failed; those rows still look unchanged locally.",
                            action.as_str(),
                            keys.len()
                        ),
                    );
                    return Err(MaintError::from(db_err));
                }
                persisted += keys.len();
                let next_status = match action {
                    PhotoActionKind::Trash => Some("trashed"),
                    PhotoActionKind::Restore => Some("uploaded"),
                    PhotoActionKind::Archive | PhotoActionKind::Unarchive => None,
                };
                for (_, indices) in chunk {
                    for &idx in indices {
                        prepared.items[idx].outcome = PhotoActionOutcome::Applied;
                        prepared.items[idx].reason = effective_note.map(ToOwned::to_owned);
                        if let Some(st) = next_status {
                            prepared.items[idx].status = Some(st.to_owned());
                        }
                    }
                }
            }
            Err(RpcError::Aborted(_)) => {
                mark_groups_aborted(&prepared.eligible_groups[offset..], &mut prepared.items);
                break;
            }
            Err(err) => {
                let err = split_non_auth_rpc(err)?;
                let msg = err.to_string();
                log_warn(
                    "maintenance.photo_actions",
                    None,
                    &[("action", LogFieldValue::from(action.as_str()))],
                    &format!("Photo {} batch failed: {msg}", action.as_str()),
                );
                for (_, indices) in chunk {
                    for &idx in indices {
                        prepared.items[idx].outcome = PhotoActionOutcome::Failed;
                        prepared.items[idx].reason = Some(msg.clone());
                    }
                }
            }
        }
        offset = end;
    }
    Ok(())
}

fn summarize_items(
    action: PhotoActionKind,
    dry_run: bool,
    note: Option<String>,
    eligible: usize,
    items: Vec<PhotoActionItemResult>,
) -> PhotoActionSummary {
    let mut applied = 0_usize;
    let mut skipped = 0_usize;
    let mut failed = 0_usize;
    for item in &items {
        match item.outcome {
            PhotoActionOutcome::Applied => applied += 1,
            PhotoActionOutcome::DryRunEligible => {}
            PhotoActionOutcome::Skipped => skipped += 1,
            PhotoActionOutcome::Failed => failed += 1,
        }
    }
    PhotoActionSummary {
        action,
        dry_run,
        note,
        requested: items.len(),
        eligible,
        applied,
        skipped,
        failed,
        items,
    }
}

/// Apply `action` (`Trash`, `Archive`, `Unarchive`, or `Restore`) to the targeted photos in Google Photos and `state.sqlite3`.
pub fn apply_photo_action_pass(
    gp_auth_data: &str,
    db_path: &Path,
    gp_client: Option<&GPhotosClient>,
    action: PhotoActionKind,
    spec: &PhotoTargetSpec,
    note: Option<&str>,
    dry_run: bool,
    stop_event: Option<&StopEvent>,
) -> Result<PhotoActionSummary, MaintError> {
    apply_photo_action_pass_with_sleep(
        gp_auth_data,
        db_path,
        gp_client,
        action,
        spec,
        note,
        dry_run,
        stop_event,
        true,
    )
}

/// Sleep-configurable variant of [`apply_photo_action_pass`] for deterministic tests.
pub fn apply_photo_action_pass_with_sleep(
    gp_auth_data: &str,
    db_path: &Path,
    gp_client: Option<&GPhotosClient>,
    action: PhotoActionKind,
    spec: &PhotoTargetSpec,
    note: Option<&str>,
    dry_run: bool,
    stop_event: Option<&StopEvent>,
    sleep_enabled: bool,
) -> Result<PhotoActionSummary, MaintError> {
    if spec.is_empty() {
        return Err(MaintError::InvalidInput(
            "At least one --pid, --target, --post-id, or --stdin target is required.".to_owned(),
        ));
    }

    let effective_note = normalize_action_note(action, note);
    let db = DbAccess::open_existing(db_path, dry_run)?;
    let prepared = prepare_items(db.reader(), action, spec, dry_run)?;

    let Some(rw_db) = db.writer() else {
        return Ok(summarize_items(
            action,
            true,
            effective_note,
            prepared.eligible_count,
            prepared.items,
        ));
    };

    apply_prepared_action(
        rw_db,
        gp_auth_data,
        gp_client,
        action,
        effective_note,
        prepared,
        stop_event,
        sleep_enabled,
    )
}

fn apply_prepared_action(
    rw_db: &SyncDatabase,
    gp_auth_data: &str,
    gp_client: Option<&GPhotosClient>,
    action: PhotoActionKind,
    effective_note: Option<String>,
    mut prepared: PreparedItems,
    stop_event: Option<&StopEvent>,
    sleep_enabled: bool,
) -> Result<PhotoActionSummary, MaintError> {
    if !prepared.eligible_groups.is_empty() {
        if stop_event.is_some_and(StopEvent::is_set) {
            mark_groups_aborted(&prepared.eligible_groups, &mut prepared.items);
        } else {
            let mut owned_client = None;
            let client_ref = resolve_client(gp_client, gp_auth_data, &mut owned_client)?;
            execute_live_groups(
                rw_db,
                client_ref,
                action,
                effective_note.as_deref(),
                &mut prepared,
                stop_event,
                sleep_enabled,
            )?;
        }
    }

    let summary = summarize_items(
        action,
        false,
        effective_note,
        prepared.eligible_count,
        prepared.items,
    );
    log_info(
        "maintenance.photo_actions",
        Some("photo_action_done"),
        &[
            ("action", LogFieldValue::from(action.as_str())),
            ("requested", LogFieldValue::Int(summary.requested as i64)),
            ("applied", LogFieldValue::Int(summary.applied as i64)),
            ("skipped", LogFieldValue::Int(summary.skipped as i64)),
            ("failed", LogFieldValue::Int(summary.failed as i64)),
        ],
        &format!(
            "Photo {} finished: {} applied, {} skipped, {} failed (of {} requested).",
            action.as_str(),
            summary.applied,
            summary.skipped,
            summary.failed,
            summary.requested
        ),
    );
    Ok(summary)
}
