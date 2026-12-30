use crate::common;

use common::{MockHttpServer, MockResponse};
use serde_json::json;
use std::collections::HashSet;
use std::time::Duration;
use w2g_core::config::AlbumUidMap;
use w2g_weibo::friendship::FOLLOW_CONTENT_PACE;
use w2g_weibo::session::StorageCookie;
use w2g_weibo::weibo_follow::{
    FOLLOW_PACE_MAX_SECONDS, FOLLOW_PACE_MIN_SECONDS, FollowState, MAX_FOLLOWS_PER_RUN,
    WeiboFollowRequest, check_and_follow,
};
use w2g_weibo::{WeiboClient, WeiboError};

fn make_album_map(entries: &[(&str, &[&str])]) -> AlbumUidMap {
    let mut map = AlbumUidMap::new();
    for &(album, uids) in entries {
        for &uid in uids {
            map.entry(uid.to_owned())
                .or_insert_with(|| album.to_owned());
        }
    }
    map
}

#[test]
fn check_and_follow_reports_followed_unfollowed_and_unavailable() {
    let server = MockHttpServer::from_queue(vec![
        MockResponse::json(
            json!({"ok": 1, "data": {"user": {"idstr": "100", "screen_name": "Alice", "following": true}}}),
        ),
        MockResponse::json(
            json!({"ok": 1, "data": {"user": {"idstr": "200", "screen_name": "Bob", "following": false}}}),
        ),
        MockResponse::json(json!({"ok": 0, "message": "用户不存在"})),
        MockResponse::json(
            json!({"ok": 1, "data": {"user": {"idstr": "400", "screen_name": "", "following": false}}}),
        ),
    ]);
    let client = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(server.base_url(), server.base_url())
        .build()
        .expect("client");

    let albums = make_album_map(&[
        ("Album 1", &["100"]),
        ("Album 2", &["200"]),
        ("Album 3", &["300"]),
        ("Album 4", &["400"]),
    ]);
    let req = WeiboFollowRequest::default();
    let outcome = check_and_follow(&client, &req, &albums, &mut |_| {});

    assert!(outcome.failed);
    let report = outcome.to_report();
    assert_eq!(report.checked.len(), 4);
    assert_eq!(report.checked[0].state, FollowState::Followed);
    assert_eq!(report.checked[0].screen_name.as_deref(), Some("Alice"));
    assert_eq!(report.checked[1].state, FollowState::NotFollowed);
    assert_eq!(report.checked[1].screen_name.as_deref(), Some("Bob"));
    assert_eq!(report.checked[2].state, FollowState::Unavailable);
    assert_eq!(report.checked[2].screen_name, None);
    assert_eq!(report.checked[3].state, FollowState::Unavailable);
    assert_eq!(report.checked[3].screen_name, None);
}

#[test]
fn bulk_follow_content_skips_profile_requests_for_more_than_5_uids() {
    let server = MockHttpServer::from_queue(vec![
        MockResponse::json(json!({
            "ok": 1,
            "data": {
                "follows": {
                    "users": [
                        {"idstr": "100", "screen_name": "Alice"},
                        {"idstr": "300", "screen_name": "Carol"},
                        {"idstr": "400", "screen_name": "Dave"},
                    ],
                    "next_cursor": 50,
                    "total_number": 5,
                }
            }
        })),
        MockResponse::json(json!({
            "ok": 1,
            "data": {
                "follows": {
                    "users": [
                        {"id": 500, "screen_name": "Eve"},
                        {"id": 600, "screen_name": "Frank"},
                    ],
                    "next_cursor": 0,
                    "total_number": 5,
                }
            }
        })),
        MockResponse::json(
            json!({"ok": 1, "data": {"user": {"idstr": "200", "screen_name": "Bob", "following": false}}}),
        ),
    ]);
    let client = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(server.base_url(), server.base_url())
        .build()
        .expect("client");

    let albums = make_album_map(&[
        ("A1", &["100"]),
        ("A2", &["200"]),
        ("A3", &["300"]),
        ("A4", &["400"]),
        ("A5", &["500"]),
        ("A6", &["600"]),
    ]);
    let req = WeiboFollowRequest::default();
    let mut sleeps = Vec::new();
    let outcome = check_and_follow(&client, &req, &albums, &mut |d| sleeps.push(d));

    assert!(!outcome.failed);
    assert_eq!(sleeps, vec![FOLLOW_CONTENT_PACE]);
    let reqs = server.requests();
    assert_eq!(reqs.len(), 3); // 2 followContent pages + 1 profile info for UID 200
    assert_eq!(reqs[2].path, "/ajax/profile/info");
    assert_eq!(
        reqs[2].query_pairs().get("uid").map(String::as_str),
        Some("200")
    );
}

#[test]
fn fetch_followed_accounts_stops_early_on_wanted_and_keeps_partial_on_error() {
    let server = MockHttpServer::from_queue(vec![
        MockResponse::json(json!({
            "ok": 1,
            "data": {"follows": {"users": [{"idstr": "100", "screen_name": "Alice"}], "next_cursor": 50, "total_number": 200}}
        })),
        MockResponse::json(json!({
            "ok": 1,
            "data": {"follows": {"users": [{"idstr": "100", "screen_name": "Alice"}], "next_cursor": 50, "total_number": 200}}
        })),
        MockResponse::status(500, "Server Error"),
    ]);
    let client = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(server.base_url(), server.base_url())
        .build()
        .expect("client");

    let wanted = HashSet::from(["100".to_owned()]);
    let res1 = client
        .fetch_followed_accounts(Some(&wanted), &mut |_| {})
        .expect("followed accounts page 1");
    assert_eq!(res1.get("100").map(String::as_str), Some("Alice"));
    assert_eq!(server.requests().len(), 1);

    let wanted2 = HashSet::from(["100".to_owned(), "200".to_owned()]);
    let res2 = client
        .fetch_followed_accounts(Some(&wanted2), &mut |_| {})
        .expect("partial followed accounts on 500");
    assert_eq!(res2.get("100").map(String::as_str), Some("Alice"));
    assert_eq!(server.requests().len(), 3);
}

#[test]
fn fetch_followed_accounts_and_bulk_follow_propagate_login_required() {
    let server = MockHttpServer::from_queue(vec![
        MockResponse::json(json!({"ok": -100, "url": "https://weibo.com/login.php"})),
        MockResponse::json(json!({"ok": -100, "url": "https://weibo.com/login.php"})),
    ]);
    let client = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(server.base_url(), server.base_url())
        .build()
        .expect("client");

    let err = client
        .fetch_followed_accounts(None, &mut |_| {})
        .expect_err("LoginRequired must propagate");
    assert!(matches!(err, WeiboError::LoginRequired { .. }));
    assert!(err.is_login_required());

    let albums = make_album_map(&[("A1", &["100", "200", "300", "400", "500", "600"])]);
    let req = WeiboFollowRequest::default();
    let outcome = check_and_follow(&client, &req, &albums, &mut |_| {});

    assert!(outcome.failed);
    assert!(outcome.bulk_login_error.is_some());
    assert_eq!(server.requests().len(), 2); // No /ajax/profile/info calls after bulk LoginRequired
    let report = outcome.to_report();
    assert_eq!(report.checked, Vec::new());
    assert_eq!(report.errors.len(), 1);
}

#[test]
fn xsrf_token_precedence_and_follow_with_jittered_pacing() {
    let now = 1_700_000_000.0;
    let future = now + 3600.0;
    let past = now - 60.0;

    let server = MockHttpServer::from_queue(vec![
        MockResponse::json(
            json!({"ok": 1, "data": {"user": {"idstr": "200", "screen_name": "Bob", "following": false}}}),
        ),
        MockResponse::json(
            json!({"ok": 1, "data": {"user": {"idstr": "300", "screen_name": "Carol", "following": false}}}),
        ),
        MockResponse::json(json!({"ok": 1, "following": true}))
            .with_header("Set-Cookie", "XSRF-TOKEN=tok_two; Path=/"),
        MockResponse::json(json!({"ok": 1, "id": 300, "following": true})),
    ]);

    let client = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(server.base_url(), server.base_url())
        .build()
        .expect("client");

    let jar = client.cookie_jar();
    for (val, domain, exp) in [
        ("mobile_tok", ".m.weibo.cn", Some(future)),
        ("cn_tok", ".weibo.cn", Some(future)),
        ("search_tok", "s.weibo.com", Some(future)),
        ("expired_tok", "weibo.com", Some(past)),
    ] {
        jar.set_cookie(StorageCookie {
            name: "XSRF-TOKEN".into(),
            value: val.into(),
            domain: domain.into(),
            path: "/".into(),
            expires: exp,
            secure: false,
            http_only: false,
        });
    }
    assert_eq!(client.desktop_xsrf_token_at(now), None);

    jar.set_cookie(StorageCookie {
        name: "XSRF-TOKEN".into(),
        value: "shared_tok".into(),
        domain: ".weibo.com".into(),
        path: "/".into(),
        expires: None,
        secure: false,
        http_only: false,
    });
    assert_eq!(
        client.desktop_xsrf_token_at(now).as_deref(),
        Some("shared_tok")
    );

    jar.set_cookie(StorageCookie {
        name: "XSRF-TOKEN".into(),
        value: "tok_one".into(),
        domain: "weibo.com".into(),
        path: "/".into(),
        expires: None,
        secure: false,
        http_only: false,
    });
    assert_eq!(
        client.desktop_xsrf_token_at(now).as_deref(),
        Some("tok_one")
    );

    let albums = make_album_map(&[("A", &["200"]), ("B", &["300"])]);
    let req = WeiboFollowRequest {
        uids: vec!["200,300".into()],
        follow: true,
        ..Default::default()
    };
    let mut sleeps: Vec<Duration> = Vec::new();
    let outcome = check_and_follow(&client, &req, &albums, &mut |d| sleeps.push(d));

    assert!(!outcome.failed);
    // 1 profile pace (2s) + 2 follow jitter paces (each 4.0..=9.0s)
    assert_eq!(sleeps.len(), 3);
    for follow_sleep in &sleeps[1..] {
        let secs = follow_sleep.as_secs_f64();
        assert!(
            (FOLLOW_PACE_MIN_SECONDS..=FOLLOW_PACE_MAX_SECONDS).contains(&secs),
            "expected follow sleep in 4..=9s, got {secs}"
        );
    }

    let reqs = server.requests();
    assert_eq!(reqs[2].path, "/ajax/friendships/create");
    assert_eq!(reqs[2].header("x-xsrf-token"), Some("tok_one"));
    assert_eq!(reqs[2].header("origin"), Some("https://weibo.com"));
    assert_eq!(reqs[2].header("referer"), Some("https://weibo.com/u/200"));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&reqs[2].body).unwrap(),
        json!({"friend_uid": "200"})
    );
    // Second follow picked up rotated XSRF-TOKEN from Set-Cookie
    assert_eq!(reqs[3].header("x-xsrf-token"), Some("tok_two"));
}

#[test]
fn follow_uid_handles_pre_follow_snapshot_and_error_responses() {
    let server = MockHttpServer::from_queue(vec![
        MockResponse::json(
            json!({"ok": 1, "id": 1_000_000_001_u64, "idstr": "1000000001", "following": false}),
        ),
        MockResponse::json(json!({"ok": 1})),
        MockResponse::json(json!({"error": "rate limit", "error_code": 20506})),
        MockResponse::json(json!({"ok": -100, "url": "https://weibo.com/login.php"})),
    ]);
    let client = WeiboClient::builder()
        .weibo_cookie("SUB=synthetic")
        .base_urls(server.base_url(), server.base_url())
        .build()
        .expect("client");

    assert!(client.follow_uid("1000000001", "tok").unwrap());
    assert!(!client.follow_uid("1000000001", "tok").unwrap());
    assert!(
        client
            .follow_uid("1000000001", "tok")
            .unwrap_err()
            .to_string()
            .contains("rate limit")
    );
    let err_login = client.follow_uid("1000000001", "tok").unwrap_err();
    assert!(matches!(err_login, WeiboError::LoginRequired { .. }));
    assert!(err_login.is_login_required());
    assert!(
        err_login
            .to_string()
            .contains("WEIBO_COOKIE may have expired")
    );
    assert_eq!(server.requests().len(), 4);
}

#[test]
fn challenged_follow_is_not_replayed_with_a_rotated_token() {
    use std::sync::Arc;
    use w2g_core::credentials::{CredentialKey, CredentialStore, MemoryCredentialStore};

    let server = MockHttpServer::from_queue(vec![
        MockResponse::json(json!({"ok": -100}))
            .with_header("Set-Cookie", "XSRF-TOKEN=after; Path=/")
            .with_header("Set-Cookie", "SUB=unverified; Path=/; Max-Age=600"),
        MockResponse::json(json!({"ok": 1, "following": true})),
    ]);
    let key = CredentialKey::WeiboCookie;
    let original = "SUB=follow-before; XSRF-TOKEN=before; SUBP=companion";
    let store = Arc::new(MemoryCredentialStore::new());
    store.set(key, original).unwrap();
    let client = WeiboClient::builder()
        .credential_store(store.clone())
        .base_urls(server.base_url(), server.base_url())
        .build()
        .unwrap();
    let err = client.follow_uid("42", "before").unwrap_err();
    assert!(err.is_login_required());
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/ajax/friendships/create");
    assert_eq!(requests[0].header("x-xsrf-token"), Some("before"));
    assert_eq!(client.desktop_xsrf_token().as_deref(), Some("after"));
    assert_eq!(store.get(key).unwrap().as_deref(), Some(original));
}

#[test]
fn follow_does_not_forward_the_post_or_token_on_redirect() {
    for status in [307, 308] {
        let server = MockHttpServer::from_queue(vec![
            MockResponse::status(status, "Redirect")
                .with_header("Location", "/newlogin")
                .with_header("Set-Cookie", "XSRF-TOKEN=after; Path=/"),
            MockResponse::json(json!({"ok": 1, "following": true})),
        ]);
        let client = WeiboClient::builder()
            .weibo_cookie("SUB=redirect-test; XSRF-TOKEN=before")
            .base_urls(server.base_url(), server.base_url())
            .build()
            .unwrap();
        let result = client.follow_uid("42", "before");
        assert_eq!(server.requests().len(), 1);
        assert!(result.unwrap_err().is_login_required());
    }
}

#[test]
fn follow_aborts_on_login_required_and_supports_report() {
    let server = MockHttpServer::from_queue(vec![
        MockResponse::json(
            json!({"ok": 1, "data": {"user": {"idstr": "100", "screen_name": "Alice", "following": false}}}),
        ),
        MockResponse::json(json!({"ok": -100})),
    ]);
    let client = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(server.base_url(), server.base_url())
        .build()
        .expect("client");

    let albums = make_album_map(&[("A1", &["100"]), ("A2", &["200"]), ("A3", &["300"])]);
    let req = WeiboFollowRequest {
        follow: true,
        ..Default::default()
    };
    let outcome = check_and_follow(&client, &req, &albums, &mut |_| {});

    assert!(outcome.failed);
    assert_eq!(server.requests().len(), 2); // UID 300 and follow skipped
    let report = outcome.to_report();
    assert_eq!(report.checked[0].state, FollowState::NotFollowed);
    assert_eq!(report.followed, Vec::new());
    assert_eq!(report.errors[0].uid, "200");
}

#[test]
fn follow_warms_up_csrf_token_when_missing_and_stops_on_first_failure() {
    let server = MockHttpServer::from_queue(vec![
        MockResponse::json(
            json!({"ok": 1, "data": {"user": {"idstr": "200", "screen_name": "Bob", "following": false}}}),
        ),
        MockResponse::json(
            json!({"ok": 1, "data": {"user": {"idstr": "300", "screen_name": "Carol", "following": false}}}),
        ),
        // followContent warmup sets XSRF-TOKEN
        MockResponse::json(json!({"ok": 1, "data": {}}))
            .with_header("Set-Cookie", "XSRF-TOKEN=warmed_xsrf; Path=/"),
        // First follow fails with verification required -> stops immediately without calling 300
        MockResponse::json(json!({"ok": 0, "message": "verification required"})),
    ]);
    let client = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(server.base_url(), server.base_url())
        .build()
        .expect("client");

    let albums = make_album_map(&[("A2", &["200"]), ("A3", &["300"])]);
    let req = WeiboFollowRequest {
        follow: true,
        ..Default::default()
    };
    let outcome = check_and_follow(&client, &req, &albums, &mut |_| {});

    assert!(outcome.failed);
    let reqs = server.requests();
    assert_eq!(reqs.len(), 4);
    assert_eq!(reqs[2].path, "/ajax/profile/followContent");
    assert_eq!(reqs[3].path, "/ajax/friendships/create");
    assert_eq!(reqs[3].header("x-xsrf-token"), Some("warmed_xsrf"));
    assert_eq!(outcome.followed.len(), 1);
    assert_eq!(outcome.followed[0].uid, "200");
    assert!(!outcome.followed[0].ok);
    assert_eq!(
        outcome.followed[0].error.as_deref(),
        Some("verification required")
    );
}

#[test]
fn fetch_csrf_token_propagates_login_required_instead_of_csrf_missing() {
    let server = MockHttpServer::from_queue(vec![
        MockResponse::json(
            json!({"ok": 1, "data": {"user": {"idstr": "200", "screen_name": "Bob", "following": false}}}),
        ),
        MockResponse::json(json!({"ok": -100, "url": "https://weibo.com/login.php"})),
    ]);
    let client = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(server.base_url(), server.base_url())
        .build()
        .expect("client");

    let albums = make_album_map(&[("A2", &["200"])]);
    let req = WeiboFollowRequest {
        follow: true,
        ..Default::default()
    };
    let outcome = check_and_follow(&client, &req, &albums, &mut |_| {});

    assert!(outcome.failed);
    assert!(matches!(
        outcome.csrf_failure,
        Some(w2g_weibo::weibo_follow::CsrfFailure::LoginRequired(_))
    ));
    let report = outcome.to_report();
    assert_eq!(report.errors.len(), 1);
    assert!(
        !report.errors[0]
            .error
            .contains("Could not fetch desktop CSRF token")
    );
}

#[test]
fn login_challenge_during_home_warmup_reports_expiry() {
    let server = MockHttpServer::from_queue(vec![
        MockResponse::json(json!({"ok": 1, "data": {}})),
        MockResponse::status(401, "Unauthorized"),
    ]);
    let client = WeiboClient::builder()
        .weibo_cookie("SUB=synthetic")
        .base_urls(server.base_url(), server.base_url())
        .build()
        .unwrap();
    let error = client.fetch_csrf_token().unwrap_err();
    assert!(error.is_login_required());
    assert!(error.to_string().contains("copy a fresh cookie"));
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn visitor_mode_and_require_personal_cookie_reject_weibo_follow_without_false_not_followed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let err = WeiboClient::builder()
        .app_home(dir.path())
        .weibo_cookie("")
        .require_personal_cookie()
        .build()
        .expect_err("weibo-follow must reject missing WEIBO_COOKIE");
    assert!(err.is_login_required());
    assert!(err.to_string().contains("WEIBO_COOKIE"));

    let gen_server = MockHttpServer::from_queue(vec![MockResponse::html(
        r#"visitor_gray_callback({"retcode":20000000,"data":{"sub":"_2AkVisitor","subp":"0033V"}});"#,
    )]);
    let api_server = MockHttpServer::from_queue(Vec::new());
    let visitor_client = WeiboClient::builder()
        .app_home(dir.path())
        .weibo_cookie("")
        .base_urls(api_server.base_url(), api_server.base_url())
        .visitor_urls([format!("{}/visitor/genvisitor2", gen_server.base_url())])
        .build()
        .expect("visitor client");

    let albums = make_album_map(&[("A1", &["100", "200", "300", "400", "500", "600"])]);
    let outcome = check_and_follow(
        &visitor_client,
        &WeiboFollowRequest::default(),
        &albums,
        &mut |_| {},
    );
    assert!(outcome.failed);
    assert_eq!(outcome.check_events.len(), 0);
    assert!(
        outcome
            .bulk_login_error
            .as_deref()
            .unwrap_or("")
            .contains("WEIBO_COOKIE")
    );
    assert_eq!(api_server.requests().len(), 0);
}

#[test]
fn bare_sub_weibo_cookie_warms_up_xsrf_via_desktop_home_fallback() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = MockHttpServer::from_queue(vec![
        MockResponse::json(
            json!({"ok": 1, "data": {"user": {"idstr": "200", "screen_name": "Bob", "following": false}}}),
        ),
        // followContent succeeds without Set-Cookie
        MockResponse::json(json!({"ok": 1, "data": {}})),
        // Desktop home `/` fallback issues XSRF-TOKEN
        MockResponse::html("<html>ok</html>")
            .with_header("Set-Cookie", "XSRF-TOKEN=home_xsrf_tok; Path=/"),
        MockResponse::json(json!({"ok": 1, "following": true})),
    ]);

    let client = WeiboClient::builder()
        .app_home(dir.path())
        .weibo_cookie("_2A25BareSubOnly")
        .require_personal_cookie()
        .base_urls(server.base_url(), server.base_url())
        .build()
        .expect("personal cookie client");

    let albums = make_album_map(&[("A2", &["200"])]);
    let outcome = check_and_follow(
        &client,
        &WeiboFollowRequest {
            follow: true,
            ..Default::default()
        },
        &albums,
        &mut |_| {},
    );
    assert!(!outcome.failed, "outcome={outcome:?}");
    let reqs = server.requests();
    assert_eq!(reqs.len(), 4);
    assert_eq!(reqs[2].path, "/");
    assert_eq!(reqs[3].path, "/ajax/friendships/create");
    assert_eq!(reqs[3].header("x-xsrf-token"), Some("home_xsrf_tok"));
    assert!(
        reqs[3]
            .header("cookie")
            .unwrap_or("")
            .contains("SUB=_2A25BareSubOnly")
    );
}

#[test]
fn follow_caps_attempts_per_run_and_reports_deferred() {
    let uids: Vec<String> = (200..=210).map(|n| n.to_string()).collect();
    let mut responses = vec![MockResponse::json(json!({
        "ok": 1,
        "data": {"follows": {"users": [], "next_cursor": 0, "total_number": 0}}
    }))];
    for uid in &uids {
        responses.push(MockResponse::json(json!({
            "ok": 1,
            "data": {"user": {"idstr": uid, "screen_name": format!("U{uid}"), "following": false}}
        })));
    }
    responses.push(
        MockResponse::json(json!({"ok": 1, "data": {}}))
            .with_header("Set-Cookie", "XSRF-TOKEN=tok; Path=/"),
    );
    for _ in 0..MAX_FOLLOWS_PER_RUN {
        responses.push(MockResponse::json(json!({"ok": 1, "id": 1})));
    }
    let server = MockHttpServer::from_queue(responses);
    let client = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(server.base_url(), server.base_url())
        .build()
        .expect("client");

    let outcome = check_and_follow(
        &client,
        &WeiboFollowRequest {
            uids: vec![uids.join(",")],
            albums: Vec::new(),
            follow: true,
            limit: Some(uids.len()),
        },
        &make_album_map(&[]),
        &mut |_| {},
    );

    assert!(!outcome.failed, "outcome={outcome:?}");
    assert_eq!(outcome.follow_attempts, MAX_FOLLOWS_PER_RUN);
    assert_eq!(outcome.deferred_follows, 2);
    assert_eq!(outcome.followed.len(), MAX_FOLLOWS_PER_RUN);
    assert!(outcome.followed.iter().all(|rec| rec.ok));
    let follows = server
        .requests()
        .iter()
        .filter(|req| req.path == "/ajax/friendships/create")
        .count();
    assert_eq!(follows, MAX_FOLLOWS_PER_RUN);
    let report = outcome.to_report();
    assert_eq!(report.follow_attempts, MAX_FOLLOWS_PER_RUN);
    assert_eq!(report.deferred_follows, 2);
}
