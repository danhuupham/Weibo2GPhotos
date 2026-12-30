//! Weibo desktop feed-group (`allGroups`) and chronological timeline (`friendstimeline` / `groupstimeline`) client and parsers.

use std::collections::HashSet;

use serde_json::{Map, Value};
use w2g_core::models::normalize_cursor_str;
use w2g_core::sina_cdn::is_safe_path_segment;

use crate::client::WeiboClient;
use crate::models::{FeedGroup, FeedPostSummary, FeedTimelinePage, WeiboError, first_json_str};
use crate::parser::{
    is_json_truthy, normalize_cursor_value, parse_weibo_datetime, value_as_id_string,
};
use crate::personal_session::is_valid_account_uid;

/// Default guest placeholder UID returned by `ajax/feed/allGroups` for unauthenticated or Visitor sessions.
pub const GUEST_TEMPLATE_UID: &str = concat!("16415", "37045");

const LATEST_WEIBO_TITLE: &str = "最新微博";
const LATEST_GROUP_PREFIX: &str = "11000";
const FEED_LOGIN_REQUIRED_MSG: &str = "Feed timeline discovery requires a logged-in Weibo session; configure WEIBO_COOKIE in Settings -> Accounts or via `weibo2gphotos auth set`.";

fn first_non_empty_str(obj: &Map<String, Value>, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| {
            obj.get(*key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("")
        .to_owned()
}

fn numeric_id_str(val: Option<&Value>) -> Option<String> {
    let raw = value_as_id_string(val);
    (!raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit())).then_some(raw)
}

fn group_from_node(obj: &Map<String, Value>) -> Option<FeedGroup> {
    let gid_opt = numeric_id_str(obj.get("gid")).or_else(|| numeric_id_str(obj.get("group_id")));
    let list_opt = numeric_id_str(obj.get("list_id"))
        .or_else(|| numeric_id_str(obj.get("listid")))
        .or_else(|| numeric_id_str(obj.get("list_idstr")));

    let gid = gid_opt.or_else(|| list_opt.clone())?;
    let list_id = list_opt.unwrap_or_else(|| gid.clone());
    let title = first_non_empty_str(obj, &["title", "name", "group_name", "label", "text"]);
    let uid = numeric_id_str(obj.get("uid"));
    Some(FeedGroup {
        gid,
        list_id,
        title,
        uid,
    })
}

fn collect_groups_recursive(
    node: &Value,
    seen: &mut HashSet<(String, String, String, Option<String>)>,
    out: &mut Vec<FeedGroup>,
) {
    match node {
        Value::Array(items) => {
            for item in items {
                collect_groups_recursive(item, seen, out);
            }
        }
        Value::Object(obj) => {
            if let Some(group) = group_from_node(obj) {
                let key = (
                    group.gid.clone(),
                    group.list_id.clone(),
                    group.title.clone(),
                    group.uid.clone(),
                );
                if seen.insert(key) {
                    out.push(group);
                }
            }
            for val in obj.values() {
                if val.is_object() || val.is_array() {
                    collect_groups_recursive(val, seen, out);
                }
            }
        }
        _ => {}
    }
}

/// Parse `ajax/feed/allGroups` into deduplicated [`FeedGroup`] entries.
/// The known guest template is a login challenge, even when the response says `ok: 1`.
pub fn parse_all_groups_response(payload: &Value) -> Result<Vec<FeedGroup>, WeiboError> {
    let Some(obj) = payload.as_object() else {
        return Err(WeiboError::network(
            "Malformed allGroups response: payload is not a JSON object",
        ));
    };
    if obj.get("ok").and_then(Value::as_i64) == Some(0) {
        let reason = first_json_str(obj, &["msg", "message"]).unwrap_or("ok=0");
        return Err(WeiboError::network(format!(
            "allGroups request rejected: {reason}"
        )));
    }
    let root = obj
        .get("groups")
        .or_else(|| obj.get("data").and_then(|d| d.get("groups")))
        .ok_or_else(|| {
            WeiboError::network("Malformed allGroups response: missing 'groups' field")
        })?;

    let mut groups = Vec::new();
    let mut seen = HashSet::new();
    collect_groups_recursive(root, &mut seen, &mut groups);
    // Weibo can return an apparently successful latest timeline for a guest.
    if groups.iter().any(|g| {
        g.uid.as_deref() == Some(GUEST_TEMPLATE_UID)
            || g.gid.ends_with(GUEST_TEMPLATE_UID)
            || g.list_id.ends_with(GUEST_TEMPLATE_UID)
    }) {
        return Err(WeiboError::login_required("Weibo returned the guest feed"));
    }
    Ok(groups)
}

/// Select the chronological `"最新微博"` feed group from parsed `allGroups` entries.
#[must_use]
pub fn select_latest_weibo_group(groups: &[FeedGroup]) -> Option<&FeedGroup> {
    let has_latest_prefix = |g: &&FeedGroup| {
        g.gid.starts_with(LATEST_GROUP_PREFIX) || g.list_id.starts_with(LATEST_GROUP_PREFIX)
    };
    let is_latest_title = |g: &&FeedGroup| g.title.trim() == LATEST_WEIBO_TITLE;

    groups
        .iter()
        .find(|g| has_latest_prefix(g) && is_latest_title(g))
        .or_else(|| groups.iter().find(is_latest_title))
        .or_else(|| {
            groups
                .iter()
                .find(|g| has_latest_prefix(g) && (g.gid.len() >= 10 || g.list_id.len() >= 10))
        })
}

/// A group title or a latest-feed prefix alone does not identify the signed-in user.
pub(crate) fn personal_group_uid(groups: &[FeedGroup]) -> Option<&str> {
    let mut uids = groups.iter().filter_map(|g| g.uid.as_deref());
    let uid = uids.next()?;
    (is_valid_account_uid(uid) && uids.all(|other| other == uid)).then_some(uid)
}

fn status_has_photos(obj: &Map<String, Value>) -> bool {
    if obj
        .get("pic_num")
        .and_then(Value::as_i64)
        .is_some_and(|n| n > 0)
    {
        return true;
    }
    if obj
        .get("pic_ids")
        .and_then(Value::as_array)
        .is_some_and(|ids| !ids.is_empty())
    {
        return true;
    }
    if obj
        .get("pic_infos")
        .and_then(Value::as_object)
        .is_some_and(|infos| !infos.is_empty())
    {
        return true;
    }
    obj.get("mix_media_info")
        .and_then(|v| v.get("items"))
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items
                .iter()
                .any(|item| item.get("type").and_then(Value::as_str) == Some("pic"))
        })
}

fn is_pinned_or_promoted_status(obj: &Map<String, Value>) -> bool {
    if is_json_truthy(obj.get("isTop")) {
        return true;
    }
    if matches!(obj.get("mblogtype").and_then(Value::as_i64), Some(1 | 2)) {
        return true;
    }
    if is_json_truthy(obj.get("ad_state")) || is_json_truthy(obj.get("promotion")) {
        return true;
    }
    obj.get("title")
        .and_then(|v| v.get("text"))
        .and_then(Value::as_str)
        .is_some_and(|t| t.contains("置顶") || t.contains("推荐") || t.contains("广告"))
}

fn parse_feed_status(raw: &Value) -> Option<FeedPostSummary> {
    let obj = raw.as_object()?;
    let post_id = [obj.get("idstr"), obj.get("id"), obj.get("mid")]
        .into_iter()
        .map(value_as_id_string)
        .find(|s| !s.is_empty())?;
    if !is_safe_path_segment(&post_id) {
        return None;
    }
    let uid = obj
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
    let numeric_id = post_id.parse::<i64>().ok();
    let created_ts = parse_weibo_datetime(obj.get("created_at").and_then(Value::as_str))
        .map(w2g_core::datetime::ArchiveTimestamp::timestamp);

    Some(FeedPostSummary {
        post_id,
        numeric_id,
        uid,
        created_ts,
        is_original: !is_json_truthy(obj.get("retweeted_status")),
        has_photos: status_has_photos(obj),
        is_pinned_or_promoted: is_pinned_or_promoted_status(obj),
    })
}

/// Parse an `ajax/feed/friendstimeline` or `groupstimeline` JSON response into a [`FeedTimelinePage`].
pub fn parse_group_timeline_response(
    list_id: &str,
    prev_max_id: Option<&str>,
    payload: &Value,
) -> Result<FeedTimelinePage, WeiboError> {
    let Some(obj) = payload.as_object() else {
        return Err(WeiboError::network(format!(
            "Malformed group timeline response for list_id={list_id}: payload is not an object"
        )));
    };
    if obj.get("ok").and_then(Value::as_i64) == Some(0) {
        let reason = first_json_str(obj, &["msg", "message"]).unwrap_or("ok=0");
        return Err(WeiboError::network(format!(
            "Group timeline rejected for list_id={list_id}: {reason}"
        )));
    }

    let raw_statuses = obj
        .get("statuses")
        .or_else(|| obj.get("data").and_then(|d| d.get("statuses")))
        .or_else(|| obj.get("data").and_then(|d| d.get("list")))
        .and_then(Value::as_array)
        .ok_or_else(|| {
            WeiboError::network(format!(
                "Malformed group timeline response for list_id={list_id}: missing 'statuses' array"
            ))
        })?;

    let items: Vec<FeedPostSummary> = raw_statuses.iter().filter_map(parse_feed_status).collect();

    let raw_next = normalize_cursor_value(obj.get("max_id_str"))
        .or_else(|| normalize_cursor_value(obj.get("max_id")))
        .or_else(|| {
            obj.get("data")
                .and_then(|d| normalize_cursor_value(d.get("max_id_str")))
        })
        .or_else(|| {
            obj.get("data")
                .and_then(|d| normalize_cursor_value(d.get("max_id")))
        });

    let norm_prev = normalize_cursor_str(prev_max_id);
    let next_max_id = if items.is_empty() {
        None
    } else {
        match (norm_prev, raw_next) {
            (Some(prev), Some(next)) if prev == next => None,
            (_, next) => next,
        }
    };

    Ok(FeedTimelinePage { items, next_max_id })
}

impl WeiboClient {
    /// Fetch all feed groups (`ajax/feed/allGroups`) for the logged-in account.
    pub fn get_feed_groups(&self) -> Result<Vec<FeedGroup>, WeiboError> {
        if self.is_visitor_mode() {
            return Err(WeiboError::login_required(FEED_LOGIN_REQUIRED_MSG));
        }
        let url = format!("{}/ajax/feed/allGroups", self.weibo_base_url());
        let referer = format!("{}/mygroups", self.weibo_base_url());
        let mut attempted = false;
        let (groups, renew) = self.execute_visitor_request(|| {
            let login = self.login_id();
            let retry = std::mem::replace(&mut attempted, true);
            self.get_json_once(
                &url,
                &[("is_new_segment", "1"), ("fetch_hot", "1")],
                Some(&referer),
                false,
                "allGroups",
                |payload| {
                    let groups = parse_all_groups_response(&payload)?;
                    if let Some(id) = login
                        && payload["ok"].as_i64() == Some(1)
                        && let Some(uid) = personal_group_uid(&groups)
                    {
                        self.confirm_feed_account(id, uid)?;
                        // The retry already used a verified rotation; don't start another one.
                        return Ok((groups, (!retry).then_some(id)));
                    }
                    if retry {
                        return Err(WeiboError::login_required(
                            "Could not verify the restored personal feed",
                        ));
                    }
                    Ok((groups, None))
                },
            )
        })?;
        if let Some(id) = renew {
            id.set_rejected(false);
            self.renew_personal_session(id)?;
        }
        Ok(groups)
    }

    /// Fetch one page of a feed group's chronological timeline.
    ///
    /// Routes system `1100*` feeds (such as `"最新微博"`) through `ajax/feed/friendstimeline`
    /// and custom friend groups through `ajax/feed/groupstimeline`.
    pub fn get_group_timeline(
        &self,
        list_id: &str,
        max_id: Option<&str>,
        count: usize,
    ) -> Result<FeedTimelinePage, WeiboError> {
        if self.is_visitor_mode() {
            return Err(WeiboError::login_required(FEED_LOGIN_REQUIRED_MSG));
        }
        let login = self.login_id();
        let norm_max = normalize_cursor_str(max_id);
        let is_system_latest = list_id.starts_with("1100");
        let path = if is_system_latest {
            "ajax/feed/friendstimeline"
        } else {
            "ajax/feed/groupstimeline"
        };
        let url = format!("{}/{path}", self.weibo_base_url());
        let referer = format!("{}/mygroups?gid={list_id}", self.weibo_base_url());
        let count_str = count.max(1).to_string();
        let mut query: Vec<(&str, &str)> = vec![
            ("list_id", list_id),
            ("refresh", "4"),
            ("count", &count_str),
        ];
        if let Some(ref cur) = norm_max {
            query.push(("max_id", cur.as_str()));
        } else if is_system_latest {
            query.push(("since_id", "0"));
        } else {
            query.push(("fast_refresh", "1"));
        }

        let endpoint = format!("group timeline (list_id={list_id})");
        let payload = self.get_json_with_xsrf(&url, &query, Some(&referer), true, &endpoint)?;
        let page = parse_group_timeline_response(list_id, norm_max.as_deref(), &payload)?;
        if let Some(id) = login {
            id.set_rejected(false);
            if norm_max.is_none() && payload["ok"].as_i64() == Some(1) {
                self.renew_personal_session(id)?;
            }
        }
        Ok(page)
    }
}
