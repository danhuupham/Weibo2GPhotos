use crate::common;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;

use common::{MockHttpServer, MockResponse};
use serde_json::json;
use w2g_core::config::AlbumUidMap;
use w2g_weibo::find_uid::{
    FIND_UID_PACE, FindUidPostSearchEntry, FindUidRequest, FindUidSearchEntry, FindUidUidEntry,
    lookup_find_uid, single_line,
};
use w2g_weibo::{VerificationKind, WeiboClient};

#[test]
fn single_line_collapses_newlines_and_whitespace() {
    assert_eq!(single_line("Actor\nStudio"), "Actor Studio");
    assert_eq!(single_line("Line 1\n\n  Line 2\t "), "Line 1 Line 2");
}

#[test]
fn lookup_find_uid_supports_uids_queries_pacing_and_report() {
    let long_bio = "A".repeat(120);
    let server = MockHttpServer::from_queue(vec![
        MockResponse::json(json!({
            "ok": 1,
            "data": {"user": {
                "idstr": "111",
                "screen_name": "DirectUser",
                "followers_count": 500,
                "following": true,
                "verified": true,
                "verified_type": 0,
                "verified_reason": "Actor",
                "description": long_bio,
            }}
        })),
        MockResponse::status(500, "Server Error"),
        MockResponse::json(json!({
            "ok": 1,
            "data": {"users": [
                {"idstr": "111", "screen_name": "DirectUser", "followers_count": 500},
                {"idstr": "222", "screen_name": "SearchUser", "followers_count": 900, "description": long_bio}
            ]}
        })),
        MockResponse::html("<html><body></body></html>"),
    ]);

    let client = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(server.base_url(), server.base_url())
        .build()
        .expect("client");

    let req = FindUidRequest {
        queries: vec!["Artist".into(), "Artist".into()],
        uids: vec!["111,999".into(), "111".into()],
        limit: 10,
        org_only: false,
        post_keywords: Vec::new(),
        post_limit: 10,
    };

    let albums = AlbumUidMap::from([("111".into(), "Album One".into())]);
    let mut sleeps = Vec::new();
    let outcome = lookup_find_uid(&client, &req, &mut |d| sleeps.push(d));

    assert!(outcome.has_failures());
    assert_eq!(sleeps, vec![FIND_UID_PACE, FIND_UID_PACE]);
    let report = outcome.to_report(&albums);
    assert_eq!(report.uids[0].uid, "111");
    assert_eq!(report.uids[0].verification, VerificationKind::Personal);
    assert_eq!(report.uids[0].album.as_deref(), Some("Album One"));
    assert_eq!(report.uids[0].description, long_bio);
    assert_eq!(report.searches[0].query, "Artist");
    assert_eq!(report.searches[0].users[1].uid, "222");
    assert_eq!(report.errors[0].target, "999");

    // flat_unique_users deduplicates UID 111 across direct lookup and search results
    let (flat_users, flat_errors) = outcome.flat_unique_users(&albums);
    assert_eq!(flat_users.len(), 2);
    assert_eq!(flat_users[0].uid, "111");
    assert_eq!(flat_users[1].uid, "222");
    assert_eq!(flat_errors.len(), 1);
    assert_eq!(flat_errors[0].target, "999");
}

#[test]
fn exact_name_in_html_precedes_side_results_before_truncation() {
    let server = MockHttpServer::from_queue(vec![
        MockResponse::json(json!({"ok":1,"data":{"users":[
            {"idstr":"101", "screen_name":"Aster Fans", "followers_count":9000},
            {"idstr":"102", "screen_name":"Aster Studio", "verified":true, "verified_type":2},
            {"idstr":"103", "screen_name":"Aster News"}
        ]}})),
        MockResponse::html(
            r#"<div class="card card-user-b"><div class="info"><div><a href="//weibo.com/u/104" class="name">Aster</a></div></div></div>"#,
        ),
    ]);
    let client = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(server.base_url(), server.base_url())
        .build()
        .unwrap();
    let req = FindUidRequest {
        queries: vec!["Aster".into()],
        limit: 3,
        ..Default::default()
    };
    let outcome = lookup_find_uid(&client, &req, &mut |_| panic!("unexpected retry"));
    let FindUidSearchEntry::Results {
        users, total_found, ..
    } = &outcome.search_entries[0]
    else {
        panic!("expected results");
    };
    assert_eq!(*total_found, 4);
    assert_eq!(
        users.iter().map(|u| u.id.as_str()).collect::<Vec<_>>(),
        ["104", "101", "102"]
    );
}

#[test]
fn anonymous_name_search_backs_off_and_recovers_without_cookies() {
    let empty = MockResponse::json(json!({"ok":1, "data":{"users":[]}}));
    let server = MockHttpServer::from_queue(vec![
        empty.clone(),
        MockResponse::status(503, "Unavailable"),
        empty,
        MockResponse::status(502, "Bad Gateway"),
        MockResponse::json(
            json!({"ok":1, "data":{"users":[{"idstr":"201","screen_name":"Aster"}]}}),
        ),
        MockResponse::html(""),
    ]);
    let client = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(server.base_url(), server.base_url())
        .build()
        .unwrap();
    let req = FindUidRequest {
        queries: vec!["Aster".into()],
        ..Default::default()
    };
    let mut sleeps = Vec::new();
    let outcome = lookup_find_uid(&client, &req, &mut |delay| sleeps.push(delay));
    assert_eq!(sleeps, [FIND_UID_PACE, FIND_UID_PACE * 2]);
    assert!(!outcome.has_failures());
    assert_eq!(
        outcome.to_report(&AlbumUidMap::new()).searches[0].users[0].uid,
        "201"
    );
    let calls = server.requests();
    assert_eq!(calls.len(), 6);
    assert!(calls.iter().all(|req| req.header("cookie").is_none()));
}

#[test]
fn name_retries_are_bounded_and_never_replay_auth_or_rate_limits() {
    for (response, attempts) in [
        (MockResponse::status(503, "Unavailable"), 3),
        (
            MockResponse::status(503, "Unavailable").with_header("Retry-After", "30"),
            1,
        ),
        (MockResponse::status(403, "Forbidden"), 1),
        (MockResponse::status(429, "Too Many Requests"), 1),
        (MockResponse::status(404, "Not Found"), 1),
    ] {
        let server = MockHttpServer::with_handler(move |_| response.clone());
        let client = WeiboClient::builder()
            .load_cookies(false)
            .base_urls(server.base_url(), server.base_url())
            .build()
            .unwrap();
        let req = FindUidRequest {
            queries: vec!["Fixture".into()],
            org_only: true,
            ..Default::default()
        };
        let mut delays = Vec::new();
        let outcome = lookup_find_uid(&client, &req, &mut |delay| delays.push(delay));
        assert!(outcome.has_failures());
        assert_eq!(server.requests().len(), attempts);
        assert_eq!(delays.len(), attempts - 1);
    }
}

#[test]
fn side_search_throttling_stops_before_html_can_mask_it_and_trigger_a_retry() {
    for response in [
        MockResponse::status(429, "Too Many Requests"),
        MockResponse::status(418, "Throttled"),
        MockResponse::status(503, "Unavailable").with_header("Retry-After", "30"),
    ] {
        let server =
            MockHttpServer::from_queue(vec![response, MockResponse::status(503, "Unavailable")]);
        let client = WeiboClient::builder()
            .load_cookies(false)
            .base_urls(server.base_url(), server.base_url())
            .build()
            .unwrap();
        let req = FindUidRequest {
            queries: vec!["Fixture".into()],
            org_only: false,
            ..Default::default()
        };
        let outcome = lookup_find_uid(&client, &req, &mut |_| panic!("unexpected retry"));
        assert!(outcome.has_failures());
        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].path, "/ajax/side/search");
    }
}

fn with_restricted_side_search(html: MockResponse, check: impl FnOnce(&WeiboClient)) {
    let home = tempfile::tempdir().unwrap();
    let server = MockHttpServer::from_queue(vec![
        MockResponse::html(
            r#"visitor_gray_callback({"retcode":20000000,"data":{"sub":"_2AkFixture","subp":"0033Fixture"}});"#,
        ),
        MockResponse::json(json!({"ok": -100})),
        html,
    ]);
    let client = WeiboClient::builder()
        .app_home(home.path())
        .weibo_cookie("")
        .visitor_urls([format!("{}/visitor/genvisitor2", server.base_url())])
        .base_urls(server.base_url(), server.base_url())
        .build()
        .unwrap();
    check(&client);
    let requests = server.requests();
    assert_eq!(
        requests.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
        ["/visitor/genvisitor2", "/ajax/side/search", "/user"]
    );
}

#[test]
fn visitor_restriction_survives_html_failure_without_replaying_search() {
    with_restricted_side_search(MockResponse::status(503, "Unavailable"), |client| {
        let req = FindUidRequest {
            queries: vec!["Fixture".into()],
            ..Default::default()
        };
        let outcome = lookup_find_uid(client, &req, &mut |_| panic!("retried a restricted search"));
        assert!(matches!(
            outcome.search_entries.as_slice(),
            [FindUidSearchEntry::Error {
                login_required: true,
                ..
            }]
        ));
        assert!(!outcome.aborted_login);
    });
}

#[test]
fn html_throttle_preserves_status_and_delay_over_side_visitor_restriction() {
    for (status, delay) in [(418, None), (429, None), (429, Some(30)), (503, Some(30))] {
        let mut html = MockResponse::status(status, "Throttled");
        if let Some(seconds) = delay {
            html = html.with_header("Retry-After", seconds.to_string());
        }
        with_restricted_side_search(html, |client| {
            let err = client.search_users("Fixture", false).unwrap_err();
            assert_eq!(err.status_code(), Some(status), "{err}");
            assert_eq!(err.retry_after(), delay.map(f64::from));
        });
    }
}

#[test]
fn lookup_find_uid_org_flag_and_limit() {
    let org_html = r#"
        <div class="card card-user-b">
            <div class="avator"><a href="//weibo.com/u/1000000001">
                <span title="微博官方认证"><svg class="woo-icon--vblue"></svg></span></a></div>
            <div class="info">
                <div><a href="//weibo.com/u/1000000001" class="name">示例艺人的小板报</a></div>
                <p>示例艺人工作室官方微博</p>
                <p><span class="s-nobr">粉丝：74.5万</span></p>
            </div>
            <div class="btn"></div>
        </div>
        <div class="card card-user-b">
            <div class="info">
                <div><a href="//weibo.com/u/999999" class="name">OtherOrg</a></div>
            </div>
            <div class="btn"></div>
        </div>
    "#;
    let server = MockHttpServer::from_queue(vec![MockResponse::html(org_html)]);
    let client = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(server.base_url(), server.base_url())
        .build()
        .expect("client");

    let req = FindUidRequest {
        queries: vec!["示例艺人".into()],
        uids: Vec::new(),
        limit: 1,
        org_only: true,
        post_keywords: Vec::new(),
        post_limit: 10,
    };
    let outcome = lookup_find_uid(&client, &req, &mut |_| {});

    assert!(!outcome.has_failures());
    assert_eq!(outcome.search_entries.len(), 1);
    match &outcome.search_entries[0] {
        FindUidSearchEntry::Results {
            query,
            users,
            total_found,
        } => {
            assert_eq!(query, "示例艺人");
            assert_eq!(*total_found, 2);
            assert_eq!(users.len(), 1);
            assert_eq!(users[0].id, "1000000001");
            assert_eq!(users[0].verification, VerificationKind::Org);
            assert_eq!(users[0].verified_reason, "示例艺人工作室官方微博");
        }
        FindUidSearchEntry::Error { .. } => panic!("expected search results"),
    }
}

#[test]
fn lookup_find_uid_retries_transient_transport_error_once() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let addr = listener.local_addr().expect("local addr");
    let handle = thread::spawn(move || {
        // 1. Direct UID lookup attempt 1: drop immediately to simulate connect/send transport failure.
        if let Ok((stream, _)) = listener.accept() {
            drop(stream);
        }
        // 2. Direct UID lookup attempt 2: read request and return valid JSON.
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0_u8; 1024];
            let _ = stream.read(&mut buf);
            let body = json!({
                "ok": 1,
                "data": {"user": {"idstr": "111", "screen_name": "RetryOk"}}
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(200)));
            let mut drain = [0_u8; 64];
            while let Ok(n) = stream.read(&mut drain) {
                if n == 0 {
                    break;
                }
            }
        }
        // 3. Search attempt 1 (org_only=true): return truncated body so resp.text() fails mid-body.
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0_u8; 1024];
            let _ = stream.read(&mut buf);
            let resp = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: 200\r\nConnection: close\r\n\r\n<html";
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
        // 4. Search attempt 2: return valid HTML result.
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0_u8; 1024];
            let _ = stream.read(&mut buf);
            let html = r#"<div class="card card-user-b"><div class="info"><div><a href="//weibo.com/u/222" class="name">BodyRetryOk</a></div></div></div>"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                html.len(),
                html
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(200)));
            let mut drain = [0_u8; 64];
            while let Ok(n) = stream.read(&mut drain) {
                if n == 0 {
                    break;
                }
            }
        }
    });

    let base = format!("http://{addr}");
    let client = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(&base, &base)
        .build()
        .expect("client");

    let uid_req = FindUidRequest {
        queries: Vec::new(),
        uids: vec!["111".into()],
        limit: 10,
        org_only: false,
        post_keywords: Vec::new(),
        post_limit: 10,
    };
    let mut sleeps = Vec::new();
    let uid_outcome = lookup_find_uid(&client, &uid_req, &mut |d| sleeps.push(d));
    assert!(!uid_outcome.has_failures());
    assert_eq!(sleeps, vec![FIND_UID_PACE]);
    assert!(matches!(
        &uid_outcome.uid_entries[0],
        FindUidUidEntry::Found(user) if user.id == "111" && user.screen_name == "RetryOk"
    ));

    let search_req = FindUidRequest {
        queries: vec!["BodyRetryOk".into()],
        uids: Vec::new(),
        limit: 10,
        org_only: true,
        post_keywords: Vec::new(),
        post_limit: 10,
    };
    sleeps.clear();
    let search_outcome = lookup_find_uid(&client, &search_req, &mut |d| sleeps.push(d));
    let _ = handle.join();

    assert!(!search_outcome.has_failures());
    assert_eq!(sleeps, vec![FIND_UID_PACE]);
    assert!(matches!(
        &search_outcome.search_entries[0],
        FindUidSearchEntry::Results { users, .. }
            if users.len() == 1 && users[0].id == "222" && users[0].screen_name == "BodyRetryOk"
    ));
}

#[test]
fn lookup_find_uid_post_search_requires_uid() {
    let server = MockHttpServer::from_queue(vec![]);
    let client = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(server.base_url(), server.base_url())
        .build()
        .expect("client");
    let req = FindUidRequest {
        queries: Vec::new(),
        uids: Vec::new(),
        limit: 10,
        org_only: false,
        post_keywords: vec!["名字".into()],
        post_limit: 10,
    };

    let outcome = lookup_find_uid(&client, &req, &mut |_| {});
    assert!(outcome.has_failures());
    let report = outcome.to_report(&AlbumUidMap::new());
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].target, "--search-posts");
    assert!(report.errors[0].error.contains("requires --uid"));
    assert_eq!(report.post_searches.len(), 0);
}

#[test]
fn lookup_find_uid_search_posts_stops_on_repeated_page() {
    let post = json!({
        "idstr": "1000000000000001",
        "mblogid": "SynthBid1",
        "text": "repeat repeat repeat",
        "created_at": "Sun Nov 07 10:34:44 +0800 2021",
        "user": {"idstr": "111", "screen_name": "DirectUser"},
    });
    let page = || {
        MockResponse::json(json!({
            "ok": 1,
            "total_number": 9999,
            "statuses": [post.clone()],
        }))
    };
    let server = MockHttpServer::from_queue(vec![
        MockResponse::json(json!({
            "ok": 1,
            "data": {"user": {"idstr": "111", "screen_name": "DirectUser", "followers_count": 500}}
        })),
        page(),
        page(),
    ]);
    let client = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(server.base_url(), server.base_url())
        .build()
        .expect("client");
    let req = FindUidRequest {
        queries: Vec::new(),
        uids: vec!["111".into()],
        limit: 10,
        org_only: false,
        post_keywords: vec!["repeat".into()],
        post_limit: 100,
    };

    let outcome = lookup_find_uid(&client, &req, &mut |_| {});
    assert!(!outcome.has_failures());
    match &outcome.post_search_entries[0] {
        FindUidPostSearchEntry::Results {
            matches, scanned, ..
        } => {
            assert_eq!(*scanned, 1);
            assert_eq!(matches.len(), 1);
        }
        FindUidPostSearchEntry::Error { .. } => panic!("expected post search results"),
    }
    // Profile lookup + first page + one repeated page, then stop.
    assert_eq!(server.requests().len(), 3);
}

#[test]
fn lookup_find_uid_searches_own_posts_with_dedupe() {
    let post = |id: &str, bid: &str, text: &str| {
        json!({
            "idstr": id,
            "mblogid": bid,
            "text": text,
            "created_at": "Sun Nov 07 10:34:44 +0800 2021",
            "user": {"idstr": "111", "screen_name": "DirectUser"},
        })
    };
    let server = MockHttpServer::from_queue(vec![
        MockResponse::json(json!({
            "ok": 1,
            "data": {"user": {"idstr": "111", "screen_name": "DirectUser", "followers_count": 500}}
        })),
        MockResponse::json(json!({
            "ok": 1,
            "total_number": 2,
            "statuses": [
                post("1000000000000001", "SynthBid1", "我的名字叫示例艺人"),
                post("222", "BBB", "nothing relevant"),
            ]
        })),
        MockResponse::json(json!({
            "ok": 1,
            "total_number": 1,
            "statuses": [
                post("1000000000000001", "SynthBid1", "我的名字叫示例艺人"),
                post("333", "CCC", "say Hello world"),
            ]
        })),
    ]);
    let client = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(server.base_url(), server.base_url())
        .build()
        .expect("client");
    let req = FindUidRequest {
        queries: Vec::new(),
        uids: vec!["111".into()],
        limit: 10,
        org_only: false,
        post_keywords: vec!["名字,Hello".into()],
        post_limit: 10,
    };

    let mut sleeps = Vec::new();
    let outcome = lookup_find_uid(&client, &req, &mut |d| sleeps.push(d));
    assert!(!outcome.has_failures());
    assert_eq!(sleeps, vec![FIND_UID_PACE, FIND_UID_PACE]);

    assert_eq!(outcome.post_search_entries.len(), 1);
    match &outcome.post_search_entries[0] {
        FindUidPostSearchEntry::Results {
            uid,
            matches,
            scanned,
            ..
        } => {
            assert_eq!(uid, "111");
            assert_eq!(*scanned, 3);
            // Server-side results are authoritative: every returned post matches.
            assert_eq!(matches.len(), 3);
            assert_eq!(matches[0].bid, "SynthBid1");
            assert_eq!(matches[1].bid, "BBB");
            assert_eq!(matches[2].bid, "CCC");
        }
        FindUidPostSearchEntry::Error { .. } => panic!("expected post search results"),
    }

    let report = outcome.to_report(&AlbumUidMap::new());
    assert_eq!(report.post_searches.len(), 1);
    assert_eq!(report.post_searches[0].scanned, 3);
    let first = &report.post_searches[0].matches[0];
    assert_eq!(first.post_id, "SynthBid1");
    assert_eq!(first.mid, "1000000000000001");
    assert_eq!(first.url, "https://weibo.com/111/SynthBid1");
    assert!(first.text.contains("示例艺人"));
}
