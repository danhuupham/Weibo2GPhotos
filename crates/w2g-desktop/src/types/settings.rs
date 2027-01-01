use serde::{Deserialize, Serialize};
use std::fmt;
use w2g_core::config_profiles::{DEFAULT_WATCH_INTERVAL_MINUTES, ScheduledCleanup};
use w2g_core::credentials::CredentialSource;
use w2g_platform::desktop_config::CleanupModeSettings;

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
    /// Presentation for Studio; retain the original English detail over IPC.
    #[serde(skip)]
    pub weibo_local_detail: Option<super::JobText>,
    #[serde(default)]
    pub weibo_source: CredentialSource,
    #[serde(default)]
    pub weibo_keyring_configured: bool,
    pub gp_auth_status: ConnectionStatus,
    pub gp_auth_ok: bool,
    #[serde(default)]
    pub gp_auth_detail: String,
    /// Presentation for Studio; retain the original English detail over IPC.
    #[serde(skip)]
    pub gp_auth_local_detail: Option<super::JobText>,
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

/// Live Feed Watcher status snapshot included in [`AppStateDto`](super::AppStateDto).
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_sync_interval_start: Option<String>,
    pub auto_trash_enabled: bool,
    #[serde(default)]
    pub auto_trash_times: Vec<String>,
    #[serde(default)]
    pub auto_trash_interval_hours: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_trash_interval_start: Option<String>,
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
    #[serde(default)]
    pub upcoming_sync_at: Vec<String>,
    #[serde(default)]
    pub upcoming_trash_at: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup_scope: Option<CleanupScopeDto>,
}

impl Default for ScheduleDto {
    fn default() -> Self {
        Self {
            auto_sync_enabled: false,
            auto_sync_times: Vec::new(),
            auto_sync_interval_hours: 0,
            auto_sync_interval_start: None,
            auto_trash_enabled: false,
            auto_trash_times: Vec::new(),
            auto_trash_interval_hours: 0,
            auto_trash_interval_start: None,
            live_watch_enabled: false,
            live_watch_interval_minutes: DEFAULT_WATCH_INTERVAL_MINUTES,
            run_at_login: false,
            close_to_tray: false,
            next_sync_at: None,
            next_trash_at: None,
            upcoming_sync_at: Vec::new(),
            upcoming_trash_at: Vec::new(),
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
    #[serde(default)]
    pub interval_start: Option<String>,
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

/// Watch and Sync values shown before edits, independent of runtime status and Cleanup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct WatchSyncSnapshot {
    pub live_watch_enabled: bool,
    pub live_watch_interval_minutes: u32,
    pub auto_sync_enabled: bool,
    pub auto_sync_times: Vec<String>,
    pub auto_sync_interval_hours: u32,
    pub auto_sync_interval_start: Option<String>,
}

impl From<&ScheduleDto> for WatchSyncSnapshot {
    fn from(saved: &ScheduleDto) -> Self {
        Self {
            live_watch_enabled: saved.live_watch_enabled,
            live_watch_interval_minutes: saved.live_watch_interval_minutes,
            auto_sync_enabled: saved.auto_sync_enabled,
            auto_sync_times: saved.auto_sync_times.clone(),
            auto_sync_interval_hours: saved.auto_sync_interval_hours,
            auto_sync_interval_start: saved.auto_sync_interval_start.clone(),
        }
    }
}

impl Default for WatchSyncSnapshot {
    fn default() -> Self {
        Self::from(&ScheduleDto::default())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleUpdateReq {
    pub expected: WatchSyncSnapshot,
    pub auto_sync_enabled: bool,
    pub auto_sync_times: Vec<String>,
    #[serde(default)]
    pub auto_sync_interval_hours: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_sync_interval_start: Option<String>,
    pub auto_trash_enabled: bool,
    pub auto_trash_times: Vec<String>,
    #[serde(default)]
    pub auto_trash_interval_hours: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_trash_interval_start: Option<String>,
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
