//! HTTP client for Weibo desktop JSON and search endpoints with automatic Sina Visitor
//! cookie minting and optional OS keyring `WEIBO_COOKIE` authentication.

mod builder;
mod renewal;
mod request;
mod throttle;
mod visitor;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::blocking::Client;
use w2g_core::credentials::{LoginId, ResolvedCredential};
use w2g_core::shutdown::StopEvent;

use crate::models::WeiboError;
use crate::personal_session::KeyringSession;
use crate::session::{WeiboCookieJar, WeiboSessionMode};
use renewal::PersonalRecoveryState;
use throttle::ApiThrottleGate;
use visitor::VisitorState;

pub use builder::WeiboClientBuilder;
pub(crate) use request::{handle_response, read_capped_text, user_profile_referer};

/// Default base URL for Weibo desktop AJAX endpoints.
pub const DEFAULT_WEIBO_BASE_URL: &str = "https://weibo.com";

/// Default base URL for Weibo desktop user search HTML pages.
pub const DEFAULT_SEARCH_BASE_URL: &str = "https://s.weibo.com";

/// Default cooldown before re-minting Sina Visitor cookies again within one client instance.
pub const DEFAULT_VISITOR_REMINT_COOLDOWN: Duration = Duration::from_secs(300);

/// Default base cooldown shared across Weibo API requests after HTTP 418/429 throttling.
pub const DEFAULT_API_THROTTLE_COOLDOWN_BASE: Duration = Duration::from_secs(30);

/// Default maximum cooldown shared across Weibo API requests after repeated HTTP 418/429 throttling.
pub const DEFAULT_API_THROTTLE_COOLDOWN_MAX: Duration = Duration::from_secs(120);

pub(crate) const FOLLOW_LOGIN_REQUIRED_MSG: &str = "weibo-follow requires a logged-in Weibo session; configure WEIBO_COOKIE in Settings -> Accounts or via `weibo2gphotos auth set`.";

/// Hard cap on one Weibo text/JSON response body.
const MAX_WEIBO_TEXT_BYTES: usize = 32 * 1024 * 1024;

/// Blocking HTTP client for Weibo desktop endpoints supporting Visitor and `WEIBO_COOKIE` sessions.
#[derive(Debug)]
pub struct WeiboClient {
    http: Client,
    cookie_jar: Arc<WeiboCookieJar>,
    app_home: PathBuf,
    visitor_cache_path: PathBuf,
    session_mode: WeiboSessionMode,
    keyring_session: Option<KeyringSession>,
    explicit_login: Option<LoginId>,
    request_timeout: Duration,
    visitor_remint_cooldown: Duration,
    throttle_gate: ApiThrottleGate,
    stop_event: Option<StopEvent>,
    weibo_base_url: String,
    search_base_url: String,
    visitor_urls: Vec<String>,
    visitor_state: Mutex<VisitorState>,
    personal_recovery: Mutex<PersonalRecoveryState>,
}

impl WeiboClient {
    /// Start configuring a new [`WeiboClient`].
    #[must_use]
    pub fn builder() -> WeiboClientBuilder {
        WeiboClientBuilder::default()
    }

    /// Build a client resolving OS keyring / Visitor cookies from the default app home.
    pub fn new() -> Result<Self, WeiboError> {
        Self::builder().build()
    }

    /// Return the configured application home directory.
    #[must_use]
    pub fn app_home(&self) -> &Path {
        &self.app_home
    }

    /// Return the `.weibo_visitor_cache.json` path inside `app_home`.
    #[must_use]
    pub fn visitor_cache_path(&self) -> &Path {
        &self.visitor_cache_path
    }

    /// Return the active [`WeiboSessionMode`].
    #[must_use]
    pub const fn session_mode(&self) -> WeiboSessionMode {
        self.session_mode
    }

    /// Return `true` when operating in automatic Sina Visitor mode without `WEIBO_COOKIE`.
    #[must_use]
    pub const fn is_visitor_mode(&self) -> bool {
        matches!(self.session_mode, WeiboSessionMode::Visitor)
    }

    /// Return `true` when authenticated via an explicit `WEIBO_COOKIE`.
    #[must_use]
    pub const fn has_personal_cookie(&self) -> bool {
        matches!(self.session_mode, WeiboSessionMode::PersonalCookie)
    }

    /// Last stored credential loaded or successfully rotated by this client.
    #[must_use]
    pub fn saved_weibo_credential(&self) -> Option<ResolvedCredential> {
        self.keyring_session
            .as_ref()
            .map(KeyringSession::saved_credential)
    }

    /// Return the configured per-request HTTP timeout.
    #[must_use]
    pub const fn request_timeout(&self) -> Duration {
        self.request_timeout
    }

    /// Return the shared cookie jar for session inspection and CSRF token reads.
    #[must_use]
    pub const fn cookie_jar(&self) -> &Arc<WeiboCookieJar> {
        &self.cookie_jar
    }

    /// Return the base URL for desktop AJAX requests (`https://weibo.com` by default).
    #[must_use]
    pub fn weibo_base_url(&self) -> &str {
        &self.weibo_base_url
    }

    pub(crate) fn login_id(&self) -> Option<LoginId> {
        self.explicit_login
            .or_else(|| self.keyring_session.as_ref()?.login_id())
    }
}
