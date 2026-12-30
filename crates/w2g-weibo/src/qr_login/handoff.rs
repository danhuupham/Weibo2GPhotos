use std::sync::LazyLock;

use regex::Regex;
use reqwest::header::{ACCEPT, HeaderValue, LOCATION, REFERER, USER_AGENT};
use serde_json::Value;
use url::Url;
use w2g_core::shutdown::StopEvent;
use w2g_core::sina_cdn::DESKTOP_USER_AGENT;

use super::url_validation::validate_handoff_url;
use super::{
    HTML_ACCEPT_VALUE, JSON_ACCEPT_VALUE, QR_RETCODE_SUCCESS, QrLoginResult, WeiboQrSession,
    XHR_HEADER_VALUE, check_not_stopped,
};
use crate::client::{handle_response, read_capped_text};
use crate::models::WeiboError;
use crate::personal_session::{
    PersonalDomainScope, encode_personal_cookies_for_keyring, is_desktop_sub_cookie,
};
use crate::session::{
    ESSENTIAL_WEIBO_COOKIE_NAMES, StorageCookie, WeiboCookieJar, current_epoch_seconds,
    is_valid_auth_cookie_value,
};

const MAX_QR_REDIRECT_HOPS: usize = 10;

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

impl WeiboQrSession {
    pub(super) fn complete_handoff(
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
            let crossdomain_urls = extract_crossdomain_urls(&body, &self.weibo_base_url);
            if let Some(next) = extract_html_redirect_url(&body, &current_url) {
                self.visit_crossdomain_urls(&crossdomain_urls, Some(&next), stop_event);
                validate_handoff_url(
                    &next,
                    false,
                    #[cfg(test)]
                    self.allow_loopback,
                )?;
                current_url = next;
                continue;
            }
            if !has_sub && let Some(first) = crossdomain_urls.first().cloned() {
                self.visit_crossdomain_urls(&crossdomain_urls[1..], None, stop_event);
                validate_handoff_url(
                    &first,
                    false,
                    #[cfg(test)]
                    self.allow_loopback,
                )?;
                current_url = first;
                continue;
            }
            self.visit_crossdomain_urls(&crossdomain_urls, None, stop_event);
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

    fn visit_crossdomain_urls(
        &self,
        urls: &[Url],
        skip: Option<&Url>,
        stop_event: Option<&StopEvent>,
    ) {
        for candidate in urls {
            if skip == Some(candidate) || stop_event.is_some_and(StopEvent::is_set) {
                continue;
            }
            let mut next_opt = Some(candidate.clone());
            for _ in 0..3 {
                let Some(url) = next_opt.take() else {
                    break;
                };
                if validate_handoff_url(
                    &url,
                    false,
                    #[cfg(test)]
                    self.allow_loopback,
                )
                .is_err()
                {
                    break;
                }
                let Ok(resp) = self
                    .http
                    .get(url.clone())
                    .header(USER_AGENT, HeaderValue::from_static(DESKTOP_USER_AGENT))
                    .header(ACCEPT, HTML_ACCEPT_VALUE)
                    .header(REFERER, self.signin_referer.as_str())
                    .send()
                else {
                    break;
                };
                if resp.status().is_redirection() {
                    next_opt = resp
                        .headers()
                        .get(LOCATION)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|loc| url.join(loc).ok());
                }
            }
        }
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
        if let Some(uid) = parse_desktop_config_account_uid(&body)
            && uid != crate::feed::GUEST_TEMPLATE_UID
        {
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
        if crate::feed::has_personal_groups(&groups) {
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
            #[cfg(test)]
            let is_loopback = self.allow_loopback && cookie.domain.eq_ignore_ascii_case(weibo_host);
            #[cfg(not(test))]
            let is_loopback = false;
            #[cfg(not(test))]
            let _ = weibo_host;

            canonical_name.clone_into(&mut cookie.name);
            cookie.secure = true;
            if is_loopback {
                match canonical_name {
                    "SRT" | "SRF" => ".passport.weibo.com".clone_into(&mut cookie.domain),
                    "SUP" | "ALC" => ".sina.com.cn".clone_into(&mut cookie.domain),
                    "XSRF-TOKEN" | "WBPSESS" => "weibo.com".clone_into(&mut cookie.domain),
                    _ => ".weibo.com".clone_into(&mut cookie.domain),
                }
            }
            let Some(scope) = PersonalDomainScope::from_domain(&cookie.domain) else {
                continue;
            };

            if let Some(existing) = kept.iter_mut().find(|c| {
                c.name == cookie.name && PersonalDomainScope::from_domain(&c.domain) == Some(scope)
            }) {
                let prefer_new = match scope {
                    PersonalDomainScope::WeiboDesktop => {
                        if matches!(canonical_name, "XSRF-TOKEN" | "WBPSESS") {
                            cookie.domain == "weibo.com" && existing.domain != "weibo.com"
                        } else {
                            cookie.domain == ".weibo.com" && existing.domain != ".weibo.com"
                        }
                    }
                    _ => cookie.domain.starts_with('.') && !existing.domain.starts_with('.'),
                };
                if prefer_new {
                    *existing = cookie;
                }
            } else {
                kept.push(cookie);
            }
        }

        if !kept.iter().any(is_desktop_sub_cookie) {
            return Err(WeiboError::login_required(
                "Weibo QR sign-in did not capture a usable Weibo SUB cookie",
            ));
        }

        let serialized = encode_personal_cookies_for_keyring(&kept)?;
        let saved_cookies: Vec<StorageCookie> =
            serde_json::from_str(&serialized).unwrap_or_else(|_| kept.clone());
        let kept_names = ESSENTIAL_WEIBO_COOKIE_NAMES
            .iter()
            .filter(|&&name| saved_cookies.iter().any(|c| c.name == name))
            .map(|&name| name.to_owned())
            .collect();

        Ok(QrLoginResult {
            serialized,
            kept_names,
        })
    }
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

pub(super) fn has_rejected_retcode(url: &Url) -> Option<String> {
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

fn decode_basic_html_entities(raw: &str) -> String {
    raw.replace("&amp;", "&")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&quot;", "\"")
}

pub(crate) fn extract_html_redirect_url(body: &str, base: &Url) -> Option<Url> {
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

pub(crate) fn extract_balanced_json_object(input: &str) -> Option<&str> {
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

pub(crate) fn extract_crossdomain_urls(body: &str, weibo_base_url: &str) -> Vec<Url> {
    let weibo_host = Url::parse(weibo_base_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase));
    let mut urls: Vec<Url> = Vec::new();
    let collect_from_obj = |obj: &serde_json::Map<String, Value>, out: &mut Vec<Url>| {
        let arr = obj
            .get("crossDomainUrlList")
            .and_then(Value::as_array)
            .or_else(|| obj.get("arrURL").and_then(Value::as_array))
            .or_else(|| {
                obj.get("data")
                    .and_then(|d| d.get("crossDomainUrlList"))
                    .and_then(Value::as_array)
            });
        if let Some(items) = arr {
            for item in items {
                if let Some(raw) = item.as_str()
                    && let Ok(parsed) = Url::parse(raw.trim())
                    && !out.contains(&parsed)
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

    if let Some(primary_idx) = urls.iter().position(|u| {
        u.host_str().map(str::to_ascii_lowercase) == weibo_host
            || u.host_str()
                .is_some_and(|h| h.eq_ignore_ascii_case("passport.weibo.com"))
    }) && primary_idx > 0
    {
        let primary = urls.remove(primary_idx);
        urls.insert(0, primary);
    }
    urls
}

#[cfg(test)]
pub(super) fn extract_crossdomain_url(body: &str, weibo_base_url: &str) -> Option<Url> {
    extract_crossdomain_urls(body, weibo_base_url)
        .into_iter()
        .next()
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
pub(super) fn parse_desktop_config_account_uid(html: &str) -> Option<String> {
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
