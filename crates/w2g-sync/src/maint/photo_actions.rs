//! Headless manual photo actions (trash, archive, unarchive, restore) shared by Desktop Studio and CLI.

mod execute;
mod preview;

use execute::{PreparedItems, apply_prepared_action, failed_item, normalize_action_note};
pub use execute::{apply_photo_action_pass, apply_photo_action_pass_with_sleep};
pub use preview::{PhotoCleanupPreview, apply_photo_cleanup_preview, preview_photo_cleanup};

use serde::{Deserialize, Serialize};
use w2g_core::cleanup_notes::MANUAL_ARCHIVE_PREFIX;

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
    /// Google acknowledged the batch request; SQLite did not commit the checkpoint.
    /// This is not independent confirmation of an individual photo's remote state.
    AcknowledgedUnrecorded,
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
    /// Selected local entries in acknowledged batches whose local transaction failed.
    /// Count entries, not distinct Google Photos items (several entries may share one key).
    #[must_use]
    pub fn acknowledged_unrecorded(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.outcome == PhotoActionOutcome::AcknowledgedUnrecorded)
            .count()
    }

    /// Return `true` when any requested target failed to resolve or its operation could not be recorded as complete.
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
