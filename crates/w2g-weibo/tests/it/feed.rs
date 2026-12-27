use crate::common;

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::{MockHttpServer, MockResponse};
use serde_json::json;
use tempfile::tempdir;
use w2g_weibo::{
    FeedGroup, WeiboClient, WeiboError, parse_all_groups_response, parse_group_timeline_response,
    select_latest_weibo_group,
};

#[test]
fn parse_all_groups_and_select_latest_priority() {
    let payload = json!({
        "ok": 1,
        "groups": [
            {
                "title": "默认分组",
                "group": [
                    {"gid": "100011000000001", "list_id": "100011000000001", "title": "全部关注", "uid": 1_000_000_001_u64},
                    {"gid": "110001000000001", "list_id": "110001000000001", "title": "最新微博", "uid": 1_000_000_001_u64},
                    {"gid": "110001000000001", "list_id": "110001000000001", "title": "最新微博", "uid": 1_000_000_001_u64},
                    {"gid": "1000000000000001", "title": "特别关注"}
                ]
            }
        ]
    });

    let groups = parse_all_groups_response(&payload).unwrap();
    assert_eq!(groups.len(), 3);
    let selected = select_latest_weibo_group(&groups).unwrap();
    assert_eq!(selected.gid, "110001000000001");
    assert_eq!(selected.title, "最新微博");
    assert_eq!(selected.uid.as_deref(), Some("1000000001"));

    // Fallback priority: exact title without 11000 prefix before generic 11000+len>=10.
    let fallback_title = vec![
        FeedGroup {
            gid: "11000999999999".to_owned(),
            list_id: "11000999999999".to_owned(),
            title: "原创".to_owned(),
            uid: None,
        },
        FeedGroup {
            gid: "55555".to_owned(),
            list_id: "55555".to_owned(),
            title: "最新微博".to_owned(),
            uid: None,
        },
    ];
    assert_eq!(
        select_latest_weibo_group(&fallback_title).unwrap().gid,
        "55555"
    );

    // Fallback priority 3: 11000 prefix with length >= 10 when title differs.
    let fallback_prefix = vec![
        FeedGroup {
            gid: "11000".to_owned(),
            list_id: "11000".to_owned(),
            title: "Short".to_owned(),
            uid: None,
        },
        FeedGroup {
            gid: "11000123456".to_owned(),
            list_id: "11000123456".to_owned(),
            title: "Latest".to_owned(),
            uid: None,
        },
    ];
    assert_eq!(
        select_latest_weibo_group(&fallback_prefix).unwrap().gid,
        "11000123456"
    );

    // Empty "title" must not hide a populated "name" key.
    let empty_title_payload = json!({
        "ok": 1,
        "groups": [{"group": [{"gid": "55555", "title": "", "name": "最新微博"}]}]
    });
    let empty_title_groups = parse_all_groups_response(&empty_title_payload).unwrap();
    assert_eq!(empty_title_groups.len(), 1);
    assert_eq!(empty_title_groups[0].title, "最新微博");
    assert_eq!(
        select_latest_weibo_group(&empty_title_groups).unwrap().gid,
        "55555"
    );
}

#[test]
fn parse_group_timeline_classifies_photos_reposts_pinned_and_cursor() {
    let payload = json!({
        "ok": 1,
        "max_id_str": "5000001",
        "statuses": [
            {
                "idstr": "5000010",
                "user": {"idstr": "101"},
                "created_at": "Wed Dec 02 08:00:00 +0800 2026",
                "pic_num": 3
            },
            {
                "idstr": "5000009",
                "user": {"id": 102},
                "created_at": "Wed Dec 02 07:59:00 +0800 2026",
                "pic_ids": ["p1"]
            },
            {
                "idstr": "5000008",
                "user": {"idstr": "103"},
                "pic_infos": {"p2": {"type": "pic"}}
            },
            {
                "idstr": "5000007",
                "user": {"idstr": "104"},
                "mix_media_info": {"items": [{"type": "video"}, {"type": "pic"}]}
            },
            {
                "idstr": "5000006",
                "user": {"idstr": "105"},
                "mix_media_info": {"items": [{"type": "video"}]},
                "pic_num": 0
            },
            {
                "idstr": "5000005",
                "user": {"idstr": "106"},
                "pic_num": 2,
                "retweeted_status": {"idstr": "4000000"}
            },
            {
                "idstr": "5000004",
                "user": {"idstr": "107"},
                "pic_num": 1,
                "isTop": 1
            },
            {
                "idstr": "5000003",
                "user": {"idstr": "108"},
                "pic_num": 1,
                "mblogtype": 2
            },
            {
                "idstr": "5000002",
                "user": {"idstr": "109"},
                "pic_num": 1,
                "ad_state": {"id": 1}
            },
            {
                "idstr": "5000001",
                "user": {"idstr": "110"},
                "pic_num": 1,
                "title": {"text": "置顶推荐"}
            }
        ]
    });

    let page = parse_group_timeline_response("110001000000001", None, &payload).unwrap();
    assert_eq!(page.next_max_id.as_deref(), Some("5000001"));
    assert_eq!(page.items.len(), 10);

    assert!(page.items[0].has_photos && page.items[0].is_original);
    assert!(!page.items[0].is_pinned_or_promoted);
    assert_eq!(page.items[0].numeric_id, Some(5_000_010));
    assert!(page.items[0].created_ts.is_some());

    assert!(page.items[1].has_photos);
    assert_eq!(page.items[1].uid, "102");
    assert!(page.items[2].has_photos);
    assert!(page.items[3].has_photos);
    assert!(!page.items[4].has_photos); // video-only
    assert!(!page.items[5].is_original); // repost
    assert!(page.items[6].is_pinned_or_promoted); // isTop
    assert!(page.items[7].is_pinned_or_promoted); // mblogtype=2
    assert!(page.items[8].is_pinned_or_promoted); // ad_state
    assert!(page.items[9].is_pinned_or_promoted); // title.text

    // Non-advancing cursor terminates cleanly.
    let non_adv =
        parse_group_timeline_response("110001000000001", Some("5000001"), &payload).unwrap();
    assert_eq!(non_adv.next_max_id, None);

    // Falsy ad_state/promotion must not mark normal posts as promoted; empty page clears cursor.
    let falsy_promo = json!({
        "ok": 1,
        "max_id_str": "4999000",
        "statuses": [
            {"idstr": "5000020", "user": {"idstr": "111"}, "pic_num": 1, "ad_state": 0, "promotion": {}}
        ]
    });
    let falsy_page = parse_group_timeline_response("110001000000001", None, &falsy_promo).unwrap();
    assert!(!falsy_page.items[0].is_pinned_or_promoted);

    let empty_page = parse_group_timeline_response(
        "110001000000001",
        None,
        &json!({"ok": 1, "max_id_str": "4999000", "statuses": []}),
    )
    .unwrap();
    assert_eq!(empty_page.items, Vec::new());
    assert_eq!(empty_page.next_max_id, None);
}

#[test]
fn client_routes_system_and_custom_groups_and_propagates_login_required() {
    let server = MockHttpServer::from_queue(vec![
        MockResponse::json(json!({
            "ok": 1,
            "groups": [{
                "group": [
                    {"gid": "110001000000001", "list_id": "110001000000001", "title": "最新微博"},
                    {"gid": "1000000000000001", "list_id": "1000000000000001", "title": "特别关注"}
                ]
            }]
        })),
        MockResponse::json(json!({
            "ok": 1,
            "max_id_str": "5000005",
            "statuses": [{"idstr": "5000010", "user": {"idstr": "101"}, "pic_num": 1}]
        })),
        MockResponse::json(json!({
            "ok": 1,
            "max_id_str": "0",
            "statuses": [{"idstr": "5000005", "user": {"idstr": "102"}, "pic_num": 2}]
        })),
        MockResponse::json(json!({
            "ok": 1,
            "max_id_str": "4999990",
            "statuses": [{"idstr": "4999995", "user": {"idstr": "103"}, "pic_num": 1}]
        })),
        MockResponse::json(json!({
            "ok": 1,
            "max_id_str": "0",
            "statuses": [{"idstr": "4999990", "user": {"idstr": "104"}, "pic_num": 1}]
        })),
        MockResponse::json(json!({"ok": -100, "url": "https://weibo.com/login.php"})),
    ]);

    let client = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(server.base_url(), server.base_url())
        .build()
        .unwrap();

    let groups = client.get_feed_groups().unwrap();
    assert_eq!(groups.len(), 2);

    // System 11000* feed routes to /ajax/feed/friendstimeline
    let sys_p1 = client
        .get_group_timeline("110001000000001", None, 25)
        .unwrap();
    assert_eq!(sys_p1.next_max_id.as_deref(), Some("5000005"));
    let sys_p2 = client
        .get_group_timeline("110001000000001", sys_p1.next_max_id.as_deref(), 25)
        .unwrap();
    assert_eq!(sys_p2.next_max_id, None);

    // Custom (non-1100*) group routes to /ajax/feed/groupstimeline
    let custom_p1 = client
        .get_group_timeline("1000000000000001", None, 25)
        .unwrap();
    assert_eq!(custom_p1.next_max_id.as_deref(), Some("4999990"));
    let custom_p2 = client
        .get_group_timeline("1000000000000001", custom_p1.next_max_id.as_deref(), 25)
        .unwrap();
    assert_eq!(custom_p2.next_max_id, None);

    // ok: -100 surfaces LoginRequired
    let err = client
        .get_group_timeline("110001000000001", None, 25)
        .unwrap_err();
    assert!(matches!(err, WeiboError::LoginRequired { .. }));

    let reqs = server.requests();
    assert_eq!(reqs[0].path, "/ajax/feed/allGroups");
    assert_eq!(reqs[1].path, "/ajax/feed/friendstimeline");
    assert_eq!(
        reqs[1].query_pairs().get("since_id").map(String::as_str),
        Some("0")
    );
    assert_eq!(reqs[2].path, "/ajax/feed/friendstimeline");
    assert_eq!(
        reqs[2].query_pairs().get("max_id").map(String::as_str),
        Some("5000005")
    );
    assert_eq!(reqs[3].path, "/ajax/feed/groupstimeline");
    assert_eq!(
        reqs[3]
            .query_pairs()
            .get("fast_refresh")
            .map(String::as_str),
        Some("1")
    );
    assert_eq!(reqs[4].path, "/ajax/feed/groupstimeline");
    assert_eq!(
        reqs[4].query_pairs().get("max_id").map(String::as_str),
        Some("4999990")
    );
}

#[test]
fn visitor_mode_rejects_feed_calls_and_follow_content_until_stops_early() {
    let dir = tempdir().unwrap();
    let gen_server = MockHttpServer::from_queue(vec![MockResponse::html(
        r#"visitor_gray_callback({"retcode":20000000,"data":{"sub":"_2AkVisitor","subp":"0033V"}});"#,
    )]);
    let api_server = MockHttpServer::from_queue(vec![
        MockResponse::json(json!({
            "ok": 1,
            "data": {"follows": {"users": [{"idstr": "100", "screen_name": "A"}], "next_cursor": 50, "total_number": 100}}
        })),
        MockResponse::json(json!({
            "ok": 1,
            "data": {"follows": {"users": [{"idstr": "200", "screen_name": "B"}], "next_cursor": 0, "total_number": 100}}
        })),
    ]);

    let visitor = WeiboClient::builder()
        .app_home(dir.path())
        .weibo_cookie("")
        .base_urls(api_server.base_url(), api_server.base_url())
        .visitor_urls([format!("{}/visitor/genvisitor2", gen_server.base_url())])
        .build()
        .unwrap();

    assert!(visitor.get_feed_groups().unwrap_err().is_login_required());
    assert!(
        visitor
            .get_group_timeline("110001000000001", None, 25)
            .unwrap_err()
            .is_login_required()
    );
    assert_eq!(api_server.requests().len(), 0);

    let personal = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(api_server.base_url(), api_server.base_url())
        .build()
        .unwrap();
    let calls = AtomicUsize::new(0);
    let map = personal
        .fetch_followed_accounts_until(
            None,
            &mut |_| {
                calls.fetch_add(1, Ordering::SeqCst);
            },
            || calls.load(Ordering::SeqCst) >= 1,
        )
        .unwrap();
    assert_eq!(map.len(), 1);
    assert_eq!(api_server.requests().len(), 1);
}

/// Read-only live probe verifying Weibo's `allGroups`, `friendstimeline` (3 pages),
/// and `followContent` endpoints using `WEIBO_COOKIE` from the OS keyring.
#[test]
#[ignore = "live network probe against Weibo using WEIBO_COOKIE"]
fn live_probe_latest_feed_schema() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("repo root")
        .to_path_buf();

    let client = WeiboClient::builder()
        .app_home(&repo_root)
        .require_personal_cookie()
        .build()
        .expect("build WeiboClient from WEIBO_COOKIE");

    let groups = client.get_feed_groups().expect("get_feed_groups");
    println!("allGroups count={}", groups.len());
    let latest = select_latest_weibo_group(&groups).expect("select_latest_weibo_group");
    println!(
        "Selected latest group: gid={} list_id={} title={:?}",
        latest.gid, latest.list_id, latest.title
    );
    assert!(latest.list_id.starts_with("11000"));

    let mut cursor: Option<String> = None;
    let mut prev_cursor_num: Option<i64> = None;
    let mut prev_first_id: Option<String> = None;

    for page_idx in 1..=3 {
        let page = client
            .get_group_timeline(&latest.list_id, cursor.as_deref(), 25)
            .unwrap_or_else(|e| panic!("friendstimeline page {page_idx}: {e}"));
        println!(
            "Page {page_idx}: items={} next_max_id={:?}",
            page.items.len(),
            page.next_max_id
        );
        if let Some(first) = page.items.first() {
            println!("  page{page_idx} first: {first:?}");
        }
        if let Some(last) = page.items.last() {
            println!("  page{page_idx} last:  {last:?}");
        }
        assert!(!page.items.is_empty(), "page {page_idx} must not be empty");
        let first_id = page.items[0].post_id.clone();
        if let Some(ref prev_first) = prev_first_id {
            assert_ne!(
                &first_id, prev_first,
                "page {page_idx} must advance past previous page"
            );
        }
        prev_first_id = Some(first_id);

        let next_cur = page
            .next_max_id
            .unwrap_or_else(|| panic!("page {page_idx} missing next_max_id"));
        let next_num = next_cur
            .parse::<i64>()
            .unwrap_or_else(|e| panic!("page {page_idx} next_max_id not i64: {e}"));
        if let Some(prev_num) = prev_cursor_num {
            assert!(
                next_num < prev_num,
                "page {page_idx} next_max_id ({next_num}) must be strictly smaller than previous ({prev_num})"
            );
        }
        prev_cursor_num = Some(next_num);
        cursor = Some(next_cur);
    }

    let followed = client
        .fetch_followed_accounts(None, &mut |d| {
            std::thread::sleep(d.min(Duration::from_millis(200)));
        })
        .expect("fetch_followed_accounts");
    println!("followContent fetched {} followed uid(s)", followed.len());
    assert!(!followed.is_empty());
}
