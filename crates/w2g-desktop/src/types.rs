//! Typed DTOs and backend error definitions for Desktop Studio UI and loopback IPC.

use std::borrow::Cow;
use std::fmt;

use serde::{Deserialize, Serialize};
pub use w2g_core::config_profiles::{
    AlbumOverrides, DEFAULT_WATCH_INTERVAL_MINUTES, DiscoveryConfig, FavoritesConfig,
    RuntimeConfig, ScheduledCleanup, ScreeningConfig, SearchTrashConfig,
};
pub use w2g_core::credentials::CredentialSource;
use w2g_weibo::find_uid::DEFAULT_FIND_UID_LIMIT;

use w2g_platform::desktop_config::CleanupModeSettings;

pub use crate::services::sino_vietnamese::{
    HanMode, HanTokenEntry, HanTranscriptResult, ParseHanModeError, ReverseHanResult,
    ReverseTokenEntry, SinoLookupReq, SinoLookupRespDto,
};

const fn default_find_uid_limit() -> usize {
    DEFAULT_FIND_UID_LIMIT
}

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
pub struct JobOutcomeText(pub(super) Box<JobText>);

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

    pub(super) fn compose<const N: usize>(key: &'static str, parts: [Self; N]) -> Self {
        Self {
            key: Cow::Borrowed(key),
            args: JobTextArgs::Messages(Box::new(parts)),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionStatus {
    #[default]
    Checking,
    Visitor,
    Configured,
    Missing,
    InvalidCookie,
    Invalid,
    Expired,
    LoginRequired,
    ReadError,
}

impl ConnectionStatus {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Checking => "Checking",
            Self::Visitor => "Visitor",
            Self::Configured => "Configured",
            Self::Missing => "Missing",
            Self::InvalidCookie => "Invalid Cookie",
            Self::Invalid => "Invalid",
            Self::Expired => "Expired",
            Self::LoginRequired => "Login Required",
            Self::ReadError => "Read Error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AuthStatusDto {
    pub weibo_status: ConnectionStatus,
    pub weibo_ok: bool,
    pub weibo_personal: bool,
    #[serde(default)]
    pub weibo_detail: String,
    #[serde(default)]
    pub weibo_source: CredentialSource,
    #[serde(default)]
    pub weibo_keyring_configured: bool,
    pub gp_auth_status: ConnectionStatus,
    pub gp_auth_ok: bool,
    #[serde(default)]
    pub gp_auth_detail: String,
    #[serde(default)]
    pub gp_auth_source: CredentialSource,
    #[serde(default)]
    pub gp_auth_keyring_configured: bool,
    #[serde(default)]
    pub keyring_backend: String,
}

/// In-process request to save or clear OS keyring credentials from Desktop Studio Settings.
///
/// Never serialized over loopback IPC; `None` leaves the corresponding keyring entry unchanged,
/// `Some("")` clears it, and `Some(non_empty)` validates, normalizes, and saves it.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct CredentialsUpdateReq {
    pub gp_auth_data: Option<String>,
    pub weibo_cookie: Option<String>,
}

impl fmt::Debug for CredentialsUpdateReq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialsUpdateReq")
            .field("update_gp_auth", &self.gp_auth_data.is_some())
            .field("update_weibo_cookie", &self.weibo_cookie.is_some())
            .finish()
    }
}

/// Result returned to the UI after saving or clearing OS keyring credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialsUpdateResp {
    pub auth: AuthStatusDto,
    pub summary: String,
    pub updated_gp_auth: bool,
    pub updated_weibo_cookie: bool,
}

const fn default_watch_interval_minutes() -> u32 {
    DEFAULT_WATCH_INTERVAL_MINUTES
}

/// Lifecycle state reported by the Desktop Studio Live Feed Watcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveWatchState {
    #[default]
    Disabled,
    Watching,
    Polling,
    Syncing,
    Backoff,
    NeedsCookie,
    AuthExpired,
    WaitingForLibrary,
}

impl LiveWatchState {
    /// Return the canonical `snake_case` state string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Watching => "watching",
            Self::Polling => "polling",
            Self::Syncing => "syncing",
            Self::Backoff => "backoff",
            Self::NeedsCookie => "needs_cookie",
            Self::AuthExpired => "auth_expired",
            Self::WaitingForLibrary => "waiting_for_library",
        }
    }

    /// Return a concise human-readable status label for Desktop Studio badges.
    #[must_use]
    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Disabled => "Off",
            Self::Watching => "Watching",
            Self::Polling => "Checking",
            Self::Syncing => "Syncing",
            Self::Backoff => "Backoff",
            Self::NeedsCookie => "Needs Cookie",
            Self::AuthExpired => ConnectionStatus::LoginRequired.label(),
            Self::WaitingForLibrary => "No Library",
        }
    }
}

/// Live Feed Watcher status snapshot included in [`AppStateDto`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveWatchStatusDto {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_watch_interval_minutes")]
    pub interval_minutes: u32,
    #[serde(default)]
    pub state: LiveWatchState,
    #[serde(default)]
    pub last_check_at: Option<String>,
    #[serde(default)]
    pub next_check_at: Option<String>,
    #[serde(default)]
    pub last_new_posts: u64,
    #[serde(default)]
    pub total_new_posts: u64,
    #[serde(default)]
    pub last_error: Option<String>,
}

impl Default for LiveWatchStatusDto {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_minutes: DEFAULT_WATCH_INTERVAL_MINUTES,
            state: LiveWatchState::default(),
            last_check_at: None,
            next_check_at: None,
            last_new_posts: 0,
            total_new_posts: 0,
            last_error: None,
        }
    }
}

/// Cleanup mode and resolved search source counts from the saved configuration, not the timer draft.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupScopeDto {
    pub configured_mode: ScheduledCleanup,
    pub allowed_mode: Option<ScheduledCleanup>,
    #[serde(default)]
    pub configured_search_sources: usize,
    #[serde(default)]
    pub active_search_sources: usize,
    #[serde(default)]
    pub skipped_search_sources: usize,
    #[serde(default)]
    pub unrestricted_search_sources: usize,
    #[serde(default)]
    pub restricted_albums: bool,
    #[serde(default)]
    pub archive_allowed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleDto {
    pub auto_sync_enabled: bool,
    #[serde(default)]
    pub auto_sync_times: Vec<String>,
    #[serde(default)]
    pub auto_sync_interval_hours: u32,
    pub auto_trash_enabled: bool,
    #[serde(default)]
    pub auto_trash_times: Vec<String>,
    #[serde(default)]
    pub auto_trash_interval_hours: u32,
    #[serde(default)]
    pub live_watch_enabled: bool,
    #[serde(default = "default_watch_interval_minutes")]
    pub live_watch_interval_minutes: u32,
    pub run_at_login: bool,
    pub close_to_tray: bool,
    #[serde(default)]
    pub next_sync_at: Option<String>,
    #[serde(default)]
    pub next_trash_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup_scope: Option<CleanupScopeDto>,
}

impl Default for ScheduleDto {
    fn default() -> Self {
        Self {
            auto_sync_enabled: false,
            auto_sync_times: Vec::new(),
            auto_sync_interval_hours: 0,
            auto_trash_enabled: false,
            auto_trash_times: Vec::new(),
            auto_trash_interval_hours: 0,
            live_watch_enabled: false,
            live_watch_interval_minutes: DEFAULT_WATCH_INTERVAL_MINUTES,
            run_at_login: false,
            close_to_tray: false,
            next_sync_at: None,
            next_trash_at: None,
            cleanup_scope: None,
        }
    }
}

/// The saved cleanup settings a Studio draft was based on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupScheduleSnapshot {
    pub mode: CleanupModeSettings,
    pub enabled: bool,
    pub times: Vec<String>,
    pub interval_hours: u32,
}

/// Changes to cleanup controls, guarded by the snapshot shown before the edit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupScheduleChange {
    pub expected: CleanupScheduleSnapshot,
    pub mode: Option<ScheduledCleanup>,
    pub enabled: Option<bool>,
    pub update_times: bool,
    pub update_interval: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleUpdateReq {
    pub auto_sync_enabled: bool,
    pub auto_sync_times: Vec<String>,
    #[serde(default)]
    pub auto_sync_interval_hours: u32,
    pub auto_trash_enabled: bool,
    pub auto_trash_times: Vec<String>,
    #[serde(default)]
    pub auto_trash_interval_hours: u32,
    #[serde(default)]
    pub cleanup_change: Option<CleanupScheduleChange>,
    #[serde(default)]
    pub live_watch_enabled: bool,
    #[serde(default = "default_watch_interval_minutes")]
    pub live_watch_interval_minutes: u32,
    #[serde(default)]
    pub run_at_login: Option<bool>,
    #[serde(default)]
    pub close_to_tray: Option<bool>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GeneralSettings {
    pub run_at_login: bool,
    pub close_to_tray: bool,
}

impl From<&ScheduleDto> for GeneralSettings {
    fn from(saved: &ScheduleDto) -> Self {
        Self {
            run_at_login: saved.run_at_login,
            close_to_tray: saved.close_to_tray,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GeneralUpdateReq {
    pub run_at_login: Option<bool>,
    pub close_to_tray: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppStateDto {
    pub active_job: Option<ActiveJobDto>,
    #[serde(default)]
    pub maintenance_job: Option<ActiveJobDto>,
    /// Every accepted Studio worker, oldest first. The legacy pair remains available via IPC.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_jobs: Vec<ActiveJobDto>,
    pub last_outcome: Option<LastJobOutcomeDto>,
    pub external_lock_holder: Option<String>,
    pub db_exists: bool,
    pub db_path: String,
    pub config_path: String,
    pub config_error: Option<String>,
    pub auth: AuthStatusDto,
    pub schedule: ScheduleDto,
    #[serde(default)]
    pub live_watch: LiveWatchStatusDto,
    pub album_count: usize,
    #[serde(default)]
    pub rev: u64,
    #[serde(default)]
    pub db_version: String,
}

impl AppStateDto {
    /// Iterate all active workers, including the legacy pair when reading an older snapshot.
    pub fn activity_jobs(&self) -> impl Iterator<Item = &ActiveJobDto> {
        let legacy = self.active_jobs.is_empty();
        let active = self.active_job.as_ref().filter(|_| legacy);
        let maintenance = self
            .maintenance_job
            .as_ref()
            .filter(|job| legacy && active.is_none_or(|previous| previous.id != job.id));
        self.active_jobs.iter().chain(active).chain(maintenance)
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlbumConfigDto {
    pub name: String,
    #[serde(default)]
    pub han: Option<String>,
    pub uids: Vec<String>,
    #[serde(default)]
    pub overrides: AlbumOverrides,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigViewDto {
    pub config_path: String,
    #[serde(default)]
    pub error: Option<String>,
    pub albums: Vec<AlbumConfigDto>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlbumUpsertReq {
    #[serde(default)]
    pub original_name: Option<String>,
    pub name: String,
    #[serde(default)]
    pub han: Option<String>,
    pub uids: Vec<String>,
    #[serde(default)]
    pub overrides: AlbumOverrides,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumDeleteReq {
    pub name: String,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindUidReq {
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub uid: Option<String>,
    #[serde(default)]
    pub org_only: bool,
    #[serde(default = "default_find_uid_limit")]
    pub limit: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindUidUserDto {
    pub uid: String,
    pub screen_name: String,
    pub followers_count: u64,
    pub following: bool,
    pub verification: String,
    pub verified_reason: String,
    pub description: String,
    #[serde(default)]
    pub album: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindUidErrorDto {
    pub target: String,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct FindUidRespDto {
    #[serde(default)]
    pub users: Vec<FindUidUserDto>,
    #[serde(default)]
    pub errors: Vec<FindUidErrorDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionRespDto {
    pub ok: bool,
    pub message: String,
}

/// Transport-agnostic category for [`BackendError`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendErrorKind {
    BadRequest,
    Conflict,
    NotFound,
    Internal,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct BackendError {
    pub kind: BackendErrorKind,
    pub message: String,
}

impl BackendError {
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self {
            kind: BackendErrorKind::BadRequest,
            message: message.into(),
        }
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self {
            kind: BackendErrorKind::Conflict,
            message: message.into(),
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self {
            kind: BackendErrorKind::NotFound,
            message: message.into(),
        }
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self {
            kind: BackendErrorKind::Internal,
            message: message.into(),
        }
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self {
            kind: BackendErrorKind::Unavailable,
            message: message.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_identifiers_round_trip() {
        for kind in [
            JobKind::Sync,
            JobKind::SetCovers,
            JobKind::SetSortOrder,
            JobKind::SearchAndTrash,
            JobKind::SearchAndArchive,
            JobKind::ArchiveToTrash,
            JobKind::RestoreTrash,
            JobKind::CheckDb,
            JobKind::Vacuum,
            JobKind::ResetAccount,
            JobKind::AlbumRepair,
        ] {
            assert_eq!(
                JobKind::from_canonical(kind.as_str()),
                Some(kind),
                "{kind:?}"
            );
        }
        for outcome in [
            JobOutcomeKind::Completed,
            JobOutcomeKind::CompletedWithPhotoFailures,
            JobOutcomeKind::NoMatches,
            JobOutcomeKind::Cancelled,
            JobOutcomeKind::Interrupted,
            JobOutcomeKind::LoginRequired,
            JobOutcomeKind::MissingSource,
            JobOutcomeKind::NoEligibleSource,
            JobOutcomeKind::RateLimited,
            JobOutcomeKind::ScanIncomplete,
            JobOutcomeKind::ApplyIncomplete,
            JobOutcomeKind::Failed,
        ] {
            assert_eq!(
                JobOutcomeKind::from_canonical(outcome.as_str()),
                Some(outcome),
                "{outcome:?}"
            );
        }
        assert_eq!(JobKind::from_canonical("future_kind"), None);
        assert_eq!(JobOutcomeKind::from_canonical("future_outcome"), None);
    }
}
