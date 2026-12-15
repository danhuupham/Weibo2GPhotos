//! Pure JSON and HTML parsers turning Weibo API payloads into [`Post`] and [`ImageWallPage`] models.

use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, FixedOffset, NaiveDate, TimeZone};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use scraper::{Html, Node};
use serde_json::Value;
use url::Url;
use w2g_core::datetime::{parse_iso_naive_datetime, parse_offset_datetime};
use w2g_core::sina_cdn::{is_safe_path_segment, is_weibo_media_url, photo_id, sina_url};

use crate::models::{ImageWallItem, ImageWallPage, Post, WeiboError, first_json_str};

const DESKTOP_PIC_SIZE_KEYS: [&str; 4] = ["largest", "mw2000", "original", "large"];
const LIVE_PHOTO_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

fn extract_emoticon_alt(alt: &str) -> Option<&str> {
    let inner = alt.strip_prefix('[')?.strip_suffix(']')?;
    (!inner.is_empty() && !inner.contains(']')).then_some(alt)
}

fn extract_html_text(raw: &str) -> String {
    let fragment = Html::parse_fragment(raw);
    let mut out = String::with_capacity(raw.len());
    for node in fragment.tree.root().descendants() {
        match node.value() {
            Node::Text(text) => out.push_str(text),
            Node::Element(el) if el.name() == "br" => out.push('\n'),
            Node::Element(el) if el.name() == "img" => {
                if let Some(alt) = el.attr("alt").and_then(extract_emoticon_alt) {
                    out.push_str(alt);
                }
            }
            _ => {}
        }
    }
    out
}

fn normalize_cleaned_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut pending_blank = false;

    for raw_line in input.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let mut collapsed = String::with_capacity(line.len());
        let mut in_ws = false;
        for ch in line.chars() {
            if ch == '\u{200B}' {
                continue;
            }
            if matches!(ch, ' ' | '\t' | '\x0B' | '\x0C') {
                if !in_ws {
                    collapsed.push(' ');
                    in_ws = true;
                }
            } else {
                in_ws = false;
                collapsed.push(ch);
            }
        }
        let trimmed = collapsed.trim();
        if trimmed.is_empty() {
            if !out.is_empty() {
                pending_blank = true;
            }
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
            if pending_blank {
                out.push('\n');
                pending_blank = false;
            }
        }
        out.push_str(trimmed);
    }
    out
}

/// Strip HTML tags from Weibo text while preserving paragraph breaks, emoticons, and entities.
#[must_use]
pub fn clean_html_text(raw: Option<&str>) -> String {
    let Some(raw) = raw else {
        return String::new();
    };
    if raw.is_empty() {
        return String::new();
    }
    if !raw.contains(['<', '&']) {
        return normalize_cleaned_text(raw);
    }
    let extracted = extract_html_text(raw);
    normalize_cleaned_text(&extracted)
}

const WEIBO_TZ: FixedOffset = FixedOffset::east_opt(8 * 3600).expect("UTC+08:00 offset is valid");

const fn weibo_tz() -> FixedOffset {
    WEIBO_TZ
}

/// Parse a Weibo timestamp string into a timezone-aware [`DateTime<FixedOffset>`].
#[must_use]
pub fn parse_weibo_datetime(raw: Option<&str>) -> Option<DateTime<FixedOffset>> {
    let text = raw?.trim();
    if text.is_empty() {
        return None;
    }

    // Weibo's standard `created_at` format: "Wed Nov 18 12:52:20 +0800 2026"
    if let Ok(dt) = DateTime::parse_from_str(text, "%a %b %d %H:%M:%S %z %Y") {
        return Some(dt);
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(text) {
        return Some(dt);
    }
    if let Some(dt) = parse_offset_datetime(text) {
        return Some(dt);
    }

    let tz = weibo_tz();
    if let Some(naive) = parse_iso_naive_datetime(text, &["%a %b %d %H:%M:%S %Y"]) {
        return tz.from_local_datetime(&naive).single();
    }
    let date = NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?;
    let naive = date.and_hms_opt(0, 0, 0)?;
    tz.from_local_datetime(&naive).single()
}

pub(crate) fn value_as_id_string(val: Option<&Value>) -> String {
    match val {
        Some(Value::String(s)) => s.trim().to_owned(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

pub(crate) fn is_json_truthy(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n
            .as_i64()
            .map(|i| i != 0)
            .or_else(|| n.as_u64().map(|u| u != 0))
            .or_else(|| n.as_f64().map(|f| f != 0.0))
            .unwrap_or(false),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// Normalize a JSON `since_id` cursor value (`Null`, `0`, `"0"`, `""`) to `None`.
pub(crate) fn normalize_cursor_value(raw: Option<&Value>) -> Option<String> {
    match raw {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => w2g_core::models::normalize_cursor_str(Some(s)),
        Some(other) => {
            let s = other.to_string();
            w2g_core::models::normalize_cursor_str(Some(&s))
        }
    }
}

fn extract_wall_post_id_from_obj(obj: &serde_json::Map<String, Value>) -> Option<String> {
    for key in ["mid", "idstr", "id", "post_id", "mblogid"] {
        let s = value_as_id_string(obj.get(key));
        if !s.is_empty() {
            return Some(s);
        }
    }
    None
}

fn extract_wall_post_id(obj: &serde_json::Map<String, Value>) -> Option<String> {
    if let Some(id) = extract_wall_post_id_from_obj(obj) {
        return Some(id);
    }
    obj.get("mblog")
        .and_then(|v| v.as_object())
        .and_then(extract_wall_post_id_from_obj)
}

fn extract_wall_pid_hint_from_obj(obj: &serde_json::Map<String, Value>) -> Option<String> {
    for key in ["pid", "pic_id"] {
        let s = value_as_id_string(obj.get(key));
        if !s.is_empty() {
            return Some(s);
        }
    }
    if let Some(url) = obj.get("pic_url").and_then(|v| v.as_str()) {
        let pid = photo_id(url.trim());
        if !pid.is_empty() {
            return Some(pid);
        }
    }
    None
}

fn extract_wall_pid_hint(obj: &serde_json::Map<String, Value>) -> Option<String> {
    if let Some(pid) = extract_wall_pid_hint_from_obj(obj) {
        return Some(pid);
    }
    obj.get("mblog")
        .and_then(|v| v.as_object())
        .and_then(extract_wall_pid_hint_from_obj)
}

/// Parse an `ajax/profile/getImageWall` JSON payload into a typed [`ImageWallPage`].
pub(crate) fn parse_image_wall_response(
    uid: &str,
    norm_since: Option<&str>,
    payload: &Value,
) -> Result<ImageWallPage, WeiboError> {
    if payload.get("ok").and_then(Value::as_i64) == Some(0) {
        let reason = payload
            .as_object()
            .and_then(|obj| first_json_str(obj, &["msg", "message"]))
            .unwrap_or("ok=0");
        return Err(WeiboError::network(format!(
            "Image wall rejected for UID {uid}: {reason}"
        )));
    }

    let Some(data) = payload.get("data").and_then(|v| v.as_object()) else {
        return Err(WeiboError::network(format!(
            "Malformed image wall response for UID {uid}: missing 'data' object"
        )));
    };

    let Some(raw_items) = data.get("list").and_then(|v| v.as_array()) else {
        return Err(WeiboError::network(format!(
            "Malformed image wall response for UID {uid}: 'data.list' is not a list"
        )));
    };

    let next_cursor = normalize_cursor_value(data.get("since_id"));
    if let (Some(prev), Some(next)) = (norm_since, &next_cursor)
        && prev == next
    {
        return Err(WeiboError::network(format!(
            "Image wall cursor did not advance for UID {uid} (cursor={next:?})"
        )));
    }

    let mut items = Vec::with_capacity(raw_items.len());
    for raw_item in raw_items {
        let Some(obj) = raw_item.as_object() else {
            continue;
        };
        let Some(post_id) = extract_wall_post_id(obj) else {
            continue;
        };
        items.push(ImageWallItem {
            post_id,
            pid_hint: extract_wall_pid_hint(obj),
        });
    }

    Ok(ImageWallPage { items, next_cursor })
}

fn extract_desktop_pic_url(info: &serde_json::Map<String, Value>) -> String {
    for key in DESKTOP_PIC_SIZE_KEYS {
        if let Some(url) = info
            .get(key)
            .and_then(|v| v.as_object())
            .and_then(|m| m.get("url"))
            .and_then(|v| v.as_str())
        {
            let trimmed = url.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    info.get("url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("")
        .to_owned()
}

fn build_live_video_url(usid: &str) -> String {
    format!("https://video.weibo.com/media/play?livephoto=https%3A%2F%2Fus.sinaimg.cn%2F{usid}.mov")
}

/// Validate a desktop Live Photo URL and strip ephemeral query parameters (`Expires`, `ssig`, `KID`).
#[must_use]
pub fn normalize_live_video_url(raw_url: &str) -> Option<String> {
    if !is_weibo_media_url(raw_url) {
        return None;
    }
    let Ok(parsed) = Url::parse(raw_url) else {
        return None;
    };
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    if host == "video.weibo.com" && parsed.path() == "/media/play" {
        let target = parsed
            .query_pairs()
            .find(|(k, _)| k == "livephoto")
            .map_or_default(|(_, v)| v.trim().to_owned());
        if target.is_empty()
            || !is_weibo_media_url(&target)
            || !is_safe_path_segment(&photo_id(&target))
        {
            return None;
        }
        let encoded = utf8_percent_encode(&target, LIVE_PHOTO_ENCODE_SET);
        return Some(format!(
            "https://video.weibo.com/media/play?livephoto={encoded}"
        ));
    }
    Some(raw_url.to_owned())
}

fn extract_desktop_live_video_url(info: &serde_json::Map<String, Value>) -> Option<String> {
    if info.get("type").and_then(|v| v.as_str()) != Some("livephoto") {
        return None;
    }
    if let Some(video) = info.get("video").and_then(|v| v.as_str()) {
        let clip_url = video.trim();
        if !clip_url.is_empty()
            && is_weibo_media_url(clip_url)
            && let Some(normalized) = normalize_live_video_url(clip_url)
        {
            return Some(normalized);
        }
    }
    let fid = info
        .get("fid")
        .and_then(Value::as_str)
        .map_or("", str::trim);
    if !fid.is_empty() && is_safe_path_segment(fid) {
        return Some(build_live_video_url(fid));
    }
    None
}

fn ordered_pic_info_keys<'a>(
    pic_infos: &'a serde_json::Map<String, Value>,
    pic_ids: Option<&Value>,
) -> Vec<&'a str> {
    let mut ordered = Vec::with_capacity(pic_infos.len());
    let mut visited = HashSet::new();

    if let Some(ids) = pic_ids.and_then(|v| v.as_array()) {
        for raw_pid in ids {
            let key = value_as_id_string(Some(raw_pid));
            if !key.is_empty()
                && let Some((existing_key, _)) = pic_infos.get_key_value(&key)
                && visited.insert(existing_key.as_str())
            {
                ordered.push(existing_key.as_str());
            }
        }
    }
    for key in pic_infos.keys() {
        if visited.insert(key.as_str()) {
            ordered.push(key.as_str());
        }
    }
    ordered
}

fn extract_post_media(
    mblog: &serde_json::Map<String, Value>,
) -> (Vec<String>, BTreeMap<String, String>) {
    let mut pic_urls = Vec::new();
    let mut live_photo_urls = BTreeMap::new();
    let mut seen_pids = HashSet::new();
    let mut video_pids = HashSet::new();

    let mut record_desktop_pic = |raw_pid: &str, info: &serde_json::Map<String, Value>| {
        let url = extract_desktop_pic_url(info);
        if url.is_empty() || !is_weibo_media_url(&url) {
            return;
        }
        let url_pid = photo_id(&url);
        if !is_safe_path_segment(&url_pid) {
            return;
        }
        if seen_pids.contains(&url_pid) || (!raw_pid.is_empty() && seen_pids.contains(raw_pid)) {
            return;
        }
        pic_urls.push(url);
        seen_pids.insert(url_pid.clone());
        if !raw_pid.is_empty() {
            seen_pids.insert(raw_pid.to_owned());
        }
        if let Some(clip_url) = extract_desktop_live_video_url(info) {
            live_photo_urls.insert(url_pid, clip_url);
        }
    };

    // 1. Scan mix_media_info.items in array order
    if let Some(items) = mblog
        .get("mix_media_info")
        .and_then(|v| v.get("items"))
        .and_then(|v| v.as_array())
    {
        for item in items {
            let Some(item_obj) = item.as_object() else {
                continue;
            };
            let item_type = item_obj.get("type").and_then(|v| v.as_str());
            let data = item_obj.get("data").and_then(|v| v.as_object());
            if item_type == Some("video") {
                let item_id = value_as_id_string(item_obj.get("id"));
                if !item_id.is_empty() {
                    video_pids.insert(item_id);
                }
                if let Some(d) = data {
                    let pic_id = value_as_id_string(d.get("pic_id"));
                    if !pic_id.is_empty() {
                        video_pids.insert(pic_id);
                    }
                }
                continue;
            }
            if item_type == Some("pic")
                && let Some(d) = data
            {
                let pic_id = value_as_id_string(d.get("pic_id"));
                let raw_pid = if pic_id.is_empty() {
                    value_as_id_string(item_obj.get("id"))
                } else {
                    pic_id
                };
                record_desktop_pic(&raw_pid, d);
            }
        }
    }

    // 2. Scan pic_infos ordered by pic_ids
    if let Some(pic_infos) = mblog.get("pic_infos").and_then(|v| v.as_object()) {
        for key in ordered_pic_info_keys(pic_infos, mblog.get("pic_ids")) {
            let Some(info) = pic_infos.get(key).and_then(|v| v.as_object()) else {
                continue;
            };
            let pic_id = value_as_id_string(info.get("pic_id"));
            let raw_pid = if pic_id.is_empty() {
                key.trim().to_owned()
            } else {
                pic_id
            };
            if info.get("type").and_then(|v| v.as_str()) == Some("video") {
                if !raw_pid.is_empty() {
                    video_pids.insert(raw_pid);
                }
                continue;
            }
            record_desktop_pic(&raw_pid, info);
        }
    }

    // 3. Expand remaining pic_ids entries not covered above into /large/*.jpg
    if let Some(pic_ids) = mblog.get("pic_ids").and_then(|v| v.as_array()) {
        for raw_pid in pic_ids {
            let pid = value_as_id_string(Some(raw_pid));
            if pid.is_empty() || seen_pids.contains(&pid) || video_pids.contains(&pid) {
                continue;
            }
            if !is_safe_path_segment(&pid) {
                continue;
            }
            pic_urls.push(sina_url(&pid, ".jpg", "large"));
            seen_pids.insert(pid);
        }
    }

    (pic_urls, live_photo_urls)
}

/// Parse one Weibo desktop post JSON object into a [`Post`].
pub(crate) fn parse_post(mblog: &Value) -> Result<Post, WeiboError> {
    let Some(obj) = mblog.as_object() else {
        return Err(WeiboError::parse("Weibo post payload is not a JSON object"));
    };

    let post_id = [obj.get("idstr"), obj.get("id"), obj.get("mid")]
        .into_iter()
        .map(value_as_id_string)
        .find(|s| !s.is_empty())
        .unwrap_or_default();

    if post_id.is_empty() {
        return Err(WeiboError::parse(
            "Weibo post payload is missing 'idstr', 'id', and 'mid'",
        ));
    }
    if !is_safe_path_segment(&post_id) {
        return Err(WeiboError::parse(format!(
            "Unsafe Weibo post id: {post_id:?}"
        )));
    }

    let raw_text = obj
        .get("text")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| obj.get("text_raw").and_then(|v| v.as_str()));

    let user_id = obj
        .get("user")
        .and_then(Value::as_object)
        .map_or_default(|u| {
            let s = value_as_id_string(u.get("idstr"));
            if s.is_empty() {
                value_as_id_string(u.get("id"))
            } else {
                s
            }
        });

    let bid = {
        let s = obj
            .get("mblogid")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_owned();
        if s.is_empty() {
            obj.get("bid")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_owned()
        } else {
            s
        }
    };

    let (pic_urls, live_photo_urls) = extract_post_media(obj);

    Ok(Post {
        id: post_id,
        bid,
        user_id,
        text: clean_html_text(raw_text),
        created_at: parse_weibo_datetime(obj.get("created_at").and_then(|v| v.as_str())),
        source: clean_html_text(obj.get("source").and_then(|v| v.as_str())),
        is_original: !is_json_truthy(obj.get("retweeted_status")),
        is_long_text: obj
            .get("isLongText")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        pic_urls,
        live_photo_urls,
    })
}

/// Parse raw Weibo desktop post JSON text into a [`Post`].
pub fn parse_post_str(raw: &str) -> Result<Post, WeiboError> {
    let val: Value = serde_json::from_str(raw)
        .map_err(|e| WeiboError::parse(format!("Invalid Weibo post JSON: {e}")))?;
    parse_post(&val)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn normalize_cursor_value_handles_terminal_values() {
        assert_eq!(normalize_cursor_value(None), None);
        assert_eq!(normalize_cursor_value(Some(&json!(null))), None);
        assert_eq!(normalize_cursor_value(Some(&json!(0))), None);
        assert_eq!(normalize_cursor_value(Some(&json!("0"))), None);
        assert_eq!(normalize_cursor_value(Some(&json!("  "))), None);
        assert_eq!(
            normalize_cursor_value(Some(&json!("cur_2"))),
            Some("cur_2".to_owned())
        );
        assert_eq!(
            normalize_cursor_value(Some(&json!(12345))),
            Some("12345".to_owned())
        );
    }

    #[test]
    fn parse_image_wall_extracts_nested_mblog_and_pid_hints() {
        let payload = json!({
            "ok": 1,
            "data": {
                "list": [
                    {"mid": "101", "pid": "pid_101"},
                    {"mblogid": "AbCdEf", "pic_id": "pid_ab"},
                    {"mblog": {"id": 303, "pic_id": "pid_303"}},
                    {"id": "404", "pic_url": "https://wx1.sinaimg.cn/mw690/pid_404.jpg"},
                    "ignored-non-object",
                    {"type": "missing-id"}
                ],
                "since_id": "next_99"
            }
        });
        let page = parse_image_wall_response("123", None, &payload).expect("wall page");
        assert_eq!(page.next_cursor.as_deref(), Some("next_99"));
        assert_eq!(
            page.items,
            vec![
                ImageWallItem {
                    post_id: "101".to_owned(),
                    pid_hint: Some("pid_101".to_owned()),
                },
                ImageWallItem {
                    post_id: "AbCdEf".to_owned(),
                    pid_hint: Some("pid_ab".to_owned()),
                },
                ImageWallItem {
                    post_id: "303".to_owned(),
                    pid_hint: Some("pid_303".to_owned()),
                },
                ImageWallItem {
                    post_id: "404".to_owned(),
                    pid_hint: Some("pid_404".to_owned()),
                },
            ]
        );
    }

    #[test]
    fn parse_weibo_datetime_supports_rfc2822_naive_weibo_and_date_only() {
        assert_eq!(
            parse_weibo_datetime(Some("Wed, 18 Nov 2026 12:52:20 +0200"))
                .expect("rfc2822")
                .to_rfc3339(),
            "2026-11-18T12:52:20+02:00"
        );
        assert_eq!(
            parse_weibo_datetime(Some("Wed Nov 18 12:52:20 2026"))
                .expect("naive weibo")
                .to_rfc3339(),
            "2026-11-18T12:52:20+08:00"
        );
        assert_eq!(
            parse_weibo_datetime(Some("2026-11-18"))
                .expect("date only")
                .to_rfc3339(),
            "2026-11-18T00:00:00+08:00"
        );
    }

    #[test]
    fn parse_image_wall_error_extracts_msg_or_message() {
        let err_msg = parse_image_wall_response(
            "123",
            None,
            &json!({"ok": 0, "msg": "rate limited", "message": "ignored"}),
        )
        .expect_err("ok=0 error");
        assert!(err_msg.to_string().contains("rate limited"));

        let err_message = parse_image_wall_response(
            "123",
            None,
            &json!({"ok": 0, "msg": 42, "message": "fallback msg"}),
        )
        .expect_err("ok=0 error");
        assert!(err_message.to_string().contains("fallback msg"));

        let err_default =
            parse_image_wall_response("123", None, &json!({"ok": 0})).expect_err("ok=0 error");
        assert!(err_default.to_string().contains("ok=0"));
    }
}
