//! Renew and recover personal Weibo keyring sessions across `.weibo.com`,
//! `passport.weibo.com`, and `login.sina.com.cn`.
//!
//! An authenticated non-guest personal feed (`ajax/feed/allGroups`), never a
//! public or Visitor page, must verify any staged rotation before committing.

#[cfg(test)]
mod tests;

use std::cell::LazyCell;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::StatusCode;
use reqwest::blocking::Client;
use reqwest::cookie::CookieStore as _;
use reqwest::header::{ACCEPT, COOKIE, HeaderMap, HeaderValue, LOCATION, REFERER, SET_COOKIE};
use reqwest::redirect::Policy;
use serde_json::Value;
use url::Url;
use w2g_core::credentials::{CredentialKey, CredentialSource, LoginId};
use w2g_core::logging::log_info;
use w2g_core::shutdown::StopEvent;
use w2g_core::sina_cdn::DESKTOP_USER_AGENT;

use super::request::{HTML_ACCEPT_VALUE, decode_json_body, handle_response};
use super::{DEFAULT_WEIBO_BASE_URL, WeiboClient};
use crate::feed::{has_personal_groups, parse_all_groups_response};
use crate::models::WeiboError;
use crate::personal_session::{
    PersonalDomainScope, Renewal, is_desktop_sub_cookie, persistent_updates, personal_cookies,
};
use crate::qr_login::{
    extract_balanced_json_object, extract_crossdomain_urls, extract_html_redirect_url,
    validate_common_handoff_url, validate_production_handoff_url,
};
use crate::session::{
    DESKTOP_HOME_URL, ESSENTIAL_WEIBO_COOKIE_NAMES, StorageCookie, VISITOR_REFERER, WeiboCookieJar,
    is_valid_auth_cookie_value,
};

const INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);
const SAVE_STATE_DAYS: &str = "365";
const SAVE_STATE_SECS: i64 = 365 * 86_400;
const GROUPS_URL: &str = "https://weibo.com/ajax/feed/allGroups";
const SINA_UPDATETGT_URL: &str =
    "https://login.sina.com.cn/sso/updatetgt.php?entry=miniblog&callback=cb";
const SINA_AUTOLOGIN_URL: &str = "https://login.sina.com.cn/sso/login.php?entry=miniblog&service=miniblog&encoding=UTF-8&gateway=1&returntype=TEXT&useticket=1&savestate=365";
const SINA_CROSSDOMAIN_URL: &str =
    "https://login.sina.com.cn/sso/crossdomain.php?action=login&domain=sina.com.cn&callback=cb";
const PASSPORT_WBSSO_LOGIN_URL: &str = "https://passport.weibo.com/wbsso/login";
const PASSPORT_VISITOR_RESTORE_URL: &str =
    "https://passport.weibo.com/visitor/visitor?a=restore&cb=restore_back&from=weibo";
const PASSPORT_GENVISITOR2_URL: &str = "https://passport.weibo.com/visitor/genvisitor2";
const PASSPORT_SSO_V2_LOGIN_URL: &str = "https://passport.weibo.com/sso/v2/login";
const MAX_SSO_HANDOFF_HOPS: usize = 8;
const ENDPOINT: &str = "Weibo session renewal";

// Studio's Watch and sync clients share one Windows keyring entry. Reserve the
// interval before doing I/O, without holding any lock during a request.
static NEXT_CHECK: Mutex<Option<Instant>> = Mutex::new(None);

#[derive(Debug, Default)]
pub(super) struct PersonalRecoveryState {
    pub generation: u64,
    pub last_failed: Option<(LoginId, Instant)>,
}

pub(crate) struct SsoResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: String,
}

pub(crate) enum SsoRequest<'a> {
    Get(&'a Url),
    PostForm(&'a Url, &'a [(&'a str, &'a str)]),
}

impl WeiboClient {
    pub(super) fn personal_recovery_generation(&self) -> u64 {
        w2g_core::lock_mutex(&self.personal_recovery).generation
    }

    pub(super) fn try_recover_personal_session(&self) -> bool {
        let before = self.personal_recovery_generation();
        let login = self.login_id();
        self.try_recover_after_challenge(before, login)
    }

    pub(super) fn try_recover_after_challenge(
        &self,
        gen_before: u64,
        login_before: Option<LoginId>,
    ) -> bool {
        if self.weibo_base_url != DEFAULT_WEIBO_BASE_URL || self.keyring_session.is_none() {
            return false;
        }
        if self.stop_event.as_ref().is_some_and(StopEvent::is_set) {
            return false;
        }
        let mut state = w2g_core::lock_mutex(&self.personal_recovery);
        if state.generation > gen_before || self.login_id() != login_before {
            return true;
        }
        if let Some((failed_id, at)) = state.last_failed
            && Some(failed_id) == login_before
            && at.elapsed() < self.visitor_remint_cooldown
        {
            return false;
        }
        match self.recover_personal_session_live() {
            Ok(true) => {
                state.generation = state.generation.wrapping_add(1);
                state.last_failed = None;
                true
            }
            Ok(false) | Err(_) => {
                state.last_failed = login_before.map(|id| (id, Instant::now()));
                false
            }
        }
    }

    fn build_sso_http(&self) -> Result<Client, WeiboError> {
        Client::builder()
            .https_only(true)
            .redirect(Policy::none())
            .dns_resolver(Arc::new(w2g_core::net::FastestIpResolver::for_weibo()))
            .user_agent(DESKTOP_USER_AGENT)
            .timeout(self.request_timeout.min(Duration::from_secs(10)))
            .build()
            .map_err(|_| WeiboError::network("Could not initialize session renewal"))
    }

    fn send_live_sso_request(
        &self,
        http: &Client,
        req: SsoRequest<'_>,
        cookie: Option<HeaderValue>,
    ) -> Result<SsoResponse, WeiboError> {
        self.throttle_gate
            .wait_if_throttled(self.stop_event.as_ref())?;
        let url = match req {
            SsoRequest::Get(u) | SsoRequest::PostForm(u, _) => u,
        };
        let referer = if url
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case("passport.weibo.com"))
            && url.path().starts_with("/visitor/")
        {
            VISITOR_REFERER
        } else {
            DESKTOP_HOME_URL
        };
        let builder = match req {
            SsoRequest::Get(u) => http.get(u.clone()),
            SsoRequest::PostForm(u, form) => http.post(u.clone()).form(form),
        };
        let mut builder = builder.header(REFERER, referer);
        if let Some(cookie_hdr) = cookie {
            builder = builder.header(COOKIE, cookie_hdr);
        }
        builder = if url.host_str() == Some("weibo.com") && url.path().starts_with("/ajax/") {
            builder
                .header(ACCEPT, "application/json, text/plain, */*")
                .header("X-Requested-With", "XMLHttpRequest")
        } else {
            builder.header(ACCEPT, HTML_ACCEPT_VALUE)
        };
        let mut response = builder
            .send()
            .map_err(|_| WeiboError::network("Session renewal request failed"))?;
        self.observe_response_throttle(&response, ENDPOINT);
        let status = response.status();
        let headers = response.headers().clone();
        if status.is_redirection() {
            return Ok(SsoResponse {
                status,
                headers,
                body: String::new(),
            });
        }
        let body = handle_response(&mut response, ENDPOINT)?;
        Ok(SsoResponse {
            status,
            headers,
            body,
        })
    }

    pub(crate) fn renew_personal_session(&self, confirmed: LoginId) -> Result<(), WeiboError> {
        // Build a separate transport only when due. Do not let an unverified
        // response mutate the active client's cookie jar.
        let http = LazyCell::new(|| self.build_sso_http());
        self.renew_with_transport(confirmed, &NEXT_CHECK, Instant::now(), |req, cookie| {
            let client = http
                .as_ref()
                .map_err(|err| WeiboError::network(err.to_string()))?;
            self.send_live_sso_request(client, req, cookie)
        })
    }

    fn recover_personal_session_live(&self) -> Result<bool, WeiboError> {
        let http = self.build_sso_http()?;
        self.recover_with_transport(|req, cookie| self.send_live_sso_request(&http, req, cookie))
    }

    #[cfg(test)]
    fn renew_if_due(
        &self,
        confirmed: LoginId,
        next_check: &Mutex<Option<Instant>>,
        now: Instant,
        mut get: impl FnMut(&Url, HeaderValue) -> Result<(HeaderMap, String), WeiboError>,
    ) -> Result<(), WeiboError> {
        self.renew_with_transport(confirmed, next_check, now, |req, cookie| {
            let url = match req {
                SsoRequest::Get(u) | SsoRequest::PostForm(u, _) => u,
            };
            let hdr = cookie.unwrap_or_else(|| HeaderValue::from_static(""));
            let (headers, body) = get(url, hdr)?;
            Ok(SsoResponse {
                status: StatusCode::OK,
                headers,
                body,
            })
        })
    }

    fn renew_with_transport(
        &self,
        confirmed: LoginId,
        next_check: &Mutex<Option<Instant>>,
        now: Instant,
        exchange: impl FnMut(SsoRequest<'_>, Option<HeaderValue>) -> Result<SsoResponse, WeiboError>,
    ) -> Result<(), WeiboError> {
        let Some(session) = &self.keyring_session else {
            return Ok(());
        };
        if self.weibo_base_url != DEFAULT_WEIBO_BASE_URL
            || session.login_id() != Some(confirmed)
            || confirmed.is_rejected()
            || self.stop_event.as_ref().is_some_and(StopEvent::is_set)
        {
            return Ok(());
        }
        let saved = session.saved_credential();
        if saved.source != CredentialSource::Keyring
            || !self
                .cookie_jar
                .store_guard()
                .get("weibo.com", "/", "SUB")
                .is_some_and(|c| CredentialKey::WeiboCookie.login_id(c.value()) == confirmed)
        {
            return Ok(());
        }
        {
            let mut next = w2g_core::lock_mutex(next_check);
            if next.is_some_and(|due| now < due) {
                return Ok(());
            }
            *next = Some(now + INTERVAL);
        }
        let Some(baseline) = session.renewal_baseline(&saved) else {
            return Ok(());
        };
        let stop = self.stop_event.as_ref();
        let result = personal_cookies(&saved).and_then(|cookies| {
            let updates = staged_sso_updates(cookies, false, exchange, stop)?;
            Ok(session.save_updates(
                Some(Renewal {
                    baseline: &baseline,
                    live_jar: &self.cookie_jar,
                    stop,
                }),
                || updates,
            ))
        });
        let outcome = match &result {
            Ok(outcome) => *outcome,
            Err(err) if err.is_login_required() => "login_required",
            Err(err) if err.is_aborted() => "canceled",
            Err(_) => "deferred",
        };
        log_info(
            "weibo.session",
            Some("weibo_session_renewal"),
            &[("outcome", outcome.into())],
            "Checked Weibo session renewal.",
        );
        match result {
            Err(err) if err.is_login_required() || err.is_aborted() => {
                Err(Self::with_cookie_hint(Some(confirmed), err))
            }
            // A temporary failure must not discard a successful feed poll.
            _ => Ok(()),
        }
    }

    pub(crate) fn recover_with_transport(
        &self,
        exchange: impl FnMut(SsoRequest<'_>, Option<HeaderValue>) -> Result<SsoResponse, WeiboError>,
    ) -> Result<bool, WeiboError> {
        let Some(session) = &self.keyring_session else {
            return Ok(false);
        };
        if self.weibo_base_url != DEFAULT_WEIBO_BASE_URL
            || self.stop_event.as_ref().is_some_and(StopEvent::is_set)
        {
            return Ok(false);
        }
        let saved = session.saved_credential();
        if saved.source != CredentialSource::Keyring {
            return Ok(false);
        }
        let Some(baseline) = session.renewal_baseline(&saved) else {
            // Another process already updated the stored keyring entry; reload it if valid.
            return Ok(false);
        };
        let stop = self.stop_event.as_ref();
        let cookies = personal_cookies(&saved)?;
        // Without any companion or SSO cookie, no silent SSO exchange is possible.
        if !cookies.iter().any(|c| !is_desktop_sub_cookie(c)) {
            return Ok(false);
        }
        let old_login = session.login_id();
        let result = staged_sso_updates(cookies, true, exchange, stop).map(|updates| {
            if !updates
                .iter()
                .any(|c| is_desktop_sub_cookie(c) && !c.is_removal())
            {
                return "unchanged";
            }
            session.save_updates(
                Some(Renewal {
                    baseline: &baseline,
                    live_jar: &self.cookie_jar,
                    stop,
                }),
                || updates,
            )
        });
        let outcome = match &result {
            Ok("saved") => "recovered",
            Ok(other) => *other,
            Err(err) if err.is_login_required() => "login_required",
            Err(err) if err.is_aborted() => "canceled",
            Err(_) => "deferred",
        };
        log_info(
            "weibo.session",
            Some("weibo_session_renewal"),
            &[("outcome", outcome.into())],
            "Attempted Weibo SSO session recovery.",
        );
        match result {
            Ok("saved") => {
                if let Some(prev) = old_login {
                    prev.set_rejected(false);
                }
                if let Some(curr) = session.login_id() {
                    curr.set_rejected(false);
                }
                Ok(true)
            }
            Ok(_) => Ok(false),
            Err(err) => Err(err),
        }
    }
}

fn sensitive_cookie_for(jar: &WeiboCookieJar, url: &Url) -> Option<HeaderValue> {
    let mut header = jar.cookies(url)?;
    header.set_sensitive(true);
    Some(header)
}

fn merge_updates(target: &mut Vec<StorageCookie>, incoming: Vec<StorageCookie>) {
    for update in incoming {
        let Some(scope) = PersonalDomainScope::from_domain(&update.domain) else {
            continue;
        };
        if let Some(existing) = target.iter_mut().find(|c| {
            c.name == update.name && PersonalDomainScope::from_domain(&c.domain) == Some(scope)
        }) {
            *existing = update;
        } else {
            target.push(update);
        }
    }
}

fn apply_issued_headers(
    jar: &WeiboCookieJar,
    tracked: &mut Vec<StorageCookie>,
    url: &Url,
    headers: &HeaderMap,
) -> Vec<StorageCookie> {
    let issued = WeiboCookieJar::new();
    issued.set_cookies(&mut headers.get_all(SET_COOKIE).iter(), url);
    let changes = persistent_updates(&issued, url, headers);
    if !changes.is_empty() {
        jar.apply_personal_updates(&changes);
        merge_updates(tracked, changes.clone());
    }
    changes
}

fn validate_sso_url(url: &Url, is_initial_hop: bool) -> Result<(), WeiboError> {
    let path_lower = validate_common_handoff_url(url)?;
    validate_production_handoff_url(url, &path_lower, is_initial_hop)
}

fn is_weibo_landing_page(url: &Url) -> bool {
    if !matches!(url.host_str(), Some("weibo.com" | "www.weibo.com")) {
        return false;
    }
    let path = url.path().to_ascii_lowercase();
    !path.starts_with("/wbsso/")
        && !path.starts_with("/ajaxlogin.php")
        && !path.starts_with("/sso/")
}

fn parse_json_or_jsonp_object(body: &str) -> Option<serde_json::Map<String, Value>> {
    let trimmed = body.trim();
    if trimmed.starts_with('{')
        && let Some(slice) = extract_balanced_json_object(trimmed)
        && let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(slice)
    {
        return Some(obj);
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
            return Some(obj);
        }
    }
    None
}

fn json_retcode_ok(obj: &serde_json::Map<String, Value>) -> bool {
    match obj.get("retcode") {
        Some(Value::Number(n)) => matches!(n.as_i64(), Some(0 | 20_000_000)),
        Some(Value::String(s)) => matches!(s.trim(), "0" | "20000000"),
        None => true,
        _ => false,
    }
}

fn follow_sso_handoff(
    start_url: Url,
    jar: &WeiboCookieJar,
    tracked: &mut Vec<StorageCookie>,
    exchange: &mut impl FnMut(SsoRequest<'_>, Option<HeaderValue>) -> Result<SsoResponse, WeiboError>,
    stop: Option<&StopEvent>,
) -> Result<(), WeiboError> {
    let mut queue = vec![(start_url, true)];
    let mut visited = 0_usize;

    while !queue.is_empty() && visited < MAX_SSO_HANDOFF_HOPS {
        if stop.is_some_and(StopEvent::is_set) {
            return Err(WeiboError::aborted("Session renewal canceled"));
        }
        let (current_url, is_initial) = queue.remove(0);
        if validate_sso_url(&current_url, is_initial).is_err() {
            continue;
        }
        visited += 1;
        let cookie = sensitive_cookie_for(jar, &current_url);
        let Ok(resp) = exchange(SsoRequest::Get(&current_url), cookie) else {
            continue;
        };
        apply_issued_headers(jar, tracked, &current_url, &resp.headers);

        if resp.status.is_redirection() {
            if let Some(next) = resp
                .headers
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|loc| current_url.join(loc).ok())
            {
                queue.insert(0, (next, false));
            }
            continue;
        }
        if is_weibo_landing_page(&current_url) {
            continue;
        }
        if let Some(obj) = parse_json_or_jsonp_object(&resp.body)
            && !json_retcode_ok(&obj)
        {
            continue;
        }
        for cross in extract_crossdomain_urls(&resp.body, DEFAULT_WEIBO_BASE_URL) {
            if !queue.iter().any(|(u, _)| u == &cross) {
                queue.push((cross, false));
            }
        }
        if let Some(next) = extract_html_redirect_url(&resp.body, &current_url)
            && !queue.iter().any(|(u, _)| u == &next)
        {
            queue.insert(0, (next, false));
        }
    }
    Ok(())
}

fn run_sina_sso_refresh(
    jar: &WeiboCookieJar,
    tracked: &mut Vec<StorageCookie>,
    force_restore: bool,
    exchange: &mut impl FnMut(SsoRequest<'_>, Option<HeaderValue>) -> Result<SsoResponse, WeiboError>,
    stop: Option<&StopEvent>,
) -> Result<(), WeiboError> {
    if stop.is_some_and(StopEvent::is_set) {
        return Err(WeiboError::aborted("Session renewal canceled"));
    }
    let updatetgt = Url::parse(SINA_UPDATETGT_URL).expect("static Sina updatetgt URL");
    if let Ok(resp) = exchange(
        SsoRequest::Get(&updatetgt),
        sensitive_cookie_for(jar, &updatetgt),
    ) {
        apply_issued_headers(jar, tracked, &updatetgt, &resp.headers);
    }

    if stop.is_some_and(StopEvent::is_set) {
        return Err(WeiboError::aborted("Session renewal canceled"));
    }
    let autologin = Url::parse(SINA_AUTOLOGIN_URL).expect("static Sina autologin URL");
    if let Ok(resp) = exchange(
        SsoRequest::Get(&autologin),
        sensitive_cookie_for(jar, &autologin),
    ) {
        apply_issued_headers(jar, tracked, &autologin, &resp.headers);
        if let Some(obj) = parse_json_or_jsonp_object(&resp.body)
            && json_retcode_ok(&obj)
        {
            for cross in extract_crossdomain_urls(&resp.body, DEFAULT_WEIBO_BASE_URL) {
                follow_sso_handoff(cross, jar, tracked, exchange, stop)?;
            }
            if let Some(ticket) = obj
                .get("ticket")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && is_valid_auth_cookie_value(s))
            {
                let savestate_until =
                    w2g_core::datetime::now_unix_seconds().saturating_add(SAVE_STATE_SECS);
                let mut wbsso =
                    Url::parse(PASSPORT_WBSSO_LOGIN_URL).expect("static passport wbsso URL");
                wbsso
                    .query_pairs_mut()
                    .append_pair("ticket", ticket)
                    .append_pair("ssosavestate", &savestate_until.to_string())
                    .append_pair("url", DESKTOP_HOME_URL);
                follow_sso_handoff(wbsso, jar, tracked, exchange, stop)?;
            }
        }
    }

    let has_fresh_sub = tracked
        .iter()
        .any(|c| is_desktop_sub_cookie(c) && !c.is_removal());
    if force_restore || !has_fresh_sub {
        let crossdomain = Url::parse(SINA_CROSSDOMAIN_URL).expect("static Sina crossdomain URL");
        if let Ok(resp) = exchange(
            SsoRequest::Get(&crossdomain),
            sensitive_cookie_for(jar, &crossdomain),
        ) {
            apply_issued_headers(jar, tracked, &crossdomain, &resp.headers);
            for cross in extract_crossdomain_urls(&resp.body, DEFAULT_WEIBO_BASE_URL) {
                follow_sso_handoff(cross, jar, tracked, exchange, stop)?;
            }
        }
    }
    Ok(())
}

fn extract_visitor_restore_alt(body: &str) -> Option<String> {
    let obj = parse_json_or_jsonp_object(body)?;
    if !json_retcode_ok(&obj) {
        return None;
    }
    obj.get("data")
        .and_then(Value::as_object)?
        .get("alt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && is_valid_auth_cookie_value(s))
        .map(str::to_owned)
}

fn run_passport_restore_refresh(
    jar: &WeiboCookieJar,
    tracked: &mut Vec<StorageCookie>,
    exchange: &mut impl FnMut(SsoRequest<'_>, Option<HeaderValue>) -> Result<SsoResponse, WeiboError>,
    stop: Option<&StopEvent>,
) -> Result<(), WeiboError> {
    if stop.is_some_and(StopEvent::is_set) {
        return Err(WeiboError::aborted("Session renewal canceled"));
    }
    // Present passport/companion cookies without `.weibo.com` `SUB` so passport runs
    // its identity-restoration branch (`visitor?a=restore` / `genvisitor2` -> `data.alt`).
    let restore_jar = WeiboCookieJar::new();
    for cookie in jar.snapshot() {
        if !is_desktop_sub_cookie(&cookie) {
            restore_jar.set_cookie(cookie);
        }
    }
    let mut restore_updates = Vec::new();

    let restore_url =
        Url::parse(PASSPORT_VISITOR_RESTORE_URL).expect("static passport visitor restore URL");
    let mut alt = exchange(
        SsoRequest::Get(&restore_url),
        sensitive_cookie_for(&restore_jar, &restore_url),
    )
    .ok()
    .and_then(|resp| {
        let extracted = extract_visitor_restore_alt(&resp.body);
        if extracted.is_some() {
            apply_issued_headers(
                &restore_jar,
                &mut restore_updates,
                &restore_url,
                &resp.headers,
            );
        }
        extracted
    });

    if alt.is_none() {
        if stop.is_some_and(StopEvent::is_set) {
            return Err(WeiboError::aborted("Session renewal canceled"));
        }
        let gen_url = Url::parse(PASSPORT_GENVISITOR2_URL).expect("static genvisitor2 URL");
        let form = [
            ("cb", "visitor_gray_callback"),
            ("ver", "20250916"),
            ("from", "weibo"),
            ("return_url", DESKTOP_HOME_URL),
        ];
        // Never apply `data.sub` from `genvisitor2`: only a non-empty SSO `data.alt`
        // exchanged through `sso/v2/login` represents a restored personal login.
        if let Ok(resp) = exchange(
            SsoRequest::PostForm(&gen_url, &form),
            sensitive_cookie_for(&restore_jar, &gen_url),
        ) {
            alt = extract_visitor_restore_alt(&resp.body);
        }
    }

    let Some(alt_ticket) = alt else {
        return Ok(());
    };
    let mut login_url =
        Url::parse(PASSPORT_SSO_V2_LOGIN_URL).expect("static passport sso/v2/login URL");
    login_url
        .query_pairs_mut()
        .append_pair("entry", "sso")
        .append_pair("source", "visitor_restore")
        .append_pair("type", "3")
        .append_pair("savestate", SAVE_STATE_DAYS)
        .append_pair("alt", &alt_ticket)
        .append_pair("url", DESKTOP_HOME_URL);
    follow_sso_handoff(
        login_url,
        &restore_jar,
        &mut restore_updates,
        exchange,
        stop,
    )?;

    let minted_valid_sub = restore_updates
        .iter()
        .any(|c| is_desktop_sub_cookie(c) && !c.is_removal())
        && !restore_updates.iter().any(|c| {
            c.name == "SUB"
                && c.is_removal()
                && PersonalDomainScope::from_domain(&c.domain)
                    == Some(PersonalDomainScope::WeiboDesktop)
        });
    if minted_valid_sub {
        jar.apply_personal_updates(&restore_updates);
        merge_updates(tracked, restore_updates);
    }
    Ok(())
}

fn is_login_challenge_location(headers: &HeaderMap, base: &Url) -> bool {
    headers
        .get(LOCATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|loc| base.join(loc).ok())
        .is_some_and(|target| {
            let s = target.as_str();
            s.contains("passport.weibo.com")
                || s.contains("weibo.com/login.php")
                || s.contains("weibo.com/newlogin")
        })
}

fn staged_sso_updates(
    cookies: Vec<StorageCookie>,
    force_restore: bool,
    mut exchange: impl FnMut(SsoRequest<'_>, Option<HeaderValue>) -> Result<SsoResponse, WeiboError>,
    stop: Option<&StopEvent>,
) -> Result<Vec<StorageCookie>, WeiboError> {
    let has_sina_sso = cookies.iter().any(|c| {
        !c.value.is_empty()
            && PersonalDomainScope::from_domain(&c.domain) == Some(PersonalDomainScope::SinaSso)
    });
    let has_passport_or_scf = cookies.iter().any(|c| {
        !c.value.is_empty()
            && (PersonalDomainScope::from_domain(&c.domain)
                == Some(PersonalDomainScope::WeiboPassport)
                || c.name == "SCF")
    });
    let has_companion = cookies.iter().any(|c| !is_desktop_sub_cookie(c));

    let staged = WeiboCookieJar::new();
    for cookie in cookies {
        if ESSENTIAL_WEIBO_COOKIE_NAMES.contains(&cookie.name.as_str()) {
            staged.set_cookie(cookie);
        }
    }

    let mut updates = Vec::new();
    if has_sina_sso {
        run_sina_sso_refresh(&staged, &mut updates, force_restore, &mut exchange, stop)?;
    }
    let sub_rotated_by_sina = updates
        .iter()
        .any(|c| is_desktop_sub_cookie(c) && !c.is_removal());
    if !sub_rotated_by_sina && (has_passport_or_scf || (force_restore && has_companion)) {
        run_passport_restore_refresh(&staged, &mut updates, &mut exchange, stop)?;
    }

    for endpoint in [DESKTOP_HOME_URL, GROUPS_URL] {
        if stop.is_some_and(StopEvent::is_set) {
            return Err(WeiboError::aborted("Session renewal canceled"));
        }
        let url = Url::parse(endpoint).expect("static Weibo URL");
        if staged.store_guard().get("weibo.com", "/", "SUB").is_none() {
            return Err(WeiboError::login_required(
                "Weibo session cookie expired or was removed",
            ));
        }
        let cookie = sensitive_cookie_for(&staged, &url)
            .ok_or_else(|| WeiboError::login_required("Missing Weibo session"))?;
        let resp = exchange(SsoRequest::Get(&url), Some(cookie))?;
        if resp.status.is_redirection() {
            if is_login_challenge_location(&resp.headers, &url) {
                return Err(WeiboError::login_required(
                    "Weibo requested sign-in during renewal",
                ));
            }
            return Err(WeiboError::network("Session renewal redirected"));
        }
        if endpoint == DESKTOP_HOME_URL {
            if resp.body.trim_start().starts_with('{') {
                decode_json_body(&resp.body, ENDPOINT)?;
                return Err(WeiboError::network("Expected the Weibo desktop home page"));
            }
            if resp.body.contains("Sina Visitor System")
                || resp.body.contains("passport.weibo.com/sso/signin")
            {
                return Err(WeiboError::login_required(
                    "Weibo requested sign-in during renewal",
                ));
            }
        } else {
            let payload = decode_json_body(&resp.body, ENDPOINT)?;
            if payload["ok"].as_i64() != Some(1)
                || !has_personal_groups(&parse_all_groups_response(&payload)?)
            {
                return Err(WeiboError::network(
                    "Could not confirm the renewed personal feed",
                ));
            }
        }
        let changes = apply_issued_headers(&staged, &mut updates, &url, &resp.headers);
        if changes.iter().any(|c| {
            c.name == "SUB"
                && c.is_removal()
                && PersonalDomainScope::from_domain(&c.domain)
                    == Some(PersonalDomainScope::WeiboDesktop)
        }) || updates.iter().any(|c| {
            c.name == "SUB"
                && c.is_removal()
                && PersonalDomainScope::from_domain(&c.domain)
                    == Some(PersonalDomainScope::WeiboDesktop)
        }) {
            return Err(WeiboError::login_required(
                "Weibo removed the personal session",
            ));
        }
        if !force_restore && updates.is_empty() && endpoint == DESKTOP_HOME_URL {
            break;
        }
    }
    Ok(updates)
}
