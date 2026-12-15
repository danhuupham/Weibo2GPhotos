//! Parsers turning Weibo profile JSON and desktop user-search HTML into [`User`] models.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use scraper::{Html, Selector};
use serde_json::Value;
use w2g_core::compile_regex;

use crate::models::{User, VerificationKind, WeiboError};
use crate::parser::{clean_html_text, is_json_truthy, value_as_id_string};

#[expect(
    clippy::expect_used,
    reason = "compile-time constant CSS selector must be valid"
)]
fn compile_selector(css: &'static str) -> Selector {
    Selector::parse(css).expect("static CSS selector must parse")
}

static FOLLOWERS_RE: LazyLock<Regex> =
    LazyLock::new(|| compile_regex(r"^\s*([0-9]+(?:\.[0-9]+)?)\s*([亿万千kKmM]?)\s*$"));
static USER_UID_HREF_RE: LazyLock<Regex> =
    LazyLock::new(|| compile_regex(r"(?i)^(?:https?:)?//weibo\.com/u/(\d+)"));
static FANS_LABEL_RE: LazyLock<Regex> = LazyLock::new(|| compile_regex(r"粉丝[:：]\s*(\S+)"));
static BIO_LABEL_RE: LazyLock<Regex> = LazyLock::new(|| compile_regex(r"^简介[:：]\s*(.*)"));

static CARD_SELECTOR: LazyLock<Selector> =
    LazyLock::new(|| compile_selector("div.card.card-user-b"));
static INFO_SELECTOR: LazyLock<Selector> = LazyLock::new(|| compile_selector("div.info"));
static NAME_ANCHOR_SELECTOR: LazyLock<Selector> = LazyLock::new(|| compile_selector("a.name"));
static PARAGRAPH_SELECTOR: LazyLock<Selector> = LazyLock::new(|| compile_selector("p"));

fn finite_nonneg_f64_to_u64(value: f64) -> u64 {
    if !value.is_finite() || value < 0.0 || value > (u64::MAX as f64) {
        return 0;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "value is checked finite and within 0.0..=u64::MAX"
    )]
    {
        value.round() as u64
    }
}

/// Parse a decimal or Chinese/SI-suffixed follower count string (e.g. `"146.3万"`, `"1,478"`).
#[must_use]
pub fn parse_followers_count_str(raw: &str) -> u64 {
    let cleaned = raw.replace(',', "");
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let Some(caps) = FOLLOWERS_RE.captures(trimmed) else {
        return 0;
    };
    let Ok(value) = caps[1].parse::<f64>() else {
        return 0;
    };
    let multiplier = match &caps[2] {
        "千" | "k" | "K" => 1_000.0,
        "万" => 10_000.0,
        "m" | "M" => 1_000_000.0,
        "亿" => 100_000_000.0,
        _ => 1.0,
    };
    finite_nonneg_f64_to_u64(value * multiplier)
}

/// Parse an integer, float, or Chinese-suffixed follower count JSON value.
pub(crate) fn parse_followers_count(raw: &Value) -> u64 {
    match raw {
        Value::Number(num) => {
            if let Some(u) = num.as_u64() {
                u
            } else if let Some(i) = num.as_i64() {
                i.max(0).cast_unsigned()
            } else if let Some(f) = num.as_f64() {
                finite_nonneg_f64_to_u64(f)
            } else {
                0
            }
        }
        Value::String(s) => parse_followers_count_str(s),
        _ => 0,
    }
}

fn parse_verification(raw: &serde_json::Map<String, Value>) -> VerificationKind {
    if !is_json_truthy(raw.get("verified")) {
        return VerificationKind::None;
    }
    if let Some(vt) = raw.get("verified_type")
        && !vt.is_boolean()
        && let Some(i) = vt.as_i64()
        && i > 0
    {
        return VerificationKind::Org;
    }
    VerificationKind::Personal
}

/// Convert a Weibo desktop `user` JSON object into a [`User`].
pub(crate) fn parse_user(raw: &Value) -> User {
    let Some(obj) = raw.as_object() else {
        return User::default();
    };
    let uid = {
        let s = value_as_id_string(obj.get("idstr"));
        if s.is_empty() {
            value_as_id_string(obj.get("id"))
        } else {
            s
        }
    };
    let followers_val = match obj.get("followers_count") {
        Some(v) if !v.is_null() && v.as_str() != Some("") => v,
        _ => obj.get("followers_count_str").unwrap_or(&Value::Null),
    };
    User {
        id: uid,
        screen_name: obj
            .get("screen_name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_owned(),
        followers_count: parse_followers_count(followers_val),
        following: is_json_truthy(obj.get("following")),
        verification: parse_verification(obj),
        verified_reason: obj
            .get("verified_reason")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_owned(),
        description: clean_html_text(obj.get("description").and_then(|v| v.as_str())),
    }
}

/// Parse raw Weibo desktop `user` JSON text into a [`User`].
pub fn parse_user_str(raw: &str) -> Result<User, WeiboError> {
    let val: Value = serde_json::from_str(raw)
        .map_err(|e| WeiboError::parse(format!("Invalid Weibo user JSON: {e}")))?;
    Ok(parse_user(&val))
}

/// Extract unique [`User`] records from a desktop `ajax/side/search` JSON response.
pub(crate) fn parse_user_search(payload: &Value) -> Vec<User> {
    let Some(raw_users) = payload
        .get("data")
        .and_then(|d| d.get("users"))
        .and_then(|u| u.as_array())
    else {
        return Vec::new();
    };

    let mut users = Vec::new();
    let mut seen_ids = HashSet::new();
    for raw_user in raw_users {
        if !raw_user.is_object() {
            continue;
        }
        let user = parse_user(raw_user);
        if !user.id.is_empty() && seen_ids.insert(user.id.clone()) {
            users.push(user);
        }
    }
    users
}

/// Parse raw `ajax/side/search` JSON text into unique [`User`] records.
pub fn parse_user_search_str(raw: &str) -> Result<Vec<User>, WeiboError> {
    let val: Value = serde_json::from_str(raw)
        .map_err(|e| WeiboError::parse(format!("Invalid Weibo user search JSON: {e}")))?;
    Ok(parse_user_search(&val))
}

fn parse_html_verification(avatar_html: &str) -> VerificationKind {
    if avatar_html.contains("微博官方认证") || avatar_html.contains("woo-icon--vblue") {
        VerificationKind::Org
    } else if avatar_html.contains("微博个人认证") || avatar_html.contains("woo-icon--vyellow")
    {
        VerificationKind::Personal
    } else {
        VerificationKind::None
    }
}

/// Extract unique [`User`] records from a desktop `s.weibo.com/user` HTML page using `scraper`.
#[must_use]
pub fn parse_user_search_html(html_text: &str) -> Vec<User> {
    if html_text.trim().is_empty() {
        return Vec::new();
    }

    let document = Html::parse_fragment(html_text);
    let mut users = Vec::new();
    let mut seen_ids = HashSet::new();

    for card in document.select(&CARD_SELECTOR) {
        let card_html = card.inner_html();
        let avatar_html = card_html.split("<div class=\"info\"").next().unwrap_or("");
        let scope = card.select(&INFO_SELECTOR).next().unwrap_or(card);

        let mut uid = String::new();
        let mut screen_name = String::new();
        for anchor in scope.select(&NAME_ANCHOR_SELECTOR) {
            let Some(href) = anchor.value().attr("href") else {
                continue;
            };
            if let Some(caps) = USER_UID_HREF_RE.captures(href) {
                caps[1].trim().clone_into(&mut uid);
                screen_name = clean_html_text(Some(&anchor.inner_html()));
                break;
            }
        }
        if uid.is_empty() || screen_name.is_empty() || !seen_ids.insert(uid.clone()) {
            continue;
        }

        let mut followers_count = 0_u64;
        let mut verified_reason = String::new();
        let mut description = String::new();
        for p in scope.select(&PARAGRAPH_SELECTOR) {
            let p_text = clean_html_text(Some(&p.inner_html()));
            if p_text.is_empty() {
                continue;
            }
            if let Some(fans_caps) = FANS_LABEL_RE.captures(&p_text) {
                followers_count = parse_followers_count_str(&fans_caps[1]);
            } else if let Some(bio_caps) = BIO_LABEL_RE.captures(&p_text) {
                bio_caps[1].trim().clone_into(&mut description);
            } else if verified_reason.is_empty()
                && !p_text.starts_with("关注")
                && !p_text.starts_with("微博")
            {
                verified_reason = p_text;
            }
        }

        users.push(User {
            id: uid,
            screen_name,
            followers_count,
            following: false,
            verification: parse_html_verification(avatar_html),
            verified_reason,
            description,
        });
    }
    users
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parse_followers_count_handles_json_numbers_and_non_strings() {
        assert_eq!(parse_followers_count(&json!(42)), 42);
        assert_eq!(parse_followers_count(&json!(true)), 0);
        assert_eq!(parse_followers_count(&json!(-5)), 0);
        assert_eq!(parse_followers_count(&json!(3.6)), 4);
        assert_eq!(parse_followers_count(&json!(-2.2)), 0);
        assert_eq!(parse_followers_count(&json!(null)), 0);
    }
}
