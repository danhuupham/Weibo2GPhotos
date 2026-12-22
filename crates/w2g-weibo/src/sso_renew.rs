//! Silent Sina SSO renewal (`login.sina.com.cn/sso/login.php` -> `passport.weibo.com/wbsso/login`)
//! for personal Weibo sessions backed by a long-lived `.sina.com.cn` `SCF` cookie.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use regex::Regex;
use reqwest::blocking::Client;
use reqwest::header::{ACCEPT, HeaderValue, LOCATION, REFERER, USER_AGENT};
use reqwest::redirect::Policy;
use url::Url;
use w2g_core::sina_cdn::DESKTOP_USER_AGENT;

use crate::client::{DEFAULT_WEIBO_BASE_URL, read_capped_text};
use crate::models::WeiboError;
use crate::session::{
    ESSENTIAL_SINA_SSO_COOKIE_NAMES, ESSENTIAL_WEIBO_COOKIE_NAMES, StorageCookie, WeiboCookieJar,
    current_epoch_seconds, has_sina_sso_renewal_at, is_allowed_personal_cookie, is_cookie_expired,
    is_sina_sso_domain, is_valid_auth_cookie_value, is_weibo_personal_domain,
};

/// Default Sina SSO gateway endpoint used by `weibo.com` to silently re-issue expired `SUB` cookies.
pub const DEFAULT_SINA_SSO_LOGIN_URL: &str = "https://login.sina.com.cn/sso/login.php";

/// Default minimum cooldown between silent Sina SSO renewal attempts within one client instance.
pub const DEFAULT_SSO_RENEW_COOLDOWN: Duration = Duration::from_secs(300);

const MAX_SSO_REDIRECT_HOPS: usize = 6;
const SSO_CLIENT_VERSION: &str = "0.6.36";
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

#[derive(Debug, Clone)]
pub(crate) struct SsoRenewalResult {
    /// Essential `.weibo.com` and `.sina.com.cn` cookies to persist in the OS keyring.
    pub(crate) persistent_cookies: Vec<StorageCookie>,
    /// Cookies to apply to the live `WeiboCookieJar` (includes loopback mirrors in offline tests).
    pub(crate) jar_cookies: Vec<StorageCookie>,
}

pub(crate) fn is_loopback_url(raw: &str) -> bool {
    let Ok(parsed) = Url::parse(raw) else {
        return false;
    };
    matches!(
        parsed.host_str().map(str::to_ascii_lowercase).as_deref(),
        Some("127.0.0.1" | "localhost" | "[::1]")
    )
}

fn is_loopback_test_mode(weibo_base_url: &str, sso_login_url: &str) -> bool {
    is_loopback_url(weibo_base_url) && is_loopback_url(sso_login_url)
}

pub(crate) fn can_attempt_sso_renewal(jar: &WeiboCookieJar) -> bool {
    has_sina_sso_renewal_at(&jar.snapshot(), current_epoch_seconds())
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

pub(crate) fn validate_sso_hop_url(
    url: &Url,
    weibo_base_url: &str,
    sso_login_url: &str,
    is_initial_hop: bool,
) -> Result<(), WeiboError> {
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

    let loopback_mode = is_loopback_test_mode(weibo_base_url, sso_login_url);
    if loopback_mode {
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
        let matches_weibo = allowed_pair(weibo_base_url).as_ref() == Some(&target);
        let matches_sso = allowed_pair(sso_login_url).as_ref() == Some(&target);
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
        return Ok(());
    }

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
    current_cookies: &[StorageCookie],
    sso_login_url: &str,
    loopback_mode: bool,
    now_epoch: f64,
) -> Arc<WeiboCookieJar> {
    let temp_jar = Arc::new(WeiboCookieJar::new());
    let sso_target = loopback_mode
        .then(|| Url::parse(sso_login_url).ok())
        .flatten()
        .and_then(|u| {
            let secure = u.scheme().eq_ignore_ascii_case("https");
            u.host_str().map(|h| (h.to_ascii_lowercase(), secure))
        });

    for cookie in current_cookies {
        if is_cookie_expired(cookie, now_epoch) || !is_valid_auth_cookie_value(&cookie.value) {
            continue;
        }
        if is_sina_sso_domain(&cookie.domain) {
            temp_jar.set_cookie(cookie.clone());
            if let Some((ref host, secure)) = sso_target {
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

fn collect_refreshed_cookies(
    temp_jar: &WeiboCookieJar,
    current_cookies: &[StorageCookie],
    weibo_base_url: &str,
    sso_login_url: &str,
    loopback_mode: bool,
    now_epoch: f64,
) -> Result<SsoRenewalResult, WeiboError> {
    let weibo_host = Url::parse(weibo_base_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .unwrap_or_else(|| "weibo.com".to_owned());
    let sso_host = Url::parse(sso_login_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .unwrap_or_else(|| "login.sina.com.cn".to_owned());

    let mut persistent: Vec<StorageCookie> = Vec::new();
    let mut jar_cookies: Vec<StorageCookie> = Vec::new();

    for mut cookie in temp_jar.snapshot() {
        if is_cookie_expired(&cookie, now_epoch) || !is_usable_cookie_value(&cookie.value) {
            continue;
        }
        if loopback_mode && cookie.domain.eq_ignore_ascii_case(&weibo_host) {
            if ESSENTIAL_WEIBO_COOKIE_NAMES.contains(&cookie.name.as_str()) {
                jar_cookies.push(cookie.clone());
                ".weibo.com".clone_into(&mut cookie.domain);
                "/".clone_into(&mut cookie.path);
                cookie.secure = true;
                persistent.push(cookie);
            }
            continue;
        }
        if loopback_mode && sso_host != weibo_host && cookie.domain.eq_ignore_ascii_case(&sso_host)
        {
            if ESSENTIAL_SINA_SSO_COOKIE_NAMES.contains(&cookie.name.as_str()) {
                ".sina.com.cn".clone_into(&mut cookie.domain);
                "/".clone_into(&mut cookie.path);
                cookie.secure = true;
                persistent.push(cookie.clone());
                jar_cookies.push(cookie);
            }
            continue;
        }
        if is_allowed_personal_cookie(&cookie) {
            cookie.secure = true;
            persistent.push(cookie.clone());
            jar_cookies.push(cookie);
        }
    }

    // Preserve existing unexpired SCF cookies on either domain if the renewal did not re-issue them.
    for existing in current_cookies {
        if existing.name != "SCF"
            || is_cookie_expired(existing, now_epoch)
            || !is_allowed_personal_cookie(existing)
        {
            continue;
        }
        let same_scope_present = persistent.iter().any(|c| {
            c.name == "SCF"
                && ((is_weibo_personal_domain(&existing.domain)
                    && is_weibo_personal_domain(&c.domain))
                    || (is_sina_sso_domain(&existing.domain) && is_sina_sso_domain(&c.domain)))
        });
        if !same_scope_present {
            persistent.push(existing.clone());
            jar_cookies.push(existing.clone());
        }
    }

    let has_sub = persistent
        .iter()
        .any(|c| c.name == "SUB" && is_weibo_personal_domain(&c.domain));
    if !has_sub {
        return Err(WeiboError::login_required(
            "Sina SSO renewal did not issue a fresh Weibo SUB cookie",
        ));
    }

    // In loopback mode, also mirror refreshed `.weibo.com` cookies onto the loopback host so
    // the retried request to the loopback mock server sends the fresh SUB immediately.
    if loopback_mode {
        let weibo_secure =
            Url::parse(weibo_base_url).is_ok_and(|u| u.scheme().eq_ignore_ascii_case("https"));
        for cookie in &persistent {
            if is_weibo_personal_domain(&cookie.domain)
                && !jar_cookies
                    .iter()
                    .any(|c| c.domain.eq_ignore_ascii_case(&weibo_host) && c.name == cookie.name)
            {
                let mut mirrored = cookie.clone();
                mirrored.domain.clone_from(&weibo_host);
                mirrored.secure = weibo_secure;
                jar_cookies.push(mirrored);
            }
        }
    }

    Ok(SsoRenewalResult {
        persistent_cookies: persistent,
        jar_cookies,
    })
}

/// Perform a bounded, single-flight Sina SSO silent renewal against `sso_login_url`.
///
/// Uses an isolated temporary cookie jar so a partial or rejected renewal never corrupts
/// the active session's cookies.
pub(crate) fn renew_personal_sso(
    current_jar: &WeiboCookieJar,
    weibo_base_url: &str,
    sso_login_url: &str,
    request_timeout: Duration,
    connect_timeout: Duration,
) -> Result<SsoRenewalResult, WeiboError> {
    let now_epoch = current_epoch_seconds();
    let current_cookies = current_jar.snapshot();
    if !has_sina_sso_renewal_at(&current_cookies, now_epoch) {
        return Err(WeiboError::login_required(
            "No unexpired Sina SSO SCF cookie available for silent renewal",
        ));
    }

    let loopback_mode = is_loopback_test_mode(weibo_base_url, sso_login_url);
    let temp_jar = seed_temp_jar(&current_cookies, sso_login_url, loopback_mode, now_epoch);

    let mut builder = Client::builder()
        .cookie_provider(Arc::clone(&temp_jar))
        .redirect(Policy::none())
        .connect_timeout(connect_timeout.min(request_timeout))
        .timeout(request_timeout);
    if !loopback_mode {
        builder = builder.dns_resolver(Arc::new(w2g_core::net::FastestIpResolver::for_weibo()));
    }
    let http = builder
        .build()
        .map_err(|e| WeiboError::network(format!("Failed to build Sina SSO client: {e}")))?;

    let mut current_url = Url::parse(sso_login_url)
        .map_err(|e| WeiboError::network(format!("Invalid Sina SSO login URL: {e}")))?;
    let return_url = format!("{}/", weibo_base_url.trim_end_matches('/'));
    let rand_str = format!("{now_epoch:.3}");
    current_url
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
    let referer = format!(
        "{}/",
        if loopback_mode {
            weibo_base_url.trim_end_matches('/')
        } else {
            DEFAULT_WEIBO_BASE_URL
        }
    );

    for hop in 0..MAX_SSO_REDIRECT_HOPS {
        validate_sso_hop_url(&current_url, weibo_base_url, sso_login_url, hop == 0)?;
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

        let on_weibo_host = weibo_target.as_ref()
            == Some(&(
                current_url.host_str().map(str::to_ascii_lowercase),
                current_url.port_or_known_default(),
            ));
        let minted_sub = has_fresh_weibo_sub(&temp_jar, &weibo_host, current_epoch_seconds());

        if let Some(next) = next_location {
            validate_sso_hop_url(&next, weibo_base_url, sso_login_url, false)?;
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

        // Once we have landed on `weibo.com` with a freshly minted `SUB`, do not scan the
        // desktop SPA HTML for unrelated `location.replace` snippets.
        if hop > 0 && on_weibo_host && minted_sub {
            break;
        }

        let body = read_capped_text(&mut resp, "Sina SSO renewal")?;
        if let Some(next) = extract_html_redirect_url(&body, &current_url) {
            validate_sso_hop_url(&next, weibo_base_url, sso_login_url, false)?;
            current_url = next;
            continue;
        }
        break;
    }

    collect_refreshed_cookies(
        &temp_jar,
        &current_cookies,
        weibo_base_url,
        sso_login_url,
        loopback_mode,
        current_epoch_seconds(),
    )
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
    fn validate_sso_hop_url_enforces_https_allowlist_and_rejects_failure_codes() {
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
            validate_sso_hop_url(
                &u,
                DEFAULT_WEIBO_BASE_URL,
                DEFAULT_SINA_SSO_LOGIN_URL,
                initial,
            )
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
            let err = validate_sso_hop_url(
                &u,
                DEFAULT_WEIBO_BASE_URL,
                DEFAULT_SINA_SSO_LOGIN_URL,
                false,
            )
            .expect_err(raw);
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
            let err =
                validate_sso_hop_url(u, DEFAULT_WEIBO_BASE_URL, DEFAULT_SINA_SSO_LOGIN_URL, false)
                    .expect_err(u.as_str());
            assert!(!err.is_login_required(), "url={}, err={err:?}", u.as_str());
        }
    }
}
