use std::collections::HashSet;
use std::error::Error as StdError;
use std::fmt::Write as _;
use std::io::Read as _;

use reqwest::blocking::Response;
use reqwest::header::{ACCEPT, HeaderMap, HeaderValue, LOCATION, REFERER};
use serde::Serialize;
use serde_json::Value;
use url::Url;
use w2g_core::logging::{LogFieldValue, log_warn};
use w2g_core::models::normalize_cursor_str;

use super::throttle::extract_retry_after_from_headers;
use super::{DEFAULT_WEIBO_BASE_URL, MAX_WEIBO_TEXT_BYTES, WeiboClient};
use crate::models::{
    ImageWallPage, Post, User, WeiboError, first_json_str, is_positive_decimal_uid,
};
use crate::parser::{parse_image_wall_response, parse_post};
use crate::user_parser::{parse_user, parse_user_search, parse_user_search_html};

const UNAUTHORIZED_OK: i64 = -100;
const LOGIN_REDIRECT_MARKERS: [&str; 2] = ["passport.weibo.com", "weibo.com/login.php"];
const VISITOR_HTML_MARKERS: [&str; 2] = ["Sina Visitor System", "passport.weibo.com"];
const LOGIN_MSG_MARKERS: [&str; 4] = ["未登录", "请先登录", "请登录", "not logged in"];
pub(super) const HTML_ACCEPT_VALUE: HeaderValue =
    HeaderValue::from_static("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8");

pub(crate) fn user_profile_referer(uid: &str) -> String {
    format!("{DEFAULT_WEIBO_BASE_URL}/u/{uid}")
}

pub(super) fn format_error_chain(err: &dyn StdError) -> String {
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

impl WeiboClient {
    pub(crate) fn get_json(
        &self,
        url: &str,
        query: &[(&str, &str)],
        referer: Option<&str>,
        endpoint: &str,
    ) -> Result<Value, WeiboError> {
        self.get_json_with_xsrf(url, query, referer, false, endpoint)
    }

    pub(crate) fn get_json_with_xsrf(
        &self,
        url: &str,
        query: &[(&str, &str)],
        referer: Option<&str>,
        with_xsrf: bool,
        endpoint: &str,
    ) -> Result<Value, WeiboError> {
        self.execute_visitor_request(|| {
            self.get_json_once(url, query, referer, with_xsrf, endpoint, Ok)
        })
    }

    /// Validate the response inside the read's retry budget, before persisting its cookies.
    pub(crate) fn get_json_once<T>(
        &self,
        url: &str,
        query: &[(&str, &str)],
        referer: Option<&str>,
        with_xsrf: bool,
        endpoint: &str,
        parse: impl FnOnce(Value) -> Result<T, WeiboError>,
    ) -> Result<T, WeiboError> {
        let resp = self.send_get_with_headers(url, query, referer, None, with_xsrf, endpoint)?;
        self.json_response(resp, endpoint, parse)
    }

    fn json_response<T>(
        &self,
        mut resp: Response,
        endpoint: &str,
        parse: impl FnOnce(Value) -> Result<T, WeiboError>,
    ) -> Result<T, WeiboError> {
        let body = handle_response(&mut resp, endpoint)?;
        let payload = decode_json_body(&body, endpoint)?;
        let ok = payload["ok"].as_i64();
        let result = parse(payload)?;
        if let Some(session) = &self.keyring_session {
            session.record(&self.cookie_jar, resp.url(), resp.headers(), ok);
        }
        Ok(result)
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
            // The read wrapper handles expiry and server challenges with one retry budget.
            return Err(WeiboError::login_required(
                "Weibo session cookie expired or was removed",
            ));
        }
        Ok(())
    }

    pub(super) fn observe_response_throttle(&self, resp: &Response, endpoint: &str) {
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
        with_xsrf: bool,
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
        // Read the token on each attempt: a sibling rotation can replace it before a retry.
        if with_xsrf
            && let Some(token) = self.desktop_xsrf_token()
            && let Ok(mut value) = HeaderValue::from_str(&token)
        {
            value.set_sensitive(true);
            req = req.header("X-XSRF-TOKEN", value);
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
        // A mutation and its CSRF token belong to one login. Never recover or replay it.
        let login = self.login_id();
        self.wait_for_request()
            .map_err(|err| Self::with_cookie_hint(login, err))?;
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
        if resp.status().is_redirection() {
            let err = redirect_error(resp.headers(), resp.url(), endpoint);
            return Err(Self::with_cookie_hint(login, err));
        }
        self.json_response(resp, endpoint, Ok)
            .map_err(|err| Self::with_cookie_hint(login, err))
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
                false,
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
        if !is_positive_decimal_uid(uid) {
            return Err(WeiboError::parse(
                "Weibo profile lookup requires a positive numeric UID.",
            ));
        }
        let url = format!("{}/ajax/profile/info", self.weibo_base_url);
        let referer = user_profile_referer(uid);
        let endpoint = format!("user profile (uid={uid})");
        let payload = self.get_json(&url, &[("uid", uid)], Some(&referer), &endpoint)?;
        let user_info = verified_profile_identity(&payload, uid)?;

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
        // A successful response must include an exact identity in the requested profile.
        // Unlike an explicit unavailable response, an empty or malformed success proves neither.
        let user_info = user_info.ok_or_else(unverified_profile)?;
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

        let is_throttle = |err: &WeiboError| {
            matches!(err.status_code(), Some(418 | 429)) || err.retry_after().is_some()
        };
        let side_url = format!("{}/ajax/side/search", self.weibo_base_url);
        let side_endpoint = format!("user search (query={query:?})");
        let mut side_restriction = None;
        let side_users = match self.get_json(&side_url, &[("q", query)], None, &side_endpoint) {
            Ok(payload) if payload.get("ok").and_then(Value::as_i64) == Some(1) => {
                parse_user_search(&payload)
            }
            Err(err @ (WeiboError::LoginRequired { .. } | WeiboError::Aborted { .. })) => {
                return Err(err);
            }
            // HTML can still succeed, but its failure must not trigger a restricted API replay.
            Err(err @ WeiboError::VisitorRestricted { .. }) => {
                side_restriction = Some(err);
                Vec::new()
            }
            Err(err) if is_throttle(&err) => return Err(err),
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
            Err(_) if !side_users.is_empty() => return Ok(side_users),
            // Explicit server backoff takes precedence over a visitor login hint.
            Err(err) if is_throttle(&err) => return Err(err),
            Err(err) => return Err(side_restriction.unwrap_or(err)),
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

pub(super) fn redirect_error(headers: &HeaderMap, base: &Url, endpoint: &str) -> WeiboError {
    let login = headers
        .get(LOCATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|loc| base.join(loc).ok())
        .is_some_and(|target| {
            target.host_str() == Some("passport.weibo.com")
                || ((target.host_str() == base.host_str()
                    || target.host_str() == Some("weibo.com"))
                    && (target.path() == "/login.php" || target.path().starts_with("/newlogin")))
        });
    if login {
        WeiboError::login_required(format!("Weibo requested sign-in on {endpoint}"))
    } else {
        WeiboError::network(format!("{endpoint} redirected"))
    }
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

pub(super) fn decode_json_body(body: &str, endpoint: &str) -> Result<Value, WeiboError> {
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

fn unverified_profile() -> WeiboError {
    WeiboError::parse("Could not verify the requested Weibo profile identity.")
}

/// Validate all supplied profile identity fields before either success or absence is classified.
/// Weibo's error envelope may carry a top-level `user` instead of the normal `data.user`.
/// An absent/null user can occur in explicit unavailable responses; a malformed non-null user
/// or conflicting/malformed identity anywhere in these envelope objects proves nothing.
fn verified_profile_identity<'a>(
    payload: &'a Value,
    uid: &str,
) -> Result<Option<&'a Value>, WeiboError> {
    let data = payload.get("data");
    let profile = data.and_then(|d| d.get("user"));
    let error_profile = payload.get("user");
    if [profile, error_profile]
        .into_iter()
        .flatten()
        .any(|user| !user.is_object() && !user.is_null())
    {
        return Err(unverified_profile());
    }
    for object in [Some(payload), data, profile, error_profile]
        .into_iter()
        .flatten()
    {
        for field in ["id", "idstr", "uid"]
            .into_iter()
            .filter_map(|key| object.get(key))
        {
            let matches = match field {
                Value::String(id) => id == uid,
                Value::Number(id) => id.as_u64().is_some_and(|id| id.to_string() == uid),
                _ => false,
            };
            if !matches {
                return Err(unverified_profile());
            }
        }
    }
    Ok(profile.filter(|user| user.get("id").is_some() || user.get("idstr").is_some()))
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
