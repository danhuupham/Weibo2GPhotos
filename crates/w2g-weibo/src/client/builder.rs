use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::blocking::Client;
use reqwest::header::{ACCEPT, HeaderMap, HeaderValue, REFERER, USER_AGENT};
use reqwest::redirect::Policy;
use w2g_core::credentials::{
    CredentialSource, CredentialStore, ResolvedCredential, default_credential_store,
};
use w2g_core::shutdown::StopEvent;
use w2g_core::sina_cdn::DESKTOP_USER_AGENT;

use super::renewal::PersonalRecoveryState;
use super::request::format_error_chain;
use super::throttle::ApiThrottleGate;
use super::visitor::VisitorState;
use super::{
    DEFAULT_API_THROTTLE_COOLDOWN_BASE, DEFAULT_API_THROTTLE_COOLDOWN_MAX, DEFAULT_SEARCH_BASE_URL,
    DEFAULT_VISITOR_REMINT_COOLDOWN, DEFAULT_WEIBO_BASE_URL, FOLLOW_LOGIN_REQUIRED_MSG,
    WeiboClient,
};
use crate::friendship::FOLLOW_CREATE_PATH;
use crate::models::WeiboError;
use crate::personal_session::{KeyringSession, personal_login_id};
use crate::session::{
    DEFAULT_VISITOR_GEN_URLS, WeiboCookieJar, WeiboSessionMode, apply_cookie_pairs_to_jar,
    personal_cookies, resolve_visitor_cache_path, resolve_weibo_credential, target_cookie_domains,
};

// hyper-util divides connect_timeout across resolved addresses per IP family (t / addrs.len());
// 10s gives 5s/IP for 2 records and 2s/IP for 5-record ALB responses within the 15s request timeout.
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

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
    throttle_cooldown_base: Duration,
    throttle_cooldown_max: Duration,
    stop_event: Option<StopEvent>,
    weibo_base_url: String,
    search_base_url: String,
    visitor_urls: Vec<String>,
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
            throttle_cooldown_base: DEFAULT_API_THROTTLE_COOLDOWN_BASE,
            throttle_cooldown_max: DEFAULT_API_THROTTLE_COOLDOWN_MAX,
            stop_event: None,
            weibo_base_url: DEFAULT_WEIBO_BASE_URL.to_owned(),
            search_base_url: DEFAULT_SEARCH_BASE_URL.to_owned(),
            visitor_urls: DEFAULT_VISITOR_GEN_URLS
                .iter()
                .map(|u| (*u).to_owned())
                .collect(),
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
    /// Reload settings and retry if the keyring entry changes before [`Self::build`].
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

    /// Build a disconnected preview using an already resolved cookie, without keyring access or SSO.
    pub fn build_with_read_only_cookie(
        self,
        credential: ResolvedCredential,
    ) -> Result<WeiboClient, WeiboError> {
        self.resolved_weibo_cookie(credential)
            .credential_store(Arc::new(w2g_core::credentials::NullCredentialStore))
            .build_inner(false)
    }

    /// Build the [`WeiboClient`], loading `WEIBO_COOKIE` or cached/minted Visitor cookies.
    pub fn build(self) -> Result<WeiboClient, WeiboError> {
        self.build_inner(true)
    }

    fn build_inner(self, allow_cookie_updates: bool) -> Result<WeiboClient, WeiboError> {
        let app_home = self
            .app_home
            .unwrap_or_else(|| w2g_core::paths::resolve_app_home(None));
        let visitor_cache_path = resolve_visitor_cache_path(&app_home);
        let cookie_jar = Arc::new(WeiboCookieJar::new());

        let connect_timeout = self.connect_timeout.min(self.request_timeout);
        let http = Client::builder()
            .dns_resolver(Arc::new(w2g_core::net::FastestIpResolver::for_weibo()))
            .cookie_provider(Arc::clone(&cookie_jar))
            .redirect(Policy::custom(|attempt| {
                // A 307/308 can replay the Follow POST before the caller sees the response.
                if attempt
                    .previous()
                    .first()
                    .is_some_and(|url| url.path().ends_with(FOLLOW_CREATE_PATH))
                {
                    attempt.stop()
                } else {
                    Policy::default().redirect(attempt)
                }
            }))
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
        let session_mode = if self.load_cookies {
            let store = self
                .credential_store
                .unwrap_or_else(default_credential_store);
            let resolved = match self.weibo_cookie {
                Some(credential) => credential,
                None => resolve_weibo_credential(store.as_ref())?,
            };
            let cookies = personal_cookies(&resolved)?;
            if cookies.is_empty() {
                WeiboSessionMode::Visitor
            } else {
                if matches!(
                    resolved.source,
                    CredentialSource::Keyring | CredentialSource::CredentialFile
                ) {
                    if resolved.source == CredentialSource::Keyring {
                        cookie_jar.pin_desktop_sub();
                    }
                    keyring_session = Some(KeyringSession::new(
                        store,
                        resolved,
                        &cookies,
                        allow_cookie_updates,
                    )?);
                    for cookie in cookies {
                        cookie_jar.set_cookie(cookie);
                    }
                } else {
                    explicit_login = personal_login_id(&cookies);
                    let domains =
                        target_cookie_domains(&self.weibo_base_url, &self.search_base_url);
                    let pairs = cookies
                        .into_iter()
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
            visitor_remint_cooldown: self.visitor_remint_cooldown,
            throttle_gate: ApiThrottleGate::new(
                self.throttle_cooldown_base,
                self.throttle_cooldown_max,
            ),
            stop_event: self.stop_event,
            weibo_base_url: self.weibo_base_url,
            search_base_url: self.search_base_url,
            visitor_urls: self.visitor_urls,
            visitor_state: Mutex::new(VisitorState::default()),
            personal_recovery: Mutex::new(PersonalRecoveryState::default()),
        };

        if session_mode == WeiboSessionMode::Visitor {
            client.init_visitor_session()?;
        }

        Ok(client)
    }
}
