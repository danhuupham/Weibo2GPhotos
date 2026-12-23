//! First-party Weibo QR code sign-in (`passport.weibo.com/sso/v2/qrcode/image` and
//! `/sso/v2/qrcode/check`) creating an isolated personal session in [`WeiboCookieJar`].

use std::fmt;
use std::io::Read as _;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use regex::Regex;
use reqwest::blocking::Client;
use reqwest::header::{ACCEPT, HeaderValue, LOCATION, REFERER, USER_AGENT};
use reqwest::redirect::Policy;
use serde_json::Value;
use url::Url;
use w2g_core::credentials::MAX_KEYRING_SECRET_BYTES;
use w2g_core::shutdown::StopEvent;
use w2g_core::sina_cdn::DESKTOP_USER_AGENT;

use crate::client::{DEFAULT_WEIBO_BASE_URL, handle_response, read_capped_text};
use crate::models::WeiboError;
use crate::session::{
    ESSENTIAL_WEIBO_COOKIE_NAMES, StorageCookie, WeiboCookieJar, current_epoch_seconds,
    is_valid_auth_cookie_value,
};

/// Default Weibo passport base URL used for QR code sign-in.
pub const DEFAULT_PASSPORT_BASE_URL: &str = "https://passport.weibo.com";

/// Default interval between QR scan status polls.
pub const DEFAULT_QR_POLL_INTERVAL: Duration = Duration::from_secs(3);

/// Default maximum wait duration for a CLI QR sign-in session.
pub const DEFAULT_QR_TIMEOUT: Duration = Duration::from_secs(180);

const DEFAULT_QR_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_QR_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const QR_IMAGE_SIZE: &str = "180";
const QR_API_VERSION: &str = "20250520";
const QR_ENTRY: &str = "miniblog";
const QR_RETCODE_SUCCESS: i64 = 20_000_000;
const QR_RETCODE_WAITING: i64 = 50_114_001;
const QR_RETCODE_SCANNED: i64 = 50_114_002;
const QR_RETCODE_EXPIRED_CODES: [i64; 4] = [50_114_003, 50_114_004, 50_114_008, 50_114_015];
const MAX_QR_IMAGE_BYTES: usize = 512 * 1024;
const MAX_QR_REDIRECT_HOPS: usize = 10;

const ALLOWED_QR_IMAGE_HOSTS: [&str; 3] = ["v2.qr.weibo.cn", "qr.weibo.cn", "passport.weibo.com"];
const ALLOWED_HANDOFF_HOSTS: [&str; 5] = [
    "passport.weibo.com",
    "login.sina.com.cn",
    "weibo.com",
    "www.weibo.com",
    "passport.weibo.cn",
];
const HTML_ACCEPT_VALUE: HeaderValue =
    HeaderValue::from_static("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8");
const JSON_ACCEPT_VALUE: HeaderValue =
    HeaderValue::from_static("application/json, text/plain, */*");
const XHR_HEADER_VALUE: HeaderValue = HeaderValue::from_static("XMLHttpRequest");

static LOCATION_REDIRECT_RE: LazyLock<Regex> = LazyLock::new(|| {
    w2g_core::compile_regex(
        r#"(?:location\.replace\(\s*(?:"([^"]+)"|'([^']+)')\s*\)|location\.href\s*=\s*(?:"([^"]+)"|'([^']+)'))"#,
    )
});

static META_REFRESH_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    w2g_core::compile_regex(r#"(?i)<meta\b[^>]*http-equiv\s*=\s*['"]?refresh['"]?[^>]*>"#)
});

static CONTENT_ATTR_RE: LazyLock<Regex> =
    LazyLock::new(|| w2g_core::compile_regex(r#"(?i)\bcontent\s*=\s*(?:"([^"]*)"|'([^']*)')"#));

/// Verified personal Weibo session ready to persist into the OS keyring.
#[derive(Clone, PartialEq, Eq)]
pub struct QrLoginResult {
    serialized: String,
    kept_names: Vec<String>,
}

impl QrLoginResult {
    /// Create a verified QR login result from serialized essential cookies and their names.
    ///
    /// Used by tests and internal handoff completion.
    #[must_use]
    pub fn from_parts(serialized: String, kept_names: Vec<String>) -> Self {
        Self {
            serialized,
            kept_names,
        }
    }

    /// Serialized JSON cookie array compatible with [`crate::session::personal_cookies`].
    #[must_use]
    pub fn serialized(&self) -> &str {
        &self.serialized
    }

    /// Essential Weibo cookie names captured during sign-in (e.g. `SUB`, `SUBP`, `XSRF-TOKEN`).
    #[must_use]
    pub fn kept_names(&self) -> &[String] {
        &self.kept_names
    }
}

impl fmt::Debug for QrLoginResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QrLoginResult")
            .field("kept_names", &self.kept_names)
            .field("bytes", &self.serialized.len())
            .finish()
    }
}

/// Outcome of polling an active [`WeiboQrSession`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QrPollOutcome {
    /// Waiting for the user to scan the QR code with the Weibo mobile app.
    Waiting,
    /// Scanned on mobile; waiting for the user to confirm sign-in on the phone.
    Scanned,
    /// QR code expired or was canceled; caller should start a fresh session.
    Expired,
    /// Sign-in completed and verified against `weibo.com`.
    Confirmed(QrLoginResult),
}

/// Active first-party Weibo QR code sign-in session backed by an isolated cookie jar.
pub struct WeiboQrSession {
    http: Client,
    jar: Arc<WeiboCookieJar>,
    qrid: String,
    qr_image_bytes: Vec<u8>,
    passport_base_url: String,
    weibo_base_url: String,
    signin_referer: String,
    #[cfg(test)]
    allow_loopback: bool,
}

impl fmt::Debug for WeiboQrSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WeiboQrSession")
            .field("qr_image_bytes", &self.qr_image_bytes.len())
            .field("passport_base_url", &self.passport_base_url)
            .finish_non_exhaustive()
    }
}

impl WeiboQrSession {
    /// Request a fresh Weibo QR code image and initialize an isolated sign-in session.
    pub fn start(stop_event: Option<&StopEvent>) -> Result<Self, WeiboError> {
        Self::start_with_timeouts(
            DEFAULT_QR_CONNECT_TIMEOUT,
            DEFAULT_QR_REQUEST_TIMEOUT,
            stop_event,
        )
    }

    /// Request a fresh Weibo QR code with explicit connect and request timeouts.
    pub fn start_with_timeouts(
        connect_timeout: Duration,
        request_timeout: Duration,
        stop_event: Option<&StopEvent>,
    ) -> Result<Self, WeiboError> {
        Self::start_inner(
            DEFAULT_PASSPORT_BASE_URL,
            DEFAULT_WEIBO_BASE_URL,
            connect_timeout,
            request_timeout,
            stop_event,
            #[cfg(test)]
            false,
        )
    }

    #[cfg(test)]
    pub(crate) fn start_for_test(
        passport_base_url: &str,
        weibo_base_url: &str,
        stop_event: Option<&StopEvent>,
    ) -> Result<Self, WeiboError> {
        Self::start_inner(
            passport_base_url,
            weibo_base_url,
            Duration::from_secs(5),
            Duration::from_secs(5),
            stop_event,
            true,
        )
    }

    fn start_inner(
        passport_base_url: &str,
        weibo_base_url: &str,
        connect_timeout: Duration,
        request_timeout: Duration,
        stop_event: Option<&StopEvent>,
        #[cfg(test)] allow_loopback: bool,
    ) -> Result<Self, WeiboError> {
        check_not_stopped(stop_event)?;
        let passport_base = passport_base_url.trim_end_matches('/').to_owned();
        let weibo_base = weibo_base_url.trim_end_matches('/').to_owned();
        let jar = Arc::new(WeiboCookieJar::new());

        #[cfg(test)]
        let use_custom_dns = !allow_loopback;
        #[cfg(not(test))]
        let use_custom_dns = true;

        let mut builder = Client::builder()
            .cookie_provider(Arc::clone(&jar))
            .redirect(Policy::none())
            .connect_timeout(connect_timeout.min(request_timeout))
            .timeout(request_timeout);
        if use_custom_dns {
            builder = builder.dns_resolver(Arc::new(w2g_core::net::FastestIpResolver::for_weibo()));
        }
        let http = builder.build().map_err(|e| {
            WeiboError::network(format!("Failed to build Weibo QR HTTP client: {e}"))
        })?;

        let return_url = format!("{weibo_base}/");
        let mut referer_url = Url::parse(&format!("{passport_base}/sso/signin"))
            .map_err(|e| WeiboError::network(format!("Invalid passport sign-in URL: {e}")))?;
        referer_url
            .query_pairs_mut()
            .append_pair("entry", QR_ENTRY)
            .append_pair("source", QR_ENTRY)
            .append_pair("url", &return_url);
        let signin_referer = referer_url.to_string();

        // Warm up `/sso/signin` so passport can issue `X-CSRF-TOKEN` before the QR request.
        let _ = http
            .get(referer_url)
            .header(USER_AGENT, HeaderValue::from_static(DESKTOP_USER_AGENT))
            .header(ACCEPT, HTML_ACCEPT_VALUE)
            .send();

        check_not_stopped(stop_event)?;
        let mut image_api_url = Url::parse(&format!("{passport_base}/sso/v2/qrcode/image"))
            .map_err(|e| WeiboError::network(format!("Invalid QR image API URL: {e}")))?;
        image_api_url
            .query_pairs_mut()
            .append_pair("entry", QR_ENTRY)
            .append_pair("size", QR_IMAGE_SIZE);

        let mut req = http
            .get(image_api_url)
            .header(USER_AGENT, HeaderValue::from_static(DESKTOP_USER_AGENT))
            .header(ACCEPT, JSON_ACCEPT_VALUE)
            .header(REFERER, signin_referer.as_str())
            .header("X-Requested-With", XHR_HEADER_VALUE);
        if let Some(csrf) = passport_csrf_token(&jar, &passport_base) {
            req = req.header("X-CSRF-TOKEN", csrf);
        }
        let mut resp = req.send().map_err(|e| {
            let clean = e.without_url();
            WeiboError::transport(format!("Weibo QR code request failed: {clean}"), clean)
        })?;
        let body = handle_response(&mut resp, "QR code image metadata")?;
        let payload: Value = serde_json::from_str(&body)
            .map_err(|_err| WeiboError::network("Weibo QR code endpoint returned invalid JSON"))?;
        let retcode = payload
            .get("retcode")
            .and_then(Value::as_i64)
            .unwrap_or_default();
        if retcode != QR_RETCODE_SUCCESS {
            return Err(WeiboError::login_required(format!(
                "Weibo rejected QR code creation (retcode={retcode})"
            )));
        }
        let data = payload
            .get("data")
            .and_then(Value::as_object)
            .ok_or_else(|| WeiboError::network("Weibo QR code response missing data object"))?;
        let qrid = data
            .get("qrid")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && is_valid_auth_cookie_value(s))
            .ok_or_else(|| WeiboError::network("Weibo QR code response missing valid qrid"))?
            .to_owned();
        let raw_image_url = data
            .get("image")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| WeiboError::network("Weibo QR code response missing image URL"))?;
        let image_url = Url::parse(raw_image_url).map_err(|_err| {
            WeiboError::network("Weibo QR code response returned malformed image URL")
        })?;
        validate_qr_image_url(
            &image_url,
            #[cfg(test)]
            allow_loopback,
        )?;

        check_not_stopped(stop_event)?;
        let qr_image_bytes = fetch_qr_image_bytes(&http, &image_url, &signin_referer)?;

        Ok(Self {
            http,
            jar,
            qrid,
            qr_image_bytes,
            passport_base_url: passport_base,
            weibo_base_url: weibo_base,
            signin_referer,
            #[cfg(test)]
            allow_loopback,
        })
    }

    /// Raw PNG/image bytes for the active Weibo QR code.
    #[must_use]
    pub fn qr_image_bytes(&self) -> &[u8] {
        &self.qr_image_bytes
    }

    /// Poll Weibo once for scan/confirmation status, completing cookie handoff on confirmation.
    pub fn poll(&self, stop_event: Option<&StopEvent>) -> Result<QrPollOutcome, WeiboError> {
        check_not_stopped(stop_event)?;
        let return_url = format!("{}/", self.weibo_base_url);
        let mut check_url = Url::parse(&format!("{}/sso/v2/qrcode/check", self.passport_base_url))
            .map_err(|e| WeiboError::network(format!("Invalid QR check URL: {e}")))?;
        check_url
            .query_pairs_mut()
            .append_pair("entry", QR_ENTRY)
            .append_pair("source", QR_ENTRY)
            .append_pair("url", &return_url)
            .append_pair("qrid", &self.qrid)
            .append_pair("rid", "norid")
            .append_pair("ver", QR_API_VERSION);

        let mut req = self
            .http
            .get(check_url)
            .header(USER_AGENT, HeaderValue::from_static(DESKTOP_USER_AGENT))
            .header(ACCEPT, JSON_ACCEPT_VALUE)
            .header(REFERER, self.signin_referer.as_str())
            .header("X-Requested-With", XHR_HEADER_VALUE);
        if let Some(csrf) = passport_csrf_token(&self.jar, &self.passport_base_url) {
            req = req.header("X-CSRF-TOKEN", csrf);
        }
        let mut resp = req.send().map_err(|e| {
            let clean = e.without_url();
            WeiboError::transport(format!("Weibo QR status check failed: {clean}"), clean)
        })?;
        let body = handle_response(&mut resp, "QR sign-in check")?;
        let payload: Value = serde_json::from_str(&body)
            .map_err(|_err| WeiboError::network("Weibo QR status check returned invalid JSON"))?;
        let retcode = payload
            .get("retcode")
            .and_then(Value::as_i64)
            .ok_or_else(|| WeiboError::network("Weibo QR status check missing retcode"))?;

        if retcode == QR_RETCODE_WAITING {
            return Ok(QrPollOutcome::Waiting);
        }
        if retcode == QR_RETCODE_SCANNED {
            return Ok(QrPollOutcome::Scanned);
        }
        if QR_RETCODE_EXPIRED_CODES.contains(&retcode) {
            return Ok(QrPollOutcome::Expired);
        }
        if retcode != QR_RETCODE_SUCCESS {
            return Err(WeiboError::login_required(format!(
                "Weibo QR sign-in failed (retcode={retcode})"
            )));
        }

        let data = payload
            .get("data")
            .and_then(Value::as_object)
            .ok_or_else(|| WeiboError::login_required("Weibo QR sign-in missing callback data"))?;
        let handoff_url = if let Some(raw_url) = data
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Url::parse(raw_url).map_err(|_err| {
                WeiboError::login_required("Weibo QR sign-in returned invalid URL")
            })?
        } else if let Some(alt) = data
            .get("alt")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let mut login_url = Url::parse(&format!("{}/sso/v2/login", self.passport_base_url))
                .map_err(|e| WeiboError::network(format!("Invalid QR login URL: {e}")))?;
            login_url
                .query_pairs_mut()
                .append_pair("entry", QR_ENTRY)
                .append_pair("source", QR_ENTRY)
                .append_pair("type", "3")
                .append_pair("alt", alt)
                .append_pair("url", &return_url);
            login_url
        } else {
            return Err(WeiboError::login_required(
                "Weibo QR sign-in succeeded without a session callback URL",
            ));
        };

        let result = self.complete_handoff(handoff_url, stop_event)?;
        Ok(QrPollOutcome::Confirmed(result))
    }

    fn complete_handoff(
        &self,
        start_url: Url,
        stop_event: Option<&StopEvent>,
    ) -> Result<QrLoginResult, WeiboError> {
        let weibo_target = Url::parse(&self.weibo_base_url).ok().map(|u| {
            (
                u.host_str().map(str::to_ascii_lowercase),
                u.port_or_known_default(),
            )
        });
        let weibo_host = weibo_target
            .as_ref()
            .and_then(|(h, _)| h.clone())
            .unwrap_or_else(|| "weibo.com".to_owned());

        let mut current_url = start_url;
        for hop in 0..MAX_QR_REDIRECT_HOPS {
            check_not_stopped(stop_event)?;
            validate_handoff_url(
                &current_url,
                hop == 0,
                #[cfg(test)]
                self.allow_loopback,
            )?;
            let mut resp = self
                .http
                .get(current_url.clone())
                .header(USER_AGENT, HeaderValue::from_static(DESKTOP_USER_AGENT))
                .header(ACCEPT, HTML_ACCEPT_VALUE)
                .header(REFERER, self.signin_referer.as_str())
                .send()
                .map_err(|e| {
                    let clean = e.without_url();
                    WeiboError::transport(
                        format!("Weibo QR sign-in handoff failed: {clean}"),
                        clean,
                    )
                })?;

            let status = resp.status();
            let next_location = if status.is_redirection() {
                resp.headers()
                    .get(LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|loc| current_url.join(loc).ok())
            } else {
                None
            };
            if let Some(next) = next_location {
                validate_handoff_url(
                    &next,
                    false,
                    #[cfg(test)]
                    self.allow_loopback,
                )?;
                current_url = next;
                continue;
            }
            if !status.is_success() {
                return Err(WeiboError::network_with(
                    format!("Weibo QR sign-in handoff returned HTTP {}", status.as_u16()),
                    None,
                    Some(status.as_u16()),
                ));
            }

            let has_sub = has_fresh_weibo_sub(&self.jar, &weibo_host, current_epoch_seconds());
            if has_sub && is_weibo_landing_url(&current_url, weibo_target.as_ref()) {
                break;
            }

            let body = read_capped_text(&mut resp, "Weibo QR sign-in handoff")?;
            check_handoff_json_status(&body)?;
            if let Some(next) = extract_html_redirect_url(&body, &current_url) {
                validate_handoff_url(
                    &next,
                    false,
                    #[cfg(test)]
                    self.allow_loopback,
                )?;
                current_url = next;
                continue;
            }
            if !has_sub && let Some(next) = extract_crossdomain_url(&body, &self.weibo_base_url) {
                validate_handoff_url(
                    &next,
                    false,
                    #[cfg(test)]
                    self.allow_loopback,
                )?;
                current_url = next;
                continue;
            }
            break;
        }

        if !has_fresh_weibo_sub(&self.jar, &weibo_host, current_epoch_seconds()) {
            return Err(WeiboError::login_required(
                "Weibo QR sign-in did not issue a Weibo SUB session cookie",
            ));
        }

        self.verify_authenticated_home(stop_event)?;
        self.collect_session_cookies(&weibo_host, current_epoch_seconds())
    }

    fn verify_authenticated_home(&self, stop_event: Option<&StopEvent>) -> Result<(), WeiboError> {
        check_not_stopped(stop_event)?;
        let url = format!("{}/", self.weibo_base_url);
        let mut resp = self
            .http
            .get(&url)
            .header(USER_AGENT, HeaderValue::from_static(DESKTOP_USER_AGENT))
            .header(ACCEPT, HTML_ACCEPT_VALUE)
            .header(REFERER, url.as_str())
            .send()
            .map_err(|e| {
                let clean = e.without_url();
                WeiboError::transport(
                    format!("Weibo session verification request failed: {clean}"),
                    clean,
                )
            })?;
        if resp.status().is_redirection() {
            return Err(WeiboError::login_required(
                "Weibo QR sign-in session redirected during verification",
            ));
        }
        let body = handle_response(&mut resp, "QR session verification")?;
        if body.contains("Sina Visitor System") {
            return Err(WeiboError::login_required(
                "Weibo QR sign-in produced a visitor session instead of a personal login",
            ));
        }
        if parse_desktop_config_account_uid(&body).is_some() {
            return Ok(());
        }
        self.verify_authenticated_feed_groups(stop_event)
    }

    fn verify_authenticated_feed_groups(
        &self,
        stop_event: Option<&StopEvent>,
    ) -> Result<(), WeiboError> {
        check_not_stopped(stop_event)?;
        let home_url = format!("{}/", self.weibo_base_url);
        let groups_url = format!("{}/ajax/feed/allGroups", self.weibo_base_url);
        let mut resp = self
            .http
            .get(&groups_url)
            .header(USER_AGENT, HeaderValue::from_static(DESKTOP_USER_AGENT))
            .header(ACCEPT, JSON_ACCEPT_VALUE)
            .header(REFERER, home_url.as_str())
            .header("X-Requested-With", XHR_HEADER_VALUE)
            .send()
            .map_err(|e| {
                let clean = e.without_url();
                WeiboError::transport(
                    format!("Weibo feed-group verification request failed: {clean}"),
                    clean,
                )
            })?;
        if resp.status().is_redirection() || !resp.status().is_success() {
            return Err(WeiboError::login_required(
                "Weibo QR sign-in could not verify a signed-in account on weibo.com",
            ));
        }
        let body = handle_response(&mut resp, "QR feed-group verification")?;
        let payload: Value = serde_json::from_str(&body).map_err(|_err| {
            WeiboError::login_required(
                "Weibo QR sign-in could not verify a signed-in account on weibo.com",
            )
        })?;
        let groups = crate::feed::parse_all_groups_response(&payload).map_err(|_err| {
            WeiboError::login_required(
                "Weibo QR sign-in could not verify a signed-in account on weibo.com",
            )
        })?;
        let verified = !groups.is_empty()
            && (groups.iter().any(|g| g.uid.is_some())
                || crate::feed::select_latest_weibo_group(&groups).is_some());
        if verified {
            Ok(())
        } else {
            Err(WeiboError::login_required(
                "Weibo QR sign-in could not verify a signed-in account on weibo.com",
            ))
        }
    }

    fn collect_session_cookies(
        &self,
        weibo_host: &str,
        now_epoch: f64,
    ) -> Result<QrLoginResult, WeiboError> {
        let mut kept: Vec<StorageCookie> = Vec::new();
        for mut cookie in self.jar.snapshot() {
            if is_cookie_expired(&cookie, now_epoch) || !is_usable_cookie_value(&cookie.value) {
                continue;
            }
            if cookie.path != "/" {
                continue;
            }
            let Some(&canonical_name) = ESSENTIAL_WEIBO_COOKIE_NAMES
                .iter()
                .find(|&&name| name.eq_ignore_ascii_case(&cookie.name))
            else {
                continue;
            };
            let is_weibo = matches!(cookie.domain.as_str(), "weibo.com" | ".weibo.com");
            #[cfg(test)]
            let is_loopback_weibo =
                self.allow_loopback && cookie.domain.eq_ignore_ascii_case(weibo_host);
            #[cfg(not(test))]
            let is_loopback_weibo = false;
            #[cfg(not(test))]
            let _ = weibo_host;

            if !is_weibo && !is_loopback_weibo {
                continue;
            }
            canonical_name.clone_into(&mut cookie.name);
            cookie.secure = true;
            if is_loopback_weibo {
                if matches!(canonical_name, "SUB" | "SUBP") {
                    ".weibo.com".clone_into(&mut cookie.domain);
                } else {
                    "weibo.com".clone_into(&mut cookie.domain);
                }
            }

            if let Some(existing) = kept.iter_mut().find(|c| c.name == cookie.name) {
                let prefer_new = if matches!(canonical_name, "SUB" | "SUBP") {
                    cookie.domain == ".weibo.com" && existing.domain != ".weibo.com"
                } else {
                    cookie.domain == "weibo.com" && existing.domain != "weibo.com"
                };
                if prefer_new {
                    *existing = cookie;
                }
            } else {
                kept.push(cookie);
            }
        }

        kept.sort_by_key(|c| {
            ESSENTIAL_WEIBO_COOKIE_NAMES
                .iter()
                .position(|&name| name == c.name)
                .unwrap_or(usize::MAX)
        });

        let has_sub = kept.iter().any(|c| c.name == "SUB");
        if !has_sub {
            return Err(WeiboError::login_required(
                "Weibo QR sign-in did not capture a usable Weibo SUB cookie",
            ));
        }

        let kept_names = kept.iter().map(|c| c.name.clone()).collect();
        let serialized = serde_json::to_string(&kept).map_err(|_err| {
            WeiboError::network("Could not encode Weibo QR session cookies for keyring storage")
        })?;
        if serialized.len() > MAX_KEYRING_SECRET_BYTES {
            return Err(WeiboError::network(format!(
                "Weibo QR session cookies are {} bytes, exceeding the {MAX_KEYRING_SECRET_BYTES}-byte OS keyring limit",
                serialized.len()
            )));
        }

        Ok(QrLoginResult {
            serialized,
            kept_names,
        })
    }
}

fn validate_handoff_url(
    url: &Url,
    is_initial_hop: bool,
    #[cfg(test)] allow_loopback: bool,
) -> Result<(), WeiboError> {
    let path_lower = validate_common_handoff_url(url)?;
    #[cfg(test)]
    if allow_loopback {
        if !matches!(url.scheme(), "http" | "https") || !is_loopback_url(url) {
            return Err(WeiboError::network(
                "Blocked non-loopback redirect during test QR sign-in handoff",
            ));
        }
        if !is_initial_hop && path_lower.starts_with("/login.php") {
            return Err(WeiboError::login_required(
                "Weibo QR sign-in redirected to login page",
            ));
        }
        return Ok(());
    }

    validate_production_handoff_url(url, &path_lower, is_initial_hop)
}

fn check_not_stopped(stop_event: Option<&StopEvent>) -> Result<(), WeiboError> {
    if stop_event.is_some_and(StopEvent::is_set) {
        return Err(WeiboError::aborted("Weibo QR sign-in canceled"));
    }
    Ok(())
}

fn passport_csrf_token(jar: &WeiboCookieJar, passport_base_url: &str) -> Option<String> {
    let host = Url::parse(passport_base_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))?;
    jar.snapshot().into_iter().find_map(|c| {
        let cookie_host = c.domain.trim_start_matches('.').to_ascii_lowercase();
        (c.name.eq_ignore_ascii_case("X-CSRF-TOKEN")
            && !c.value.is_empty()
            && is_valid_auth_cookie_value(&c.value)
            && (cookie_host == host || host.ends_with(&format!(".{cookie_host}"))))
        .then_some(c.value)
    })
}

fn is_cookie_expired(cookie: &StorageCookie, now_epoch: f64) -> bool {
    matches!(cookie.expires, Some(exp) if exp > 0.0 && exp <= now_epoch)
}

fn is_usable_cookie_value(val: &str) -> bool {
    !val.is_empty() && !val.eq_ignore_ascii_case("deleted") && is_valid_auth_cookie_value(val)
}

fn is_weibo_landing_url(url: &Url, weibo_target: Option<&(Option<String>, Option<u16>)>) -> bool {
    let host_lower = url.host_str().map(str::to_ascii_lowercase);
    let on_target_host = weibo_target == Some(&(host_lower.clone(), url.port_or_known_default()))
        || matches!(host_lower.as_deref(), Some("weibo.com" | "www.weibo.com"));
    if !on_target_host {
        return false;
    }
    let path_lower = url.path().to_ascii_lowercase();
    !path_lower.starts_with("/wbsso/")
        && !path_lower.starts_with("/ajaxlogin.php")
        && !path_lower.starts_with("/sso/")
}

fn has_fresh_weibo_sub(jar: &WeiboCookieJar, weibo_host: &str, now_epoch: f64) -> bool {
    jar.snapshot().iter().any(|c| {
        c.name.eq_ignore_ascii_case("SUB")
            && c.path == "/"
            && is_usable_cookie_value(&c.value)
            && !is_cookie_expired(c, now_epoch)
            && (matches!(c.domain.as_str(), "weibo.com" | ".weibo.com")
                || c.domain.eq_ignore_ascii_case(weibo_host))
    })
}

fn has_rejected_retcode(url: &Url) -> Option<String> {
    url.query_pairs().find_map(|(k, v)| {
        let trimmed = v.trim();
        (k.eq_ignore_ascii_case("retcode")
            && !trimmed.is_empty()
            && trimmed != "0"
            && trimmed != "20000000")
            .then(|| {
                if trimmed.len() <= 16
                    && trimmed
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                {
                    trimmed.to_owned()
                } else {
                    "invalid".to_owned()
                }
            })
    })
}

fn validate_common_handoff_url(url: &Url) -> Result<String, WeiboError> {
    if !url.username().is_empty() || url.password().is_some() {
        return Err(WeiboError::network(
            "Blocked QR sign-in redirect URL with embedded credentials",
        ));
    }
    if let Some(retcode) = has_rejected_retcode(url) {
        return Err(WeiboError::login_required(format!(
            "Weibo QR sign-in handoff rejected (retcode={retcode})"
        )));
    }
    let path_lower = url.path().to_ascii_lowercase();
    if path_lower.starts_with("/sso/signin") || path_lower.starts_with("/visitor/") {
        return Err(WeiboError::login_required(
            "Weibo QR sign-in redirected back to sign-in or visitor challenge",
        ));
    }
    Ok(path_lower)
}

fn validate_production_handoff_url(
    url: &Url,
    path_lower: &str,
    is_initial_hop: bool,
) -> Result<(), WeiboError> {
    if url.scheme() != "https" || url.port().is_some() {
        return Err(WeiboError::network(
            "Blocked non-HTTPS or non-standard-port redirect during Weibo QR sign-in",
        ));
    }
    let host = url.host_str().map(str::to_ascii_lowercase);
    let Some(host_str) = host.as_deref() else {
        return Err(WeiboError::network(
            "Blocked redirect without host during Weibo QR sign-in",
        ));
    };
    if !ALLOWED_HANDOFF_HOSTS.contains(&host_str) {
        return Err(WeiboError::network(
            "Blocked unexpected redirect host during Weibo QR sign-in",
        ));
    }
    if !is_initial_hop
        && matches!(host_str, "weibo.com" | "www.weibo.com")
        && path_lower.starts_with("/login.php")
    {
        return Err(WeiboError::login_required(
            "Weibo QR sign-in redirected to login page",
        ));
    }
    Ok(())
}

fn validate_qr_image_url(url: &Url, #[cfg(test)] allow_loopback: bool) -> Result<(), WeiboError> {
    if !url.username().is_empty() || url.password().is_some() {
        return Err(WeiboError::network(
            "Blocked QR image URL with embedded credentials",
        ));
    }
    #[cfg(test)]
    if allow_loopback {
        if matches!(url.scheme(), "http" | "https") && is_loopback_url(url) {
            return Ok(());
        }
        return Err(WeiboError::network(
            "Blocked non-loopback QR image URL in test mode",
        ));
    }
    if url.scheme() != "https" || url.port().is_some() {
        return Err(WeiboError::network(
            "Blocked non-HTTPS or non-standard-port Weibo QR image URL",
        ));
    }
    let host = url.host_str().map(str::to_ascii_lowercase);
    let Some(host_str) = host.as_deref() else {
        return Err(WeiboError::network("Blocked QR image URL without host"));
    };
    if ALLOWED_QR_IMAGE_HOSTS.contains(&host_str) || host_str.ends_with(".qr.weibo.cn") {
        Ok(())
    } else {
        Err(WeiboError::network(
            "Blocked unexpected host for Weibo QR image",
        ))
    }
}

#[cfg(test)]
fn is_loopback_url(url: &Url) -> bool {
    matches!(
        url.host_str().map(str::to_ascii_lowercase).as_deref(),
        Some("127.0.0.1" | "localhost" | "[::1]")
    )
}

fn fetch_qr_image_bytes(
    http: &Client,
    image_url: &Url,
    referer: &str,
) -> Result<Vec<u8>, WeiboError> {
    let mut resp = http
        .get(image_url.clone())
        .header(USER_AGENT, HeaderValue::from_static(DESKTOP_USER_AGENT))
        .header(REFERER, referer)
        .send()
        .map_err(|e| {
            let clean = e.without_url();
            WeiboError::transport(format!("Failed downloading Weibo QR image: {clean}"), clean)
        })?;
    if !resp.status().is_success() {
        return Err(WeiboError::network_with(
            format!(
                "Weibo QR image download failed with HTTP {}",
                resp.status().as_u16()
            ),
            None,
            Some(resp.status().as_u16()),
        ));
    }
    let mut bytes = Vec::new();
    resp.by_ref()
        .take((MAX_QR_IMAGE_BYTES as u64) + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| WeiboError::transport(format!("Failed reading Weibo QR image: {e}"), e))?;
    if bytes.is_empty() || bytes.len() > MAX_QR_IMAGE_BYTES {
        return Err(WeiboError::network(
            "Weibo QR image response was empty or exceeded size limit",
        ));
    }
    if !has_valid_image_magic(&bytes) {
        return Err(WeiboError::network(
            "Weibo QR image endpoint did not return a valid PNG, JPEG, or WebP image",
        ));
    }
    Ok(bytes)
}

fn has_valid_image_magic(bytes: &[u8]) -> bool {
    let is_png = bytes.starts_with(b"\x89PNG\r\n\x1a\n");
    let is_jpeg = bytes.len() >= 3 && bytes[..3] == [0xFF, 0xD8, 0xFF];
    let is_webp = bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP";
    is_png || is_jpeg || is_webp
}

fn decode_basic_html_entities(raw: &str) -> String {
    raw.replace("&amp;", "&")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&quot;", "\"")
}

fn extract_html_redirect_url(body: &str, base: &Url) -> Option<Url> {
    if let Some(caps) = LOCATION_REDIRECT_RE.captures(body)
        && let Some(raw_match) = caps
            .get(1)
            .or_else(|| caps.get(2))
            .or_else(|| caps.get(3))
            .or_else(|| caps.get(4))
    {
        let decoded = decode_basic_html_entities(&raw_match.as_str().replace("\\/", "/"));
        let candidate = decoded.trim();
        if !candidate.is_empty()
            && let Ok(resolved) = base.join(candidate)
        {
            return Some(resolved);
        }
    }
    for tag in META_REFRESH_TAG_RE.find_iter(body) {
        let Some(caps) = CONTENT_ATTR_RE.captures(tag.as_str()) else {
            continue;
        };
        let Some(content) = caps.get(1).or_else(|| caps.get(2)).map(|m| m.as_str()) else {
            continue;
        };
        let decoded = decode_basic_html_entities(content);
        let lower = decoded.to_ascii_lowercase();
        let Some(pos) = lower.find("url=") else {
            continue;
        };
        let after = decoded.get(pos + 4..)?.trim();
        let candidate = after
            .strip_prefix('\'')
            .and_then(|s| s.strip_suffix('\''))
            .or_else(|| after.strip_prefix('"').and_then(|s| s.strip_suffix('"')))
            .unwrap_or(after)
            .trim();
        if !candidate.is_empty()
            && let Ok(resolved) = base.join(candidate)
        {
            return Some(resolved);
        }
    }
    None
}

fn extract_balanced_json_object(input: &str) -> Option<&str> {
    if !input.starts_with('{') {
        return None;
    }
    let mut depth = 0_usize;
    let mut in_string = false;
    let mut escaped = false;
    for (idx, ch) in input.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return input.get(..=idx);
                }
            }
            _ => {}
        }
    }
    None
}

fn check_handoff_json_status(body: &str) -> Result<(), WeiboError> {
    let check_obj = |obj: &serde_json::Map<String, Value>| -> Result<(), WeiboError> {
        if let Some(retcode) = obj.get("retcode") {
            let ok = match retcode {
                Value::Number(n) => matches!(n.as_i64(), Some(0 | QR_RETCODE_SUCCESS)),
                Value::String(s) => matches!(s.trim(), "0" | "20000000"),
                _ => false,
            };
            if !ok {
                return Err(WeiboError::login_required(
                    "Weibo QR sign-in callback rejected",
                ));
            }
        }
        if obj.get("result").and_then(Value::as_bool) == Some(false) {
            return Err(WeiboError::login_required(
                "Weibo QR sign-in ticket exchange returned result=false",
            ));
        }
        Ok(())
    };

    let trimmed = body.trim();
    if trimmed.starts_with('{')
        && let Some(slice) = extract_balanced_json_object(trimmed)
        && let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(slice)
    {
        check_obj(&obj)?;
    }
    for (open, _) in body.match_indices('(') {
        let Some(after_open) = body.get(open + 1..).map(str::trim_start) else {
            continue;
        };
        if !after_open.starts_with('{') {
            continue;
        }
        let Some(slice) = extract_balanced_json_object(after_open) else {
            continue;
        };
        if after_open
            .get(slice.len()..)
            .is_some_and(|rest| rest.trim_start().starts_with(')'))
            && let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(slice)
        {
            check_obj(&obj)?;
        }
    }
    Ok(())
}

fn extract_crossdomain_url(body: &str, weibo_base_url: &str) -> Option<Url> {
    let weibo_host = Url::parse(weibo_base_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase));
    let mut urls: Vec<Url> = Vec::new();
    let collect_from_obj = |obj: &serde_json::Map<String, Value>, out: &mut Vec<Url>| {
        let arr = obj
            .get("crossDomainUrlList")
            .and_then(Value::as_array)
            .or_else(|| {
                obj.get("data")
                    .and_then(|d| d.get("crossDomainUrlList"))
                    .and_then(Value::as_array)
            });
        if let Some(items) = arr {
            for item in items {
                if let Some(raw) = item.as_str()
                    && let Ok(parsed) = Url::parse(raw.trim())
                {
                    out.push(parsed);
                }
            }
        }
    };

    let trimmed = body.trim();
    if trimmed.starts_with('{')
        && let Some(slice) = extract_balanced_json_object(trimmed)
        && let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(slice)
    {
        collect_from_obj(&obj, &mut urls);
    }
    for (open, _) in body.match_indices('(') {
        let Some(after_open) = body.get(open + 1..).map(str::trim_start) else {
            continue;
        };
        if !after_open.starts_with('{') {
            continue;
        }
        let Some(slice) = extract_balanced_json_object(after_open) else {
            continue;
        };
        if after_open
            .get(slice.len()..)
            .is_some_and(|rest| rest.trim_start().starts_with(')'))
            && let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(slice)
        {
            collect_from_obj(&obj, &mut urls);
        }
    }

    urls.iter()
        .find(|u| {
            u.host_str().map(str::to_ascii_lowercase) == weibo_host
                || u.host_str()
                    .is_some_and(|h| h.eq_ignore_ascii_case("passport.weibo.com"))
        })
        .cloned()
        .or_else(|| urls.into_iter().next())
}

fn is_valid_account_uid(uid: &str) -> bool {
    !uid.is_empty()
        && uid.len() <= 32
        && uid.bytes().all(|b| b.is_ascii_digit())
        && uid.bytes().any(|b| b != b'0')
}

fn json_uid_value(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            is_valid_account_uid(trimmed).then(|| trimmed.to_owned())
        }
        Value::Number(n) => {
            let num = n.as_u64()?;
            let s = num.to_string();
            is_valid_account_uid(&s).then_some(s)
        }
        _ => None,
    }
}

/// Extract an authenticated numeric UID from `GET https://weibo.com/` (`window.$CONFIG = { ... }`).
fn parse_desktop_config_account_uid(html: &str) -> Option<String> {
    let marker = "window.$CONFIG";
    let mut found_uid: Option<String> = None;

    for (start, _) in html.match_indices(marker) {
        if start > 0
            && let Some(prev) = html
                .get(..start)
                .and_then(|prefix| prefix.chars().next_back())
            && (prev.is_ascii_alphanumeric() || matches!(prev, '_' | '$' | '.'))
        {
            continue;
        }
        let Some(after_marker) = html.get(start + marker.len()..) else {
            continue;
        };
        let after_ws = after_marker.trim_start();
        let Some(after_eq) = after_ws.strip_prefix('=') else {
            continue;
        };
        if after_eq.starts_with('=') {
            continue;
        }
        let rhs = after_eq.trim_start();
        if !rhs.starts_with('{') {
            continue;
        }
        let json_slice = extract_balanced_json_object(rhs)?;
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(json_slice) else {
            return None;
        };
        if obj.is_empty() {
            continue;
        }
        let top_uid = json_uid_value(obj.get("uid")?)?;
        if let Some(user) = obj.get("user").and_then(Value::as_object) {
            if let Some(idstr_val) = user.get("idstr") {
                let idstr = json_uid_value(idstr_val)?;
                if idstr != top_uid {
                    return None;
                }
            }
            if let Some(id_val) = user.get("id") {
                let id = json_uid_value(id_val)?;
                if id != top_uid {
                    return None;
                }
            }
        }
        match &found_uid {
            None => found_uid = Some(top_uid),
            Some(prev) if prev != &top_uid => return None,
            Some(_) => {}
        }
    }

    found_uid
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Write as _};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::thread;

    use serde_json::json;
    use w2g_core::credentials::{CredentialSource, ResolvedCredential};

    use super::*;
    use crate::session::personal_cookies;

    struct TestReq {
        path: String,
        headers: HashMap<String, String>,
    }

    impl TestReq {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .get(&name.to_ascii_lowercase())
                .map(String::as_str)
        }
    }

    struct TestResp {
        status: u16,
        reason: &'static str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    impl TestResp {
        fn json(val: &Value) -> Self {
            Self {
                status: 200,
                reason: "OK",
                headers: vec![("Content-Type".into(), "application/json".into())],
                body: val.to_string().into_bytes(),
            }
        }

        fn html(html: impl Into<String>) -> Self {
            Self {
                status: 200,
                reason: "OK",
                headers: vec![("Content-Type".into(), "text/html; charset=utf-8".into())],
                body: html.into().into_bytes(),
            }
        }

        fn bytes(content_type: &str, body: Vec<u8>) -> Self {
            Self {
                status: 200,
                reason: "OK",
                headers: vec![("Content-Type".into(), content_type.to_owned())],
                body,
            }
        }

        fn status(status: u16, reason: &'static str) -> Self {
            Self {
                status,
                reason,
                headers: Vec::new(),
                body: Vec::new(),
            }
        }

        fn with_header(mut self, name: &str, value: impl Into<String>) -> Self {
            self.headers.push((name.to_owned(), value.into()));
            self
        }
    }

    struct TestHttpServer {
        base_url: String,
        stop: Arc<AtomicBool>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl TestHttpServer {
        fn start<F>(handler: F) -> Self
        where
            F: Fn(&TestReq) -> TestResp + Send + Sync + 'static,
        {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
            listener.set_nonblocking(true).expect("set nonblocking");
            let port = listener.local_addr().expect("local addr").port();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = Arc::clone(&stop);
            let handle = thread::spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    let Ok((mut stream, _)) = listener.accept() else {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    };
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
                    let mut first_line = String::new();
                    if reader.read_line(&mut first_line).unwrap_or(0) == 0 {
                        continue;
                    }
                    let target = first_line.split_whitespace().nth(1).unwrap_or("/");
                    let path = target.split('?').next().unwrap_or(target).to_owned();
                    let mut headers = HashMap::new();
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0
                            || line == "\r\n"
                            || line == "\n"
                        {
                            break;
                        }
                        if let Some((k, v)) = line.split_once(':') {
                            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
                        }
                    }
                    let resp = handler(&TestReq { path, headers });
                    let mut head = format!(
                        "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                        resp.status,
                        resp.reason,
                        resp.body.len()
                    );
                    for (k, v) in &resp.headers {
                        use std::fmt::Write as _;
                        let _ = write!(head, "{k}: {v}\r\n");
                    }
                    head.push_str("\r\n");
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&resp.body);
                    let _ = stream.flush();
                }
            });
            Self {
                base_url: format!("http://127.0.0.1:{port}"),
                stop,
                handle: Some(handle),
            }
        }

        fn base_url(&self) -> &str {
            &self.base_url
        }
    }

    impl Drop for TestHttpServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    const TINY_PNG: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, b'I', b'D', b'A', b'T', 0x08, 0xD7, 0x63, 0xF8,
        0xFF, 0xFF, 0x3F, 0x00, 0x05, 0xFE, 0x02, 0xFE, 0xDC, 0xCC, 0x59, 0xE7, 0x00, 0x00, 0x00,
        0x00, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
    ];

    fn desktop_config_html(uid: &str) -> String {
        format!(
            r#"<html><script>window.$CONFIG = {{"uid":{uid},"user":{{"id":{uid},"idstr":"{uid}"}}}};</script></html>"#
        )
    }

    #[test]
    fn qr_signin_full_lifecycle_waiting_scanned_confirmed_persists_valid_personal_cookies() {
        let weibo_server = TestHttpServer::start(|req| match req.path.as_str() {
            "/wbsso/login" => {
                TestResp::html(r#"<html><script>location.replace("/");</script></html>"#)
                    .with_header(
                        "Set-Cookie",
                        "SUB=_2A25QrSyntheticSub; Path=/; Max-Age=31536000; HttpOnly",
                    )
                    .with_header(
                        "Set-Cookie",
                        "SUBP=0033QrSyntheticSubp; Path=/; Max-Age=31536000",
                    )
            }
            "/" => {
                let cookie_hdr = req.header("cookie").unwrap_or("");
                if cookie_hdr.contains("SUB=_2A25QrSyntheticSub") {
                    TestResp::html(desktop_config_html("1000000001"))
                        .with_header("Set-Cookie", "XSRF-TOKEN=QrSyntheticXsrf; Path=/")
                        .with_header(
                            "Set-Cookie",
                            "WBPSESS=QrSyntheticWbpsess; Path=/; Max-Age=86400; HttpOnly",
                        )
                } else {
                    TestResp::status(302, "Found")
                        .with_header("Location", "https://passport.weibo.com/visitor/visitor")
                }
            }
            _ => TestResp::status(404, "Not Found"),
        });
        let weibo_base = weibo_server.base_url().to_owned();
        let poll_count = Arc::new(AtomicUsize::new(0));
        let poll_count_bg = Arc::clone(&poll_count);

        let passport_server = TestHttpServer::start(move |req| match req.path.as_str() {
            "/sso/signin" => TestResp::html("<html>signin</html>")
                .with_header("Set-Cookie", "X-CSRF-TOKEN=PassportCsrf123; Path=/"),
            "/sso/v2/qrcode/image" => {
                let host = req.header("host").unwrap_or("127.0.0.1");
                TestResp::json(&json!({
                    "retcode": 20_000_000,
                    "msg": "succ",
                    "data": {
                        "qrid": "3SyntheticQrIdValue..",
                        "image": format!("http://{host}/qr.png")
                    }
                }))
            }
            "/qr.png" => TestResp::bytes("image/png", TINY_PNG.to_vec()),
            "/sso/v2/qrcode/check" => {
                assert_eq!(req.header("x-csrf-token"), Some("PassportCsrf123"));
                assert_eq!(req.header("x-requested-with"), Some("XMLHttpRequest"));
                match poll_count_bg.fetch_add(1, Ordering::SeqCst) {
                    0 => TestResp::json(
                        &json!({"retcode": 50_114_001, "msg": "waiting", "data": null}),
                    ),
                    1 => TestResp::json(
                        &json!({"retcode": 50_114_002, "msg": "scanned", "data": null}),
                    ),
                    _ => TestResp::json(&json!({
                        "retcode": 20_000_000,
                        "msg": "succ",
                        "data": { "url": format!("{weibo_base}/wbsso/login?ticket=ST-qr&retcode=0") }
                    })),
                }
            }
            _ => TestResp::status(404, "Not Found"),
        });

        let session = WeiboQrSession::start_for_test(
            passport_server.base_url(),
            weibo_server.base_url(),
            None,
        )
        .expect("start QR session");
        assert_eq!(session.qr_image_bytes(), TINY_PNG);
        assert_eq!(session.poll(None).unwrap(), QrPollOutcome::Waiting);
        assert_eq!(session.poll(None).unwrap(), QrPollOutcome::Scanned);

        let QrPollOutcome::Confirmed(result) = session.poll(None).unwrap() else {
            panic!("expected Confirmed outcome on third poll");
        };
        assert_eq!(
            result.kept_names(),
            &["SUB", "SUBP", "XSRF-TOKEN", "WBPSESS"]
        );
        let debug_text = format!("{result:?}");
        assert!(
            !debug_text.contains("_2A25QrSyntheticSub"),
            "Debug output must never expose serialized session contents"
        );

        let parsed = personal_cookies(&ResolvedCredential {
            source: CredentialSource::Keyring,
            value: Some(result.serialized().to_owned()),
        })
        .expect("serialized QR session must round-trip through personal_cookies");
        assert!(
            parsed
                .iter()
                .any(|c| c.name == "SUB" && c.domain == ".weibo.com" && c.expires.is_some())
        );
        assert!(
            parsed
                .iter()
                .any(|c| c.name == "WBPSESS" && c.domain == "weibo.com")
        );
    }

    #[test]
    fn qr_signin_handles_expired_canceled_and_visitor_rejection() {
        let weibo_server = TestHttpServer::start(|req| match req.path.as_str() {
            "/wbsso/login" => {
                TestResp::html(r#"<html><script>location.replace("/");</script></html>"#)
                    .with_header(
                        "Set-Cookie",
                        "SUB=_2AkVisitorOnlySub; Path=/; Max-Age=31536000",
                    )
            }
            "/" => TestResp::html("<html><title>Sina Visitor System</title></html>"),
            _ => TestResp::status(404, "Not Found"),
        });
        let weibo_base = weibo_server.base_url().to_owned();
        let step = Arc::new(AtomicUsize::new(0));
        let step_bg = Arc::clone(&step);

        let passport_server = TestHttpServer::start(move |req| match req.path.as_str() {
            "/sso/signin" => TestResp::html("<html>signin</html>"),
            "/sso/v2/qrcode/image" => {
                let host = req.header("host").unwrap_or("127.0.0.1");
                TestResp::json(&json!({
                    "retcode": 20_000_000,
                    "data": { "qrid": "3ExpiredQrId..", "image": format!("http://{host}/qr.png") }
                }))
            }
            "/qr.png" => TestResp::bytes("image/png", TINY_PNG.to_vec()),
            "/sso/v2/qrcode/check" => match step_bg.fetch_add(1, Ordering::SeqCst) {
                0 => TestResp::json(&json!({"retcode": 50_114_003, "msg": "expired"})),
                _ => TestResp::json(&json!({
                    "retcode": 20_000_000,
                    "data": { "url": format!("{weibo_base}/wbsso/login?ticket=ST-vis&retcode=0") }
                })),
            },
            _ => TestResp::status(404, "Not Found"),
        });

        let session = WeiboQrSession::start_for_test(
            passport_server.base_url(),
            weibo_server.base_url(),
            None,
        )
        .expect("start QR session");
        assert_eq!(session.poll(None).unwrap(), QrPollOutcome::Expired);

        let err = session
            .poll(None)
            .expect_err("visitor home page must reject QR sign-in");
        assert!(err.is_login_required());

        let cancel_event = StopEvent::new();
        cancel_event.set();
        assert!(session.poll(Some(&cancel_event)).unwrap_err().is_aborted());
    }

    #[test]
    fn qr_signin_allowlists_enforce_https_and_reject_untrusted_hosts() {
        let ok_img = Url::parse("https://v2.qr.weibo.cn/inf/gen?size=180").unwrap();
        assert!(validate_qr_image_url(&ok_img, false).is_ok());

        for bad in [
            "http://v2.qr.weibo.cn/inf/gen",
            "https://evil.example/qr.png",
            "https://v2.qr.weibo.cn:8443/inf/gen",
            "https://user@v2.qr.weibo.cn/inf/gen",
        ] {
            let u = Url::parse(bad).unwrap();
            assert!(validate_qr_image_url(&u, false).is_err(), "image url {bad}");
        }

        let ok_hop = Url::parse("https://passport.weibo.com/wbsso/login?retcode=0").unwrap();
        assert!(validate_production_handoff_url(&ok_hop, "/wbsso/login", true).is_ok());

        for bad in [
            "http://passport.weibo.com/wbsso/login",
            "https://evil.example/wbsso/login",
            "https://weibo.com:8443/",
            "https://passport.weibo.com/sso/signin",
            "https://passport.weibo.com/visitor/visitor",
            "https://weibo.com/?retcode=6102",
        ] {
            let u = Url::parse(bad).unwrap();
            let res = validate_common_handoff_url(&u)
                .and_then(|p| validate_production_handoff_url(&u, &p, false));
            assert!(res.is_err(), "handoff url {bad}");
        }
    }

    #[test]
    fn qr_signin_extracts_html_redirects_crossdomain_and_desktop_config() {
        let base = Url::parse("https://passport.weibo.com/wbsso/login").unwrap();
        assert_eq!(
            extract_html_redirect_url(
                r#"<script>window.location.href = "https://weibo.com/?retcode=0";</script>"#,
                &base
            )
            .unwrap()
            .as_str(),
            "https://weibo.com/?retcode=0"
        );
        assert_eq!(
            extract_html_redirect_url(
                r#"<meta http-equiv="refresh" content="0; url=&#39;https://weibo.com/&#39;">"#,
                &base
            )
            .unwrap()
            .as_str(),
            "https://weibo.com/"
        );
        assert_eq!(
            extract_crossdomain_url(
                r#"cb({"retcode":0,"crossDomainUrlList":["https://login.sina.com.cn/a","https://weibo.com/ajaxlogin.php?ticket=1"]});"#,
                "https://weibo.com"
            )
            .unwrap()
            .as_str(),
            "https://weibo.com/ajaxlogin.php?ticket=1"
        );
        assert_eq!(
            parse_desktop_config_account_uid(&desktop_config_html("1000000001")).as_deref(),
            Some("1000000001")
        );
        assert_eq!(
            parse_desktop_config_account_uid(
                r#"<script>window.$CONFIG = {"uid":1000000001,"user":{"idstr":"1000000002"}};</script>"#
            ),
            None
        );
    }

    #[test]
    fn qr_signin_allgroups_fallback_accepts_personal_groups_and_rejects_empty_groups() {
        let return_empty_groups = Arc::new(AtomicBool::new(false));
        let empty_bg = Arc::clone(&return_empty_groups);

        let weibo_server = TestHttpServer::start(move |req| match req.path.as_str() {
            "/wbsso/login" => TestResp::status(302, "Found")
                .with_header("Location", "/u/1000000001")
                .with_header(
                    "Set-Cookie",
                    "SUB=_2A25FallbackSub; Path=/; Max-Age=31536000; HttpOnly",
                )
                .with_header(
                    "Set-Cookie",
                    "SUBP=0033FallbackSubp; Path=/; Max-Age=31536000",
                ),
            // Non-root desktop SPA page with a decoy unexecuted redirect branch in JS:
            // once SUB is set on a Weibo landing route, handoff must stop without scraping it.
            "/u/1000000001" => TestResp::html(
                r#"<html><script>if(false){location.href="https://passport.weibo.com/sso/signin";}</script></html>"#,
            ),
            // Home page without window.$CONFIG triggers the /ajax/feed/allGroups fallback.
            "/" => TestResp::html("<html><body>Weibo SPA shell</body></html>")
                .with_header("Set-Cookie", "XSRF-TOKEN=FallbackXsrf; Path=/"),
            "/ajax/feed/allGroups" => {
                if empty_bg.load(Ordering::SeqCst) {
                    TestResp::json(&json!({"ok": 1, "groups": []}))
                } else {
                    TestResp::json(&json!({
                        "ok": 1,
                        "data": {
                            "groups": [
                                {"gid": "110001000000001", "title": "最新微博", "uid": "1000000001"}
                            ]
                        }
                    }))
                }
            }
            _ => TestResp::status(404, "Not Found"),
        });
        let weibo_base = weibo_server.base_url().to_owned();

        let passport_server = TestHttpServer::start(move |req| match req.path.as_str() {
            "/sso/signin" => TestResp::html("<html>signin</html>"),
            "/sso/v2/qrcode/image" => {
                let host = req.header("host").unwrap_or("127.0.0.1");
                TestResp::json(&json!({
                    "retcode": 20_000_000,
                    "data": { "qrid": "3FallbackQrId..", "image": format!("http://{host}/qr.png") }
                }))
            }
            "/qr.png" => TestResp::bytes("image/png", TINY_PNG.to_vec()),
            "/sso/v2/qrcode/check" => TestResp::json(&json!({
                "retcode": 20_000_000,
                "data": { "url": format!("{weibo_base}/wbsso/login?ticket=ST-fb&retcode=0") }
            })),
            _ => TestResp::status(404, "Not Found"),
        });

        let session = WeiboQrSession::start_for_test(
            passport_server.base_url(),
            weibo_server.base_url(),
            None,
        )
        .expect("start QR session");
        let confirmed = session.poll(None).expect("fallback verification succeeds");
        assert!(matches!(confirmed, QrPollOutcome::Confirmed(_)));

        return_empty_groups.store(true, Ordering::SeqCst);
        let session2 = WeiboQrSession::start_for_test(
            passport_server.base_url(),
            weibo_server.base_url(),
            None,
        )
        .expect("start second QR session");
        let err = session2
            .poll(None)
            .expect_err("empty allGroups must not validate a personal session");
        assert!(err.is_login_required());
    }
}
