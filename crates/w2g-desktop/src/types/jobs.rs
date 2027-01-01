use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    Sync,
    SetCovers,
    SetSortOrder,
    SearchAndTrash,
    SearchAndArchive,
    ArchiveToTrash,
    RestoreTrash,
    CheckDb,
    Vacuum,
    ResetAccount,
    AlbumRepair,
}

impl JobKind {
    /// Live Google Photos jobs whose ownership checks need the database run lock.
    /// Sync and exclusive database jobs obtain that lock separately.
    #[must_use]
    pub const fn requires_guarded_run_lock(self, dry_run: bool) -> bool {
        !dry_run
            && matches!(
                self,
                Self::SearchAndTrash
                    | Self::SearchAndArchive
                    | Self::RestoreTrash
                    | Self::SetCovers
                    | Self::AlbumRepair
            )
    }

    /// Return a human-readable display label suitable for UI status messages and toasts.
    #[must_use]
    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Sync => "Sync",
            Self::SetCovers => "Apply Covers",
            Self::SetSortOrder => "Sort Order",
            Self::SearchAndTrash => "Search & Trash",
            Self::SearchAndArchive => "Search & Archive",
            Self::ArchiveToTrash => "Archive to Trash",
            Self::RestoreTrash => "Restore Trash",
            Self::CheckDb => "Check DB",
            Self::Vacuum => "Vacuum",
            Self::ResetAccount => "Reset Account",
            Self::AlbumRepair => "Album Repair",
        }
    }

    /// Return the canonical `snake_case` identifier persisted in job history.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sync => "sync",
            Self::SetCovers => "set_covers",
            Self::SetSortOrder => "set_sort_order",
            Self::SearchAndTrash => "search_and_trash",
            Self::SearchAndArchive => "search_and_archive",
            Self::ArchiveToTrash => "archive_to_trash",
            Self::RestoreTrash => "restore_trash",
            Self::CheckDb => "check_db",
            Self::Vacuum => "vacuum",
            Self::ResetAccount => "reset_account",
            Self::AlbumRepair => "album_repair",
        }
    }

    /// Parse a persisted [`JobKind`] identifier.
    #[must_use]
    pub fn from_canonical(text: &str) -> Option<Self> {
        match text {
            "sync" => Some(Self::Sync),
            "set_covers" => Some(Self::SetCovers),
            "set_sort_order" => Some(Self::SetSortOrder),
            "search_and_trash" => Some(Self::SearchAndTrash),
            "search_and_archive" => Some(Self::SearchAndArchive),
            "archive_to_trash" => Some(Self::ArchiveToTrash),
            "restore_trash" => Some(Self::RestoreTrash),
            "check_db" => Some(Self::CheckDb),
            "vacuum" => Some(Self::Vacuum),
            "reset_account" => Some(Self::ResetAccount),
            "album_repair" => Some(Self::AlbumRepair),
            _ => None,
        }
    }
}

/// Typed execution phase serialized into [`JobProgressDto::phase`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobPhase {
    Queued,
    #[default]
    Starting,
    Discovering,
    Uploading,
    SetCovers,
    SetSortOrder,
    SearchAndTrash,
    SearchAndArchive,
    ArchiveToTrash,
    RestoreTrash,
    CheckDb,
    Vacuum,
    ResetAccount,
    AlbumRepair,
    Stopping,
}

impl JobPhase {
    /// Return the canonical `snake_case` phase identifier for Studio UI polling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Starting => "starting",
            Self::Discovering => "discovering",
            Self::Uploading => "uploading",
            Self::SetCovers => "set_covers",
            Self::SetSortOrder => "set_sort_order",
            Self::SearchAndTrash => "search_and_trash",
            Self::SearchAndArchive => "search_and_archive",
            Self::ArchiveToTrash => "archive_to_trash",
            Self::RestoreTrash => "restore_trash",
            Self::CheckDb => "check_db",
            Self::Vacuum => "vacuum",
            Self::ResetAccount => "reset_account",
            Self::AlbumRepair => "album_repair",
            Self::Stopping => "stopping",
        }
    }
}

impl fmt::Display for JobPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Opaque, non-serialized Studio presentation attached to a public job error.
#[doc(hidden)]
#[derive(Debug)]
pub struct JobOutcomeText(pub(crate) Box<JobText>);

/// Producer-owned Studio copy. Arguments are data, never translation keys or format strings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobText {
    key: Cow<'static, str>,
    args: JobTextArgs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum JobTextArgs {
    Literal(Box<[String]>),
    // Only explicit app-owned messages can be composed; provider text never becomes a key.
    Messages(Box<[JobText]>),
}

impl JobText {
    #[must_use]
    pub fn new<const N: usize>(key: &'static str, values: [String; N]) -> Self {
        Self {
            key: Cow::Borrowed(key),
            args: JobTextArgs::Literal(Box::new(values)),
        }
    }

    pub(crate) fn compose<const N: usize>(key: &'static str, parts: [Self; N]) -> Self {
        Self {
            key: Cow::Borrowed(key),
            args: JobTextArgs::Messages(Box::new(parts)),
        }
    }

    /// Compose a variable number of producer-owned lines without nested
    /// formatting or treating source labels as translation keys.
    pub(crate) fn lines(mut parts: Vec<Self>) -> Self {
        if parts.len() == 1 {
            return parts.pop().expect("one message");
        }
        Self {
            key: Cow::Owned(
                std::iter::repeat_n("{}", parts.len())
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            args: JobTextArgs::Messages(parts.into_boxed_slice()),
        }
    }

    #[must_use]
    pub fn english(&self) -> String {
        self.render(|key| key)
    }

    #[must_use]
    pub fn render(&self, lookup: fn(&str) -> &str) -> String {
        let template = lookup(&self.key);
        match &self.args {
            JobTextArgs::Literal(values) => interpolate_message(template, values.iter()),
            JobTextArgs::Messages(parts) => {
                interpolate_message(template, parts.iter().map(|part| part.render(lookup)))
            }
        }
    }
}

impl From<&'static str> for JobText {
    fn from(key: &'static str) -> Self {
        Self::new(key, [])
    }
}

// Substitute once. Braces in an argument, such as an album title, stay literal.
#[must_use]
pub fn interpolate_message(
    template: &str,
    values: impl IntoIterator<Item = impl fmt::Display>,
) -> String {
    let mut parts = template.split("{}");
    let mut out = parts.next().unwrap_or_default().to_owned();
    for (value, suffix) in values.into_iter().zip(parts) {
        out.push_str(&value.to_string());
        out.push_str(suffix);
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct JobProgressDto {
    #[serde(default)]
    pub phase: JobPhase,
    #[serde(default)]
    pub message: String,
    /// Local presentation only. IPC retains the original English message.
    #[serde(skip)]
    pub local_text: Option<JobText>,
    #[serde(default)]
    pub album: Option<String>,
    #[serde(default)]
    pub uid: Option<String>,
    #[serde(default)]
    pub photos_rejected: u64,
    #[serde(default)]
    pub photos_failed: u64,
}

impl JobProgressDto {
    pub fn set_text(&mut self, text: impl Into<JobText>) {
        let text = text.into();
        self.message = text.english();
        self.local_text = Some(text);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveJobDto {
    pub id: u64,
    /// Database identity once this sync owns a committed `sync_runs` row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<i64>,
    pub kind: JobKind,
    pub started_at: String,
    #[serde(default)]
    pub stop_requested: bool,
    #[serde(default)]
    pub dry_run: bool,
    /// Reviewed request scope for local Activity; distinct from the current progress album.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default)]
    pub progress: JobProgressDto,
}

/// Stable, non-sensitive reason for a background job's final outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobOutcomeKind {
    Completed,
    CompletedWithPhotoFailures,
    NoMatches,
    Cancelled,
    Interrupted,
    LoginRequired,
    MissingSource,
    NoEligibleSource,
    RateLimited,
    ScanIncomplete,
    ApplyIncomplete,
    Failed,
}

impl JobOutcomeKind {
    /// Canonical diagnostic label, independent of the current language.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::CompletedWithPhotoFailures => "completed_with_photo_failures",
            Self::NoMatches => "no_matches",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
            Self::LoginRequired => "login_required",
            Self::MissingSource => "missing_source",
            Self::NoEligibleSource => "no_eligible_source",
            Self::RateLimited => "rate_limited",
            Self::ScanIncomplete => "scan_incomplete",
            Self::ApplyIncomplete => "apply_incomplete",
            Self::Failed => "failed",
        }
    }

    /// Parse a persisted [`JobOutcomeKind`] identifier.
    #[must_use]
    pub fn from_canonical(text: &str) -> Option<Self> {
        match text {
            "completed" => Some(Self::Completed),
            "completed_with_photo_failures" => Some(Self::CompletedWithPhotoFailures),
            "no_matches" => Some(Self::NoMatches),
            "cancelled" => Some(Self::Cancelled),
            "interrupted" => Some(Self::Interrupted),
            "login_required" => Some(Self::LoginRequired),
            "missing_source" => Some(Self::MissingSource),
            "no_eligible_source" => Some(Self::NoEligibleSource),
            "rate_limited" => Some(Self::RateLimited),
            "scan_incomplete" => Some(Self::ScanIncomplete),
            "apply_incomplete" => Some(Self::ApplyIncomplete),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// Only verified counts are populated. A missing count is not zero; mixed scheduled cleanup
/// leaves totals absent rather than combining figures from different passes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobOutcomeCounts {
    /// Items confirmed processed by this run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processed: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<u64>,
    /// Matches observed so far. Not necessarily a complete tally when the scan did not finish.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobOutcomeDetails {
    pub kind: JobOutcomeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<JobPhase>,
    #[serde(default)]
    pub counts: JobOutcomeCounts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastJobOutcomeDto {
    pub id: u64,
    pub kind: JobKind,
    /// False for both interruptions and failures, including on older IPC clients.
    pub ok: bool,
    /// Cleanup stopped before making changes; older snapshots default to false.
    #[serde(default)]
    pub interrupted: bool,
    pub started_at: String,
    pub finished_at: String,
    pub summary: String,
    /// Local presentation only; do not serialize arguments into diagnostics or IPC.
    #[serde(skip)]
    pub local_summary: Option<Box<JobText>>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<JobOutcomeDetails>,
    /// Reviewed album name for local Activity only. Do not export it to diagnostics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

impl LastJobOutcomeDto {
    #[must_use]
    pub const fn outcome_kind(&self) -> JobOutcomeKind {
        match self.details {
            Some(details) => details.kind,
            None if self.interrupted => JobOutcomeKind::Cancelled,
            None if self.ok => JobOutcomeKind::Completed,
            None => JobOutcomeKind::Failed,
        }
    }

    /// Failure that warrants a foreground alert, rather than a no-mutation stop.
    #[must_use]
    pub const fn is_failure(&self) -> bool {
        !self.ok && !self.interrupted && !matches!(self.outcome_kind(), JobOutcomeKind::Interrupted)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SyncStartReq {
    #[serde(default)]
    pub album: Option<String>,
    #[serde(default)]
    pub uids: Option<String>,
    #[serde(default)]
    pub wall_pages: Option<u32>,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SyncStopReq {
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub job_id: Option<u64>,
}

/// Internally-tagged (`"kind"`) maintenance/background job command for Desktop Studio.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JobStartReq {
    Sync {
        #[serde(default)]
        album: Option<String>,
        #[serde(default)]
        dry_run: bool,
    },
    SetCovers {
        #[serde(default)]
        album: Option<String>,
        #[serde(default)]
        dry_run: bool,
        #[serde(default)]
        force: bool,
    },
    SetSortOrder {
        #[serde(default)]
        album: Option<String>,
        #[serde(default)]
        dry_run: bool,
    },
    SearchAndTrash {
        #[serde(default)]
        dry_run: bool,
    },
    SearchAndArchive {
        #[serde(default)]
        dry_run: bool,
    },
    ArchiveToTrash {
        #[serde(default)]
        dry_run: bool,
    },
    RestoreTrash {
        keyword: String,
        #[serde(default)]
        dry_run: bool,
    },
    CheckDb,
    Vacuum,
    ResetAccount {
        uid: String,
        #[serde(default)]
        wipe: bool,
        #[serde(default)]
        dry_run: bool,
    },
}

impl JobStartReq {
    /// Return the corresponding [`JobKind`] discriminant for this request.
    #[must_use]
    pub const fn kind(&self) -> JobKind {
        match self {
            Self::Sync { .. } => JobKind::Sync,
            Self::SetCovers { .. } => JobKind::SetCovers,
            Self::SetSortOrder { .. } => JobKind::SetSortOrder,
            Self::SearchAndTrash { .. } => JobKind::SearchAndTrash,
            Self::SearchAndArchive { .. } => JobKind::SearchAndArchive,
            Self::ArchiveToTrash { .. } => JobKind::ArchiveToTrash,
            Self::RestoreTrash { .. } => JobKind::RestoreTrash,
            Self::CheckDb => JobKind::CheckDb,
            Self::Vacuum => JobKind::Vacuum,
            Self::ResetAccount { .. } => JobKind::ResetAccount,
        }
    }

    /// Return whether this request runs in dry-run mode.
    #[must_use]
    pub const fn is_dry_run(&self) -> bool {
        match self {
            Self::Sync { dry_run, .. }
            | Self::SetCovers { dry_run, .. }
            | Self::SetSortOrder { dry_run, .. }
            | Self::SearchAndTrash { dry_run }
            | Self::SearchAndArchive { dry_run }
            | Self::ArchiveToTrash { dry_run }
            | Self::RestoreTrash { dry_run, .. }
            | Self::ResetAccount { dry_run, .. } => *dry_run,
            Self::CheckDb | Self::Vacuum => false,
        }
    }
}
