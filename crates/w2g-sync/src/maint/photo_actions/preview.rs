//! Fail-closed local validation for Studio selection actions.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

use w2g_core::shutdown::StopEvent;
use w2g_db::{PhotoCleanupRow, ReadOnlyDb, SyncDatabase, canonical_cleanup_key};
use w2g_gphotos::rpc::client::GPhotosClient;

use super::{
    PhotoActionItemResult, PhotoActionKind, PhotoActionOutcome, PhotoActionSummary, PreparedItems,
    apply_prepared_action, failed_item, normalize_action_note,
};
use crate::maint::MaintError;

/// The exact target set and local owner/binding snapshot for a Studio action.
#[derive(Debug, PartialEq, Eq)]
pub struct PhotoCleanupPreview {
    action: PhotoActionKind,
    targets: Vec<(String, String)>,
    owners: Vec<PhotoCleanupRow>,
    prepared: PreparedItems,
}

impl PhotoCleanupPreview {
    /// Rows in the explicit selection; unselected aliases appear in the block reason.
    #[must_use]
    pub fn items(&self) -> &[PhotoActionItemResult] {
        &self.prepared.items
    }

    /// Distinct local library identities that can safely be sent to Google Photos.
    #[must_use]
    pub fn actionable_count(&self) -> usize {
        self.prepared.eligible_groups.len()
    }
}

/// Read only the local database. This does not resolve live Google Photos membership or credentials.
pub fn preview_photo_cleanup(
    db_path: &Path,
    action: PhotoActionKind,
    mut targets: Vec<(String, String)>,
) -> Result<PhotoCleanupPreview, MaintError> {
    targets.sort_unstable();
    targets.dedup();
    let owners = ReadOnlyDb::open(db_path)?.query_photo_cleanup_rows(&targets)?;
    let prepared = prepare_preview(action, &targets, &owners);
    Ok(PhotoCleanupPreview {
        action,
        targets,
        owners,
        prepared,
    })
}

/// Recheck the preview under the caller's DB run and Google Photos maintenance locks.
/// Execute only the approved groups, never a newly resolved selection.
pub fn apply_photo_cleanup_preview(
    db_path: &Path,
    gp_auth_data: &str,
    gp_client: Option<&GPhotosClient>,
    approved: PhotoCleanupPreview,
    stop_event: Option<&StopEvent>,
    sleep_enabled: bool,
) -> Result<PhotoActionSummary, MaintError> {
    if approved.actionable_count() == 0 {
        return Err(MaintError::InvalidInput(
            "No selected Google Photos items can be changed.".to_owned(),
        ));
    }
    let current = preview_photo_cleanup(db_path, approved.action, approved.targets.clone())?;
    if current != approved {
        return Err(MaintError::Validation(
            "Photos, linked albums, or destinations changed. Select the photos again.".to_owned(),
        ));
    }
    let db = SyncDatabase::open_existing(db_path)?;
    apply_prepared_action(
        &db,
        gp_auth_data,
        gp_client,
        approved.action,
        normalize_action_note(approved.action, None),
        approved.prepared,
        stop_event,
        sleep_enabled,
    )
}

fn prepare_preview(
    action: PhotoActionKind,
    targets: &[(String, String)],
    owners: &[PhotoCleanupRow],
) -> PreparedItems {
    let selected: HashSet<_> = targets.iter().collect();
    let by_target: BTreeMap<_, _> = owners.iter().map(|row| (&row.target, row)).collect();
    let mut groups = BTreeMap::<String, Vec<usize>>::new();
    let mut items = Vec::with_capacity(targets.len());
    let mut eligible_count = 0;
    for target in targets {
        let Some(row) = by_target.get(target) else {
            items.push(failed_item(
                Some(target.0.clone()),
                Some(target.1.clone()),
                None,
                "Photo is no longer tracked.",
            ));
            continue;
        };
        let eligible = eligible_key(action, row, owners, &selected);
        let (outcome, reason) = match eligible {
            Ok(key) => {
                groups.entry(key.to_owned()).or_default().push(items.len());
                eligible_count += 1;
                (PhotoActionOutcome::DryRunEligible, None)
            }
            Err(reason) => (PhotoActionOutcome::Skipped, Some(reason)),
        };
        items.push(PhotoActionItemResult {
            uid: Some(target.0.clone()),
            pid: Some(target.1.clone()),
            post_id: None,
            album: row.album_name.clone(),
            previous_status: Some(row.status.clone()),
            status: Some(row.status.clone()),
            dedup_key: row.dedup_key.clone(),
            outcome,
            reason,
        });
    }
    PreparedItems {
        items,
        eligible_groups: groups.into_iter().collect(),
        eligible_count,
    }
}

fn eligible_key<'a>(
    action: PhotoActionKind,
    row: &'a PhotoCleanupRow,
    owners: &[PhotoCleanupRow],
    selected: &HashSet<&(String, String)>,
) -> Result<&'a str, String> {
    let status = if action == PhotoActionKind::Restore {
        "trashed"
    } else {
        "uploaded"
    };
    if row.status != status {
        return Err(format!("This photo is no longer {status}."));
    }
    let destructive = matches!(action, PhotoActionKind::Trash | PhotoActionKind::Archive);
    let Some(key) = exact_key(row.dedup_key.as_deref()) else {
        return Err("The Google Photos identity is missing or incomplete.".to_owned());
    };
    let media = if destructive {
        let Some(media) = exact_key(row.media_key.as_deref()) else {
            return Err("The Google Photos identity is missing or incomplete.".to_owned());
        };
        Some(media)
    } else {
        // Legacy recovery requires the exact library key but may have no saved
        // media key or album destination. Gather any known media identity from
        // all dedup aliases so a missing key cannot conceal a conflicting alias.
        let media: HashSet<_> = owners
            .iter()
            .filter(|other| canonical_cleanup_key(other.dedup_key.as_deref()) == Some(key))
            .filter_map(|other| canonical_cleanup_key(other.media_key.as_deref()))
            .collect();
        if media.len() > 1 {
            return Err(
                "A linked photo has an uncertain identity, status, or saved destination."
                    .to_owned(),
            );
        }
        media.into_iter().next()
    };
    let linked: Vec<_> = owners
        .iter()
        .filter(|other| {
            canonical_cleanup_key(other.dedup_key.as_deref()) == Some(key)
                || media.is_some_and(|media| {
                    canonical_cleanup_key(other.media_key.as_deref()) == Some(media)
                })
        })
        .collect();
    if linked.iter().any(|other| !selected.contains(&other.target)) {
        let names = linked
            .iter()
            .filter(|other| !selected.contains(&other.target))
            .map(|other| other.album_name.as_deref().unwrap_or("Unknown album"))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "Shared with unselected tracked photos in: {names}."
        ));
    }
    let binding_conflicts: BTreeSet<_> = linked
        .iter()
        .flat_map(|other| other.conflicting_bindings.iter().map(String::as_str))
        .collect();
    if !binding_conflicts.is_empty() {
        let names = binding_conflicts.into_iter().collect::<Vec<_>>().join(", ");
        return Err(format!(
            "The saved destination is also assigned to: {names}."
        ));
    }
    if linked.iter().any(|other| {
        other.dedup_key.as_deref() != Some(key)
            || other.status != status
            || (destructive
                && (other.media_key.as_deref() != media || !other.has_saved_destination()))
    }) {
        return Err(
            "A linked photo has an uncertain identity, status, or saved destination.".to_owned(),
        );
    }
    Ok(key)
}

fn exact_key(key: Option<&str>) -> Option<&str> {
    canonical_cleanup_key(key).filter(|value| key == Some(*value))
}
