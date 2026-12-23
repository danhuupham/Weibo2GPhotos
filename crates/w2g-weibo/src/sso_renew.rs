//! Silent Sina SSO renewal (`login.sina.com.cn/sso/login.php` -> `passport.weibo.com/wbsso/login`)
//! for personal Weibo sessions backed by Sina's rolling `.login.sina.com.cn` `ALC` auto-login
//! credential and a verified Weibo account UID.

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
use crate::personal_session::{
    is_runtime_weibo_cookie, is_sso_renewal_cookie, is_valid_account_uid,
    serialize_personal_session_within_limit,
};
use crate::session::{
    NormalizedWeiboCookie, ParsedWeiboCookieInput, StorageCookie, WeiboCookieJar,
    current_epoch_seconds, has_sina_sso_renewal_at, is_allowed_personal_cookie, is_cookie_expired,
    is_sina_sso_domain, is_valid_auth_cookie_value, is_weibo_personal_domain,
    parse_weibo_cookie_input, personal_domain_scope,
};

/// Default Sina SSO gateway endpoint used by `weibo.com` to silently re-issue expired `SUB` cookies.
pub const DEFAULT_SINA_SSO_LOGIN_URL: &str = "https://login.sina.com.cn/sso/login.php";

/// Default minimum cooldown between silent Sina SSO renewal attempts within one client instance.
pub const DEFAULT_SSO_RENEW_COOLDOWN: Duration = Duration::from_secs(300);

/// Default cooldown sharing a transient Sina SSO network failure across concurrent callers.
pub const DEFAULT_SSO_TRANSIENT_COOLDOWN: Duration = Duration::from_secs(15);

const MAX_SSO_REDIRECT_HOPS: usize = 6;
const SSO_CLIENT_VERSION: &str = "0.6.36";
const SSO_BOOTSTRAP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const SSO_BOOTSTRAP_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const ALLOWED_PRODUCTION_SSO_HOSTS: [&str; 3] =
    ["login.sina.com.cn", "passport.weibo.com", "weibo.com"];
const HTML_ACCEPT_VALUE: HeaderValue =
    HeaderValue::from_static("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8");

static LOCATION_REPLACE_RE: LazyLock<Regex> = LazyLock::new(|| {
    w2g_core::compile_regex(r#"location\.replace\(\s*(?:"([^"]+)"|'([^']+)')\s*\)"#)
});

static META_REFRESH_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    w2g_core::compile_regex(r#"(?i)<meta\b[^>]*http-equiv\s*=\s*['"]?refresh['"]?[^>]*>"#)
});

static CONTENT_ATTR_RE: LazyLock<Regex> =
    LazyLock::new(|| w2g_core::compile_regex(r#"(?i)\bcontent\s*=\s*(?:"([^"]*)"|'([^']*)')"#));

/// Test-only loopback fixture endpoints for offline SSO renewal tests.
///
/// Compiled exclusively under `#[cfg(test)]` so production builds never accept custom SSO URLs or
/// loopback HTTP transports.
#[cfg(test)]
#[derive(Debug, Clone)]
pub(crate) struct TestSsoEndpoints {
    pub(crate) weibo_base_url: String,
    pub(crate) sso_login_url: String,
}

#[derive(Debug, Clone)]
pub(crate) struct SsoRenewalResult {
    /// Verified numeric Weibo account UID confirmed via first-party `weibo.com` `window.$CONFIG`
    /// (and any explicit Sina SSO `uid` / `userinfo.uniqueid` returned during the ticket exchange).
    pub(crate) account_uid: String,
    /// Essential `.weibo.com`, `.login.sina.com.cn`, and `.sina.com.cn` cookies to persist.
    pub(crate) persistent_cookies: Vec<StorageCookie>,
    /// Runtime `.weibo.com` session cookies (`SUB`, `SUBP`, `XSRF-TOKEN`, `WBPSESS`) for `cookie_jar`.
    pub(crate) runtime_jar_cookies: Vec<StorageCookie>,
    /// Renewal-only cookies (`.login.sina.com.cn`, `.sina.com.cn`, and `.weibo.com` `SCF`/`ALF`).
    pub(crate) sso_cookies: Vec<StorageCookie>,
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

/// Extract the authenticated numeric Weibo account UID from `GET https://weibo.com/` desktop SPA
/// bootstrap HTML (`window.$CONFIG = { "uid": ..., "user": { "id": ..., "idstr": "..." } }`).
///
/// Scans direct `window.$CONFIG = { ... }` assignments (ignoring property writes like
/// `window.$CONFIG.meta = ...` and earlier mentions such as `window.$CONFIG = window.$CONFIG || {}`).
/// Requires both top-level `uid` and `user.idstr` to be valid non-zero numeric UIDs that agree
/// (and also agree with `user.id` when present). Visitor/unauthenticated, malformed, or
/// conflicting pages return `None`.
#[must_use]
pub(crate) fn parse_desktop_config_account_uid(html: &str) -> Option<String> {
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
        let user = obj.get("user")?.as_object()?;
        let user_idstr = json_uid_value(user.get("idstr")?)?;
        if user_idstr != top_uid {
            return None;
        }
        if let Some(user_id_val) = user.get("id") {
            let user_id = json_uid_value(user_id_val)?;
            if user_id != top_uid {
                return None;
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

fn record_hop_uid(
    uid: String,
    expected_account_uid: Option<&str>,
    observed_hop_uid: &mut Option<String>,
) -> Result<(), WeiboError> {
    if let Some(expected) = expected_account_uid
        && uid != expected
    {
        return Err(WeiboError::login_required(
            "Sina SSO renewal returned a different Weibo account; keeping existing login unchanged",
        ));
    }
    match observed_hop_uid.as_deref() {
        Some(prev) if prev != uid => {
            return Err(WeiboError::login_required(
                "Sina SSO ticket exchange returned inconsistent Weibo account identifiers",
            ));
        }
        None => *observed_hop_uid = Some(uid),
        Some(_) => {}
    }
    Ok(())
}

fn validate_sso_hop_json_object(
    obj: &serde_json::Map<String, Value>,
    expected_account_uid: Option<&str>,
    observed_hop_uid: &mut Option<String>,
) -> Result<(), WeiboError> {
    if let Some(retcode) = obj.get("retcode") {
        let ok = match retcode {
            Value::Number(n) => n.as_i64() == Some(0),
            Value::String(s) => s.trim() == "0",
            _ => false,
        };
        if !ok {
            return Err(WeiboError::login_required(
                "Sina SSO renewal rejected by SSO gateway",
            ));
        }
    }
    if obj.get("result").and_then(Value::as_bool) == Some(false) {
        return Err(WeiboError::login_required(
            "Sina SSO ticket exchange returned result=false",
        ));
    }
    if let Some(uid_val) = obj.get("uid") {
        let Some(uid) = json_uid_value(uid_val) else {
            return Err(WeiboError::login_required(
                "Sina SSO renewal returned an invalid account identifier",
            ));
        };
        record_hop_uid(uid, expected_account_uid, observed_hop_uid)?;
    }
    if let Some(uniqueid_val) = obj.get("userinfo").and_then(|u| u.get("uniqueid")) {
        let Some(uniqueid) = json_uid_value(uniqueid_val) else {
            return Err(WeiboError::login_required(
                "Sina SSO ticket exchange returned an invalid account identifier",
            ));
        };
        record_hop_uid(uniqueid, expected_account_uid, observed_hop_uid)?;
    }
    Ok(())
}

fn check_sso_hop_json_identity(
    body: &str,
    expected_account_uid: Option<&str>,
    observed_hop_uid: &mut Option<String>,
) -> Result<(), WeiboError> {
    let trimmed = body.trim();
    if trimmed.starts_with('{')
        && let Some(json_slice) = extract_balanced_json_object(trimmed)
        && let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(json_slice)
    {
        validate_sso_hop_json_object(&obj, expected_account_uid, observed_hop_uid)?;
    }

    for (open, _) in body.match_indices('(') {
        let Some(after_open) = body.get(open + 1..).map(str::trim_start) else {
            continue;
        };
        if !after_open.starts_with('{') {
            continue;
        }
        let Some(json_slice) = extract_balanced_json_object(after_open) else {
            continue;
        };
        if !after_open
            .get(json_slice.len()..)
            .is_some_and(|rest| rest.trim_start().starts_with(')'))
        {
            continue;
        }
        if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(json_slice) {
            validate_sso_hop_json_object(&obj, expected_account_uid, observed_hop_uid)?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn is_loopback_url(raw: &str) -> bool {
    let Ok(parsed) = Url::parse(raw) else {
        return false;
    };
    matches!(
        parsed.host_str().map(str::to_ascii_lowercase).as_deref(),
        Some("127.0.0.1" | "localhost" | "[::1]")
    )
}

pub(crate) fn can_attempt_sso_renewal(
    sso_cookies: &[StorageCookie],
    verified_account_uid: Option<&str>,
) -> bool {
    verified_account_uid.is_some_and(is_valid_account_uid)
        && has_sina_sso_renewal_at(sso_cookies, current_epoch_seconds())
}

fn decode_basic_html_entities(raw: &str) -> String {
    raw.replace("&amp;", "&")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&quot;", "\"")
}

pub(crate) fn extract_html_redirect_url(body: &str, base: &Url) -> Option<Url> {
    if let Some(caps) = LOCATION_REPLACE_RE.captures(body)
        && let Some(raw_match) = caps.get(1).or_else(|| caps.get(2))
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

fn has_rejected_retcode(url: &Url) -> Option<String> {
    url.query_pairs().find_map(|(k, v)| {
        let trimmed = v.trim();
        (k.eq_ignore_ascii_case("retcode") && !trimmed.is_empty() && trimmed != "0").then(|| {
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

fn validate_common_sso_hop(url: &Url) -> Result<String, WeiboError> {
    if !url.username().is_empty() || url.password().is_some() {
        return Err(WeiboError::network(
            "Blocked SSO redirect URL with embedded credentials",
        ));
    }
    if let Some(retcode) = has_rejected_retcode(url) {
        return Err(WeiboError::login_required(format!(
            "Sina SSO renewal rejected (retcode={retcode})"
        )));
    }
    let path_lower = url.path().to_ascii_lowercase();
    if path_lower.starts_with("/sso/signin") || path_lower.starts_with("/visitor/") {
        return Err(WeiboError::login_required(
            "Sina SSO renewal redirected to interactive sign-in",
        ));
    }
    Ok(path_lower)
}

pub(crate) fn validate_production_sso_hop_url(
    url: &Url,
    is_initial_hop: bool,
) -> Result<(), WeiboError> {
    let path_lower = validate_common_sso_hop(url)?;
    if url.scheme() != "https" || url.port().is_some() {
        return Err(WeiboError::network(
            "Blocked non-HTTPS or non-standard-port redirect during Sina SSO renewal",
        ));
    }
    let host = url.host_str().map(str::to_ascii_lowercase);
    let Some(host_str) = host.as_deref() else {
        return Err(WeiboError::network(
            "Blocked redirect without host during Sina SSO renewal",
        ));
    };
    if !ALLOWED_PRODUCTION_SSO_HOSTS.contains(&host_str) {
        return Err(WeiboError::network(
            "Blocked unexpected redirect host during Sina SSO renewal",
        ));
    }
    if !is_initial_hop && host_str == "weibo.com" && path_lower.starts_with("/login.php") {
        return Err(WeiboError::login_required(
            "Sina SSO renewal redirected to Weibo login",
        ));
    }
    Ok(())
}

#[cfg(test)]
fn validate_test_sso_hop_url(
    url: &Url,
    endpoints: &TestSsoEndpoints,
    is_initial_hop: bool,
) -> Result<(), WeiboError> {
    let path_lower = validate_common_sso_hop(url)?;
    if !is_loopback_url(&endpoints.weibo_base_url) || !is_loopback_url(&endpoints.sso_login_url) {
        return Err(WeiboError::network(
            "Test SSO endpoints must use loopback URLs",
        ));
    }
    if !matches!(url.scheme(), "http" | "https") {
        return Err(WeiboError::network(
            "Blocked non-HTTP redirect scheme during Sina SSO renewal",
        ));
    }
    let allowed_pair = |raw: &str| {
        Url::parse(raw).ok().map(|u| {
            (
                u.host_str().map(str::to_ascii_lowercase),
                u.port_or_known_default(),
            )
        })
    };
    let target = (
        url.host_str().map(str::to_ascii_lowercase),
        url.port_or_known_default(),
    );
    let matches_weibo = allowed_pair(&endpoints.weibo_base_url).as_ref() == Some(&target);
    let matches_sso = allowed_pair(&endpoints.sso_login_url).as_ref() == Some(&target);
    if !matches_weibo && !matches_sso {
        return Err(WeiboError::network(
            "Blocked unexpected redirect host during Sina SSO renewal",
        ));
    }
    if !is_initial_hop && matches_weibo && path_lower.starts_with("/login.php") {
        return Err(WeiboError::login_required(
            "Sina SSO renewal redirected to Weibo login",
        ));
    }
    Ok(())
}

fn is_usable_cookie_value(val: &str) -> bool {
    !val.is_empty() && !val.eq_ignore_ascii_case("deleted") && is_valid_auth_cookie_value(val)
}

fn has_fresh_weibo_sub(jar: &WeiboCookieJar, weibo_host: &str, now_epoch: f64) -> bool {
    jar.snapshot().iter().any(|c| {
        c.name == "SUB"
            && is_usable_cookie_value(&c.value)
            && !is_cookie_expired(c, now_epoch)
            && (is_weibo_personal_domain(&c.domain) || c.domain.eq_ignore_ascii_case(weibo_host))
    })
}

fn seed_temp_jar(
    sso_cookies: &[StorageCookie],
    now_epoch: f64,
    #[cfg(test)] test_endpoints: Option<&TestSsoEndpoints>,
) -> Arc<WeiboCookieJar> {
    let temp_jar = Arc::new(WeiboCookieJar::new());
    #[cfg(test)]
    let test_sso_target = test_endpoints
        .filter(|ep| is_loopback_url(&ep.weibo_base_url) && is_loopback_url(&ep.sso_login_url))
        .and_then(|ep| Url::parse(&ep.sso_login_url).ok())
        .and_then(|u| {
            let secure = u.scheme().eq_ignore_ascii_case("https");
            u.host_str().map(|h| (h.to_ascii_lowercase(), secure))
        });

    for cookie in sso_cookies {
        if is_cookie_expired(cookie, now_epoch) || !is_valid_auth_cookie_value(&cookie.value) {
            continue;
        }
        if is_sina_sso_domain(&cookie.domain) {
            temp_jar.set_cookie(cookie.clone());
            #[cfg(test)]
            if let Some((ref host, secure)) = test_sso_target {
                let mut mirrored = cookie.clone();
                mirrored.domain.clone_from(host);
                mirrored.secure = secure;
                temp_jar.set_cookie(mirrored);
            }
        } else if is_weibo_personal_domain(&cookie.domain)
            && matches!(cookie.name.as_str(), "SCF" | "ALF")
        {
            temp_jar.set_cookie(cookie.clone());
        }
    }
    temp_jar
}

fn preserve_existing_sso_tokens(
    persistent: &mut Vec<StorageCookie>,
    existing_sso: &[StorageCookie],
    now_epoch: f64,
) {
    for existing in existing_sso {
        if !matches!(existing.name.as_str(), "ALC" | "SVB" | "SCF")
            || is_cookie_expired(existing, now_epoch)
            || !is_allowed_personal_cookie(existing)
        {
            continue;
        }
        let Some(scope) = personal_domain_scope(&existing.domain) else {
            continue;
        };
        let same_scope_present = persistent
            .iter()
            .any(|c| c.name == existing.name && personal_domain_scope(&c.domain) == Some(scope));
        if !same_scope_present {
            persistent.push(existing.clone());
        }
    }
}

fn collect_refreshed_cookies(
    temp_jar: &WeiboCookieJar,
    existing_sso: &[StorageCookie],
    expected_account_uid: &str,
    now_epoch: f64,
    #[cfg(test)] test_endpoints: Option<&TestSsoEndpoints>,
) -> Result<SsoRenewalResult, WeiboError> {
    let mut persistent: Vec<StorageCookie> = Vec::new();
    let mut runtime_jar_cookies: Vec<StorageCookie> = Vec::new();
    #[cfg(test)]
    let mut loopback_login_overrides: Vec<StorageCookie> = Vec::new();

    #[cfg(test)]
    let test_hosts = test_endpoints
        .filter(|ep| is_loopback_url(&ep.weibo_base_url) && is_loopback_url(&ep.sso_login_url))
        .and_then(|ep| {
            let w = Url::parse(&ep.weibo_base_url).ok()?;
            let s = Url::parse(&ep.sso_login_url).ok()?;
            Some((
                w.host_str()?.to_ascii_lowercase(),
                w.scheme().eq_ignore_ascii_case("https"),
                s.host_str()?.to_ascii_lowercase(),
            ))
        });

    for mut cookie in temp_jar.snapshot() {
        if is_cookie_expired(&cookie, now_epoch) || !is_usable_cookie_value(&cookie.value) {
            continue;
        }
        #[cfg(test)]
        if let Some((ref weibo_host, _, ref sso_host)) = test_hosts {
            if cookie.domain.eq_ignore_ascii_case(sso_host)
                && crate::session::ESSENTIAL_SINA_LOGIN_COOKIE_NAMES.contains(&cookie.name.as_str())
            {
                ".login.sina.com.cn".clone_into(&mut cookie.domain);
                "/".clone_into(&mut cookie.path);
                cookie.secure = true;
                loopback_login_overrides.push(cookie);
                continue;
            }
            if cookie.domain.eq_ignore_ascii_case(weibo_host) {
                if crate::session::ESSENTIAL_WEIBO_COOKIE_NAMES.contains(&cookie.name.as_str()) {
                    let mut canonical = cookie.clone();
                    ".weibo.com".clone_into(&mut canonical.domain);
                    "/".clone_into(&mut canonical.path);
                    canonical.secure = true;
                    if is_runtime_weibo_cookie(&canonical) {
                        runtime_jar_cookies.push(cookie);
                        runtime_jar_cookies.push(canonical.clone());
                    }
                    persistent.push(canonical);
                }
                continue;
            }
            if sso_host != weibo_host && cookie.domain.eq_ignore_ascii_case(sso_host) {
                if crate::session::ESSENTIAL_SINA_SSO_COOKIE_NAMES.contains(&cookie.name.as_str()) {
                    ".sina.com.cn".clone_into(&mut cookie.domain);
                    "/".clone_into(&mut cookie.path);
                    cookie.secure = true;
                    persistent.push(cookie);
                }
                continue;
            }
        }
        if is_allowed_personal_cookie(&cookie) {
            cookie.secure = true;
            if is_runtime_weibo_cookie(&cookie) {
                runtime_jar_cookies.push(cookie.clone());
            }
            persistent.push(cookie);
        }
    }

    #[cfg(test)]
    for override_cookie in loopback_login_overrides {
        persistent.retain(|c| {
            !(c.name == override_cookie.name && crate::session::is_sina_login_domain(&c.domain))
        });
        persistent.push(override_cookie);
    }

    preserve_existing_sso_tokens(&mut persistent, existing_sso, now_epoch);

    let has_sub = persistent
        .iter()
        .any(|c| c.name == "SUB" && is_weibo_personal_domain(&c.domain));
    if !has_sub {
        return Err(WeiboError::login_required(
            "Sina SSO renewal did not issue a fresh Weibo SUB cookie",
        ));
    }

    #[cfg(test)]
    if let Some((ref weibo_host, weibo_secure, _)) = test_hosts {
        for cookie in &persistent {
            if is_runtime_weibo_cookie(cookie)
                && !runtime_jar_cookies
                    .iter()
                    .any(|c| c.domain.eq_ignore_ascii_case(weibo_host) && c.name == cookie.name)
            {
                let mut mirrored = cookie.clone();
                mirrored.domain.clone_from(weibo_host);
                mirrored.secure = weibo_secure;
                runtime_jar_cookies.push(mirrored);
            }
        }
    }

    let sso_cookies = persistent
        .iter()
        .filter(|c| is_sso_renewal_cookie(c))
        .cloned()
        .collect();

    Ok(SsoRenewalResult {
        account_uid: expected_account_uid.to_owned(),
        persistent_cookies: persistent,
        runtime_jar_cookies,
        sso_cookies,
    })
}

/// Verify in the isolated renewal jar that the newly minted `SUB` belongs to a valid authenticated
/// Weibo account via `GET https://weibo.com/` (`window.$CONFIG.uid` and `window.$CONFIG.user.idstr`),
/// requiring exact agreement with `expected_account_uid` (for silent renewal) and any `observed_hop_uid`.
fn verify_account_identity(
    http: &Client,
    weibo_base_url: &str,
    expected_account_uid: Option<&str>,
    observed_hop_uid: Option<&str>,
    stop_event: Option<&StopEvent>,
) -> Result<String, WeiboError> {
    if stop_event.is_some_and(StopEvent::is_set) {
        return Err(WeiboError::aborted(
            "Sina SSO renewal aborted by stop request",
        ));
    }
    let url = format!("{}/", weibo_base_url.trim_end_matches('/'));
    let mut resp = http
        .get(&url)
        .header(USER_AGENT, HeaderValue::from_static(DESKTOP_USER_AGENT))
        .header(ACCEPT, HTML_ACCEPT_VALUE)
        .header(REFERER, url.as_str())
        .send()
        .map_err(|e| {
            let clean = e.without_url();
            WeiboError::transport(
                format!("Sina SSO account verification request failed: {clean}"),
                clean,
            )
        })?;
    if resp.status().is_redirection() {
        return Err(WeiboError::login_required(
            "Sina SSO renewal redirected during account verification",
        ));
    }
    let body = handle_response(&mut resp, "SSO account verification")?;
    let Some(verified_uid) = parse_desktop_config_account_uid(&body) else {
        return Err(WeiboError::login_required(
            "Sina SSO renewal could not establish a verified Weibo account identity",
        ));
    };
    if let Some(expected) = expected_account_uid
        && verified_uid != expected
    {
        return Err(WeiboError::login_required(
            "Sina SSO renewal returned a different Weibo account; keeping existing login unchanged",
        ));
    }
    if let Some(hop_uid) = observed_hop_uid
        && verified_uid != hop_uid
    {
        return Err(WeiboError::login_required(
            "Sina SSO ticket exchange returned an inconsistent Weibo account identity",
        ));
    }
    Ok(verified_uid)
}

fn build_sso_entry_url(
    sso_login_url: &str,
    weibo_base_url: &str,
    now_epoch: f64,
) -> Result<Url, WeiboError> {
    let mut entry = Url::parse(sso_login_url)
        .map_err(|e| WeiboError::network(format!("Invalid Sina SSO login URL: {e}")))?;
    let return_url = format!("{}/", weibo_base_url.trim_end_matches('/'));
    let rand_str = format!("{now_epoch:.3}");
    entry
        .query_pairs_mut()
        .append_pair("url", &return_url)
        .append_pair("_rand", &rand_str)
        .append_pair("gateway", "1")
        .append_pair("service", "miniblog")
        .append_pair("entry", "miniblog")
        .append_pair("useticket", "1")
        .append_pair("returntype", "META")
        .append_pair("sudaref", "")
        .append_pair("_client_version", SSO_CLIENT_VERSION);
    Ok(entry)
}

fn follow_sso_hops(
    http: &Client,
    temp_jar: &WeiboCookieJar,
    weibo_base_url: &str,
    expected_account_uid: Option<&str>,
    mut current_url: Url,
    stop_event: Option<&StopEvent>,
    #[cfg(test)] test_endpoints: Option<&TestSsoEndpoints>,
) -> Result<Option<String>, WeiboError> {
    let weibo_target = Url::parse(weibo_base_url).ok().map(|u| {
        (
            u.host_str().map(str::to_ascii_lowercase),
            u.port_or_known_default(),
        )
    });
    let weibo_host = weibo_target
        .as_ref()
        .and_then(|(h, _)| h.clone())
        .unwrap_or_else(|| "weibo.com".to_owned());
    let referer = format!("{}/", weibo_base_url.trim_end_matches('/'));
    let mut observed_hop_uid: Option<String> = None;

    let validate_hop = |url: &Url, initial: bool| -> Result<(), WeiboError> {
        #[cfg(test)]
        if let Some(ep) = test_endpoints {
            return validate_test_sso_hop_url(url, ep, initial);
        }
        validate_production_sso_hop_url(url, initial)
    };

    for hop in 0..MAX_SSO_REDIRECT_HOPS {
        if stop_event.is_some_and(StopEvent::is_set) {
            return Err(WeiboError::aborted(
                "Sina SSO renewal aborted by stop request",
            ));
        }
        validate_hop(&current_url, hop == 0)?;
        let mut resp = http
            .get(current_url.clone())
            .header(USER_AGENT, HeaderValue::from_static(DESKTOP_USER_AGENT))
            .header(ACCEPT, HTML_ACCEPT_VALUE)
            .header(REFERER, referer.as_str())
            .send()
            .map_err(|e| {
                let clean = e.without_url();
                WeiboError::transport(format!("Sina SSO renewal hop failed: {clean}"), clean)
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

        let on_weibo_home = weibo_target.as_ref()
            == Some(&(
                current_url.host_str().map(str::to_ascii_lowercase),
                current_url.port_or_known_default(),
            ))
            && current_url.path() == "/";
        let minted_sub = has_fresh_weibo_sub(temp_jar, &weibo_host, current_epoch_seconds());

        if let Some(next) = next_location {
            validate_hop(&next, false)?;
            current_url = next;
            continue;
        }
        if !status.is_success() {
            return Err(WeiboError::network_with(
                format!("Sina SSO renewal returned HTTP {}", status.as_u16()),
                None,
                Some(status.as_u16()),
            ));
        }

        // Once we have landed on `weibo.com/` with a freshly minted `SUB`, do not scan the
        // desktop SPA HTML for unrelated `location.replace` snippets.
        if hop > 0 && on_weibo_home && minted_sub {
            break;
        }

        let body = read_capped_text(&mut resp, "Sina SSO renewal")?;
        check_sso_hop_json_identity(&body, expected_account_uid, &mut observed_hop_uid)?;
        if let Some(next) = extract_html_redirect_url(&body, &current_url) {
            validate_hop(&next, false)?;
            current_url = next;
            continue;
        }
        break;
    }
    Ok(observed_hop_uid)
}

fn run_personal_sso_exchange(
    sso_cookies: &[StorageCookie],
    expected_account_uid: Option<&str>,
    request_timeout: Duration,
    connect_timeout: Duration,
    stop_event: Option<&StopEvent>,
    #[cfg(test)] test_endpoints: Option<&TestSsoEndpoints>,
) -> Result<SsoRenewalResult, WeiboError> {
    if stop_event.is_some_and(StopEvent::is_set) {
        return Err(WeiboError::aborted(
            "Sina SSO renewal aborted by stop request",
        ));
    }
    if let Some(expected) = expected_account_uid
        && !is_valid_account_uid(expected)
    {
        return Err(WeiboError::login_required(
            "Cannot renew Weibo session without a verified account identity",
        ));
    }
    let now_epoch = current_epoch_seconds();
    if !has_sina_sso_renewal_at(sso_cookies, now_epoch) {
        return Err(WeiboError::login_required(
            "No unexpired Sina SSO ALC cookie available for silent renewal",
        ));
    }

    #[cfg(test)]
    let (weibo_base_url, sso_login_url, use_test_dns) = match test_endpoints {
        Some(ep) => (ep.weibo_base_url.as_str(), ep.sso_login_url.as_str(), true),
        None => (DEFAULT_WEIBO_BASE_URL, DEFAULT_SINA_SSO_LOGIN_URL, false),
    };
    #[cfg(not(test))]
    let (weibo_base_url, sso_login_url, use_test_dns) =
        (DEFAULT_WEIBO_BASE_URL, DEFAULT_SINA_SSO_LOGIN_URL, false);

    let temp_jar = seed_temp_jar(
        sso_cookies,
        now_epoch,
        #[cfg(test)]
        test_endpoints,
    );

    let mut builder = Client::builder()
        .cookie_provider(Arc::clone(&temp_jar))
        .redirect(Policy::none())
        .connect_timeout(connect_timeout.min(request_timeout))
        .timeout(request_timeout);
    if !use_test_dns {
        builder = builder.dns_resolver(Arc::new(w2g_core::net::FastestIpResolver::for_weibo()));
    }
    let http = builder
        .build()
        .map_err(|e| WeiboError::network(format!("Failed to build Sina SSO client: {e}")))?;

    let entry_url = build_sso_entry_url(sso_login_url, weibo_base_url, now_epoch)?;
    let observed_hop_uid = follow_sso_hops(
        &http,
        &temp_jar,
        weibo_base_url,
        expected_account_uid,
        entry_url,
        stop_event,
        #[cfg(test)]
        test_endpoints,
    )?;

    let weibo_host = Url::parse(weibo_base_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .unwrap_or_else(|| "weibo.com".to_owned());
    if !has_fresh_weibo_sub(&temp_jar, &weibo_host, current_epoch_seconds()) {
        return Err(WeiboError::login_required(
            "Sina SSO renewal did not issue a fresh Weibo SUB cookie",
        ));
    }

    // Confirm the newly minted session in `temp_jar` belongs to a verified Weibo account
    // (matching `expected_account_uid` for silent renewal and any hop-level UID) before
    // collecting any cookies for `WeiboClient::cookie_jar` or OS keyring persistence.
    let verified_uid = verify_account_identity(
        &http,
        weibo_base_url,
        expected_account_uid,
        observed_hop_uid.as_deref(),
        stop_event,
    )?;

    collect_refreshed_cookies(
        &temp_jar,
        sso_cookies,
        &verified_uid,
        current_epoch_seconds(),
        #[cfg(test)]
        test_endpoints,
    )
}

/// Perform a bounded, single-flight Sina SSO silent renewal in an isolated cookie jar and verify
/// that the renewed session belongs to `expected_account_uid` before returning any cookies.
pub(crate) fn renew_personal_sso(
    sso_cookies: &[StorageCookie],
    expected_account_uid: &str,
    request_timeout: Duration,
    connect_timeout: Duration,
    stop_event: Option<&StopEvent>,
    #[cfg(test)] test_endpoints: Option<&TestSsoEndpoints>,
) -> Result<SsoRenewalResult, WeiboError> {
    run_personal_sso_exchange(
        sso_cookies,
        Some(expected_account_uid),
        request_timeout,
        connect_timeout,
        stop_event,
        #[cfg(test)]
        test_endpoints,
    )
}

fn prepare_weibo_cookie_for_save_inner(
    raw: &str,
    #[cfg(test)] test_endpoints: Option<&TestSsoEndpoints>,
) -> Result<Option<NormalizedWeiboCookie>, WeiboError> {
    match parse_weibo_cookie_input(raw)? {
        ParsedWeiboCookieInput::Empty => Ok(None),
        ParsedWeiboCookieInput::Ready(norm) => Ok(Some(norm)),
        ParsedWeiboCookieInput::NeedsSsoBootstrap {
            sso_cookies,
            dropped_count,
        } => {
            let mut bootstrapped = run_personal_sso_exchange(
                &sso_cookies,
                None,
                SSO_BOOTSTRAP_REQUEST_TIMEOUT,
                SSO_BOOTSTRAP_CONNECT_TIMEOUT,
                None,
                #[cfg(test)]
                test_endpoints,
            )?;
            let serialized = serialize_personal_session_within_limit(
                Some(&bootstrapped.account_uid),
                &mut bootstrapped.persistent_cookies,
            )
            .ok_or_else(|| {
                WeiboError::login_required(format!(
                    "Invalid WEIBO_COOKIE: essential cookies exceed the {MAX_KEYRING_SECRET_BYTES}-byte OS keyring limit."
                ))
            })?;
            let kept_names: Vec<String> = bootstrapped
                .persistent_cookies
                .iter()
                .filter(|c| is_weibo_personal_domain(&c.domain))
                .map(|c| c.name.clone())
                .collect();
            let sso_auto_renew =
                has_sina_sso_renewal_at(&bootstrapped.persistent_cookies, current_epoch_seconds());
            Ok(Some(NormalizedWeiboCookie {
                serialized,
                kept_names,
                dropped_count,
                sso_auto_renew,
            }))
        }
    }
}

/// Normalize a user-supplied Weibo credential for OS keyring storage, bootstrapping `.weibo.com`
/// cookies and the verified account UID via Sina SSO when given an `ALC`-only table.
///
/// Inputs that already contain a fresh `.weibo.com` `SUB` cookie are normalized completely offline
/// with zero network requests. When the input provides an unexpired `.login.sina.com.cn` `ALC`
/// cookie without a fresh `.weibo.com` `SUB` (such as copying only the `DevTools` Cookies table from
/// `https://login.sina.com.cn/favicon.ico`), performs one bounded Sina SSO exchange in an isolated
/// cookie jar to mint fresh `.weibo.com` cookies and persist the verified `account_uid`.
pub fn prepare_weibo_cookie_for_save(
    raw: &str,
) -> Result<Option<NormalizedWeiboCookie>, WeiboError> {
    prepare_weibo_cookie_for_save_inner(
        raw,
        #[cfg(test)]
        None,
    )
}

#[cfg(test)]
pub(crate) fn prepare_weibo_cookie_for_save_with_endpoints(
    raw: &str,
    endpoints: &TestSsoEndpoints,
) -> Result<Option<NormalizedWeiboCookie>, WeiboError> {
    prepare_weibo_cookie_for_save_inner(raw, Some(endpoints))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_html_redirect_handles_location_replace_and_meta_refresh() {
        let base = Url::parse(DEFAULT_SINA_SSO_LOGIN_URL).unwrap();

        let meta_only = r#"<html><head><meta http-equiv="refresh" content="0; url=&#39;https://passport.weibo.com/wbsso/login?ticket=ST-1&amp;retcode=0&#39;"/></head></html>"#;
        assert_eq!(
            extract_html_redirect_url(meta_only, &base)
                .unwrap()
                .as_str(),
            "https://passport.weibo.com/wbsso/login?ticket=ST-1&retcode=0"
        );

        let js_replace = r#"<html><script>location.replace("https://passport.weibo.com/wbsso/login?ssosavestate=1900000000&url=https%3A%2F%2Fweibo.com%2F&ticket=ST-2&retcode=0");</script></html>"#;
        assert_eq!(
            extract_html_redirect_url(js_replace, &base)
                .unwrap()
                .as_str(),
            "https://passport.weibo.com/wbsso/login?ssosavestate=1900000000&url=https%3A%2F%2Fweibo.com%2F&ticket=ST-2&retcode=0"
        );

        let empty_meta =
            r#"<html><head><meta http-equiv="refresh" content="0; url="/></head></html>"#;
        assert!(extract_html_redirect_url(empty_meta, &base).is_none());
    }

    #[test]
    fn validate_production_sso_hop_url_enforces_https_allowlist_and_rejects_failure_codes() {
        let ok_urls = [
            (
                "https://login.sina.com.cn/sso/login.php?gateway=1&retcode=0",
                true,
            ),
            (
                "https://passport.weibo.com/wbsso/login?ticket=ST-ok&retcode=0",
                false,
            ),
            ("https://weibo.com/?retcode=0", false),
        ];
        for (raw, initial) in ok_urls {
            let u = Url::parse(raw).unwrap();
            validate_production_sso_hop_url(&u, initial)
                .unwrap_or_else(|e| panic!("expected {raw} to pass: {e}"));
        }

        let rejected_login = [
            "https://weibo.com/?display=0&retcode=6102",
            "https://passport.weibo.com/sso/signin?entry=miniblog",
            "https://passport.weibo.com/visitor/visitor?a=enter",
            "https://weibo.com/login.php?url=https%3A%2F%2Fweibo.com%2F",
        ];
        for raw in rejected_login {
            let u = Url::parse(raw).unwrap();
            let err = validate_production_sso_hop_url(&u, false).expect_err(raw);
            assert!(err.is_login_required(), "raw={raw}, err={err:?}");
        }

        let mut with_embedded_creds =
            Url::parse("https://passport.weibo.com/wbsso/login?ticket=ST-1").unwrap();
        with_embedded_creds.set_username("demo").unwrap();
        with_embedded_creds.set_password(Some("demo")).unwrap();

        let blocked_hosts = [
            Url::parse("http://passport.weibo.com/wbsso/login?ticket=ST-1").unwrap(),
            Url::parse("https://passport.weibo.com:8443/wbsso/login?ticket=ST-1").unwrap(),
            Url::parse("https://evil.example/wbsso/login?ticket=ST-1").unwrap(),
            with_embedded_creds,
        ];
        for u in &blocked_hosts {
            let err = validate_production_sso_hop_url(u, false).expect_err(u.as_str());
            assert!(!err.is_login_required(), "url={}, err={err:?}", u.as_str());
        }
    }

    #[test]
    fn parse_desktop_config_account_uid_requires_explicit_agreeing_fields() {
        let valid_html = r#"<html><script>window.$CONFIG = {"serverTime":1700000000000,"uid":1000000001,"user":{"id":1000000001,"idstr":"1000000001","screen_name":"Demo \"User\" {brace}"}};</script></html>"#;
        assert_eq!(
            parse_desktop_config_account_uid(valid_html).as_deref(),
            Some("1000000001")
        );

        let string_uid_html = r#"<html><script>window.$CONFIG={"uid":"1000000002","user":{"idstr":"1000000002"}};</script></html>"#;
        assert_eq!(
            parse_desktop_config_account_uid(string_uid_html).as_deref(),
            Some("1000000002")
        );

        let earlier_mentions_html = r#"<html><script>if (window.$CONFIG) {} window.$CONFIG = window.$CONFIG || {}; window.$CONFIG = {};</script><script type="text/javascript">window.$CONFIG = {"uid":1000000001,"user":{"id":1000000001,"idstr":"1000000001"}};</script></html>"#;
        assert_eq!(
            parse_desktop_config_account_uid(earlier_mentions_html).as_deref(),
            Some("1000000001")
        );

        let rejected_samples = [
            // Missing window.$CONFIG (visitor page)
            "<html><title>Sina Visitor System</title></html>",
            // Property assignment or unrelated assignment after mention
            r#"<script>window.$CONFIG.meta = {"uid":1000000001,"user":{"idstr":"1000000001"}};</script>"#,
            r#"<script>var x = window.$CONFIG; var other = {"uid":1000000001,"user":{"idstr":"1000000001"}};</script>"#,
            r#"<script>fake_window.$CONFIG = {"uid":1000000001,"user":{"idstr":"1000000001"}};</script>"#,
            // Conflicting dual assignments
            r#"<script>window.$CONFIG = {"uid":1000000001,"user":{"idstr":"1000000001"}}; window.$CONFIG = {"uid":1000000002,"user":{"idstr":"1000000002"}};</script>"#,
            // Mismatched top-level uid vs user.idstr
            r#"<script>window.$CONFIG = {"uid":1000000001,"user":{"id":1000000002,"idstr":"1000000002"}};</script>"#,
            // Mismatched user.id vs user.idstr
            r#"<script>window.$CONFIG = {"uid":1000000001,"user":{"id":1000000002,"idstr":"1000000001"}};</script>"#,
            // Missing user.idstr
            r#"<script>window.$CONFIG = {"uid":1000000001,"user":{}};</script>"#,
            // Zero / non-numeric / overlong values
            r#"<script>window.$CONFIG = {"uid":0,"user":{"idstr":"0"}};</script>"#,
            r#"<script>window.$CONFIG = {"uid":"abc","user":{"idstr":"abc"}};</script>"#,
            r#"<script>window.$CONFIG = {"uid":"111111111111111111111111111111111","user":{"idstr":"111111111111111111111111111111111"}};</script>"#,
        ];
        for (idx, sample) in rejected_samples.iter().enumerate() {
            assert_eq!(
                parse_desktop_config_account_uid(sample),
                None,
                "sample index {idx} must be rejected"
            );
        }

        // SSO JSON/JSONP identity guard catches mismatched uniqueid/uid and non-zero retcode,
        // including callbacks wrapped inside HTML scripts with other `(...)` calls.
        let mut observed = None;
        assert!(
            check_sso_hop_json_identity(
                r#"{"result":true,"userinfo":{"uniqueid":"1000000001"}}"#,
                Some("1000000001"),
                &mut observed,
            )
            .is_ok()
        );
        assert_eq!(observed.as_deref(), Some("1000000001"));
        assert!(
            check_sso_hop_json_identity(
                r#"<html><script>parent.sinaSSOController.feedBackUrlCallBack({"result":true,"userinfo":{"uniqueid":"1000000002"}}); location.replace("https://weibo.com/");</script></html>"#,
                Some("1000000001"),
                &mut None,
            )
            .unwrap_err()
            .is_login_required()
        );
        assert!(
            check_sso_hop_json_identity(
                r#"{"result":true,"userinfo":{"uniqueid":"1000000002"}}"#,
                Some("1000000001"),
                &mut None,
            )
            .unwrap_err()
            .is_login_required()
        );
        // Bootstrap mode (`expected_account_uid = None`) captures hop UID and rejects conflicting hops.
        let mut bootstrap_uid = None;
        assert!(
            check_sso_hop_json_identity(
                r#"{"result":true,"userinfo":{"uniqueid":"1000000001"}}"#,
                None,
                &mut bootstrap_uid,
            )
            .is_ok()
        );
        assert_eq!(bootstrap_uid.as_deref(), Some("1000000001"));
        assert!(
            check_sso_hop_json_identity(
                r#"{"result":true,"userinfo":{"uniqueid":"1000000002"}}"#,
                None,
                &mut bootstrap_uid,
            )
            .unwrap_err()
            .is_login_required()
        );
        assert!(
            check_sso_hop_json_identity(
                r#"{"retcode":"6102","reason":""}"#,
                Some("1000000001"),
                &mut None,
            )
            .unwrap_err()
            .is_login_required()
        );
    }
}
