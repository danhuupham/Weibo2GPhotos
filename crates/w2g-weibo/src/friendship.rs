//! Weibo desktop friendship endpoints (`followContent` and `friendships/create`) on [`WeiboClient`].

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderValue, ORIGIN, REFERER};
use serde::Serialize;
use serde_json::Value;

use crate::client::{DEFAULT_WEIBO_BASE_URL, WeiboClient, user_profile_referer};
use crate::models::{WeiboError, first_json_str};
use crate::user_parser::parse_user;

/// Delay between `followContent` bulk pagination requests.
pub const FOLLOW_CONTENT_PACE: Duration = Duration::from_millis(500);
pub(crate) const FOLLOW_CREATE_PATH: &str = "/ajax/friendships/create";
const FOLLOW_PAGE_SIZE: usize = 50;
const MAX_FOLLOW_PAGES: usize = 200;

#[derive(Serialize)]
struct FollowCreateRequest<'a> {
    friend_uid: &'a str,
}

fn parse_follow_page(payload: &Value) -> Option<(&Vec<Value>, i64, usize)> {
    if payload.get("ok").and_then(Value::as_i64) != Some(1) {
        return None;
    }
    let follows = payload
        .get("data")
        .and_then(|d| d.get("follows"))
        .and_then(Value::as_object)?;
    let users = follows.get("users").and_then(Value::as_array)?;
    if users.is_empty() {
        return None;
    }
    let next_cursor = follows
        .get("next_cursor")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let total_number = follows
        .get("total_number")
        .and_then(Value::as_u64)
        .map_or(0, |n| usize::try_from(n).unwrap_or(usize::MAX));
    Some((users, next_cursor, total_number))
}

impl WeiboClient {
    /// Read the unexpired `XSRF-TOKEN` cookie for this client's `weibo_base_url`.
    #[must_use]
    pub fn desktop_xsrf_token(&self) -> Option<String> {
        self.cookie_jar().desktop_xsrf_token(self.weibo_base_url())
    }

    /// Deterministic variant of [`Self::desktop_xsrf_token`] accepting an explicit Unix timestamp.
    #[must_use]
    pub fn desktop_xsrf_token_at(&self, now_epoch: f64) -> Option<String> {
        self.cookie_jar()
            .desktop_xsrf_token_at(self.weibo_base_url(), now_epoch)
    }

    /// Fetch the logged-in account's followed UIDs and screen names in bulk via `followContent`.
    ///
    /// Stops early once every UID in `wanted` has been found, or when a non-auth network or
    /// payload error occurs. Propagates [`WeiboError::LoginRequired`] immediately.
    pub fn fetch_followed_accounts(
        &self,
        wanted: Option<&HashSet<String>>,
        sleep: &mut dyn FnMut(Duration),
    ) -> Result<HashMap<String, String>, WeiboError> {
        self.fetch_followed_accounts_until(wanted, sleep, || false)
    }

    /// Stop-aware variant of [`Self::fetch_followed_accounts`], polling `should_stop` before
    /// each page request and after every inter-page sleep.
    pub fn fetch_followed_accounts_until(
        &self,
        wanted: Option<&HashSet<String>>,
        sleep: &mut dyn FnMut(Duration),
        mut should_stop: impl FnMut() -> bool,
    ) -> Result<HashMap<String, String>, WeiboError> {
        let url = format!("{}/ajax/profile/followContent", self.weibo_base_url());
        let mut followed = HashMap::new();

        for page in 1..=MAX_FOLLOW_PAGES {
            if should_stop() {
                break;
            }
            if page > 1 {
                sleep(FOLLOW_CONTENT_PACE);
                if should_stop() {
                    break;
                }
            }
            let page_str = page.to_string();
            let cursor_str = FOLLOW_PAGE_SIZE.to_string();
            let payload = match self.get_json(
                &url,
                &[("page", &page_str), ("next_cursor", &cursor_str)],
                None,
                "followContent",
            ) {
                Ok(p) => p,
                Err(err @ WeiboError::LoginRequired { .. }) => return Err(err),
                Err(_) => break,
            };

            let Some((users, next_cursor, total_number)) = parse_follow_page(&payload) else {
                break;
            };
            if page == 1
                && let Some(id) = self.login_id()
            {
                id.set_rejected(false);
                self.renew_personal_session(id)?;
            }

            let mut added = 0_usize;
            for raw_user in users {
                if !raw_user.is_object() {
                    continue;
                }
                let user = parse_user(raw_user);
                if !user.id.is_empty()
                    && !user.screen_name.is_empty()
                    && !followed.contains_key(&user.id)
                {
                    followed.insert(user.id, user.screen_name);
                    added += 1;
                }
            }

            if added == 0
                || wanted.is_some_and(|w| w.iter().all(|id| followed.contains_key(id)))
                || next_cursor <= 0
                || (total_number > 0 && followed.len() >= total_number)
            {
                break;
            }
        }
        Ok(followed)
    }

    /// Return the desktop `XSRF-TOKEN` required by `/ajax/friendships/create`, warming up
    /// via `followContent` if the token cookie has not been issued yet.
    ///
    /// # Errors
    /// Propagates any [`WeiboError`] (including [`WeiboError::LoginRequired`]) raised by the
    /// desktop `followContent` warmup request.
    pub fn fetch_csrf_token(&self) -> Result<Option<String>, WeiboError> {
        if let Some(token) = self.desktop_xsrf_token() {
            return Ok(Some(token));
        }
        let url = format!("{}/ajax/profile/followContent", self.weibo_base_url());
        self.get_json(
            &url,
            &[("page", "1"), ("next_cursor", "1")],
            None,
            "followContent warmup",
        )?;
        if let Some(token) = self.desktop_xsrf_token() {
            return Ok(Some(token));
        }
        if let Err(err @ WeiboError::LoginRequired { .. }) = self.warmup_desktop_home() {
            return Err(err);
        }
        Ok(self.desktop_xsrf_token())
    }

    /// Follow one account through `/ajax/friendships/create`.
    pub fn follow_uid(&self, uid: &str, xsrf_token: &str) -> Result<bool, WeiboError> {
        if xsrf_token.is_empty() {
            return Ok(false);
        }
        let url = format!("{}{FOLLOW_CREATE_PATH}", self.weibo_base_url());
        let mut headers = HeaderMap::new();
        headers.insert(ORIGIN, HeaderValue::from_static(DEFAULT_WEIBO_BASE_URL));
        if let Ok(referer) = HeaderValue::from_str(&user_profile_referer(uid)) {
            headers.insert(REFERER, referer);
        }
        if let Ok(token_hdr) = HeaderValue::from_str(xsrf_token) {
            headers.insert("X-XSRF-TOKEN", token_hdr);
        }

        let payload = self.post_json_with_headers(
            &url,
            &FollowCreateRequest { friend_uid: uid },
            headers,
            &format!("follow uid={uid}"),
        )?;

        let Some(obj) = payload.as_object() else {
            return Ok(false);
        };
        let ok = obj.get("ok").and_then(Value::as_i64);
        if ok != Some(1) {
            let msg = first_json_str(obj, &["message", "msg", "error"]).map_or("", str::trim);
            if !msg.is_empty() {
                return Err(WeiboError::network(msg.to_owned()));
            }
            return Ok(false);
        }

        let confirmed = obj.get("id").is_some_and(|v| !v.is_null())
            || obj
                .get("idstr")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
            || obj.get("following").and_then(Value::as_bool) == Some(true)
            || obj.get("data").is_some_and(Value::is_object);
        Ok(confirmed)
    }
}
