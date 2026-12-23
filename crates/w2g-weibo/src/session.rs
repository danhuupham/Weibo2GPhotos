//! Weibo cookie jar, optional `WEIBO_COOKIE` parsing & essential-cookie normalization,
//! Sina Visitor (`genvisitor2`) JSONP parsing, and atomic `.weibo_visitor_cache.json` persistence.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use cookie_store::{CookieDomain, CookieExpiration};
use reqwest::cookie::CookieStore as ReqwestCookieStore;
use reqwest::header::HeaderValue;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use url::Url;
use w2g_core::credentials::{
    CredentialKey, CredentialStore, MAX_KEYRING_SECRET_BYTES, ResolvedCredential,
    resolve_credential_with,
};

use crate::models::WeiboError;

pub use crate::personal_session::{personal_cookies, personal_login_id};
pub use crate::sso_renew::prepare_weibo_cookie_for_save;

/// Essential Weibo session cookies retained when persisting personal cookies to the OS keyring.
pub const ESSENTIAL_WEIBO_COOKIE_NAMES: [&str; 6] =
    ["SUB", "SUBP", "XSRF-TOKEN", "WBPSESS", "SCF", "ALF"];

/// Essential Sina SSO login-host cookies retained for `.login.sina.com.cn` / `login.sina.com.cn`.
///
/// `ALC` is Sina's rolling 30-day auto-login credential required by `login.sina.com.cn/sso/login.php`
/// to silently issue a fresh Weibo SSO ticket; `SVB` is the companion browser token on that host.
pub const ESSENTIAL_SINA_LOGIN_COOKIE_NAMES: [&str; 2] = ["ALC", "SVB"];

/// Essential Sina SSO companion cookies retained for `.sina.com.cn`.
pub const ESSENTIAL_SINA_SSO_COOKIE_NAMES: [&str; 4] = ["SCF", "ALF", "SUB", "SUBP"];

/// Weibo desktop home URL used for CSRF cookie warm-up.
pub const DESKTOP_HOME_URL: &str = "https://weibo.com/";

/// Default filename inside `app_home` storing auto-minted Sina Visitor cookies.
pub const VISITOR_CACHE_FILENAME: &str = ".weibo_visitor_cache.json";

/// Lifetime (365 days in seconds) applied to cached Sina Visitor cookies.
pub const VISITOR_CACHE_TTL_SECS: f64 = 365.0 * 86_400.0;

/// Success `retcode` returned by Sina Visitor `genvisitor2` JSONP payloads.
pub const VISITOR_RETCODE_OK: i64 = 20_000_000;

/// Primary and fallback Sina Visitor `genvisitor2` endpoints.
pub const DEFAULT_VISITOR_GEN_URLS: [&str; 2] = [
    "https://visitor.passport.weibo.cn/visitor/genvisitor2",
    "https://passport.weibo.com/visitor/genvisitor2",
];

/// Referer header sent when minting Sina Visitor cookies.
pub const VISITOR_REFERER: &str = "https://visitor.passport.weibo.cn/visitor/visitor";

const JSONP_CALLBACK_PREFIX: &str = "visitor_gray_callback(";

/// Authentication strategy active on a [`crate::client::WeiboClient`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeiboSessionMode {
    /// Automatic anonymous session backed by Sina Visitor `SUB`/`SUBP` cookies.
    Visitor,
    /// Authenticated personal session backed by `WEIBO_COOKIE` from the OS keyring.
    PersonalCookie,
    /// Unauthenticated raw cookie jar without keyring or visitor minting (used in offline tests).
    Disabled,
}

/// Tokens extracted from a Sina Visitor `genvisitor2` JSONP response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisitorTokens {
    pub sub: String,
    pub subp: String,
    pub tid: String,
}

/// On-disk JSON payload persisted in `.weibo_visitor_cache.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VisitorCookieCache {
    pub sub: String,
    #[serde(default)]
    pub subp: String,
    #[serde(default)]
    pub tid: String,
    pub minted_at: f64,
    pub expires_at: f64,
}

/// Single cookie entry tracked in [`WeiboCookieJar`] or parsed from an HTTP `Set-Cookie` header.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct StorageCookie {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub domain: String,
    #[serde(
        default = "default_cookie_path",
        deserialize_with = "deserialize_cookie_path",
        skip_serializing_if = "is_default_cookie_path"
    )]
    pub path: String,
    #[serde(
        default,
        alias = "expirationDate",
        deserialize_with = "deserialize_positive_expires",
        skip_serializing_if = "Option::is_none"
    )]
    pub expires: Option<f64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub secure: bool,
    #[serde(default, rename = "httpOnly", skip_serializing_if = "is_false")]
    pub http_only: bool,
}

impl fmt::Debug for StorageCookie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StorageCookie")
            .field("name", &self.name)
            .field("domain", &self.domain)
            .field("expires", &self.expires)
            .finish_non_exhaustive()
    }
}

fn default_cookie_path() -> String {
    "/".to_owned()
}

fn is_default_cookie_path(path: &str) -> bool {
    path == "/"
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if passes field by reference"
)]
const fn is_false(value: &bool) -> bool {
    !*value
}

fn deserialize_cookie_path<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<String>::deserialize(deserializer)?;
    Ok(opt
        .filter(|s| !s.is_empty())
        .unwrap_or_else(default_cookie_path))
}

fn deserialize_positive_expires<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<f64>::deserialize(deserializer)?;
    Ok(opt.filter(|&exp| exp > 0.0))
}

pub(crate) fn current_epoch_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// Return the `.weibo_visitor_cache.json` path inside `app_home`.
#[must_use]
pub fn resolve_visitor_cache_path(app_home: &Path) -> PathBuf {
    app_home.join(VISITOR_CACHE_FILENAME)
}

/// Read optional `WEIBO_COOKIE` from an explicit [`CredentialStore`].
///
/// Returns `Ok(None)` when `WEIBO_COOKIE` is unset or whitespace-only.
pub fn resolve_weibo_cookie_with_store(
    store: &dyn CredentialStore,
) -> Result<Option<String>, WeiboError> {
    Ok(resolve_weibo_credential(store)?
        .value
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty()))
}

pub(crate) fn resolve_weibo_credential(
    store: &dyn CredentialStore,
) -> Result<ResolvedCredential, WeiboError> {
    resolve_credential_with(CredentialKey::WeiboCookie, store)
        .map_err(|e| WeiboError::network(format!("Failed reading WEIBO_COOKIE: {e}")))
}

fn is_valid_cookie_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().all(|c| {
            c.is_ascii()
                && !c.is_ascii_control()
                && !c.is_ascii_whitespace()
                && !matches!(
                    c,
                    '(' | ')'
                        | '<'
                        | '>'
                        | '@'
                        | ','
                        | ';'
                        | ':'
                        | '\\'
                        | '"'
                        | '/'
                        | '['
                        | ']'
                        | '?'
                        | '='
                        | '{'
                        | '}'
                )
        })
}

fn is_set_cookie_attribute_name(lower: &str) -> bool {
    matches!(
        lower,
        "path" | "domain" | "expires" | "max-age" | "samesite" | "priority"
    )
}

fn is_set_cookie_flag(lower: &str) -> bool {
    matches!(lower, "secure" | "httponly" | "partitioned")
}

fn canonical_weibo_cookie_name(name: &str) -> String {
    if name.eq_ignore_ascii_case("SUB") {
        "SUB".to_owned()
    } else if name.eq_ignore_ascii_case("SUBP") {
        "SUBP".to_owned()
    } else if name.eq_ignore_ascii_case("XSRF-TOKEN") {
        "XSRF-TOKEN".to_owned()
    } else if name.eq_ignore_ascii_case("WBPSESS") {
        "WBPSESS".to_owned()
    } else if name.eq_ignore_ascii_case("SCF") {
        "SCF".to_owned()
    } else if name.eq_ignore_ascii_case("ALF") {
        "ALF".to_owned()
    } else if name.eq_ignore_ascii_case("ALC") {
        "ALC".to_owned()
    } else if name.eq_ignore_ascii_case("SVB") {
        "SVB".to_owned()
    } else {
        name.to_owned()
    }
}

pub(crate) fn is_valid_auth_cookie_value(val: &str) -> bool {
    !val.is_empty()
        && val.chars().all(|c| {
            c.is_ascii()
                && !c.is_ascii_control()
                && !c.is_ascii_whitespace()
                && !matches!(
                    c,
                    ';' | '"' | '\'' | '\\' | ',' | '<' | '>' | '(' | ')' | '{' | '}' | '[' | ']'
                )
        })
}

fn is_valid_header_cookie_value(val: &str) -> bool {
    !val.is_empty()
        && val
            .bytes()
            .all(|b| (0x21..=0x7E).contains(&b) && !matches!(b, b';' | b'"' | b'\\'))
}

fn strip_matching_outer_quotes(s: &str) -> std::borrow::Cow<'_, str> {
    for q in ['"', '\''] {
        if let Some(inner) = s.strip_prefix(q).and_then(|rest| rest.strip_suffix(q)) {
            let inner = inner.trim();
            let esc = if q == '"' { "\\\"" } else { "\\'" };
            if inner.contains(esc) {
                return std::borrow::Cow::Owned(inner.replace(esc, &q.to_string()));
            }
            return std::borrow::Cow::Borrowed(inner);
        }
    }
    std::borrow::Cow::Borrowed(s)
}

/// Parse an optional `WEIBO_COOKIE` string into `(name, value)` cookie pairs.
///
/// Accepts:
/// - Empty or whitespace-only text -> `Ok(None)` (Visitor mode)
/// - Bare `SUB` value (`_2A25...`, with optional trailing `;`) -> `Ok(Some([("SUB", "_2A25...")]))`
/// - Full `Cookie` header (`SUB=_2A25...; SUBP=0033...;` with optional `Cookie:` prefix)
///
/// Rejects non-empty strings that lack a valid ASCII `SUB` cookie or contain control characters,
/// without echoing raw secret tokens into error messages.
pub fn parse_weibo_cookie_str(raw: &str) -> Result<Option<Vec<(String, String)>>, WeiboError> {
    let trimmed = raw.trim_start_matches('\u{FEFF}').trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().any(|c| c.is_ascii_control()) {
        return Err(WeiboError::login_required(
            "Invalid WEIBO_COOKIE: cookie cannot contain control characters or newlines.",
        ));
    }

    let unquoted = strip_matching_outer_quotes(trimmed);
    if unquoted.is_empty() {
        return Ok(None);
    }
    let body = if unquoted
        .get(.."cookie:".len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("cookie:"))
    {
        let rest = unquoted.get("cookie:".len()..).unwrap_or("").trim();
        if rest.is_empty() {
            return Err(WeiboError::login_required(
                "Invalid WEIBO_COOKIE: empty Cookie header.",
            ));
        }
        rest
    } else {
        unquoted.as_ref()
    };

    let body_trimmed = body.trim_end_matches(|c: char| c == ';' || c.is_whitespace());
    if body_trimmed.is_empty() {
        return Err(WeiboError::login_required(
            "Invalid WEIBO_COOKIE: expected a non-empty SUB value or 'SUB=...; SUBP=...' cookie string.",
        ));
    }

    let is_bare_sub = !body_trimmed.contains(';')
        && (!body_trimmed.contains('=')
            || (body_trimmed.starts_with("_2")
                && body_trimmed.trim_end_matches('=').find('=').is_none()));
    if is_bare_sub {
        if !is_valid_auth_cookie_value(body_trimmed) {
            return Err(WeiboError::login_required(
                "Invalid WEIBO_COOKIE: bare SUB value contains whitespace or invalid characters.",
            ));
        }
        return Ok(Some(vec![("SUB".to_owned(), body_trimmed.to_owned())]));
    }

    parse_semicolon_cookie_pairs(body_trimmed).map(Some)
}

fn parse_semicolon_cookie_pairs(body: &str) -> Result<Vec<(String, String)>, WeiboError> {
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut saw_empty_sub = false;

    for raw_seg in body.split(';') {
        let seg = raw_seg.trim();
        if seg.is_empty() {
            continue;
        }
        let Some((raw_name, raw_val)) = seg.split_once('=') else {
            if is_set_cookie_flag(&seg.to_ascii_lowercase()) {
                continue;
            }
            return Err(WeiboError::login_required(
                "Invalid WEIBO_COOKIE: malformed cookie segment; expected 'SUB=...' cookie pair.",
            ));
        };
        let name = raw_name.trim();
        if !is_valid_cookie_name(name) {
            return Err(WeiboError::login_required(
                "Invalid WEIBO_COOKIE: malformed cookie name; expected 'SUB=...; SUBP=...'.",
            ));
        }
        if is_set_cookie_attribute_name(&name.to_ascii_lowercase()) {
            continue;
        }

        let norm_name = canonical_weibo_cookie_name(name);
        let val = raw_val
            .trim()
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or_else(|| raw_val.trim());
        if norm_name == "SUB" && val.trim().is_empty() {
            saw_empty_sub = true;
            continue;
        }
        if matches!(
            norm_name.as_str(),
            "SUB" | "SUBP" | "XSRF-TOKEN" | "WBPSESS" | "SCF" | "ALF"
        ) {
            if !val.is_empty() && !is_valid_auth_cookie_value(val) {
                return Err(WeiboError::login_required(format!(
                    "Invalid WEIBO_COOKIE: {norm_name} cookie value contains invalid characters."
                )));
            }
        } else if !is_valid_header_cookie_value(val) {
            continue;
        }

        if let Some(existing) = pairs.iter_mut().find(|(k, _)| *k == norm_name) {
            val.clone_into(&mut existing.1);
        } else {
            pairs.push((norm_name, val.to_owned()));
        }
    }

    let has_sub = pairs
        .iter()
        .any(|(k, v)| k == "SUB" && !v.trim().is_empty());
    if !has_sub {
        let msg = if saw_empty_sub {
            "Invalid WEIBO_COOKIE: SUB cookie value cannot be empty."
        } else {
            "Invalid WEIBO_COOKIE: expected a non-empty SUB value or 'SUB=...; SUBP=...' cookie string."
        };
        return Err(WeiboError::login_required(msg));
    }

    pairs.retain(|(_, v)| !v.is_empty());
    Ok(pairs)
}

/// Essential Weibo session cookies normalized for compact OS keyring storage.
#[derive(Clone, PartialEq, Eq)]
pub struct NormalizedWeiboCookie {
    /// Compact `Cookie` string or JSON cookie array containing only essential auth cookies.
    pub serialized: String,
    /// Canonical `.weibo.com` cookie names retained in [`Self::serialized`].
    pub kept_names: Vec<String>,
    /// Number of non-essential cookies stripped during normalization.
    pub dropped_count: usize,
    /// Whether an unexpired `.login.sina.com.cn` `ALC` token was retained for silent SSO renewal.
    pub sso_auto_renew: bool,
}

impl fmt::Debug for NormalizedWeiboCookie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NormalizedWeiboCookie")
            .field("kept_names", &self.kept_names)
            .field("dropped_count", &self.dropped_count)
            .field("sso_auto_renew", &self.sso_auto_renew)
            .field("bytes", &self.serialized.len())
            .finish()
    }
}

/// Strip an optional leading `WEIBO_COOKIE=` assignment prefix (for migrating pasted assignment lines).
fn strip_weibo_cookie_assignment_prefix(input: &str) -> &str {
    const PREFIX: &str = "weibo_cookie=";
    let trimmed = input.trim_start_matches('\u{FEFF}').trim();
    if trimmed
        .get(..PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(PREFIX))
    {
        trimmed.get(PREFIX.len()..).unwrap_or("").trim()
    } else {
        trimmed
    }
}

pub(crate) fn is_devtools_cookie_table(raw: &str) -> bool {
    raw.lines()
        .any(|line| !line.trim().is_empty() && line.matches('\t').count() >= 2)
}

fn parse_cookie_expires_cell(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("session") {
        return None;
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(trimmed) {
        let secs = (dt.timestamp() as f64) + (f64::from(dt.timestamp_subsec_nanos()) / 1e9);
        return (secs.is_finite() && secs > 0.0).then_some(secs);
    }
    if let Ok(epoch) = trimmed.parse::<f64>()
        && epoch.is_finite()
        && epoch > 0.0
    {
        return Some(epoch);
    }
    None
}

fn parse_devtools_cookie_flag(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed == "✓"
        || trimmed.eq_ignore_ascii_case("true")
        || trimmed == "1"
        || trimmed.eq_ignore_ascii_case("yes")
}

pub(crate) fn parse_devtools_tsv_cookies(raw: &str) -> Result<Vec<StorageCookie>, WeiboError> {
    let mut parsed = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 3 {
            return Err(WeiboError::login_required(
                "Invalid WEIBO_COOKIE: malformed browser cookie table row.",
            ));
        }
        let name = cols[0].trim();
        let value = cols[1].trim();
        let domain = cols[2].trim();
        if name.eq_ignore_ascii_case("name")
            && value.eq_ignore_ascii_case("value")
            && domain.eq_ignore_ascii_case("domain")
        {
            continue;
        }
        let path = cols
            .get(3)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("/");
        let expires = cols.get(4).and_then(|cell| parse_cookie_expires_cell(cell));
        let http_only = cols
            .get(6)
            .is_some_and(|cell| parse_devtools_cookie_flag(cell));
        parsed.push(StorageCookie {
            name: canonical_weibo_cookie_name(name),
            value: value.to_owned(),
            domain: domain.to_ascii_lowercase(),
            path: path.to_owned(),
            expires,
            secure: true,
            http_only,
        });
    }
    Ok(parsed)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PersonalDomainScope {
    Weibo,
    SinaLogin,
    SinaSso,
}

pub(crate) fn personal_domain_scope(domain: &str) -> Option<PersonalDomainScope> {
    if is_weibo_personal_domain(domain) {
        Some(PersonalDomainScope::Weibo)
    } else if is_sina_login_domain(domain) {
        Some(PersonalDomainScope::SinaLogin)
    } else if is_sina_sso_domain(domain) {
        Some(PersonalDomainScope::SinaSso)
    } else {
        None
    }
}

pub(crate) fn sort_personal_cookies(cookies: &mut [StorageCookie]) {
    cookies.sort_by_key(|c| match personal_domain_scope(&c.domain) {
        Some(PersonalDomainScope::Weibo) => (
            0_u8,
            ESSENTIAL_WEIBO_COOKIE_NAMES
                .iter()
                .position(|&name| name == c.name)
                .unwrap_or(usize::MAX),
        ),
        Some(PersonalDomainScope::SinaLogin) => (
            1_u8,
            ESSENTIAL_SINA_LOGIN_COOKIE_NAMES
                .iter()
                .position(|&name| name == c.name)
                .unwrap_or(usize::MAX),
        ),
        Some(PersonalDomainScope::SinaSso) => (
            2_u8,
            ESSENTIAL_SINA_SSO_COOKIE_NAMES
                .iter()
                .position(|&name| name == c.name)
                .unwrap_or(usize::MAX),
        ),
        None => (3_u8, usize::MAX),
    });
}

pub(crate) fn filter_essential_cookie_records(
    records: Vec<StorageCookie>,
) -> Result<Vec<StorageCookie>, WeiboError> {
    let mut filtered = Vec::new();
    for mut cookie in records {
        cookie.name = canonical_weibo_cookie_name(cookie.name.trim());
        cookie.domain = cookie.domain.trim().to_ascii_lowercase();
        let trimmed_path = cookie.path.trim();
        if !trimmed_path.is_empty() && trimmed_path != "/" {
            continue;
        }
        "/".clone_into(&mut cookie.path);
        cookie.secure = true;

        let Some(scope) = personal_domain_scope(&cookie.domain) else {
            continue;
        };
        let is_essential = match scope {
            PersonalDomainScope::Weibo => {
                ESSENTIAL_WEIBO_COOKIE_NAMES.contains(&cookie.name.as_str())
            }
            PersonalDomainScope::SinaLogin => {
                ESSENTIAL_SINA_LOGIN_COOKIE_NAMES.contains(&cookie.name.as_str())
            }
            PersonalDomainScope::SinaSso => {
                ESSENTIAL_SINA_SSO_COOKIE_NAMES.contains(&cookie.name.as_str())
            }
        };
        if !is_essential || cookie.path != "/" {
            continue;
        }
        if cookie.value.is_empty() && !(scope == PersonalDomainScope::Weibo && cookie.name == "SUB")
        {
            continue;
        }
        if !is_valid_auth_cookie_value(&cookie.value) {
            return Err(WeiboError::login_required(format!(
                "Invalid WEIBO_COOKIE: {} cookie value contains invalid characters.",
                cookie.name
            )));
        }
        filtered.push(cookie);
    }
    Ok(filtered)
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ParsedWeiboCookieInput {
    Empty,
    Ready(NormalizedWeiboCookie),
    NeedsSsoBootstrap {
        sso_cookies: Vec<StorageCookie>,
        dropped_count: usize,
    },
}

fn parse_cookie_records_input(
    records: Vec<StorageCookie>,
    now_epoch: f64,
) -> Result<ParsedWeiboCookieInput, WeiboError> {
    let total = records.len();
    let filtered = filter_essential_cookie_records(records)?;
    let mut kept: Vec<StorageCookie> = Vec::new();
    let mut saw_expired_weibo_sub = false;
    let mut saw_expired_sina_alc = false;

    for cookie in filtered {
        let Some(scope) = personal_domain_scope(&cookie.domain) else {
            continue;
        };
        if is_cookie_expired(&cookie, now_epoch) {
            if scope == PersonalDomainScope::Weibo && cookie.name == "SUB" {
                saw_expired_weibo_sub = true;
            } else if scope == PersonalDomainScope::SinaLogin && cookie.name == "ALC" {
                saw_expired_sina_alc = true;
            }
            continue;
        }
        if let Some(existing) = kept.iter_mut().find(|existing| {
            personal_domain_scope(&existing.domain) == Some(scope) && existing.name == cookie.name
        }) {
            *existing = cookie;
        } else {
            kept.push(cookie);
        }
    }

    let has_weibo_sub = kept
        .iter()
        .any(|c| is_weibo_personal_domain(&c.domain) && c.name == "SUB");
    let sso_auto_renew = has_sina_sso_renewal_at(&kept, now_epoch);
    if !has_weibo_sub {
        if sso_auto_renew {
            sort_personal_cookies(&mut kept);
            let dropped_count = total.saturating_sub(kept.len());
            return Ok(ParsedWeiboCookieInput::NeedsSsoBootstrap {
                sso_cookies: kept,
                dropped_count,
            });
        }
        if saw_expired_weibo_sub || saw_expired_sina_alc {
            return Err(WeiboError::LoginRequired {
                message: "WEIBO_COOKIE expired. Sign in to Weibo and copy a fresh cookie."
                    .to_owned(),
                expired: true,
            });
        }
        return Err(WeiboError::login_required(
            "Invalid WEIBO_COOKIE: expected a weibo.com SUB cookie or a .login.sina.com.cn ALC cookie.",
        ));
    }

    let serialized = crate::personal_session::serialize_personal_session_within_limit(None, &mut kept)
        .ok_or_else(|| {
            WeiboError::login_required(format!(
                "Invalid WEIBO_COOKIE: essential cookies exceed the {MAX_KEYRING_SECRET_BYTES}-byte OS keyring limit."
            ))
        })?;
    let dropped_count = total.saturating_sub(kept.len());
    let kept_names: Vec<String> = kept
        .iter()
        .filter(|c| is_weibo_personal_domain(&c.domain))
        .map(|c| c.name.clone())
        .collect();
    let sso_auto_renew = has_sina_sso_renewal_at(&kept, now_epoch);
    Ok(ParsedWeiboCookieInput::Ready(NormalizedWeiboCookie {
        serialized,
        kept_names,
        dropped_count,
        sso_auto_renew,
    }))
}

pub(crate) fn parse_weibo_cookie_input(raw: &str) -> Result<ParsedWeiboCookieInput, WeiboError> {
    let trimmed = raw.trim_start_matches('\u{FEFF}').trim();
    if trimmed.is_empty() {
        return Ok(ParsedWeiboCookieInput::Empty);
    }
    if trimmed
        .chars()
        .any(|c| c.is_ascii_control() && !matches!(c, '\t' | '\r' | '\n'))
    {
        return Err(WeiboError::login_required(
            "Invalid WEIBO_COOKIE: cookie cannot contain control characters.",
        ));
    }
    if trimmed.starts_with('[') {
        let records = serde_json::from_str::<Vec<StorageCookie>>(trimmed).map_err(|_err| {
            WeiboError::login_required("Invalid WEIBO_COOKIE: malformed JSON cookie array.")
        })?;
        return parse_cookie_records_input(records, current_epoch_seconds());
    }
    if is_devtools_cookie_table(trimmed) {
        let records = parse_devtools_tsv_cookies(trimmed)?;
        return parse_cookie_records_input(records, current_epoch_seconds());
    }
    if trimmed.chars().any(|c| c.is_ascii_control()) {
        return Err(WeiboError::login_required(
            "Invalid WEIBO_COOKIE: cookie cannot contain control characters or newlines.",
        ));
    }
    let body = strip_weibo_cookie_assignment_prefix(trimmed);
    let Some(all_pairs) = parse_weibo_cookie_str(body)? else {
        return Ok(ParsedWeiboCookieInput::Empty);
    };

    let mut essential: Vec<(String, String)> = Vec::new();
    for canonical in ESSENTIAL_WEIBO_COOKIE_NAMES {
        if let Some((_, val)) = all_pairs.iter().find(|(k, _)| k == canonical) {
            essential.push((canonical.to_owned(), val.clone()));
        }
    }
    let dropped_count = all_pairs.len().saturating_sub(essential.len());
    let kept_names: Vec<String> = essential.iter().map(|(k, _)| k.clone()).collect();
    let serialized = essential
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ");

    if serialized.len() > MAX_KEYRING_SECRET_BYTES {
        return Err(WeiboError::login_required(format!(
            "Invalid WEIBO_COOKIE: essential cookies are {} bytes, exceeding the {MAX_KEYRING_SECRET_BYTES}-byte OS keyring limit.",
            serialized.len()
        )));
    }

    Ok(ParsedWeiboCookieInput::Ready(NormalizedWeiboCookie {
        serialized,
        kept_names,
        dropped_count,
        sso_auto_renew: false,
    }))
}

/// Parse and compact `raw` offline to essential Weibo and Sina SSO cookies for OS keyring storage.
///
/// Accepts empty text (`Ok(None)`), a bare `SUB` token, a full browser `Cookie:` header,
/// a pasted `WEIBO_COOKIE=...` line, a tab-separated browser `DevTools` Cookies table, or a JSON
/// cookie array containing a fresh `.weibo.com` `SUB`. Rejects invalid, oversized, or
/// `ALC`-only inputs (use [`prepare_weibo_cookie_for_save`] to bootstrap `ALC`-only tables via
/// Sina SSO) without echoing secret token material.
pub fn normalize_weibo_cookie(raw: &str) -> Result<Option<NormalizedWeiboCookie>, WeiboError> {
    match parse_weibo_cookie_input(raw)? {
        ParsedWeiboCookieInput::Empty => Ok(None),
        ParsedWeiboCookieInput::Ready(norm) => Ok(Some(norm)),
        ParsedWeiboCookieInput::NeedsSsoBootstrap { .. } => Err(WeiboError::login_required(
            "Invalid WEIBO_COOKIE: expected a non-empty weibo.com SUB cookie (or use save bootstrap with .login.sina.com.cn ALC).",
        )),
    }
}

/// Parse a `visitor_gray_callback({...})` JSONP or plain JSON payload from `genvisitor2`.
pub fn parse_visitor_jsonp(raw: &str) -> Result<VisitorTokens, WeiboError> {
    let trimmed = raw.trim_start_matches('\u{FEFF}').trim();
    let json_slice = if trimmed.starts_with('{') {
        trimmed
    } else if let Some((_, after)) = trimmed.split_once(JSONP_CALLBACK_PREFIX) {
        let without_semi = after.trim_end().trim_end_matches(';').trim_end();
        without_semi
            .strip_suffix(')')
            .ok_or_else(|| WeiboError::network("Malformed genvisitor2 JSONP wrapper"))?
            .trim()
    } else {
        return Err(WeiboError::network(
            "Unexpected non-JSONP response from genvisitor2",
        ));
    };

    let payload: Value = serde_json::from_str(json_slice)
        .map_err(|e| WeiboError::network(format!("Invalid genvisitor2 JSON payload: {e}")))?;

    if let Some(retcode) = payload.get("retcode").and_then(Value::as_i64)
        && retcode != VISITOR_RETCODE_OK
    {
        let msg = payload
            .get("msg")
            .and_then(Value::as_str)
            .unwrap_or("unknown error");
        return Err(WeiboError::login_required(format!(
            "Sina Visitor System rejected token minting (retcode={retcode}, msg={msg})"
        )));
    }

    let data = payload
        .get("data")
        .and_then(Value::as_object)
        .ok_or_else(|| WeiboError::network("genvisitor2 response missing data object"))?;

    let sub = data
        .get("sub")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            WeiboError::login_required("genvisitor2 returned an empty visitor SUB cookie")
        })?;
    let subp = data
        .get("subp")
        .and_then(Value::as_str)
        .map_or("", str::trim);
    let tid = data
        .get("tid")
        .and_then(Value::as_str)
        .map_or("", str::trim);

    if [sub, subp, tid]
        .iter()
        .any(|val| val.chars().any(|c| c.is_ascii_control() || c == ';'))
    {
        return Err(WeiboError::network(
            "genvisitor2 returned invalid control characters in visitor cookies",
        ));
    }

    Ok(VisitorTokens {
        sub: sub.to_owned(),
        subp: subp.to_owned(),
        tid: tid.to_owned(),
    })
}

/// Load a valid, unexpired [`VisitorCookieCache`] from `cache_path` using the current clock.
#[must_use]
pub fn load_visitor_cache(cache_path: &Path) -> Option<VisitorCookieCache> {
    load_visitor_cache_at(cache_path, current_epoch_seconds())
}

/// Deterministic variant of [`load_visitor_cache`] accepting an explicit Unix timestamp.
#[must_use]
pub fn load_visitor_cache_at(cache_path: &Path, now_epoch: f64) -> Option<VisitorCookieCache> {
    let raw = fs::read_to_string(cache_path).ok()?;
    let text = raw.trim_start_matches('\u{FEFF}');
    let mut cache: VisitorCookieCache = serde_json::from_str(text).ok()?;
    cache.sub = cache.sub.trim().to_owned();
    cache.subp = cache.subp.trim().to_owned();
    cache.tid = cache.tid.trim().to_owned();
    if cache.sub.is_empty()
        || !cache.expires_at.is_finite()
        || cache.expires_at <= now_epoch
        || cache.sub.chars().any(|c| c.is_ascii_control() || c == ';')
        || cache.subp.chars().any(|c| c.is_ascii_control() || c == ';')
    {
        return None;
    }
    Some(cache)
}

/// Atomically persist [`VisitorCookieCache`] to `cache_path` via a sibling temporary file.
pub fn save_visitor_cache(cache_path: &Path, cache: &VisitorCookieCache) -> Result<(), WeiboError> {
    w2g_core::paths::write_json_atomic(cache_path, cache)?;
    Ok(())
}

/// Compute `(domain, secure)` cookie targets for `weibo_base_url` and `search_base_url`.
///
/// Maps `*.weibo.com` / `weibo.com` to `(".weibo.com", secure)` and preserves host-only
/// loopback targets (`"127.0.0.1"`, `"localhost"`) for offline HTTP mock servers.
#[must_use]
pub fn target_cookie_domains(weibo_base_url: &str, search_base_url: &str) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    for raw_url in [weibo_base_url, search_base_url] {
        let Ok(parsed) = Url::parse(raw_url) else {
            continue;
        };
        let Some(raw_host) = parsed.host_str() else {
            continue;
        };
        let secure = parsed.scheme().eq_ignore_ascii_case("https");
        let host = raw_host.to_ascii_lowercase();
        let domain = if host == "weibo.com" || host.ends_with(".weibo.com") {
            ".weibo.com".to_owned()
        } else {
            host
        };
        if !out.iter().any(|(d, _)| *d == domain) {
            out.push((domain, secure));
        }
    }
    if out.is_empty() {
        out.push((".weibo.com".to_owned(), true));
    }
    out
}

/// Populate `jar` with `(name, value)` cookies across every `(domain, secure)` target.
pub fn apply_cookie_pairs_to_jar(
    jar: &WeiboCookieJar,
    pairs: &[(String, String)],
    domains: &[(String, bool)],
    expires: Option<f64>,
) {
    for (domain, secure) in domains {
        for (name, value) in pairs {
            if value.is_empty() {
                continue;
            }
            jar.set_cookie(StorageCookie {
                name: name.clone(),
                value: value.clone(),
                domain: domain.clone(),
                path: "/".to_owned(),
                expires,
                secure: *secure,
                http_only: false,
            });
        }
    }
}

/// Return `true` when `domain` belongs to `weibo.com` or `weibo.cn`.
#[must_use]
pub fn is_weibo_domain(domain: &str) -> bool {
    let host = domain.trim().trim_start_matches('.').to_ascii_lowercase();
    host == "weibo.com"
        || host == "weibo.cn"
        || host.ends_with(".weibo.com")
        || host.ends_with(".weibo.cn")
}

/// Return `true` when `domain` is a desktop Weibo personal cookie domain (`weibo.com` or `.weibo.com`).
#[must_use]
pub fn is_weibo_personal_domain(domain: &str) -> bool {
    matches!(domain, "weibo.com" | ".weibo.com")
}

/// Return `true` when `domain` is Sina's SSO login host (`.login.sina.com.cn` or `login.sina.com.cn`).
#[must_use]
pub fn is_sina_login_domain(domain: &str) -> bool {
    matches!(domain, ".login.sina.com.cn" | "login.sina.com.cn")
}

/// Return `true` when `domain` is a Sina SSO cookie domain (`.sina.com.cn`, `sina.com.cn`,
/// `.login.sina.com.cn`, or `login.sina.com.cn`).
#[must_use]
pub fn is_sina_sso_domain(domain: &str) -> bool {
    matches!(
        domain,
        ".sina.com.cn" | "sina.com.cn" | ".login.sina.com.cn" | "login.sina.com.cn"
    )
}

pub(crate) fn is_allowed_personal_cookie(cookie: &StorageCookie) -> bool {
    cookie.path == "/"
        && is_valid_auth_cookie_value(&cookie.value)
        && match personal_domain_scope(&cookie.domain) {
            Some(PersonalDomainScope::Weibo) => {
                ESSENTIAL_WEIBO_COOKIE_NAMES.contains(&cookie.name.as_str())
            }
            Some(PersonalDomainScope::SinaLogin) => {
                ESSENTIAL_SINA_LOGIN_COOKIE_NAMES.contains(&cookie.name.as_str())
            }
            Some(PersonalDomainScope::SinaSso) => {
                ESSENTIAL_SINA_SSO_COOKIE_NAMES.contains(&cookie.name.as_str())
            }
            None => false,
        }
}

pub(crate) fn is_cookie_expired(cookie: &StorageCookie, now_epoch: f64) -> bool {
    matches!(cookie.expires, Some(exp) if exp > 0.0 && exp <= now_epoch)
}

/// Return `true` when `cookies` include an unexpired Sina SSO `ALC` token on `login.sina.com.cn`.
#[must_use]
pub fn has_sina_sso_renewal(cookies: &[StorageCookie]) -> bool {
    has_sina_sso_renewal_at(cookies, current_epoch_seconds())
}

/// Deterministic variant of [`has_sina_sso_renewal`] accepting an explicit Unix timestamp.
#[must_use]
pub fn has_sina_sso_renewal_at(cookies: &[StorageCookie], now_epoch: f64) -> bool {
    cookies.iter().any(|c| {
        c.name == "ALC"
            && !c.value.is_empty()
            && !is_cookie_expired(c, now_epoch)
            && is_sina_login_domain(&c.domain)
    })
}

/// Return `true` when `cookies` carry a valid, unexpired `SUB` cookie on a Weibo domain at `now_epoch`.
#[must_use]
pub fn has_weibo_sub_cookie_at(cookies: &[StorageCookie], now_epoch: f64) -> bool {
    cookies.iter().any(|c| {
        c.name == "SUB"
            && !c.value.is_empty()
            && !is_cookie_expired(c, now_epoch)
            && is_weibo_domain(&c.domain)
    })
}

/// Return `true` when `cookies` carry a valid, unexpired `SUB` cookie on `weibo.com` at `now_epoch`.
#[must_use]
pub fn has_desktop_auth_cookie_at(cookies: &[StorageCookie], now_epoch: f64) -> bool {
    cookies.iter().any(|c| {
        let host = c.domain.trim().trim_start_matches('.').to_ascii_lowercase();
        c.name == "SUB"
            && !c.value.is_empty()
            && !is_cookie_expired(c, now_epoch)
            && (host == "weibo.com" || host.ends_with(".weibo.com"))
    })
}

fn epoch_secs_to_offset_datetime(secs: f64) -> Option<cookie::time::OffsetDateTime> {
    // Clamp to RFC 3339 / `time::OffsetDateTime` representable bounds (years 0000..=9999).
    const MIN_UNIX_SECS: f64 = -62_167_219_200.0;
    const MAX_UNIX_SECS: f64 = 253_402_300_799.0;
    if !secs.is_finite() {
        return None;
    }
    let clamped = secs.clamp(MIN_UNIX_SECS, MAX_UNIX_SECS);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "clamped to finite RFC 3339 seconds bounds well inside i64"
    )]
    let whole_secs = clamped.floor() as i64;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "fractional second nanoseconds are in 0..=1_000_000_000"
    )]
    let frac_nanos = ((clamped - clamped.floor()) * 1_000_000_000.0).round() as i128;
    let total_nanos = i128::from(whole_secs) * 1_000_000_000 + frac_nanos;
    cookie::time::OffsetDateTime::from_unix_timestamp_nanos(total_nanos).ok()
}

fn is_store_cookie_expired_at(
    cookie: &cookie_store::Cookie<'_>,
    now_dt: Option<cookie::time::OffsetDateTime>,
) -> bool {
    now_dt.is_some_and(|dt| cookie.expires_by(&dt))
}

pub(crate) fn storage_cookie_from_store(cookie: &cookie_store::Cookie<'_>) -> StorageCookie {
    let domain = match &cookie.domain {
        CookieDomain::HostOnly(host) => host.clone(),
        CookieDomain::Suffix(suffix) => format!(".{suffix}"),
        CookieDomain::NotPresent | CookieDomain::Empty => String::new(),
    };
    let expires = match cookie.expires {
        CookieExpiration::AtUtc(dt) => {
            let secs =
                (dt.unix_timestamp() as f64) + (f64::from(dt.nanosecond()) / 1_000_000_000.0);
            Some(secs.max(1.0))
        }
        CookieExpiration::SessionEnd => None,
    };
    StorageCookie {
        name: cookie.name().to_owned(),
        value: cookie.value().to_owned(),
        domain,
        path: cookie.path.as_ref().to_owned(),
        expires,
        secure: cookie.secure().unwrap_or(false),
        http_only: cookie.http_only().unwrap_or(false),
    }
}

fn build_store_cookie(cookie: StorageCookie) -> Option<(cookie_store::Cookie<'static>, Url)> {
    let domain_trimmed = cookie.domain.trim();
    let host_for_url = domain_trimmed.trim_start_matches('.');
    let scheme = if cookie.secure || is_weibo_domain(domain_trimmed) {
        "https"
    } else {
        "http"
    };
    let url_str = if host_for_url.is_empty() {
        DESKTOP_HOME_URL.to_owned()
    } else {
        format!("{scheme}://{host_for_url}/")
    };
    let request_url = Url::parse(&url_str).ok()?;

    let path = if cookie.path.is_empty() {
        "/".to_owned()
    } else {
        cookie.path
    };
    let mut builder = cookie::Cookie::build((cookie.name, cookie.value))
        .path(path)
        .secure(true);
    if domain_trimmed.starts_with('.') && !host_for_url.is_empty() {
        builder = builder.domain(domain_trimmed.to_ascii_lowercase());
    }
    if cookie.http_only {
        builder = builder.http_only(true);
    }
    if let Some(exp) = cookie.expires
        && exp.is_finite()
        && exp > 0.0
        && let Some(dt) = epoch_secs_to_offset_datetime(exp)
    {
        builder = builder.expires(dt);
    }
    let raw = builder.build();
    let store_cookie = cookie_store::Cookie::try_from_raw_cookie(&raw, &request_url)
        .ok()?
        .into_owned();
    Some((store_cookie, request_url))
}

/// Cookie store backed by [`cookie_store::CookieStore`] implementing
/// [`reqwest::cookie::CookieStore`] directly with cookie inspection and CSRF token reads.
#[derive(Default)]
pub struct WeiboCookieJar {
    store: Mutex<cookie_store::CookieStore>,
}

impl fmt::Debug for WeiboCookieJar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.store.lock().ok().map(|s| s.iter_any().count());
        f.debug_struct("WeiboCookieJar")
            .field("cookie_count", &count)
            .finish_non_exhaustive()
    }
}

impl WeiboCookieJar {
    /// Create an empty cookie jar.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn store_guard(&self) -> MutexGuard<'_, cookie_store::CookieStore> {
        w2g_core::lock_mutex(&self.store)
    }

    /// Snapshot all tracked cookie records.
    #[must_use]
    pub fn snapshot(&self) -> Vec<StorageCookie> {
        self.store_guard()
            .iter_any()
            .map(storage_cookie_from_store)
            .collect()
    }

    /// Clear all cookies in this jar (used when invalidating a superseded session).
    pub(crate) fn clear(&self) {
        *self.store_guard() = cookie_store::CookieStore::default();
    }

    /// Insert or replace a [`StorageCookie`], enforcing `Secure` even for imported cookies.
    pub fn set_cookie(&self, cookie: StorageCookie) {
        if !is_valid_cookie_name(&cookie.name)
            || !cookie
                .value
                .bytes()
                .all(|b| (0x20..=0x7E).contains(&b) && b != b';')
        {
            return;
        }
        let Some((store_cookie, request_url)) = build_store_cookie(cookie) else {
            return;
        };
        let mut store = self.store_guard();
        if store_cookie.is_expired() {
            // `CookieStore::insert` drops wall-clock-expired cookies; preserve synthetic
            // timestamps so deterministic `*_at(now_epoch)` tests can check expiry.
            let domain_key = String::from(&store_cookie.domain);
            let path_key = String::from(&store_cookie.path);
            let name_key = store_cookie.name().to_owned();
            store.remove(&domain_key, &path_key, &name_key);
            let Ok(next_store) = cookie_store::CookieStore::from_cookies(
                store
                    .iter_any()
                    .cloned()
                    .chain(std::iter::once(store_cookie))
                    .map(Ok::<_, std::convert::Infallible>),
                true,
            );
            *store = next_store;
        } else {
            let _ = store.insert(store_cookie, &request_url);
        }
    }

    /// Read the unexpired `XSRF-TOKEN` cookie for `weibo_base_url` (preferring host-only `weibo.com`).
    #[must_use]
    pub fn desktop_xsrf_token(&self, weibo_base_url: &str) -> Option<String> {
        self.desktop_xsrf_token_at(weibo_base_url, current_epoch_seconds())
    }

    /// Deterministic variant of [`Self::desktop_xsrf_token`] accepting an explicit Unix timestamp.
    #[must_use]
    pub fn desktop_xsrf_token_at(&self, weibo_base_url: &str, now_epoch: f64) -> Option<String> {
        let base_host = Url::parse(weibo_base_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
            .unwrap_or_else(|| "weibo.com".to_owned());
        let custom_test_host = (base_host != "weibo.com").then_some(base_host.as_str());
        let now_dt = epoch_secs_to_offset_datetime(now_epoch);

        let mut best: Option<((u8, bool, String), String)> = None;
        let store = self.store_guard();
        for cookie in store.iter_any() {
            let value = cookie.value().trim();
            if cookie.name() != "XSRF-TOKEN"
                || value.is_empty()
                || is_store_cookie_expired_at(cookie, now_dt)
            {
                continue;
            }
            let tier = match &cookie.domain {
                CookieDomain::HostOnly(host) if custom_test_host == Some(host.as_str()) => 0_u8,
                CookieDomain::HostOnly(host) if host == "weibo.com" => 1_u8,
                CookieDomain::Suffix(suffix) if suffix == "weibo.com" => 2_u8,
                _ => continue,
            };
            let path: &str = cookie.path.as_ref();
            let rank = (tier, path != "/", path.to_owned());
            if best.as_ref().is_none_or(|(best_rank, _)| rank < *best_rank) {
                best = Some((rank, value.to_owned()));
            }
        }
        best.map(|(_, val)| val)
    }
}

impl ReqwestCookieStore for WeiboCookieJar {
    fn set_cookies(&self, cookie_headers: &mut dyn Iterator<Item = &HeaderValue>, url: &Url) {
        let iter = cookie_headers.filter_map(|val| {
            let raw = std::str::from_utf8(val.as_bytes()).ok()?;
            let mut cookie = cookie::Cookie::parse(raw).ok()?;
            cookie.set_secure(true);
            Some(cookie.into_owned())
        });
        self.store_guard().store_response_cookies(iter, url);
    }

    fn cookies(&self, url: &Url) -> Option<HeaderValue> {
        let header = self
            .store_guard()
            .get_request_values(url)
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("; ");
        if header.is_empty() {
            return None;
        }
        HeaderValue::from_str(&header).ok()
    }
}
