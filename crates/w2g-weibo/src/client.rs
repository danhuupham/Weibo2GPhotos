//! HTTP client for Weibo desktop JSON and search endpoints with automatic Sina Visitor
//! cookie minting and optional OS keyring `WEIBO_COOKIE` authentication.

use std::collections::HashSet;
use std::error::Error as StdError;
use std::fmt::Write as _;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::blocking::{Client, Response};
use reqwest::cookie::CookieStore as _;
use reqwest::header::{ACCEPT, COOKIE, HeaderMap, HeaderValue, REFERER, RETRY_AFTER, USER_AGENT};
use reqwest::redirect::Policy;
use serde::Serialize;
use serde_json::Value;
use w2g_core::credentials::{
    CredentialSource, CredentialStore, LoginId, ResolvedCredential, default_credential_store,
};
use w2g_core::logging::{LogFieldValue, log_debug, log_warn};
use w2g_core::models::normalize_cursor_str;
use w2g_core::pacing::{MAX_RETRY_AFTER_SECONDS, parse_retry_after};
use w2g_core::shutdown::StopEvent;
use w2g_core::sina_cdn::DESKTOP_USER_AGENT;

use crate::models::{ImageWallPage, Post, User, WeiboError, first_json_str};
use crate::parser::{parse_image_wall_response, parse_post};
use crate::personal_session::{
    EXPIRED_HINT, KeyringSession, SsoPersistOutcome, is_sso_renewal_cookie, parse_personal_session,
    personal_login_id,
};
use crate::session::{
    DEFAULT_VISITOR_GEN_URLS, StorageCookie, VISITOR_CACHE_TTL_SECS, VISITOR_REFERER,
    VisitorCookieCache, WeiboCookieJar, WeiboSessionMode, apply_cookie_pairs_to_jar,
    current_epoch_seconds, has_sina_sso_renewal_at, is_weibo_personal_domain, load_visitor_cache,
    parse_visitor_jsonp, resolve_visitor_cache_path, resolve_weibo_credential, save_visitor_cache,
    target_cookie_domains,
};
pub use crate::sso_renew::{
    DEFAULT_SINA_SSO_LOGIN_URL, DEFAULT_SSO_RENEW_COOLDOWN, DEFAULT_SSO_TRANSIENT_COOLDOWN,
};
#[cfg(test)]
use crate::sso_renew::{TestSsoEndpoints, is_loopback_url};
use crate::sso_renew::{
    can_attempt_sso_renewal, parse_desktop_config_account_uid, renew_personal_sso,
};
use crate::user_parser::{parse_user, parse_user_search, parse_user_search_html};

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

pub(crate) const FOLLOW_LOGIN_REQUIRED_MSG: &str = "weibo-follow requires a logged-in Weibo session; configure WEIBO_COOKIE in Settings -> Connections or via `weibo2gphotos auth set`.";

/// Hard cap on one Weibo text/JSON response body.
const MAX_WEIBO_TEXT_BYTES: usize = 32 * 1024 * 1024;

const UNAUTHORIZED_OK: i64 = -100;
// hyper-util divides connect_timeout across resolved addresses per IP family (t / addrs.len());
// 10s gives 5s/IP for 2 records and 2s/IP for 5-record ALB responses within the 15s request timeout.
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const LOGIN_REDIRECT_MARKERS: [&str; 2] = ["passport.weibo.com", "weibo.com/login.php"];
const VISITOR_HTML_MARKERS: [&str; 2] = ["Sina Visitor System", "passport.weibo.com"];
const LOGIN_MSG_MARKERS: [&str; 3] = ["未登录", "请先登录", "not logged in"];
const HTML_ACCEPT_VALUE: HeaderValue =
    HeaderValue::from_static("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8");

#[derive(Debug, Default)]
struct VisitorState {
    generation: u64,
    last_mint_at: Option<Instant>,
}

#[derive(Debug, Clone)]
enum SsoAttemptOutcome {
    Renewed,
    StaleCredential,
    AuthRejected,
    TransientFailure(WeiboError),
}

#[derive(Debug, Default)]
struct SsoRefreshState {
    attempt_at: Option<Instant>,
    transient_at: Option<Instant>,
    outcome: Option<SsoAttemptOutcome>,
}

enum SsoRenewAction {
    Renewed,
    StaleCredential,
}

enum SsoExecutionPlan {
    Retry,
    ReturnErr(WeiboError),
    RejectLogin,
}

#[derive(Debug, Default)]
struct ApiThrottleState {
    cooldown_until: Option<Instant>,
    consecutive_throttles: u32,
}

#[derive(Debug)]
struct ApiThrottleGate {
    cooldown_base: Duration,
    cooldown_max: Duration,
    state: Mutex<ApiThrottleState>,
}

impl ApiThrottleGate {
    fn new(cooldown_base: Duration, cooldown_max: Duration) -> Self {
        let clamped_max = cooldown_max.max(cooldown_base);
        Self {
            cooldown_base,
            cooldown_max: clamped_max,
            state: Mutex::new(ApiThrottleState::default()),
        }
    }

    fn wait_if_throttled(&self, stop_event: Option<&StopEvent>) -> Result<(), WeiboError> {
        if self.cooldown_max.is_zero() {
            return Ok(());
        }
        loop {
            let remaining = {
                let mut guard = w2g_core::lock_mutex(&self.state);
                let now = Instant::now();
                match guard.cooldown_until {
                    Some(cd) if cd > now => Some(cd.saturating_duration_since(now)),
                    Some(_) => {
                        guard.cooldown_until = None;
                        None
                    }
                    None => None,
                }
            };
            let Some(wait_dur) = remaining else {
                return Ok(());
            };
            if let Some(stop) = stop_event {
                if stop.wait_timeout(wait_dur) {
                    return Err(WeiboError::aborted(
                        "Weibo API request aborted during throttle cooldown.",
                    ));
                }
            } else {
                std::thread::sleep(wait_dur);
            }
        }
    }

    fn record_throttle(&self, retry_after_secs: Option<f64>) -> Option<f64> {
        if self.cooldown_max.is_zero() {
            return None;
        }
        let mut guard = w2g_core::lock_mutex(&self.state);
        let now = Instant::now();
        let in_active_cooldown = guard.cooldown_until.is_some_and(|cd| cd > now);
        // Only escalate once per cooldown window so concurrent in-flight 418s from one burst do
        // not double the backoff multiple times.
        let shift = if in_active_cooldown {
            guard.consecutive_throttles.saturating_sub(1).min(10)
        } else {
            let s = guard.consecutive_throttles.min(10);
            guard.consecutive_throttles = guard.consecutive_throttles.saturating_add(1);
            s
        };
        let base_secs = (self.cooldown_base.as_secs_f64() * 2.0_f64.powi(shift.cast_signed()))
            .min(self.cooldown_max.as_secs_f64());
        let delay_secs = match retry_after_secs {
            Some(ra) if ra.is_finite() && ra > 0.0 => base_secs.max(ra),
            _ => base_secs,
        };
        let target = now + Duration::from_secs_f64(delay_secs.max(0.0));
        let prev = guard.cooldown_until;
        prev.is_none_or(|p| target > p).then(|| {
            guard.cooldown_until = Some(target);
            delay_secs
        })
    }

    fn record_success(&self) {
        if self.cooldown_max.is_zero() {
            return;
        }
        let mut guard = w2g_core::lock_mutex(&self.state);
        guard.consecutive_throttles = 0;
        if guard.cooldown_until.is_some_and(|cd| cd <= Instant::now()) {
            guard.cooldown_until = None;
        }
    }
}

pub(crate) fn user_profile_referer(uid: &str) -> String {
    format!("{DEFAULT_WEIBO_BASE_URL}/u/{uid}")
}

fn extract_retry_after_from_headers(headers: &HeaderMap) -> Option<f64> {
    headers
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| parse_retry_after(s, MAX_RETRY_AFTER_SECONDS))
}

fn format_error_chain(err: &dyn StdError) -> String {
    let mut out = err.to_string();
    let mut current = err.source();
    while let Some(source) = current {
        let msg = source.to_string();
        if !msg.is_empty() && !out.contains(&msg) {
            let _ = write!(out, ": {msg}");
        }
        current = source.source();
    }
    out
}

fn default_desktop_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(DESKTOP_USER_AGENT));
    headers.insert(
        ACCEPT,
        HeaderValue::from_static("application/json, text/plain, */*"),
    );
    headers.insert(REFERER, HeaderValue::from_static("https://weibo.com/"));
    headers.insert(
        "X-Requested-With",
        HeaderValue::from_static("XMLHttpRequest"),
    );
    headers
}

fn degrade_visitor_login_error(err: &WeiboError) -> WeiboError {
    WeiboError::visitor_restricted(format!(
        "{err} (visitor mode; configure WEIBO_COOKIE in the OS keyring if this content requires login)"
    ))
}

#[cfg(test)]
#[derive(Clone)]
struct TestHook(Arc<dyn Fn() + Send + Sync>);

#[cfg(test)]
impl std::fmt::Debug for TestHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TestHook(..)")
    }
}

/// Builder for configuring [`WeiboClient`].
#[derive(Debug, Clone)]
pub struct WeiboClientBuilder {
    app_home: Option<PathBuf>,
    weibo_cookie: Option<ResolvedCredential>,
    credential_store: Option<Arc<dyn CredentialStore>>,
    load_cookies: bool,
    require_personal_cookie: bool,
    request_timeout: Duration,
    connect_timeout: Duration,
    visitor_remint_cooldown: Duration,
    sso_renew_cooldown: Duration,
    sso_transient_cooldown: Duration,
    throttle_cooldown_base: Duration,
    throttle_cooldown_max: Duration,
    stop_event: Option<StopEvent>,
    weibo_base_url: String,
    search_base_url: String,
    visitor_urls: Vec<String>,
    #[cfg(test)]
    test_sso_login_url: Option<String>,
    #[cfg(test)]
    test_after_sso_persist_hook: Option<TestHook>,
    #[cfg(test)]
    test_before_sso_retry_hook: Option<TestHook>,
}

impl Default for WeiboClientBuilder {
    fn default() -> Self {
        Self {
            app_home: None,
            weibo_cookie: None,
            credential_store: None,
            load_cookies: true,
            require_personal_cookie: false,
            request_timeout: Duration::from_secs(15),
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            visitor_remint_cooldown: DEFAULT_VISITOR_REMINT_COOLDOWN,
            sso_renew_cooldown: DEFAULT_SSO_RENEW_COOLDOWN,
            sso_transient_cooldown: DEFAULT_SSO_TRANSIENT_COOLDOWN,
            throttle_cooldown_base: DEFAULT_API_THROTTLE_COOLDOWN_BASE,
            throttle_cooldown_max: DEFAULT_API_THROTTLE_COOLDOWN_MAX,
            stop_event: None,
            weibo_base_url: DEFAULT_WEIBO_BASE_URL.to_owned(),
            search_base_url: DEFAULT_SEARCH_BASE_URL.to_owned(),
            visitor_urls: DEFAULT_VISITOR_GEN_URLS
                .iter()
                .map(|u| (*u).to_owned())
                .collect(),
            #[cfg(test)]
            test_sso_login_url: None,
            #[cfg(test)]
            test_after_sso_persist_hook: None,
            #[cfg(test)]
            test_before_sso_retry_hook: None,
        }
    }
}

impl WeiboClientBuilder {
    /// Set the application home directory used to locate `.weibo_visitor_cache.json`.
    #[must_use]
    pub fn app_home(mut self, path: impl Into<PathBuf>) -> Self {
        self.app_home = Some(path.into());
        self
    }

    /// Provide an explicit `WEIBO_COOKIE` value (empty string selects automatic Visitor mode).
    #[must_use]
    pub fn weibo_cookie(self, raw_cookie: impl Into<String>) -> Self {
        self.resolved_weibo_cookie(ResolvedCredential {
            value: Some(raw_cookie.into()),
            source: CredentialSource::Explicit,
        })
    }

    /// Use the credential and its source from the current sync settings.
    #[must_use]
    pub fn resolved_weibo_cookie(mut self, resolved: ResolvedCredential) -> Self {
        self.weibo_cookie = Some(resolved);
        self
    }

    /// Inject an explicit [`CredentialStore`] used when resolving `WEIBO_COOKIE` (defaults to OS keyring).
    #[must_use]
    pub fn credential_store(mut self, store: Arc<dyn CredentialStore>) -> Self {
        self.credential_store = Some(store);
        self
    }

    /// Control whether keyring/env cookies or automatic Visitor cookies are loaded on startup.
    #[must_use]
    pub const fn load_cookies(mut self, load: bool) -> Self {
        self.load_cookies = load;
        self
    }

    /// Require a personal `WEIBO_COOKIE` (rejecting Visitor mode for commands like `weibo-follow`).
    #[must_use]
    pub const fn require_personal_cookie(mut self) -> Self {
        self.require_personal_cookie = true;
        self
    }

    /// Override the per-request HTTP timeout (default: 15s).
    #[must_use]
    pub const fn request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// Override the TCP connect timeout (default: 10s, clamped to `request_timeout`).
    #[must_use]
    pub const fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    /// Override the minimum cooldown between Sina Visitor re-mints (primarily for tests).
    #[must_use]
    pub const fn visitor_remint_cooldown(mut self, cooldown: Duration) -> Self {
        self.visitor_remint_cooldown = cooldown;
        self
    }

    /// Override the shared HTTP 418/429 API throttle cooldown window (set both to `Duration::ZERO` to disable).
    #[must_use]
    pub const fn throttle_cooldown(mut self, base: Duration, max: Duration) -> Self {
        self.throttle_cooldown_base = base;
        self.throttle_cooldown_max = max;
        self
    }

    /// Attach a cooperative cancellation [`StopEvent`] so throttle cooldown sleeps abort promptly on shutdown.
    #[must_use]
    pub fn stop_event(mut self, stop_event: StopEvent) -> Self {
        self.stop_event = Some(stop_event);
        self
    }

    /// Override Weibo and search base URLs (primarily for offline loopback HTTP server tests).
    #[must_use]
    pub fn base_urls(
        mut self,
        weibo_base_url: impl Into<String>,
        search_base_url: impl Into<String>,
    ) -> Self {
        weibo_base_url
            .into()
            .trim_end_matches('/')
            .clone_into(&mut self.weibo_base_url);
        search_base_url
            .into()
            .trim_end_matches('/')
            .clone_into(&mut self.search_base_url);
        self
    }

    /// Override the Sina Visitor `genvisitor2` endpoint list (for offline loopback tests).
    #[must_use]
    pub fn visitor_urls<I, S>(mut self, urls: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.visitor_urls = urls.into_iter().map(Into::into).collect();
        self
    }

    /// Test-only loopback seam for overriding the Sina SSO gateway URL in offline unit tests.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn test_sso_login_url(mut self, url: impl Into<String>) -> Self {
        self.test_sso_login_url = Some(url.into());
        self
    }

    /// Test-only override for the minimum cooldown between silent Sina SSO renewal attempts.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn test_sso_renew_cooldown(mut self, cooldown: Duration) -> Self {
        self.sso_renew_cooldown = cooldown;
        self
    }

    /// Test-only override for the shared transient Sina SSO failure backoff window.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn test_sso_transient_cooldown(mut self, cooldown: Duration) -> Self {
        self.sso_transient_cooldown = cooldown;
        self
    }

    /// Test-only hook invoked right after keyring persistence succeeds and before adopting the
    /// renewed session into memory (for deterministic Clear/Replace window regressions).
    #[cfg(test)]
    #[must_use]
    pub(crate) fn test_after_sso_persist_hook(
        mut self,
        hook: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        self.test_after_sso_persist_hook = Some(TestHook(Arc::new(hook)));
        self
    }

    /// Test-only hook invoked after memory adoption and right before retrying the challenged
    /// request (for deterministic Clear/Replace window regressions).
    #[cfg(test)]
    #[must_use]
    pub(crate) fn test_before_sso_retry_hook(
        mut self,
        hook: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        self.test_before_sso_retry_hook = Some(TestHook(Arc::new(hook)));
        self
    }

    fn populate_stored_personal_cookies(
        cookie_jar: &WeiboCookieJar,
        cookies: Vec<StorageCookie>,
        sso_cookies: &mut Vec<StorageCookie>,
        #[cfg(test)] loopback_domains: &[(String, bool)],
    ) {
        for cookie in cookies {
            if is_sso_renewal_cookie(&cookie) {
                sso_cookies.push(cookie);
                continue;
            }
            if is_weibo_personal_domain(&cookie.domain) {
                #[cfg(test)]
                for (host, secure) in loopback_domains {
                    let mut mirrored = cookie.clone();
                    mirrored.domain.clone_from(host);
                    mirrored.secure = *secure;
                    cookie_jar.set_cookie(mirrored);
                }
                cookie_jar.set_cookie(cookie);
            }
        }
    }

    /// Build the [`WeiboClient`], loading `WEIBO_COOKIE` or cached/minted Visitor cookies.
    pub fn build(self) -> Result<WeiboClient, WeiboError> {
        let app_home = self
            .app_home
            .unwrap_or_else(|| w2g_core::paths::resolve_app_home(None));
        let visitor_cache_path = resolve_visitor_cache_path(&app_home);
        let cookie_jar = Arc::new(WeiboCookieJar::new());

        let connect_timeout = self.connect_timeout.min(self.request_timeout);
        let http = Client::builder()
            .dns_resolver(Arc::new(w2g_core::net::FastestIpResolver::for_weibo()))
            .cookie_provider(Arc::clone(&cookie_jar))
            .connect_timeout(connect_timeout)
            .timeout(self.request_timeout)
            .default_headers(default_desktop_headers())
            .build()
            .map_err(|e| {
                WeiboError::network(format!(
                    "Failed to build Weibo HTTP client: {}",
                    format_error_chain(&e)
                ))
            })?;

        let mut keyring_session = None;
        let mut explicit_login = None;
        let mut sso_cookies = Vec::new();
        let session_mode = if self.load_cookies {
            let store = self
                .credential_store
                .unwrap_or_else(default_credential_store);
            let resolved = match self.weibo_cookie {
                Some(credential) => credential,
                None => resolve_weibo_credential(store.as_ref())?,
            };
            let parsed = parse_personal_session(&resolved)?;
            if parsed.cookies.is_empty() {
                WeiboSessionMode::Visitor
            } else {
                if matches!(
                    resolved.source,
                    CredentialSource::Keyring | CredentialSource::CredentialFile
                ) {
                    keyring_session = Some(KeyringSession::new(
                        store,
                        resolved,
                        &parsed.cookies,
                        parsed.account_uid,
                    ));
                    #[cfg(test)]
                    let loopback_domains = if self.test_sso_login_url.is_some()
                        && is_loopback_url(&self.weibo_base_url)
                    {
                        target_cookie_domains(&self.weibo_base_url, &self.search_base_url)
                    } else {
                        Vec::new()
                    };
                    Self::populate_stored_personal_cookies(
                        &cookie_jar,
                        parsed.cookies,
                        &mut sso_cookies,
                        #[cfg(test)]
                        &loopback_domains,
                    );
                } else {
                    explicit_login = personal_login_id(&parsed.cookies);
                    let domains =
                        target_cookie_domains(&self.weibo_base_url, &self.search_base_url);
                    let pairs = parsed
                        .cookies
                        .into_iter()
                        .filter(|c| !is_sso_renewal_cookie(c))
                        .map(|c| (c.name, c.value))
                        .collect::<Vec<_>>();
                    apply_cookie_pairs_to_jar(&cookie_jar, &pairs, &domains, None);
                }
                WeiboSessionMode::PersonalCookie
            }
        } else {
            WeiboSessionMode::Disabled
        };

        if self.require_personal_cookie && session_mode != WeiboSessionMode::PersonalCookie {
            return Err(WeiboError::login_required(FOLLOW_LOGIN_REQUIRED_MSG));
        }

        let client = WeiboClient {
            http,
            cookie_jar,
            app_home,
            visitor_cache_path,
            session_mode,
            keyring_session,
            explicit_login,
            request_timeout: self.request_timeout,
            connect_timeout,
            visitor_remint_cooldown: self.visitor_remint_cooldown,
            sso_renew_cooldown: self.sso_renew_cooldown,
            sso_transient_cooldown: self.sso_transient_cooldown,
            throttle_gate: ApiThrottleGate::new(
                self.throttle_cooldown_base,
                self.throttle_cooldown_max,
            ),
            stop_event: self.stop_event,
            weibo_base_url: self.weibo_base_url,
            search_base_url: self.search_base_url,
            visitor_urls: self.visitor_urls,
            #[cfg(test)]
            test_sso_login_url: self.test_sso_login_url,
            #[cfg(test)]
            test_after_sso_persist_hook: self.test_after_sso_persist_hook,
            #[cfg(test)]
            test_before_sso_retry_hook: self.test_before_sso_retry_hook,
            visitor_state: Mutex::new(VisitorState::default()),
            sso_attempt_seq: AtomicU64::new(0),
            sso_state: Mutex::new(SsoRefreshState::default()),
            sso_cookies: Mutex::new(sso_cookies),
            uid_probe_attempted: AtomicBool::new(false),
            session_superseded: AtomicBool::new(false),
        };

        if session_mode == WeiboSessionMode::Visitor {
            client.init_visitor_session()?;
        }

        Ok(client)
    }
}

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
    connect_timeout: Duration,
    visitor_remint_cooldown: Duration,
    sso_renew_cooldown: Duration,
    sso_transient_cooldown: Duration,
    throttle_gate: ApiThrottleGate,
    stop_event: Option<StopEvent>,
    weibo_base_url: String,
    search_base_url: String,
    visitor_urls: Vec<String>,
    #[cfg(test)]
    test_sso_login_url: Option<String>,
    #[cfg(test)]
    test_after_sso_persist_hook: Option<TestHook>,
    #[cfg(test)]
    test_before_sso_retry_hook: Option<TestHook>,
    visitor_state: Mutex<VisitorState>,
    sso_attempt_seq: AtomicU64,
    sso_state: Mutex<SsoRefreshState>,
    /// Renewal-only credentials (`.login.sina.com.cn`, `.sina.com.cn`, and `.weibo.com`
    /// `SCF`/`ALF`) isolated from the normal Weibo request cookie jar.
    sso_cookies: Mutex<Vec<StorageCookie>>,
    uid_probe_attempted: AtomicBool,
    session_superseded: AtomicBool,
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

    fn init_visitor_session(&self) -> Result<(), WeiboError> {
        if let Some(cached) = load_visitor_cache(&self.visitor_cache_path) {
            let domains = target_cookie_domains(&self.weibo_base_url, &self.search_base_url);
            let pairs = [
                ("SUB".to_owned(), cached.sub),
                ("SUBP".to_owned(), cached.subp),
            ];
            apply_cookie_pairs_to_jar(&self.cookie_jar, &pairs, &domains, Some(cached.expires_at));
            let mut state = w2g_core::lock_mutex(&self.visitor_state);
            state.generation = 1;
            state.last_mint_at = None;
            return Ok(());
        }

        let mut state = w2g_core::lock_mutex(&self.visitor_state);
        self.mint_and_persist_visitor_unlocked()?;
        state.generation = 1;
        state.last_mint_at = Some(Instant::now());
        Ok(())
    }

    fn mint_and_persist_visitor_unlocked(&self) -> Result<(), WeiboError> {
        let mut last_err: Option<WeiboError> = None;
        let mint_timeout = self.request_timeout.min(Duration::from_secs(10));

        for url in &self.visitor_urls {
            let send_res = self
                .http
                .post(url)
                .timeout(mint_timeout)
                .header(REFERER, HeaderValue::from_static(VISITOR_REFERER))
                .header(ACCEPT, HeaderValue::from_static("*/*"))
                .form(&[
                    ("cb", "visitor_gray_callback"),
                    ("tid", ""),
                    ("from", "weibo"),
                ])
                .send();

            let mut resp = match send_res {
                Ok(r) => r,
                Err(e) => {
                    last_err = Some(WeiboError::transport(
                        format!("genvisitor2 ({url}) failed: {}", format_error_chain(&e)),
                        e,
                    ));
                    continue;
                }
            };

            let status = resp.status();
            if !status.is_success() {
                last_err = Some(WeiboError::network_with(
                    format!("genvisitor2 ({url}) returned HTTP {}", status.as_u16()),
                    extract_retry_after_from_headers(resp.headers()),
                    Some(status.as_u16()),
                ));
                continue;
            }

            let body = match read_capped_text(&mut resp, &format!("genvisitor2 ({url})")) {
                Ok(text) => text,
                Err(e) => {
                    last_err = Some(e);
                    continue;
                }
            };

            match parse_visitor_jsonp(&body) {
                Ok(tokens) => {
                    let now_epoch = current_epoch_seconds();
                    let expires_at = now_epoch + VISITOR_CACHE_TTL_SECS;
                    let domains =
                        target_cookie_domains(&self.weibo_base_url, &self.search_base_url);
                    let pairs = [
                        ("SUB".to_owned(), tokens.sub.clone()),
                        ("SUBP".to_owned(), tokens.subp.clone()),
                    ];
                    apply_cookie_pairs_to_jar(&self.cookie_jar, &pairs, &domains, Some(expires_at));
                    let cache = VisitorCookieCache {
                        sub: tokens.sub,
                        subp: tokens.subp,
                        tid: tokens.tid,
                        minted_at: now_epoch,
                        expires_at,
                    };
                    if let Err(err) = save_visitor_cache(&self.visitor_cache_path, &cache) {
                        log_debug(
                            "weibo.session",
                            Some("visitor_cache_write_failed"),
                            &[],
                            &format!(
                                "Could not write visitor cache {}: {err}",
                                self.visitor_cache_path.display()
                            ),
                        );
                    }
                    log_debug(
                        "weibo.session",
                        Some("visitor_cookie_minted"),
                        &[],
                        "Minted Sina Visitor SUB/SUBP cookies.",
                    );
                    return Ok(());
                }
                Err(err) => {
                    last_err = Some(err);
                }
            }
        }

        Err(last_err.unwrap_or_else(|| {
            WeiboError::network("No Sina Visitor genvisitor2 endpoints configured")
        }))
    }

    pub(crate) fn login_id(&self) -> Option<LoginId> {
        self.explicit_login
            .or_else(|| self.keyring_session.as_ref()?.login_id())
    }

    pub(crate) fn try_bind_account_uid_once(&self) {
        if self.session_superseded.load(Ordering::Acquire) {
            return;
        }
        let Some(session) = &self.keyring_session else {
            return;
        };
        if session.account_uid().is_some() {
            return;
        }
        let has_sso = has_sina_sso_renewal_at(
            &w2g_core::lock_mutex(&self.sso_cookies),
            current_epoch_seconds(),
        );
        if !has_sso || self.uid_probe_attempted.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Err(err) = self.wait_for_request() {
            if !err.is_login_required() {
                self.uid_probe_attempted.store(false, Ordering::Release);
            }
            return;
        }
        let url = format!("{}/", self.weibo_base_url);
        let Ok(parsed_url) = url::Url::parse(&url) else {
            return;
        };
        // Use a redirect-disabled client with a read-only Cookie snapshot so a login/visitor 302
        // is rejected outright without following redirects or mutating the active `cookie_jar`.
        let Ok(probe_client) = Client::builder()
            .redirect(Policy::none())
            .connect_timeout(self.connect_timeout)
            .timeout(self.request_timeout)
            .build()
        else {
            self.uid_probe_attempted.store(false, Ordering::Release);
            return;
        };
        let mut req = probe_client
            .get(parsed_url.clone())
            .header(USER_AGENT, HeaderValue::from_static(DESKTOP_USER_AGENT))
            .header(ACCEPT, HTML_ACCEPT_VALUE)
            .header(REFERER, url.as_str());
        if let Some(cookie_hdr) = self.cookie_jar.cookies(&parsed_url) {
            req = req.header(COOKIE, cookie_hdr);
        }
        let probe = req
            .send()
            .map_err(|e| {
                let clean = e.without_url();
                WeiboError::transport(
                    format!("desktop config account binding request failed: {clean}"),
                    clean,
                )
            })
            .and_then(|mut resp| {
                self.observe_response_throttle(&resp, "desktop config account binding");
                if resp.status().is_redirection() {
                    return Err(WeiboError::login_required(
                        "Weibo desktop home redirected during account verification",
                    ));
                }
                handle_response(&mut resp, "desktop config account binding")
            });
        match probe {
            Ok(body) => {
                if let Some(uid) = parse_desktop_config_account_uid(&body) {
                    session.record_verified_account_uid(&uid);
                }
            }
            Err(err) if !err.is_login_required() => {
                // Allow a later personal request to retry account binding after transient failures.
                self.uid_probe_attempted.store(false, Ordering::Release);
            }
            Err(_) => {}
        }
    }

    fn verified_account_uid(&self) -> Option<String> {
        self.keyring_session.as_ref()?.account_uid()
    }

    fn stale_credential_error() -> WeiboError {
        WeiboError::login_required("Weibo credential changed during session renewal")
    }

    fn invalidate_superseded_session(&self) {
        self.session_superseded.store(true, Ordering::Release);
        self.cookie_jar.clear();
        w2g_core::lock_mutex(&self.sso_cookies).clear();
    }

    fn confirm_backing_credential_before_retry(&self) -> Result<(), WeiboError> {
        if self.session_superseded.load(Ordering::Acquire) {
            return Err(Self::stale_credential_error());
        }
        let Some(session) = &self.keyring_session else {
            return Ok(());
        };
        if session.is_backing_credential_current()? {
            return Ok(());
        }
        let mut state = w2g_core::lock_mutex(&self.sso_state);
        self.sso_attempt_seq.fetch_add(1, Ordering::AcqRel);
        state.attempt_at = Some(Instant::now());
        state.outcome = Some(SsoAttemptOutcome::StaleCredential);
        self.invalidate_superseded_session();
        drop(state);
        Err(Self::stale_credential_error())
    }

    fn with_cookie_hint(login: Option<LoginId>, mut err: WeiboError) -> WeiboError {
        if let Some(id) = login
            && let WeiboError::LoginRequired { message, .. } = &mut err
        {
            id.set_rejected(true);
            message.push_str(". ");
            message.push_str(EXPIRED_HINT);
        }
        err
    }

    fn renew_personal_sso_unlocked(&self) -> Result<SsoRenewAction, WeiboError> {
        let Some(expected_uid) = self.verified_account_uid() else {
            return Err(WeiboError::login_required(
                "Cannot renew Weibo session without a verified account identity",
            ));
        };
        if let Some(session) = &self.keyring_session
            && !session.is_backing_credential_current()?
        {
            self.invalidate_superseded_session();
            return Ok(SsoRenewAction::StaleCredential);
        }
        let sso_snapshot = w2g_core::lock_mutex(&self.sso_cookies).clone();
        #[cfg(test)]
        let test_endpoints =
            self.test_sso_login_url
                .as_ref()
                .map(|sso_login_url| TestSsoEndpoints {
                    weibo_base_url: self.weibo_base_url.clone(),
                    sso_login_url: sso_login_url.clone(),
                });
        let renewed = renew_personal_sso(
            &sso_snapshot,
            &expected_uid,
            self.request_timeout,
            self.connect_timeout,
            self.stop_event.as_ref(),
            #[cfg(test)]
            test_endpoints.as_ref(),
        )?;

        // Confirm persistence (and that the saved login was not cleared or replaced in flight)
        // BEFORE mutating the active cookie jar or retrying the failed request.
        if let Some(session) = &self.keyring_session {
            match session.record_sso_renewal(&renewed.persistent_cookies, &renewed.account_uid) {
                SsoPersistOutcome::Persisted | SsoPersistOutcome::InMemoryOnly => {}
                SsoPersistOutcome::StaleCredential => {
                    self.invalidate_superseded_session();
                    return Ok(SsoRenewAction::StaleCredential);
                }
                SsoPersistOutcome::Failed => {
                    return Err(WeiboError::network(
                        "Could not confirm OS keyring persistence for renewed Weibo session",
                    ));
                }
            }
        }

        #[cfg(test)]
        if let Some(hook) = &self.test_after_sso_persist_hook {
            (hook.0)();
        }

        // Re-verify the backing keyring entry AFTER persistence and BEFORE adopting the renewed
        // session into memory so a concurrent Clear or Replace in that window invalidates it.
        if let Some(session) = &self.keyring_session
            && !session.is_backing_credential_current()?
        {
            self.invalidate_superseded_session();
            return Ok(SsoRenewAction::StaleCredential);
        }

        for cookie in renewed.runtime_jar_cookies {
            self.cookie_jar.set_cookie(cookie);
        }
        *w2g_core::lock_mutex(&self.sso_cookies) = renewed.sso_cookies;
        Ok(SsoRenewAction::Renewed)
    }

    fn coordinate_sso_renewal(&self, seq_before: u64) -> SsoExecutionPlan {
        let mut state = w2g_core::lock_mutex(&self.sso_state);
        if self.sso_attempt_seq.load(Ordering::Acquire) > seq_before {
            return match state.outcome.as_ref() {
                Some(SsoAttemptOutcome::Renewed) => match self
                    .keyring_session
                    .as_ref()
                    .map_or(Ok(true), KeyringSession::is_backing_credential_current)
                {
                    Ok(true) => SsoExecutionPlan::Retry,
                    Ok(false) => {
                        state.outcome = Some(SsoAttemptOutcome::StaleCredential);
                        self.invalidate_superseded_session();
                        SsoExecutionPlan::ReturnErr(WeiboError::login_required(
                            "Weibo credential changed during session renewal",
                        ))
                    }
                    Err(err) => SsoExecutionPlan::ReturnErr(err),
                },
                Some(SsoAttemptOutcome::StaleCredential) => SsoExecutionPlan::ReturnErr(
                    WeiboError::login_required("Weibo credential changed during session renewal"),
                ),
                Some(SsoAttemptOutcome::TransientFailure(err)) => {
                    SsoExecutionPlan::ReturnErr(err.clone())
                }
                Some(SsoAttemptOutcome::AuthRejected) | None => SsoExecutionPlan::RejectLogin,
            };
        }
        if matches!(state.outcome, Some(SsoAttemptOutcome::StaleCredential)) {
            return SsoExecutionPlan::ReturnErr(WeiboError::login_required(
                "Weibo credential changed during session renewal",
            ));
        }
        if let Some(SsoAttemptOutcome::TransientFailure(err)) = state.outcome.as_ref()
            && state
                .transient_at
                .is_some_and(|t| t.elapsed() < self.sso_transient_cooldown)
        {
            return SsoExecutionPlan::ReturnErr(err.clone());
        }
        if matches!(
            state.outcome,
            Some(SsoAttemptOutcome::Renewed | SsoAttemptOutcome::AuthRejected)
        ) && state
            .attempt_at
            .is_some_and(|t| t.elapsed() < self.sso_renew_cooldown)
        {
            return SsoExecutionPlan::RejectLogin;
        }

        match self.renew_personal_sso_unlocked() {
            Ok(SsoRenewAction::Renewed) => {
                self.sso_attempt_seq.fetch_add(1, Ordering::AcqRel);
                state.attempt_at = Some(Instant::now());
                state.outcome = Some(SsoAttemptOutcome::Renewed);
                SsoExecutionPlan::Retry
            }
            Ok(SsoRenewAction::StaleCredential) => {
                self.sso_attempt_seq.fetch_add(1, Ordering::AcqRel);
                state.attempt_at = Some(Instant::now());
                state.outcome = Some(SsoAttemptOutcome::StaleCredential);
                SsoExecutionPlan::ReturnErr(WeiboError::login_required(
                    "Weibo credential changed during session renewal",
                ))
            }
            Err(err) if err.is_aborted() => SsoExecutionPlan::ReturnErr(err),
            Err(err) => {
                let summary = w2g_core::logging::compact_error_text(&err.to_string());
                log_warn(
                    "weibo.session",
                    Some("personal_sso_renew_failed"),
                    &[],
                    &format!("Silent Sina SSO renewal failed: {summary}"),
                );
                self.sso_attempt_seq.fetch_add(1, Ordering::AcqRel);
                if err.is_login_required() {
                    state.attempt_at = Some(Instant::now());
                    state.outcome = Some(SsoAttemptOutcome::AuthRejected);
                    SsoExecutionPlan::RejectLogin
                } else {
                    state.transient_at = Some(Instant::now());
                    state.outcome = Some(SsoAttemptOutcome::TransientFailure(err.clone()));
                    SsoExecutionPlan::ReturnErr(err)
                }
            }
        }
    }

    fn execute_personal_request<T>(
        &self,
        mut op: impl FnMut() -> Result<T, WeiboError>,
    ) -> Result<T, WeiboError> {
        if self.session_superseded.load(Ordering::Acquire) {
            return Err(Self::stale_credential_error());
        }
        let seq_before = self.sso_attempt_seq.load(Ordering::Acquire);
        let login_before = self.login_id();
        let first_err = match op() {
            Ok(val) => {
                self.try_bind_account_uid_once();
                return Ok(val);
            }
            Err(err) if err.is_login_required() => err,
            Err(err) => return Err(err),
        };
        if self.session_superseded.load(Ordering::Acquire) {
            return Err(Self::stale_credential_error());
        }

        let verified_uid = self.verified_account_uid();
        let eligible = {
            let sso_cookies = w2g_core::lock_mutex(&self.sso_cookies);
            if can_attempt_sso_renewal(&sso_cookies, verified_uid.as_deref()) {
                true
            } else {
                if verified_uid.is_none()
                    && has_sina_sso_renewal_at(&sso_cookies, current_epoch_seconds())
                {
                    log_warn(
                        "weibo.session",
                        Some("personal_sso_unverified_account"),
                        &[],
                        "Skipping silent Sina SSO renewal because the current Weibo account identity has not been verified.",
                    );
                }
                false
            }
        };
        if !eligible {
            if self.session_superseded.load(Ordering::Acquire) {
                return Err(Self::stale_credential_error());
            }
            return Err(Self::with_cookie_hint(login_before, first_err));
        }

        match self.coordinate_sso_renewal(seq_before) {
            SsoExecutionPlan::Retry => {
                #[cfg(test)]
                if let Some(hook) = &self.test_before_sso_retry_hook {
                    (hook.0)();
                }
                self.confirm_backing_credential_before_retry()?;
                match op() {
                    Ok(val) => {
                        if let Some(id) = login_before {
                            id.set_rejected(false);
                        }
                        if let Some(id) = self.login_id() {
                            id.set_rejected(false);
                        }
                        Ok(val)
                    }
                    Err(err) => {
                        if self.session_superseded.load(Ordering::Acquire) {
                            return Err(Self::stale_credential_error());
                        }
                        Err(Self::with_cookie_hint(self.login_id(), err))
                    }
                }
            }
            SsoExecutionPlan::ReturnErr(err) => Err(err),
            SsoExecutionPlan::RejectLogin => {
                if self.session_superseded.load(Ordering::Acquire) {
                    return Err(Self::stale_credential_error());
                }
                Err(Self::with_cookie_hint(login_before, first_err))
            }
        }
    }

    fn execute_visitor_request<T>(
        &self,
        mut op: impl FnMut() -> Result<T, WeiboError>,
    ) -> Result<T, WeiboError> {
        if self.session_mode == WeiboSessionMode::PersonalCookie {
            return self.execute_personal_request(op);
        }
        if self.session_mode != WeiboSessionMode::Visitor {
            let login = self.login_id();
            return op().map_err(|err| Self::with_cookie_hint(login, err));
        }

        let gen_before = w2g_core::lock_mutex(&self.visitor_state).generation;
        let first_err = match op() {
            Ok(val) => return Ok(val),
            Err(err) if err.is_login_required() => err,
            Err(err) => return Err(err),
        };

        let should_retry = {
            let mut state = w2g_core::lock_mutex(&self.visitor_state);
            if state.generation > gen_before {
                true
            } else if state
                .last_mint_at
                .is_none_or(|t| t.elapsed() >= self.visitor_remint_cooldown)
            {
                self.mint_and_persist_visitor_unlocked()?;
                state.generation += 1;
                state.last_mint_at = Some(Instant::now());
                true
            } else {
                false
            }
        };

        if !should_retry {
            return Err(degrade_visitor_login_error(&first_err));
        }

        match op() {
            Ok(val) => Ok(val),
            Err(err) if err.is_login_required() => Err(degrade_visitor_login_error(&err)),
            Err(err) => Err(err),
        }
    }

    pub(crate) fn get_json(
        &self,
        url: &str,
        query: &[(&str, &str)],
        referer: Option<&str>,
        endpoint: &str,
    ) -> Result<Value, WeiboError> {
        self.execute_visitor_request(|| {
            let resp = self.send_get_with_headers(url, query, referer, None, None, endpoint)?;
            self.json_response(resp, endpoint)
        })
    }

    pub(crate) fn get_json_with_xsrf(
        &self,
        url: &str,
        query: &[(&str, &str)],
        referer: Option<&str>,
        endpoint: &str,
    ) -> Result<Value, WeiboError> {
        self.execute_visitor_request(|| {
            let mut headers = HeaderMap::new();
            if let Some(tok) = self.desktop_xsrf_token()
                && let Ok(val) = HeaderValue::from_str(&tok)
            {
                headers.insert("X-XSRF-TOKEN", val);
            }
            let extra = (!headers.is_empty()).then_some(&headers);
            let resp = self.send_get_with_headers(url, query, referer, None, extra, endpoint)?;
            self.json_response(resp, endpoint)
        })
    }

    fn json_response(&self, mut resp: Response, endpoint: &str) -> Result<Value, WeiboError> {
        let body = handle_response(&mut resp, endpoint)?;
        let payload = decode_json_body(&body, endpoint)?;
        if let Some(session) = &self.keyring_session {
            session.record(&self.cookie_jar, resp.url(), resp.headers(), &payload);
        }
        Ok(payload)
    }

    fn wait_for_request(&self) -> Result<(), WeiboError> {
        self.throttle_gate
            .wait_if_throttled(self.stop_event.as_ref())?;
        if self.keyring_session.is_some()
            && self
                .cookie_jar
                .store_guard()
                .get("weibo.com", "/", "SUB")
                .is_none_or(|c| c.value().is_empty())
        {
            return Err(WeiboError::login_required(
                "Weibo session cookie expired or was removed",
            ));
        }
        Ok(())
    }

    fn observe_response_throttle(&self, resp: &Response, endpoint: &str) {
        let status = resp.status();
        if status.as_u16() == 418 || status.as_u16() == 429 {
            let retry_after = extract_retry_after_from_headers(resp.headers());
            if let Some(cooldown_s) = self.throttle_gate.record_throttle(retry_after) {
                log_warn(
                    "weibo.client",
                    Some("api_throttle_cooldown"),
                    &[
                        (
                            "http_status",
                            LogFieldValue::from(i64::from(status.as_u16())),
                        ),
                        ("cooldown_s", LogFieldValue::Float(cooldown_s)),
                        ("endpoint", LogFieldValue::from(endpoint)),
                    ],
                    &format!(
                        "Weibo returned HTTP {} on {endpoint}; pausing shared Weibo API requests for {cooldown_s:.1}s.",
                        status.as_u16()
                    ),
                );
            }
        } else if status.is_success() {
            self.throttle_gate.record_success();
        }
    }

    fn send_get_with_headers(
        &self,
        url: &str,
        query: &[(&str, &str)],
        referer: Option<&str>,
        accept: Option<HeaderValue>,
        extra_headers: Option<&HeaderMap>,
        endpoint: &str,
    ) -> Result<Response, WeiboError> {
        self.wait_for_request()?;
        let mut req = self.http.get(url).query(query);
        if let Some(ref_str) = referer
            && let Ok(val) = HeaderValue::from_str(ref_str)
        {
            req = req.header(REFERER, val);
        }
        if let Some(acc) = accept {
            req = req.header(ACCEPT, acc);
        }
        if let Some(hdrs) = extra_headers {
            req = req.headers(hdrs.clone());
        }
        let resp = req.send().map_err(|e| {
            let msg = format!("{endpoint} request failed: {}", format_error_chain(&e));
            WeiboError::transport(msg, e)
        })?;

        self.observe_response_throttle(&resp, endpoint);
        Ok(resp)
    }

    pub(crate) fn warmup_desktop_home(&self) -> Result<(), WeiboError> {
        let home_url = format!("{}/", self.weibo_base_url);
        self.get_html(&home_url, &[], "desktop home warmup")?;
        Ok(())
    }

    pub(crate) fn post_json_with_headers<T: Serialize + ?Sized>(
        &self,
        url: &str,
        json_body: &T,
        headers: HeaderMap,
        endpoint: &str,
    ) -> Result<Value, WeiboError> {
        if self.session_superseded.load(Ordering::Acquire) {
            return Err(Self::stale_credential_error());
        }
        let login = self.login_id();
        self.wait_for_request().map_err(|err| {
            if self.session_superseded.load(Ordering::Acquire) {
                Self::stale_credential_error()
            } else {
                Self::with_cookie_hint(login, err)
            }
        })?;
        let resp = self
            .http
            .post(url)
            .headers(headers)
            .json(json_body)
            .send()
            .map_err(|e| {
                let msg = format!("{endpoint} request failed: {}", format_error_chain(&e));
                WeiboError::transport(msg, e)
            })?;
        self.observe_response_throttle(&resp, endpoint);
        self.json_response(resp, endpoint).map_err(|err| {
            if self.session_superseded.load(Ordering::Acquire) {
                Self::stale_credential_error()
            } else {
                Self::with_cookie_hint(login, err)
            }
        })
    }

    fn get_html(
        &self,
        url: &str,
        query: &[(&str, &str)],
        endpoint: &str,
    ) -> Result<String, WeiboError> {
        self.execute_visitor_request(|| {
            let mut resp = self.send_get_with_headers(
                url,
                query,
                None,
                Some(HTML_ACCEPT_VALUE),
                None,
                endpoint,
            )?;
            let body = handle_response(&mut resp, endpoint)?;
            let final_url = resp.url().as_str();
            if LOGIN_REDIRECT_MARKERS.iter().any(|m| final_url.contains(m))
                || VISITOR_HTML_MARKERS.iter().any(|m| body.contains(m))
            {
                return Err(WeiboError::login_required(format!(
                    "Weibo login or visitor session required ({endpoint})"
                )));
            }
            Ok(body)
        })
    }

    /// Fetch one page of an account's desktop image wall (`ajax/profile/getImageWall`).
    ///
    /// Normalizes `since_id` and returned `since_id` (`None`/`0`/`"0"`/`""` -> `None`)
    /// and rejects non-advancing cursors.
    pub fn get_image_wall(
        &self,
        uid: &str,
        since_id: Option<&str>,
    ) -> Result<ImageWallPage, WeiboError> {
        let norm_since = normalize_cursor_str(since_id);
        let since_param = norm_since.as_deref().unwrap_or("0");
        let url = format!("{}/ajax/profile/getImageWall", self.weibo_base_url);
        let referer = user_profile_referer(uid);
        let endpoint = format!("image wall (uid={uid})");

        let payload = self.get_json(
            &url,
            &[("uid", uid), ("sinceid", since_param)],
            Some(&referer),
            &endpoint,
        )?;
        parse_image_wall_response(uid, norm_since.as_deref(), &payload)
    }

    /// Fetch and parse one post by numeric `mid` or base62 `mblogid`.
    pub fn get_post_detail(&self, post_id: &str) -> Result<Post, WeiboError> {
        let url = format!("{}/ajax/statuses/show", self.weibo_base_url);
        let endpoint = format!("post detail (id={post_id})");
        let payload = self.get_json(
            &url,
            &[("id", post_id), ("isGetLongText", "true")],
            None,
            &endpoint,
        )?;
        let ok = payload.get("ok").and_then(Value::as_i64);
        if ok != Some(1) {
            let message = format!("Post {post_id} unavailable (ok={:?})", payload.get("ok"));
            return Err(if is_permanent_unavailable_payload(&payload) {
                WeiboError::parse(message)
            } else {
                WeiboError::network(message)
            });
        }
        parse_post(&payload)
    }

    /// Look up one Weibo account profile by numeric UID (`ajax/profile/info`).
    pub fn get_user_by_uid(&self, uid: &str) -> Result<User, WeiboError> {
        let url = format!("{}/ajax/profile/info", self.weibo_base_url);
        let referer = user_profile_referer(uid);
        let endpoint = format!("user profile (uid={uid})");
        let payload = self.get_json(&url, &[("uid", uid)], Some(&referer), &endpoint)?;

        let ok = payload.get("ok").and_then(Value::as_i64);
        let abnormal = payload
            .get("abnormal")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if abnormal {
            return Err(WeiboError::user_not_found(format!(
                "Weibo user {uid} not found"
            )));
        }
        if ok != Some(1) {
            return Err(if is_permanent_unavailable_payload(&payload) {
                WeiboError::user_not_found(format!("Weibo user {uid} not found"))
            } else {
                WeiboError::network(format!(
                    "Weibo user {uid} lookup failed (ok={:?})",
                    payload.get("ok")
                ))
            });
        }
        let Some(user_info) = payload.get("data").and_then(|d| d.get("user")) else {
            return Err(WeiboError::user_not_found(format!(
                "Weibo user {uid} not found"
            )));
        };
        let has_id = user_info.as_object().is_some_and(|u| {
            u.get("id")
                .is_some_and(|v| !v.is_null() && v.as_str() != Some(""))
                || u.get("idstr")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.is_empty())
        });
        if !has_id {
            return Err(WeiboError::user_not_found(format!(
                "Weibo user {uid} not found"
            )));
        }
        Ok(parse_user(user_info))
    }

    /// Search Weibo accounts via `ajax/side/search` and `s.weibo.com/user` HTML.
    ///
    /// When `org_only` is `true`, restricts search to Blue-V organization accounts (`auth=org_vip`).
    pub fn search_users(&self, query: &str, org_only: bool) -> Result<Vec<User>, WeiboError> {
        let html_url = format!("{}/user", self.search_base_url);
        if org_only {
            let endpoint = format!("org user search page (query={query:?})");
            let html = self.get_html(
                &html_url,
                &[("q", query), ("auth", "org_vip"), ("Refer", "weibo_user")],
                &endpoint,
            )?;
            return Ok(parse_user_search_html(&html));
        }

        let side_url = format!("{}/ajax/side/search", self.weibo_base_url);
        let side_endpoint = format!("user search (query={query:?})");
        let side_users = match self.get_json(&side_url, &[("q", query)], None, &side_endpoint) {
            Ok(payload) if payload.get("ok").and_then(Value::as_i64) == Some(1) => {
                parse_user_search(&payload)
            }
            Err(err @ (WeiboError::LoginRequired { .. } | WeiboError::Aborted { .. })) => {
                return Err(err);
            }
            Ok(_) | Err(_) => Vec::new(),
        };

        let html_endpoint = format!("user search page (query={query:?})");
        let html = match self.get_html(
            &html_url,
            &[("q", query), ("Refer", "weibo_user")],
            &html_endpoint,
        ) {
            Ok(body) => body,
            Err(err @ (WeiboError::LoginRequired { .. } | WeiboError::Aborted { .. })) => {
                return Err(err);
            }
            Err(err) => {
                if !side_users.is_empty() {
                    return Ok(side_users);
                }
                return Err(err);
            }
        };

        let mut merged = Vec::new();
        let mut seen_ids = HashSet::new();
        for user in side_users.into_iter().chain(parse_user_search_html(&html)) {
            if !user.id.is_empty() && seen_ids.insert(user.id.clone()) {
                merged.push(user);
            }
        }
        Ok(merged)
    }

    /// Fetch one page of an account's own posts matching `keyword` (`ajax/statuses/search`).
    ///
    /// The keyword filter runs server-side; returns the page's posts plus the
    /// server-reported total match count for `keyword`.
    pub fn search_user_posts_page(
        &self,
        uid: &str,
        keyword: &str,
        page: usize,
    ) -> Result<(Vec<Post>, usize), WeiboError> {
        let url = format!("{}/ajax/statuses/search", self.weibo_base_url);
        let referer = user_profile_referer(uid);
        let endpoint = format!("post search (uid={uid}, q={keyword:?}, page={page})");
        let page_str = page.to_string();
        let payload = self.get_json(
            &url,
            &[("uid", uid), ("q", keyword), ("page", &page_str)],
            Some(&referer),
            &endpoint,
        )?;
        if payload.get("ok").and_then(Value::as_i64) != Some(1) {
            return Err(WeiboError::network(format!(
                "Post search failed (ok={:?})",
                payload.get("ok")
            )));
        }
        let posts: Vec<Post> = payload
            .get("statuses")
            .and_then(Value::as_array)
            .map_or_default(|items| {
                items
                    .iter()
                    .filter_map(|item| parse_post(item).ok())
                    .collect()
            });
        let total = payload
            .get("total_number")
            .and_then(Value::as_u64)
            .map(|v| usize::try_from(v).unwrap_or(usize::MAX))
            .filter(|t| *t > 0)
            .unwrap_or(posts.len());
        Ok((posts, total))
    }
}

/// Read a response body with a hard size cap instead of unbounded `text()`.
pub(crate) fn read_capped_text(resp: &mut Response, endpoint: &str) -> Result<String, WeiboError> {
    let mut buf = Vec::new();
    resp.by_ref()
        .take((MAX_WEIBO_TEXT_BYTES as u64) + 1)
        .read_to_end(&mut buf)
        .map_err(|e| {
            WeiboError::transport(format!("{endpoint} failed reading response body: {e}"), e)
        })?;
    if buf.len() > MAX_WEIBO_TEXT_BYTES {
        return Err(WeiboError::network(format!(
            "{endpoint} response exceeds {MAX_WEIBO_TEXT_BYTES}-byte cap"
        )));
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

pub(crate) fn handle_response(resp: &mut Response, endpoint: &str) -> Result<String, WeiboError> {
    let status = resp.status();
    let retry_after = extract_retry_after_from_headers(resp.headers());

    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Err(WeiboError::login_required(format!(
            "Weibo login required (HTTP {}) on {endpoint}",
            status.as_u16()
        )));
    }
    if !status.is_success() {
        let kind = if status.is_client_error() {
            "Client"
        } else {
            "Server"
        };
        return Err(WeiboError::network_with(
            format!(
                "{endpoint} request failed: {} {kind} Error",
                status.as_u16()
            ),
            retry_after,
            Some(status.as_u16()),
        ));
    }

    read_capped_text(resp, endpoint)
}

pub(crate) fn decode_json_body(body: &str, endpoint: &str) -> Result<Value, WeiboError> {
    let payload: Value = if let Ok(val) = serde_json::from_str(body) {
        val
    } else {
        if VISITOR_HTML_MARKERS.iter().any(|m| body.contains(m)) {
            return Err(WeiboError::login_required(format!(
                "Weibo login or visitor session required ({endpoint})"
            )));
        }
        return Err(WeiboError::network(format!(
            "{endpoint} returned non-JSON response"
        )));
    };

    let Some(obj) = payload.as_object() else {
        return Err(WeiboError::network(format!(
            "{endpoint} returned non-object JSON payload"
        )));
    };

    let ok = obj.get("ok").and_then(Value::as_i64);
    let redirect_url = obj.get("url").and_then(|v| v.as_str()).unwrap_or("");
    let msg_text = first_json_str(obj, &["msg", "message"])
        .unwrap_or("")
        .to_ascii_lowercase();

    let is_unauthorized = ok == Some(UNAUTHORIZED_OK);
    let has_login_redirect = LOGIN_REDIRECT_MARKERS
        .iter()
        .any(|m| redirect_url.contains(m));
    let has_zero_login_msg =
        ok == Some(0) && LOGIN_MSG_MARKERS.iter().any(|m| msg_text.contains(m));

    if is_unauthorized || has_login_redirect || has_zero_login_msg {
        return Err(WeiboError::login_required(format!(
            "Weibo login or captcha required (ok: {}) on {endpoint}",
            ok.map_or_else(|| "None".to_owned(), |v| v.to_string())
        )));
    }

    Ok(payload)
}

/// Return `true` when a Weibo payload explicitly reports the post or account as gone.
///
/// Only explicit deleted/missing/inaccessible indicators count; generic `ok: 0`
/// failures (rate limit, busy, empty payload) stay retryable.
fn is_permanent_unavailable_payload(payload: &Value) -> bool {
    const PERMANENT_ERROR_CODES: [i64; 3] = [20101, 20112, 20120];
    const PERMANENT_MESSAGE_MARKERS: [&str; 6] =
        ["不存在", "已删除", "不可见", "无权", "deleted", "not exist"];
    let error_code = payload.get("error_code").and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
    });
    if error_code.is_some_and(|code| PERMANENT_ERROR_CODES.contains(&code)) {
        return true;
    }
    ["msg", "message"].iter().any(|key| {
        let message = payload
            .get(*key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        PERMANENT_MESSAGE_MARKERS
            .iter()
            .any(|marker| message.contains(marker))
    })
}
