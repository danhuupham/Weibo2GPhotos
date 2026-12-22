mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{MockHttpServer, MockResponse};
use serde_json::json;
use tempfile::tempdir;
use w2g_core::credentials::{CredentialKey, MemoryCredentialStore, save_credential_to};
use w2g_core::pacing::RetryErrorInfo;
use w2g_weibo::session::{
    StorageCookie, VisitorCookieCache, WeiboSessionMode, has_desktop_auth_cookie_at,
    has_weibo_sub_cookie_at, load_visitor_cache_at, normalize_weibo_cookie, parse_visitor_jsonp,
    parse_weibo_cookie_str, resolve_visitor_cache_path, resolve_weibo_cookie_with_store,
    save_visitor_cache,
};
use w2g_weibo::{
    DESKTOP_USER_AGENT, ImageWallItem, User, VerificationKind, WeiboClient, WeiboError,
};

fn cookie(name: &str, value: &str, domain: &str, expires: Option<f64>) -> StorageCookie {
    StorageCookie {
        name: name.to_owned(),
        value: value.to_owned(),
        domain: domain.to_owned(),
        path: "/".to_owned(),
        expires,
        secure: false,
        http_only: false,
    }
}

#[test]
fn desktop_and_weibo_sub_cookie_domain_and_expiry_checks() {
    let now = 1_700_000_000.0;
    let future = now + 3600.0;
    let past = now - 60.0;

    assert!(!has_desktop_auth_cookie_at(
        &[cookie("SUB", "valid", "evilweibo.com", Some(future))],
        now
    ));
    assert!(!has_desktop_auth_cookie_at(
        &[cookie(
            "SUB",
            "valid",
            "weibo.com.attacker.example",
            Some(future)
        )],
        now
    ));
    assert!(!has_desktop_auth_cookie_at(
        &[cookie("SUB", "expired", ".weibo.com", Some(past))],
        now
    ));
    assert!(has_desktop_auth_cookie_at(
        &[cookie("SUB", "valid", "weibo.com", Some(future))],
        now
    ));
    assert!(has_desktop_auth_cookie_at(
        &[cookie("SUB", "valid", ".weibo.com", Some(future))],
        now
    ));
    assert!(has_desktop_auth_cookie_at(
        &[cookie("SUB", "valid", "m.weibo.com", Some(future))],
        now
    ));
    assert!(has_weibo_sub_cookie_at(
        &[cookie("SUB", "valid", ".weibo.cn", Some(future))],
        now
    ));
    assert!(!has_weibo_sub_cookie_at(
        &[cookie("SUB", "", ".weibo.com", Some(future))],
        now
    ));
}

#[test]
fn parse_weibo_cookie_str_accepts_bare_sub_cookie_headers_and_rejects_malformed() {
    assert_eq!(parse_weibo_cookie_str("").unwrap(), None);
    assert_eq!(parse_weibo_cookie_str("   \t ").unwrap(), None);
    assert_eq!(parse_weibo_cookie_str("\u{FEFF}   ").unwrap(), None);
    assert_eq!(parse_weibo_cookie_str("\"\"").unwrap(), None);

    // Bare SUB token (with base64 '=' padding, outer quotes, or trailing semicolons)
    assert_eq!(
        parse_weibo_cookie_str("_2A25abc-XYZ_99").unwrap(),
        Some(vec![("SUB".to_owned(), "_2A25abc-XYZ_99".to_owned())])
    );
    assert_eq!(
        parse_weibo_cookie_str("\"_2A25padded==\"").unwrap(),
        Some(vec![("SUB".to_owned(), "_2A25padded==".to_owned())])
    );
    assert_eq!(
        parse_weibo_cookie_str("  _2A25trailing_semi; ; ").unwrap(),
        Some(vec![("SUB".to_owned(), "_2A25trailing_semi".to_owned())])
    );

    // Outer quotes wrapping RFC-quoted cookie values, SUBP before SUB, and non-ASCII secondary cookie dropped safely
    assert_eq!(
        parse_weibo_cookie_str(
            "\"SUBP=\\\"0033first\\\"; SUB=\\\"_2A25second\\\"; UOR=a,b,c; OTHER=中文;\""
        )
        .unwrap(),
        Some(vec![
            ("SUBP".to_owned(), "0033first".to_owned()),
            ("SUB".to_owned(), "_2A25second".to_owned()),
            ("UOR".to_owned(), "a,b,c".to_owned()),
        ])
    );

    // Full Cookie header (with Cookie: prefix, base64 '=', case normalization, and duplicate override)
    assert_eq!(
        parse_weibo_cookie_str(
            "Cookie: sub=_2A25old; SUB=_2A25new==; subp=0033xyz; xsrf-token=tok123; ALF=999;"
        )
        .unwrap(),
        Some(vec![
            ("SUB".to_owned(), "_2A25new==".to_owned()),
            ("SUBP".to_owned(), "0033xyz".to_owned()),
            ("XSRF-TOKEN".to_owned(), "tok123".to_owned()),
            ("ALF".to_owned(), "999".to_owned()),
        ])
    );

    // Pasted Set-Cookie header strips standard attributes cleanly
    assert_eq!(
        parse_weibo_cookie_str(
            "SUB=_2A25from_set_cookie; Domain=.weibo.com; Path=/; Expires=Wed, 21 Oct 2030 07:28:00 GMT; Max-Age=31536000; Secure; HttpOnly; SameSite=None"
        )
        .unwrap(),
        Some(vec![("SUB".to_owned(), "_2A25from_set_cookie".to_owned())])
    );

    // Invalid inputs fail fast with LoginRequired and NEVER echo secret tokens in error strings
    for bad in [
        "SUB=",
        ";;;",
        "SUB=   ; SUBP=0033",
        "SUBP=0033xyz; XSRF-TOKEN=abc",
        "Cookie:   ",
        "_2A25 has spaces",
        "chưa_có",
        "<paste_sub_here>",
        "SUB=chưa_có; SUBP=0033",
        "SUB=_2A25ok\r\nX-Injected: 1",
        "SUB=_2A25SuperSecret; stray_token_SuperSecret",
        "Bearer _2A25SuperSecret=1; SUB=_2A25ok",
    ] {
        let err = parse_weibo_cookie_str(bad).expect_err(bad);
        assert!(err.is_login_required(), "bad={bad:?}, err={err:?}");
        assert!(
            !err.to_string().contains("SuperSecret"),
            "error leaked raw secret from {bad:?}: {err}"
        );
    }
}

#[test]
fn parse_visitor_jsonp_and_visitor_cache_roundtrip() {
    let live_jsonp = "window.visitor_gray_callback && visitor_gray_callback({\"retcode\":20000000,\"msg\":\"succ\",\"data\":{\"sub\":\"_2AkMcVisitorSub\",\"subp\":\"0033VisitorSubp\",\"next\":\"cross_domain\",\"alt\":\"\",\"tid\":\"01AeTid\",\"new_tid\":true}});";
    let parsed = parse_visitor_jsonp(live_jsonp).expect("parse live JSONP");
    assert_eq!(parsed.sub, "_2AkMcVisitorSub");
    assert_eq!(parsed.subp, "0033VisitorSubp");
    assert_eq!(parsed.tid, "01AeTid");

    let bare_jsonp = "\u{FEFF}visitor_gray_callback({\"retcode\":20000000,\"data\":{\"sub\":\"_2AkBare\",\"subp\":\"\"}})";
    let parsed_bare = parse_visitor_jsonp(bare_jsonp).expect("parse bare JSONP");
    assert_eq!(parsed_bare.sub, "_2AkBare");
    assert_eq!(parsed_bare.subp, "");

    let plain_json = r#"{"retcode":20000000,"data":{"sub":"_2AkPlain","subp":"0033P"}}"#;
    assert_eq!(parse_visitor_jsonp(plain_json).unwrap().sub, "_2AkPlain");

    // Rejected retcode or empty sub -> LoginRequired; HTML/broken JSON -> Network
    assert!(
        parse_visitor_jsonp(
            r#"visitor_gray_callback({"retcode":50000000,"msg":"denied","data":{}});"#
        )
        .unwrap_err()
        .is_login_required()
    );
    assert!(
        parse_visitor_jsonp(r#"visitor_gray_callback({"retcode":20000000,"data":{"sub":"  "}});"#)
            .unwrap_err()
            .is_login_required()
    );
    assert!(matches!(
        parse_visitor_jsonp("<html>502 Bad Gateway</html>").unwrap_err(),
        WeiboError::Network { .. }
    ));
    assert!(matches!(
        parse_visitor_jsonp("visitor_gray_callback({unclosed").unwrap_err(),
        WeiboError::Network { .. }
    ));
    assert!(matches!(
        parse_visitor_jsonp(r#"{"retcode":20000000,"data":{"sub":"bad;cookie"}}"#).unwrap_err(),
        WeiboError::Network { .. }
    ));

    let dir = tempdir().expect("tempdir");
    let cache_path = resolve_visitor_cache_path(dir.path());
    let now = 1_700_000_000.0;
    let cache = VisitorCookieCache {
        sub: "_2AkCached".to_owned(),
        subp: "0033Cached".to_owned(),
        tid: "tid1".to_owned(),
        minted_at: now,
        expires_at: now + 86_400.0,
    };
    save_visitor_cache(&cache_path, &cache).expect("save visitor cache");
    assert_eq!(load_visitor_cache_at(&cache_path, now + 60.0), Some(cache));
    assert_eq!(load_visitor_cache_at(&cache_path, now + 86_400.0), None);

    let store: Arc<dyn w2g_core::credentials::CredentialStore> =
        Arc::new(MemoryCredentialStore::new());
    save_credential_to(
        store.as_ref(),
        CredentialKey::WeiboCookie,
        "  _2A25keyring  ",
    )
    .expect("save keyring cookie");
    if std::env::var("WEIBO_COOKIE").is_err() {
        assert_eq!(
            resolve_weibo_cookie_with_store(store.as_ref())
                .unwrap()
                .as_deref(),
            Some("_2A25keyring")
        );
        let client = WeiboClient::builder()
            .app_home(dir.path())
            .credential_store(Arc::clone(&store))
            .build()
            .expect("build WeiboClient from credential store");
        assert!(client.has_personal_cookie());
    }
}

#[test]
fn normalize_weibo_cookie_retains_only_essential_cookies() {
    assert_eq!(normalize_weibo_cookie("").unwrap(), None);
    assert_eq!(normalize_weibo_cookie("   ").unwrap(), None);
    assert_eq!(normalize_weibo_cookie("WEIBO_COOKIE=\"\"").unwrap(), None);

    let full = "Cookie: SINAGLOBAL=1.2.3; wbpsess=sess_tok; subp=0033xyz; UOR=google; SUB=_2A25main==; ALF=1899999999; SCF=scf_tok; xsrf-token=csrf99; _s_tentry=direct; wb_view_log=1920x1080;";
    let normalized = normalize_weibo_cookie(full).unwrap().unwrap();
    assert_eq!(
        normalized.serialized,
        "SUB=_2A25main==; SUBP=0033xyz; XSRF-TOKEN=csrf99; WBPSESS=sess_tok; SCF=scf_tok; ALF=1899999999"
    );
    assert_eq!(
        normalized.kept_names,
        vec![
            "SUB".to_owned(),
            "SUBP".to_owned(),
            "XSRF-TOKEN".to_owned(),
            "WBPSESS".to_owned(),
            "SCF".to_owned(),
            "ALF".to_owned(),
        ]
    );
    assert_eq!(normalized.dropped_count, 4);
    assert!(!normalized.sso_auto_renew);
    assert!(
        !format!("{normalized:?}").contains("_2A25main"),
        "Debug output must not leak raw cookies"
    );

    // Migrating a pasted WEIBO_COOKIE=... assignment line works too.
    let from_assignment = normalize_weibo_cookie("WEIBO_COOKIE=_2A25bare_only")
        .unwrap()
        .unwrap();
    assert_eq!(from_assignment.serialized, "SUB=_2A25bare_only");
    assert_eq!(from_assignment.kept_names, vec!["SUB".to_owned()]);
    assert_eq!(from_assignment.dropped_count, 0);

    // Oversized essential cookies are rejected without leaking raw secret bytes.
    let huge = format!("SUB=_2A25SecretMarker{}", "a".repeat(3000));
    let err = normalize_weibo_cookie(&huge).expect_err("oversized cookie must fail");
    assert!(err.is_login_required());
    assert!(!err.to_string().contains("SecretMarker"));
}

#[test]
fn visitor_mode_mints_with_failover_caches_to_disk_and_reuses_cached_cookies() {
    let dir = tempdir().expect("tempdir");
    let dead_primary = MockHttpServer::from_queue(vec![MockResponse::status(502, "Bad Gateway")]);
    let secondary_gen = MockHttpServer::from_queue(vec![MockResponse::html(
        r#"window.visitor_gray_callback && visitor_gray_callback({"retcode":20000000,"msg":"succ","data":{"sub":"_2AkMinted1","subp":"0033Subp1","tid":"tid_1","new_tid":true}});"#,
    )]);
    let api_server = MockHttpServer::from_queue(vec![
        MockResponse::json(json!({
            "ok": 1,
            "data": {"list": [{"mid": "101", "pid": "pid_101", "type": "pic"}], "since_id": "0"}
        })),
        MockResponse::json(json!({
            "ok": 1,
            "data": {"list": [], "since_id": "0"}
        })),
    ]);

    let client = WeiboClient::builder()
        .app_home(dir.path())
        .weibo_cookie("")
        .base_urls(api_server.base_url(), api_server.base_url())
        .visitor_urls([
            format!("{}/visitor/genvisitor2", dead_primary.base_url()),
            format!("{}/visitor/genvisitor2", secondary_gen.base_url()),
        ])
        .build()
        .expect("mint visitor via secondary endpoint");

    assert_eq!(client.session_mode(), WeiboSessionMode::Visitor);
    assert!(client.is_visitor_mode());
    assert!(!client.has_personal_cookie());
    assert!(client.visitor_cache_path().is_file());

    let page = client.get_image_wall("123", None).expect("wall page");
    assert_eq!(page.items.len(), 1);

    let mint_reqs = secondary_gen.requests();
    assert_eq!(mint_reqs.len(), 1);
    assert_eq!(mint_reqs[0].method, "POST");
    assert!(mint_reqs[0].body.contains("cb=visitor_gray_callback"));
    assert!(mint_reqs[0].body.contains("from=weibo"));

    let api_reqs = api_server.requests();
    let sent_cookie = api_reqs[0].header("cookie").unwrap_or("");
    assert!(
        sent_cookie.contains("SUB=_2AkMinted1"),
        "cookie={sent_cookie}"
    );
    assert!(
        sent_cookie.contains("SUBP=0033Subp1"),
        "cookie={sent_cookie}"
    );

    // Second client against same app_home loads `.weibo_visitor_cache.json` with zero genvisitor2 calls.
    let unused_gen = MockHttpServer::from_queue(Vec::new());
    let cached_client = WeiboClient::builder()
        .app_home(dir.path())
        .weibo_cookie("")
        .base_urls(api_server.base_url(), api_server.base_url())
        .visitor_urls([format!("{}/visitor/genvisitor2", unused_gen.base_url())])
        .build()
        .expect("reuse cached visitor cookies");
    let page2 = cached_client
        .get_image_wall("123", None)
        .expect("cached wall page");
    assert_eq!(page2.items, Vec::<ImageWallItem>::new());
    assert_eq!(unused_gen.requests().len(), 0);
}

#[test]
fn visitor_mode_remints_once_on_expired_cache_and_degrades_locked_items_without_spamming() {
    let dir = tempdir().expect("tempdir");
    let now = 4_000_000_000.0; // far in the future so initial cache is considered unexpired locally
    save_visitor_cache(
        &resolve_visitor_cache_path(dir.path()),
        &VisitorCookieCache {
            sub: "_2AkStaleCached".to_owned(),
            subp: "0033Stale".to_owned(),
            tid: "tid_old".to_owned(),
            minted_at: 1_700_000_000.0,
            expires_at: now,
        },
    )
    .expect("seed cache");

    let gen_server = MockHttpServer::from_queue(vec![MockResponse::html(
        r#"visitor_gray_callback({"retcode":20000000,"data":{"sub":"_2AkFresh2","subp":"0033Fresh2","tid":"tid_2"}});"#,
    )]);
    let api_server = MockHttpServer::from_queue(vec![
        // 1. Stale cached cookie gets ok=-100 -> triggers 1 genvisitor2 refresh + retry
        MockResponse::json(json!({"ok": -100, "url": "https://weibo.com/login.php"})),
        // 2. Retry with _2AkFresh2 succeeds!
        MockResponse::json(
            json!({"ok": 1, "idstr": "501", "mblogid": "m501", "text": "Public post"}),
        ),
        // 3. Immediately following locked post returns ok=-100; within cooldown, degrades to VisitorRestricted without re-minting!
        MockResponse::json(json!({"ok": -100, "msg": "请先登录"})),
        // 4. Locked UID wall returns HTTP 403; within cooldown, degrades to VisitorRestricted without re-minting!
        MockResponse::status(403, "Forbidden"),
    ]);

    let client = WeiboClient::builder()
        .app_home(dir.path())
        .weibo_cookie("")
        .visitor_remint_cooldown(Duration::from_secs(300))
        .base_urls(api_server.base_url(), api_server.base_url())
        .visitor_urls([format!("{}/visitor/genvisitor2", gen_server.base_url())])
        .build()
        .expect("build client from seeded cache");

    let post = client
        .get_post_detail("m501")
        .expect("recovered after 1 visitor re-mint");
    assert_eq!(post.id, "501");
    assert_eq!(gen_server.requests().len(), 1);

    let api_reqs = api_server.requests();
    assert!(
        api_reqs[0]
            .header("cookie")
            .unwrap_or("")
            .contains("SUB=_2AkStaleCached")
    );
    assert!(
        api_reqs[1]
            .header("cookie")
            .unwrap_or("")
            .contains("SUB=_2AkFresh2")
    );

    // Locked post degrades to VisitorRestricted without a second genvisitor2 call
    let err_post = client
        .get_post_detail("locked_post")
        .expect_err("locked post");
    assert!(err_post.is_visitor_restricted());
    assert!(!err_post.to_string().contains("may have expired"));
    assert!(!err_post.is_login_required());
    assert!(err_post.is_permanent_post_error());
    assert_eq!(gen_server.requests().len(), 1);

    // Locked wall degrades to VisitorRestricted without a second genvisitor2 call
    let err_wall = client
        .get_image_wall("locked_uid", None)
        .expect_err("locked wall");
    assert!(err_wall.is_visitor_restricted());
    assert!(!err_wall.is_login_required());
    assert!(err_wall.is_permanent_wall_error());
    assert_eq!(gen_server.requests().len(), 1);
}

#[test]
fn personal_weibo_cookie_sends_sub_and_propagates_fatal_login_required() {
    let dir = tempdir().expect("tempdir");
    let unused_gen = MockHttpServer::from_queue(Vec::new());
    let api_server = MockHttpServer::from_queue(vec![
        MockResponse::json(json!({
            "ok": 1,
            "data": {"user": {"idstr": "77", "screen_name": "LoggedUser", "following": true}}
        })),
        MockResponse::json(json!({"ok": -100, "url": "https://weibo.com/login.php"})),
        MockResponse::status(503, "Service Unavailable"),
        MockResponse::json(json!({"ok": 1, "data": {"list": []}})),
        MockResponse::json(json!({"ok": 1, "groups": []})),
    ]);

    let client = WeiboClient::builder()
        .app_home(dir.path())
        .weibo_cookie("_2A25PersonalSub")
        .base_urls(api_server.base_url(), api_server.base_url())
        .visitor_urls([format!("{}/visitor/genvisitor2", unused_gen.base_url())])
        .build()
        .expect("build personal cookie client");

    assert_eq!(client.session_mode(), WeiboSessionMode::PersonalCookie);
    assert!(client.has_personal_cookie());
    assert!(!client.is_visitor_mode());

    let user = client.get_user_by_uid("77").expect("uid 77");
    assert_eq!(user.screen_name, "LoggedUser");
    assert!(
        api_server.requests()[0]
            .header("cookie")
            .unwrap_or("")
            .contains("SUB=_2A25PersonalSub")
    );

    // Expired WEIBO_COOKIE raises fatal LoginRequired instead of silently downgrading to Visitor
    let err = client
        .get_image_wall("77", None)
        .expect_err("expired personal cookie must fail");
    assert!(err.is_login_required());
    assert!(!err.is_visitor_restricted());
    let message = err.to_string();
    assert!(message.contains("WEIBO_COOKIE may have expired"));
    assert!(message.contains("copy a fresh cookie"));
    assert!(!message.contains("_2A25PersonalSub"));
    let login = CredentialKey::WeiboCookie.login_id("_2A25PersonalSub");
    assert!(login.is_rejected());
    assert!(client.get_feed_groups().is_err());
    client.get_image_wall("77", None).unwrap();
    assert!(
        login.is_rejected(),
        "A public wall cannot confirm a personal login"
    );
    client.get_feed_groups().unwrap();
    assert!(!login.is_rejected());
    assert_eq!(api_server.requests().len(), 5);
    assert_eq!(unused_gen.requests().len(), 0);
}

#[test]
fn loss_of_a_keyring_sub_stops_the_active_client_before_the_next_request() {
    use w2g_core::credentials::{CredentialSource, ResolvedCredential};

    let api = MockHttpServer::from_queue(Vec::new());
    let client = WeiboClient::builder()
        .credential_store(Arc::new(MemoryCredentialStore::new()))
        .resolved_weibo_cookie(ResolvedCredential {
            source: CredentialSource::Keyring,
            value: Some("SUB=synthetic".to_owned()),
        })
        .base_urls(api.base_url(), api.base_url())
        .build()
        .unwrap();
    client
        .cookie_jar()
        .set_cookie(cookie("SUB", "old", ".weibo.com", Some(1.0)));
    let err = client.get_feed_groups().unwrap_err();
    assert!(err.is_login_required());
    assert!(
        CredentialKey::WeiboCookie
            .login_id("synthetic")
            .is_rejected()
    );
    assert!(err.to_string().contains("copy a fresh cookie"));
    assert!(api.requests().is_empty());
}

#[test]
fn get_image_wall_normalizes_cursor_and_rejects_non_advancing_or_malformed() {
    let server = MockHttpServer::from_queue(vec![
        MockResponse::json(json!({
            "ok": 1,
            "data": {"list": [{"mid": "101", "pid": "pid_101", "type": "pic"}], "since_id": "cur_2"}
        })),
        MockResponse::json(json!({
            "ok": 1,
            "data": {"list": [], "since_id": "0"}
        })),
        MockResponse::json(json!({
            "ok": 1,
            "data": {"list": [{"mid": "102", "type": "pic"}], "since_id": "cur_2"}
        })),
        MockResponse::json(json!({"ok": 0, "msg": "denied"})),
        MockResponse::json(json!({"ok": -100, "url": "https://weibo.com/login.php"})),
        MockResponse::json(json!({"ok": 1})),
        MockResponse::json(json!({"ok": 1, "data": "not-a-dict"})),
        MockResponse::json(json!({"ok": 1, "data": {"list": "not-a-list"}})),
    ]);

    let client = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(server.base_url(), server.base_url())
        .build()
        .expect("build client");

    // Page 1: None/0/"0"/"" normalize to sinceid=0 on request, returns cur_2
    let page1 = client.get_image_wall("123", Some("")).expect("page 1");
    assert_eq!(
        page1.items,
        vec![ImageWallItem {
            post_id: "101".to_owned(),
            pid_hint: Some("pid_101".to_owned()),
        }]
    );
    assert_eq!(page1.next_cursor.as_deref(), Some("cur_2"));

    // Page 2: terminal "0" normalizes to None
    let page2 = client.get_image_wall("123", Some("cur_2")).expect("page 2");
    assert_eq!(page2.items, Vec::<ImageWallItem>::new());
    assert_eq!(page2.next_cursor, None);

    // Page 3: non-advancing cursor -> error
    let err_non_adv = client
        .get_image_wall("123", Some("cur_2"))
        .expect_err("non-advancing cursor");
    assert!(matches!(err_non_adv, WeiboError::Network { .. }));
    assert!(err_non_adv.to_string().contains("did not advance"));

    // Malformed payloads & ok=-100
    assert!(matches!(
        client.get_image_wall("123", None).unwrap_err(),
        WeiboError::Network { .. }
    ));
    assert!(matches!(
        client.get_image_wall("123", None).unwrap_err(),
        WeiboError::LoginRequired { .. }
    ));
    for _ in 0..3 {
        assert!(matches!(
            client.get_image_wall("123", None).unwrap_err(),
            WeiboError::Network { .. }
        ));
    }

    let reqs = server.requests();
    assert_eq!(reqs[0].header("user-agent"), Some(DESKTOP_USER_AGENT));
    assert_eq!(reqs[0].header("referer"), Some("https://weibo.com/u/123"));
    assert_eq!(
        reqs[0].query_pairs().get("sinceid").map(String::as_str),
        Some("0")
    );
    assert_eq!(
        reqs[1].query_pairs().get("sinceid").map(String::as_str),
        Some("cur_2")
    );
}

#[test]
fn get_image_wall_attaches_clamped_retry_after_and_401_403_login_required() {
    let server = MockHttpServer::from_queue(vec![
        MockResponse::status(429, "Too Many Requests").with_header("Retry-After", "45"),
        MockResponse::status(429, "Too Many Requests").with_header("Retry-After", "9999"),
        MockResponse::status(401, "Unauthorized"),
        MockResponse::status(403, "Forbidden"),
    ]);

    let client = WeiboClient::builder()
        .load_cookies(false)
        .throttle_cooldown(Duration::ZERO, Duration::ZERO)
        .base_urls(server.base_url(), server.base_url())
        .build()
        .expect("build client");

    let err45 = client.get_image_wall("123", None).unwrap_err();
    assert_eq!(err45.retry_after(), Some(45.0));
    assert_eq!(err45.status_code(), Some(429));
    assert_eq!(RetryErrorInfo::retry_after(&err45), Some(45.0));
    assert_eq!(RetryErrorInfo::http_status(&err45), Some(429));

    let err_clamped = client.get_image_wall("123", None).unwrap_err();
    assert_eq!(err_clamped.retry_after(), Some(120.0));

    assert!(matches!(
        client.get_image_wall("123", None).unwrap_err(),
        WeiboError::LoginRequired { .. }
    ));
    assert!(matches!(
        client.get_image_wall("123", None).unwrap_err(),
        WeiboError::LoginRequired { .. }
    ));
}

#[test]
fn get_post_detail_errors_and_valid_caption_with_visitor_text() {
    let server = MockHttpServer::from_queue(vec![
        MockResponse::status(404, "Not Found"),
        MockResponse::html("<title>Sina Visitor System</title>"),
        MockResponse::json(json!({"ok": -100})),
        MockResponse::status(401, "Unauthorized"),
        MockResponse::status(403, "Forbidden"),
        MockResponse::json(json!({"ok": 0, "message": "该微博不存在", "error_code": 20101})),
        MockResponse::json(json!({"ok": 0, "message": "not logged in"})),
        MockResponse::json(json!({"ok": 0, "url": "https://passport.weibo.com/visitor/visitor"})),
        MockResponse::json(json!({
            "ok": 1,
            "idstr": "500",
            "mblogid": "cap500",
            "text": "Read https://passport.weibo.com and Sina Visitor System notes"
        })),
    ]);

    let client = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(server.base_url(), server.base_url())
        .build()
        .expect("build client");

    let err_404 = client.get_post_detail("missing").unwrap_err();
    assert!(err_404.is_permanent_post_error());

    for _ in 0..4 {
        let err = client.get_post_detail("any").unwrap_err();
        assert!(err.is_login_required());
    }

    let err_deleted = client.get_post_detail("gone").unwrap_err();
    assert!(matches!(err_deleted, WeiboError::Parse { .. }));
    assert!(err_deleted.is_permanent_post_error());
    assert!(!err_deleted.is_login_required());

    assert!(
        client
            .get_post_detail("any")
            .unwrap_err()
            .is_login_required()
    );
    assert!(
        client
            .get_post_detail("any")
            .unwrap_err()
            .is_login_required()
    );

    let post = client
        .get_post_detail("cap500")
        .expect("valid caption post");
    assert_eq!(post.id, "500");
    assert!(post.text.contains("passport.weibo.com"));
}

#[test]
fn get_post_detail_classifies_permanent_and_transient_ok_zero() {
    let server = MockHttpServer::from_queue(vec![
        // Explicit deleted/missing/inaccessible indicators are permanent.
        MockResponse::json(json!({"ok": 0, "message": "该微博不存在", "error_code": 20101})),
        MockResponse::json(json!({"ok": 0, "error_code": 20112})),
        MockResponse::json(json!({"ok": 0, "error_code": "20120"})),
        MockResponse::json(json!({"ok": 0, "message": "该微博已删除"})),
        MockResponse::json(json!({"ok": 0, "msg": "该微博不存在"})),
        MockResponse::json(json!({"ok": 0, "message": "此内容不可见"})),
        MockResponse::json(json!({"ok": 0, "message": "无权查看"})),
        MockResponse::json(json!({"ok": 0, "message": "Post deleted"})),
        MockResponse::json(json!({"ok": 0, "message": "post does not exist"})),
        // Generic/transient failures are retryable.
        MockResponse::json(json!({"ok": 0, "message": "系统繁忙，请稍后再试"})),
        MockResponse::json(json!({"ok": 0, "message": "请求过于频繁", "error_code": 20003})),
        MockResponse::json(json!({"ok": 0, "message": "删除失败，请重试"})),
        MockResponse::json(json!({"ok": 0})),
    ]);

    let client = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(server.base_url(), server.base_url())
        .build()
        .expect("build client");

    for index in 0..9 {
        let err = client.get_post_detail("gone").expect_err("permanent");
        assert!(
            matches!(err, WeiboError::Parse { .. }),
            "case {index}: err={err:?}"
        );
        assert!(err.is_permanent_post_error());
    }
    for _ in 0..4 {
        let err = client.get_post_detail("busy").expect_err("transient");
        assert!(matches!(err, WeiboError::Network { .. }), "err={err:?}");
        assert!(!err.is_permanent_post_error());
    }
}

#[test]
fn user_lookup_and_search_merge_and_org_only() {
    let html_doc = r#"
        <div class="card card-user-b">
            <div class="info">
                <div><a href="//weibo.com/u/9" class="name">IgnoredDup</a></div>
                <p><span class="s-nobr">粉丝：1</span></p>
            </div>
            <div class="btn"></div>
        </div>
        <div class="card card-user-b">
            <div class="info">
                <div><a href="//weibo.com/u/10" class="name">十</a></div>
                <p><span class="s-nobr">粉丝：500</span></p>
            </div>
            <div class="btn"></div>
        </div>
    "#;
    let org_html = r#"
        <div class="card card-user-b">
            <div class="avator"><a href="//weibo.com/u/1000000001">
                <span title="微博官方认证" class="woo-icon-wrap"><svg class="woo-icon--vblue"></svg></span></a></div>
            <div class="info">
                <div><a href="//weibo.com/u/1000000001" class="name">示例艺人的小板报</a></div>
                <p>示例艺人工作室官方微博</p>
                <p><span class="s-nobr">粉丝：74.5万</span></p>
            </div>
            <div class="btn"></div>
        </div>
    "#;

    let server = MockHttpServer::from_queue(vec![
        MockResponse::json(json!({
            "ok": 1,
            "data": {"user": {"idstr": "77", "id": 77, "screen_name": "Star", "following": true}}
        })),
        MockResponse::json(json!({"user": {}, "message": "用户不存在", "abnormal": true, "ok": 1})),
        MockResponse::json(json!({"ok": 0})),
        MockResponse::json(json!({
            "ok": 1,
            "data": {"users": [{"idstr": "9", "screen_name": "九 🌸", "followers_count": 900}]}
        })),
        MockResponse::html(html_doc),
        // Visitor HTML triggers LoginRequired even when side_users is non-empty
        MockResponse::json(
            json!({"ok": 1, "data": {"users": [{"idstr": "9", "screen_name": "九"}]}}),
        ),
        MockResponse::html("<title>Sina Visitor System</title>"),
        // Transient HTML 500 falls back to non-empty side_users
        MockResponse::json(
            json!({"ok": 1, "data": {"users": [{"idstr": "9", "screen_name": "九"}]}}),
        ),
        MockResponse::status(500, "Internal Server Error"),
        // Transient HTML 500 fails when side_users is empty
        MockResponse::json(json!({"ok": 1, "data": {"users": []}})),
        MockResponse::status(500, "Internal Server Error"),
        // org_only=true
        MockResponse::html(org_html),
    ]);

    let client = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(server.base_url(), server.base_url())
        .build()
        .expect("build client");

    let user = client.get_user_by_uid("77").expect("uid 77");
    assert_eq!(user.id, "77");
    assert!(user.following);

    assert!(matches!(
        client.get_user_by_uid("999").unwrap_err(),
        WeiboError::UserNotFound { .. }
    ));
    // Bare {"ok": 0} carries no not-found indicator, so it stays retryable.
    assert!(matches!(
        client.get_user_by_uid("999").unwrap_err(),
        WeiboError::Network { .. }
    ));

    let merged = client
        .search_users("a&t=1 九", false)
        .expect("merged search");
    assert_eq!(
        merged
            .iter()
            .map(|u| (u.id.as_str(), u.screen_name.as_str(), u.followers_count))
            .collect::<Vec<_>>(),
        vec![("9", "九 🌸", 900), ("10", "十", 500)]
    );

    assert!(matches!(
        client.search_users("九", false).unwrap_err(),
        WeiboError::LoginRequired { .. }
    ));

    let fallback = client
        .search_users("九", false)
        .expect("fallback to side_users");
    assert_eq!(fallback.len(), 1);
    assert_eq!(fallback[0].id, "9");

    assert!(matches!(
        client.search_users("九", false).unwrap_err(),
        WeiboError::Network { .. }
    ));

    let org_users = client
        .search_users("示例艺人", true)
        .expect("org_only search");
    assert_eq!(
        org_users,
        vec![User {
            id: "1000000001".to_owned(),
            screen_name: "示例艺人的小板报".to_owned(),
            followers_count: 745_000,
            following: false,
            verification: VerificationKind::Org,
            verified_reason: "示例艺人工作室官方微博".to_owned(),
            description: String::new(),
        }]
    );

    let reqs = server.requests();
    let org_req = reqs.last().expect("org req");
    assert_eq!(org_req.path, "/user");
    assert_eq!(
        org_req.query_pairs().get("auth").map(String::as_str),
        Some("org_vip")
    );
    assert_eq!(
        org_req.query_pairs().get("Refer").map(String::as_str),
        Some("weibo_user")
    );
}

#[test]
fn get_user_by_uid_classifies_permanent_and_transient_ok_zero() {
    let server = MockHttpServer::from_queue(vec![
        // Explicit not-found indicators stay permanent.
        MockResponse::json(json!({"ok": 0, "message": "用户不存在"})),
        MockResponse::json(json!({"ok": 0, "error_code": 20101})),
        MockResponse::json(json!({"ok": 1, "data": {"user": {}}})),
        MockResponse::json(json!({"ok": 1, "data": {}})),
        MockResponse::json(json!({"ok": 1, "data": {"user": {"idstr": "9"}}, "abnormal": true})),
        // Generic/transient failures are retryable.
        MockResponse::json(json!({"ok": 0, "message": "系统繁忙，请稍后再试"})),
        MockResponse::json(json!({"ok": 0, "message": "rate limit exceeded"})),
        MockResponse::json(json!({"ok": 0})),
    ]);

    let client = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(server.base_url(), server.base_url())
        .build()
        .expect("build client");

    for _ in 0..5 {
        let err = client.get_user_by_uid("999").expect_err("permanent");
        assert!(
            matches!(err, WeiboError::UserNotFound { .. }),
            "err={err:?}"
        );
    }
    for _ in 0..3 {
        let err = client.get_user_by_uid("999").expect_err("transient");
        assert!(matches!(err, WeiboError::Network { .. }), "err={err:?}");
    }
}

#[test]
fn search_users_falls_back_to_html_when_side_search_errors() {
    let html_doc = r#"
        <div class="card card-user-b">
            <div class="info">
                <div><a href="//weibo.com/u/10" class="name">十</a></div>
                <p><span class="s-nobr">粉丝：500</span></p>
            </div>
            <div class="btn"></div>
        </div>
    "#;
    let server = MockHttpServer::from_queue(vec![
        MockResponse::status(500, "Internal Server Error"),
        MockResponse::html(html_doc),
    ]);
    let client = WeiboClient::builder()
        .load_cookies(false)
        .base_urls(server.base_url(), server.base_url())
        .build()
        .expect("build client");

    let users = client.search_users("十", false).expect("html fallback");
    assert_eq!(users.len(), 1);
    assert_eq!(users[0].id, "10");
}

#[test]
fn client_includes_timeout_cause_in_network_error() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let addr = listener.local_addr().expect("local addr");
    let handle = std::thread::spawn(move || {
        if let Ok((_stream, _)) = listener.accept() {
            std::thread::sleep(Duration::from_millis(250));
        }
    });

    let base = format!("http://{addr}");
    let client = WeiboClient::builder()
        .load_cookies(false)
        .request_timeout(Duration::from_millis(80))
        .connect_timeout(Duration::from_millis(50))
        .base_urls(&base, &base)
        .build()
        .expect("build client");

    let err = client.get_user_by_uid("1").expect_err("must time out");
    let _ = handle.join();
    assert!(matches!(
        err,
        WeiboError::Network {
            status_code: None,
            ..
        }
    ));
    assert!(err.is_transport_error());
    assert!(std::error::Error::source(&err).is_some());
    let msg = err.to_string().to_ascii_lowercase();
    assert!(msg.contains("request failed:"), "msg={msg}");
    assert!(msg.contains("timed out"), "msg={msg}");
}

#[test]
fn visitor_search_users_degrades_single_gated_leg_and_concurrent_cache_saves_succeed() {
    let dir = tempdir().expect("tempdir");
    let cache_path = resolve_visitor_cache_path(dir.path());
    let now = 4_000_000_000.0;

    // Hammer `save_visitor_cache` concurrently across 6 threads on Windows NTFS.
    std::thread::scope(|s| {
        for idx in 0..6_u32 {
            let p = cache_path.clone();
            s.spawn(move || {
                for iter in 0..5_u32 {
                    save_visitor_cache(
                        &p,
                        &VisitorCookieCache {
                            sub: format!("_2AkConcurrent_{idx}_{iter}"),
                            subp: "0033Conc".to_owned(),
                            tid: "tid_c".to_owned(),
                            minted_at: 1_700_000_000.0,
                            expires_at: now,
                        },
                    )
                    .expect("concurrent visitor cache persist");
                }
            });
        }
    });
    assert!(load_visitor_cache_at(&cache_path, 1_800_000_000.0).is_some());
    let lingering_tmps: Vec<_> = std::fs::read_dir(dir.path())
        .expect("read_dir")
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(lingering_tmps.is_empty(), "lingering={lingering_tmps:?}");

    // Seed Visitor client right after initial mint (within cooldown) and verify search_users:
    // 1) side/search gated (ok=-100 -> VisitorRestricted) + s.weibo.com HTML succeeds -> returns HTML user
    // 2) side/search succeeds + s.weibo.com HTML gated (Sina Visitor System) -> returns side user
    let html_user = r#"
        <div class="card card-user-b">
            <div class="info"><div><a href="//weibo.com/u/801" class="name">HtmlArtist</a></div></div>
            <div class="btn"></div>
        </div>
    "#;
    let gen_server = MockHttpServer::from_queue(vec![MockResponse::html(
        r#"visitor_gray_callback({"retcode":20000000,"data":{"sub":"_2AkSearch","subp":"0033S"}});"#,
    )]);
    let dir2 = tempdir().expect("tempdir2");
    let api_server = MockHttpServer::from_queue(vec![
        MockResponse::json(json!({"ok": -100, "msg": "未登录"})),
        MockResponse::html(html_user),
        MockResponse::json(json!({
            "ok": 1,
            "data": {"users": [{"idstr": "802", "screen_name": "SideArtist", "followers_count": 100}]}
        })),
        MockResponse::html("<html><title>Sina Visitor System</title></html>"),
    ]);
    let client = WeiboClient::builder()
        .app_home(dir2.path())
        .weibo_cookie("")
        .base_urls(api_server.base_url(), api_server.base_url())
        .visitor_urls([format!("{}/visitor/genvisitor2", gen_server.base_url())])
        .build()
        .expect("visitor client");

    let leg1 = client.search_users("HtmlArtist", false).expect("leg1");
    assert_eq!(leg1.len(), 1);
    assert_eq!(leg1[0].id, "801");

    let leg2 = client.search_users("SideArtist", false).expect("leg2");
    assert_eq!(leg2.len(), 1);
    assert_eq!(leg2[0].id, "802");

    // Also verify non-ASCII secondary cookies never poison outgoing Cookie headers in PersonalCookie mode.
    let cookie_echo = MockHttpServer::from_queue(vec![MockResponse::json(
        json!({"ok": 1, "data": {"user": {"idstr": "99", "screen_name": "U99"}}}),
    )]);
    let personal = WeiboClient::builder()
        .app_home(dir2.path())
        .weibo_cookie("SUB=_2A25GoodSub; UOR=a,b; BAD_UTF8=中文")
        .base_urls(cookie_echo.base_url(), cookie_echo.base_url())
        .build()
        .expect("personal client with secondary UTF-8 cookie");
    let _ = personal.get_user_by_uid("99").expect("u99");
    let echo_reqs = cookie_echo.requests();
    let hdr = echo_reqs[0].header("cookie").unwrap_or("");
    assert!(hdr.contains("SUB=_2A25GoodSub"), "hdr={hdr}");
    assert!(hdr.contains("UOR=a,b"), "hdr={hdr}");
}

#[test]
fn weibo_jar_keeps_imported_and_response_cookies_off_plain_http() {
    use reqwest::cookie::CookieStore as _;
    use reqwest::header::HeaderValue;
    use url::Url;
    use w2g_weibo::WeiboCookieJar;

    let jar = WeiboCookieJar::new();
    let https = Url::parse("https://weibo.com/").expect("HTTPS URL");
    let http = Url::parse("http://weibo.com/").expect("HTTP URL");
    jar.set_cookie(cookie("imported", "example", ".weibo.com", None));
    let headers = [HeaderValue::from_static("received=example; Path=/")];
    jar.set_cookies(&mut headers.iter(), &https);

    assert!(jar.cookies(&http).is_none());
    let sent = jar.cookies(&https).expect("HTTPS cookies");
    let sent = sent.to_str().expect("ASCII header");
    assert!(sent.contains("imported=example"));
    assert!(sent.contains("received=example"));
}

#[test]
fn weibo_cookie_jar_handles_rfc6265_set_cookie_expiry_and_deterministic_xsrf_precedence() {
    use reqwest::cookie::CookieStore as _;
    use reqwest::header::HeaderValue;
    use url::Url;
    use w2g_weibo::WeiboCookieJar;

    let jar = WeiboCookieJar::new();
    let weibo_url = Url::parse("https://weibo.com/ajax/profile/info").expect("weibo url");
    let sub_url = Url::parse("https://s.weibo.com/user").expect("sub url");

    // RFC 6265 Set-Cookie parsing: domain suffix, Expires (RFC 2822 + hyphenated RFC 850), Secure/HttpOnly,
    // plus rejecting mismatched third-party Domain attributes.
    let headers = [
        HeaderValue::from_static(
            "SUB=_2A25FromHeader; Domain=.weibo.com; Path=/; Expires=Wed, 21 Oct 2037 07:28:00 GMT; Secure; HttpOnly",
        ),
        HeaderValue::from_static(
            "XSRF-TOKEN=shared_path; Domain=.weibo.com; Path=/ajax; Expires=Wed, 21-Oct-37 07:28:00 GMT",
        ),
        HeaderValue::from_static("EVIL=blocked; Domain=attacker.example; Path=/"),
    ];
    let mut iter = headers.iter();
    jar.set_cookies(&mut iter, &weibo_url);

    let snap = jar.snapshot();
    assert!(has_desktop_auth_cookie_at(&snap, 1_700_000_000.0));
    assert!(has_weibo_sub_cookie_at(&snap, 1_700_000_000.0));
    assert!(snap.iter().all(|c| c.name != "EVIL"));
    let sub_cookie = snap.iter().find(|c| c.name == "SUB").expect("SUB cookie");
    assert_eq!(sub_cookie.domain, ".weibo.com");
    assert!(sub_cookie.secure);
    assert!(sub_cookie.http_only);
    assert!(sub_cookie.expires.is_some_and(|exp| exp > 2_000_000_000.0));

    // Domain cookie `.weibo.com` is sent to `s.weibo.com` over HTTPS
    let sent_to_search = jar
        .cookies(&sub_url)
        .expect("cookies for s.weibo.com")
        .to_str()
        .expect("ascii")
        .to_owned();
    assert!(
        sent_to_search.contains("SUB=_2A25FromHeader"),
        "sent={sent_to_search}"
    );

    // Deterministic synthetic timestamps (`now` in 2023) work for `desktop_xsrf_token_at`:
    // Host-only `weibo.com` on `/` takes precedence over `.weibo.com` on `/ajax`,
    // and expires cleanly at `now_epoch >= exp`.
    let now = 1_700_000_000.0;
    jar.set_cookie(cookie(
        "XSRF-TOKEN",
        "host_synthetic",
        "weibo.com",
        Some(now + 60.0),
    ));
    assert_eq!(
        jar.desktop_xsrf_token_at("https://weibo.com", now)
            .as_deref(),
        Some("host_synthetic")
    );
    // Once `host_synthetic` expires at `now + 60`, falls back to `.weibo.com` (`shared_path`)
    assert_eq!(
        jar.desktop_xsrf_token_at("https://weibo.com", now + 60.0)
            .as_deref(),
        Some("shared_path")
    );

    // Loopback test host takes precedence over `weibo.com` when queried with loopback base URL
    let loopback_url = Url::parse("http://127.0.0.1:43210/").expect("loopback url");
    let loopback_hdr = [HeaderValue::from_static("XSRF-TOKEN=loopback_tok; Path=/")];
    let mut loopback_iter = loopback_hdr.iter();
    jar.set_cookies(&mut loopback_iter, &loopback_url);
    assert_eq!(
        jar.desktop_xsrf_token_at("http://127.0.0.1:43210", now)
            .as_deref(),
        Some("loopback_tok")
    );

    // `Max-Age=0` expires an existing cookie for both HTTP requests and `has_weibo_sub_cookie_at`
    let expire_hdr = [HeaderValue::from_static(
        "SUB=deleted; Domain=.weibo.com; Path=/; Max-Age=0",
    )];
    let mut expire_iter = expire_hdr.iter();
    jar.set_cookies(&mut expire_iter, &weibo_url);
    assert!(!has_weibo_sub_cookie_at(&jar.snapshot(), now));
    assert!(
        jar.cookies(&sub_url)
            .is_none_or(|v| !v.to_str().unwrap_or("").contains("SUB="))
    );

    // Deterministic XSRF ranking across multiple paths on the same domain: `/` beats `/ajax`,
    // and `Debug` output must never leak raw cookie values.
    let path_jar = WeiboCookieJar::new();
    let multi_hdr = [
        HeaderValue::from_static("SUB=_2A25SecretSubToken; Domain=.weibo.com; Path=/"),
        HeaderValue::from_static("XSRF-TOKEN=ajax_tok; Path=/ajax"),
        HeaderValue::from_static("XSRF-TOKEN=root_tok; Path=/"),
        HeaderValue::from_static("XSRF-TOKEN=z_tok; Path=/z"),
    ];
    let mut multi_iter = multi_hdr.iter();
    path_jar.set_cookies(&mut multi_iter, &weibo_url);
    assert_eq!(
        path_jar
            .desktop_xsrf_token_at("https://weibo.com", now)
            .as_deref(),
        Some("root_tok")
    );
    let debug_str = format!("{path_jar:?}");
    assert!(debug_str.contains("WeiboCookieJar"), "debug={debug_str}");
    assert!(!debug_str.contains("_2A25SecretSubToken"));
    assert!(!debug_str.contains("root_tok"));
    assert!(!debug_str.contains("ajax_tok"));
}

#[test]
fn api_throttle_cooldown_pauses_subsequent_calls_and_aborts_promptly_on_stop() {
    let server = MockHttpServer::from_queue(vec![
        MockResponse::status(418, "I'm a teapot"),
        MockResponse::json(json!({"ok": 1, "data": {"list": [], "since_id": "0"}})),
        MockResponse::status(418, "I'm a teapot"),
        MockResponse::json(json!({"ok": 1, "data": {"list": [], "since_id": "0"}})),
    ]);

    let stop = w2g_core::shutdown::StopEvent::new();
    let client = WeiboClient::builder()
        .load_cookies(false)
        .throttle_cooldown(Duration::from_millis(70), Duration::from_millis(140))
        .stop_event(stop.clone())
        .base_urls(server.base_url(), server.base_url())
        .build()
        .expect("build client");

    let first_err = client.get_image_wall("111", None).unwrap_err();
    assert_eq!(first_err.status_code(), Some(418));

    // A subsequent call to a different UID waits for the shared cooldown before hitting Weibo.
    let started = std::time::Instant::now();
    let page = client
        .get_image_wall("222", None)
        .expect("cooldown elapsed and recovered");
    assert_eq!(page.items.len(), 0);
    assert!(
        started.elapsed() >= Duration::from_millis(50),
        "expected shared cooldown delay, elapsed={:?}",
        started.elapsed()
    );

    // Another 418 starts a fresh cooldown; setting StopEvent aborts waiting calls immediately.
    let third_err = client.get_image_wall("333", None).unwrap_err();
    assert_eq!(third_err.status_code(), Some(418));
    stop.set();
    let abort_start = std::time::Instant::now();
    let aborted = client.get_image_wall("444", None).unwrap_err();
    assert!(aborted.is_aborted(), "expected Aborted, got {aborted:?}");
    assert!(aborted.is_permanent_wall_error());
    assert!(aborted.is_permanent_post_error());
    assert!(
        abort_start.elapsed() < Duration::from_millis(50),
        "stop should abort immediately, elapsed={:?}",
        abort_start.elapsed()
    );
    // The 4th queued response was never consumed because the aborted request did not hit HTTP.
    assert_eq!(server.requests().len(), 3);
}

fn sample_devtools_cookie_table() -> &'static str {
    concat!(
        "Name\tValue\tDomain\tPath\tExpires / Max-Age\tSize\tHttpOnly\tSecure\tSameSite\n",
        "ALF\t1900000001\t.weibo.com\t/\t2037-01-01T00:00:00.000Z\t10\t\t✓\tNone\n",
        "ALF\t1900000000\t.sina.com.cn\t/\t2037-01-01T00:00:00.000Z\t10\t\t✓\tNone\n",
        "SCF\tSyntheticWeiboScfToken.\t.weibo.com\t/\t2037-06-01T00:00:00.000Z\t23\t✓\t✓\tNone\n",
        "SCF\tSyntheticSinaScfToken.\t.sina.com.cn\t/\t2037-06-01T00:00:00.000Z\t22\t✓\t✓\tNone\n",
        "SINAGLOBAL\t1234567890.001\t.weibo.com\t/\t2037-06-01T00:00:00.000Z\t14\t\t\t\n",
        "SUB\t_2A25SyntheticWeiboSub\t.weibo.com\t/\t2037-12-01T00:00:00.000Z\t22\t✓\t✓\tNone\n",
        "SUB\t_2A25SyntheticSinaSub\t.sina.com.cn\t/\t2037-12-01T00:00:00.000Z\t21\t✓\t✓\tNone\n",
        "SUBP\t0033SyntheticWeiboSubp\t.weibo.com\t/\t2037-12-01T00:00:00.000Z\t22\t\t✓\tNone\n",
        "SUBP\t0033SyntheticSinaSubp\t.sina.com.cn\t/\t2037-12-08T00:00:00.000Z\t21\t\t✓\tNone\n",
        "UOR\t,,www.example.invalid\t.weibo.com\t/\t2037-08-01T00:00:00.000Z\t21\t\t\t\n",
        "EVIL\tignored\t.attacker.example\t/\t2037-08-01T00:00:00.000Z\t7\t\t✓\t\n",
        "WBPSESS\tSyntheticWbpsess==\tweibo.com\t/\t2037-02-01T00:00:00.000Z\t18\t✓\t✓\t\n",
        "XSRF-TOKEN\tSyntheticXsrf\tweibo.com\t/\tSession\t13\t\t✓\t\n",
    )
}

#[test]
fn normalize_weibo_cookie_parses_devtools_table_and_json_with_sina_sso() {
    use w2g_core::credentials::{CredentialSource, ResolvedCredential};
    use w2g_weibo::session::{has_sina_sso_renewal, personal_cookies};

    let norm = normalize_weibo_cookie(sample_devtools_cookie_table())
        .expect("parse DevTools table")
        .expect("non-empty normalized cookie");
    assert!(norm.sso_auto_renew);
    assert_eq!(
        norm.kept_names,
        vec![
            "SUB".to_owned(),
            "SUBP".to_owned(),
            "XSRF-TOKEN".to_owned(),
            "WBPSESS".to_owned(),
            "SCF".to_owned(),
            "ALF".to_owned(),
        ]
    );
    assert_eq!(norm.dropped_count, 3);
    assert!(norm.serialized.starts_with('['));
    assert!(!format!("{norm:?}").contains("SyntheticWeiboSub"));
    assert!(!format!("{norm:?}").contains("SyntheticSinaScf"));

    let resolved = ResolvedCredential {
        value: Some(norm.serialized.clone()),
        source: CredentialSource::Keyring,
    };
    let parsed = personal_cookies(&resolved).expect("round-trip stored JSON cookies");
    assert_eq!(parsed.len(), 10);
    assert!(has_sina_sso_renewal(&parsed));
    assert!(parsed.iter().any(|c| {
        c.name == "SUB" && c.domain == ".weibo.com" && c.http_only && c.expires.is_some()
    }));
    assert!(parsed.iter().any(|c| {
        c.name == "SCF" && c.domain == ".sina.com.cn" && c.http_only && c.expires.is_some()
    }));
    assert!(
        parsed
            .iter()
            .any(|c| { c.name == "XSRF-TOKEN" && c.domain == "weibo.com" && c.expires.is_none() })
    );

    // JSON array input also normalizes cleanly and drops non-essential entries.
    let from_json = normalize_weibo_cookie(&norm.serialized)
        .expect("parse JSON cookie array")
        .expect("non-empty JSON");
    assert!(from_json.sso_auto_renew);
    assert_eq!(from_json.kept_names, norm.kept_names);

    // Malformed TSV rows and expired weibo SUB without fresh login fail without leaking secrets.
    let bad_row = "SUB\t_2A25SecretBadRow\nSUBP\tval\t.weibo.com\t/";
    let bad_err = normalize_weibo_cookie(bad_row).expect_err("malformed TSV row");
    assert!(bad_err.is_login_required());
    assert!(!bad_err.to_string().contains("SecretBadRow"));

    let expired_tsv = "SUB\t_2A25ExpiredSecret\t.weibo.com\t/\t2000-01-01T00:00:00Z\t10\t✓\t✓\t";
    let exp_err = normalize_weibo_cookie(expired_tsv).expect_err("expired SUB must fail");
    assert!(matches!(
        exp_err,
        WeiboError::LoginRequired { expired: true, .. }
    ));
    assert!(!exp_err.to_string().contains("ExpiredSecret"));
}

fn sso_renewal_mock_servers(
    fresh_sub: &'static str,
    post_id: &'static str,
) -> (MockHttpServer, MockHttpServer) {
    let weibo_api = MockHttpServer::with_handler(move |req| match req.path.as_str() {
        "/ajax/feed/friendstimeline" => {
            let cookie_hdr = req.header("cookie").unwrap_or("");
            if cookie_hdr.contains(&format!("SUB={fresh_sub}")) {
                MockResponse::json(json!({
                    "ok": 1,
                    "max_id_str": "0",
                    "statuses": [{"idstr": post_id, "user": {"idstr": "42"}, "pic_num": 2}]
                }))
            } else {
                MockResponse::json(json!({
                    "ok": -100,
                    "url": "https://weibo.com/login.php"
                }))
            }
        }
        "/wbsso/login" => MockResponse::status(302, "Found")
            .with_header("Location", "/")
            .with_header(
                "Set-Cookie",
                format!("SUB={fresh_sub}; Path=/; Max-Age=31536000; HttpOnly"),
            )
            .with_header(
                "Set-Cookie",
                "SUBP=0033FreshWeiboSubp; Path=/; Max-Age=31536000",
            )
            .with_header("Set-Cookie", "ALF=1900001111; Path=/; Max-Age=2592000"),
        "/" => MockResponse::html(
            "<html><script>location.replace('https://evil.example/ignored');</script></html>",
        )
        .with_header("Set-Cookie", "XSRF-TOKEN=FreshXsrfAfterSso; Path=/")
        .with_header(
            "Set-Cookie",
            "WBPSESS=FreshWbpsessAfterSso; Path=/; Max-Age=86400; HttpOnly",
        ),
        _ => MockResponse::status(404, "Not Found"),
    });

    let weibo_base = weibo_api.base_url().to_owned();
    let sso_gateway = MockHttpServer::with_handler(move |req| {
        let cookie_hdr = req.header("cookie").unwrap_or("");
        assert!(
            cookie_hdr.contains("SCF=SyntheticSinaScfToken."),
            "SSO gateway must receive Sina SCF cookie, got: {cookie_hdr}"
        );
        let q = req.query_pairs();
        assert_eq!(q.get("gateway").map(String::as_str), Some("1"));
        assert_eq!(q.get("useticket").map(String::as_str), Some("1"));
        assert_eq!(q.get("returntype").map(String::as_str), Some("META"));
        let redirect = format!("{weibo_base}/wbsso/login?ticket=ST-synthetic&retcode=0");
        MockResponse::html(format!(
            r#"<html><script>location.replace("{redirect}");</script></html>"#
        ))
        .with_header(
            "Set-Cookie",
            "SUB=_2A25FreshSinaSub; Path=/; Max-Age=31536000; HttpOnly",
        )
        .with_header("Set-Cookie", "ALF=1900001110; Path=/; Max-Age=2592000")
    });
    (weibo_api, sso_gateway)
}

#[test]
fn personal_session_silently_renews_via_sina_sso_on_login_required_and_persists_to_keyring() {
    use w2g_core::credentials::{CredentialSource, ResolvedCredential};
    use w2g_weibo::session::personal_cookies;

    let norm = normalize_weibo_cookie(sample_devtools_cookie_table())
        .unwrap()
        .unwrap();
    let store: Arc<dyn w2g_core::credentials::CredentialStore> =
        Arc::new(MemoryCredentialStore::new());
    save_credential_to(store.as_ref(), CredentialKey::WeiboCookie, &norm.serialized).unwrap();

    let (weibo_api, sso_gateway) = sso_renewal_mock_servers("_2A25FreshRenewedSub", "9001");
    let client = WeiboClient::builder()
        .credential_store(Arc::clone(&store))
        .resolved_weibo_cookie(ResolvedCredential {
            value: Some(norm.serialized),
            source: CredentialSource::Keyring,
        })
        .base_urls(weibo_api.base_url(), weibo_api.base_url())
        .sso_login_url(format!("{}/sso/login.php", sso_gateway.base_url()))
        .sso_renew_cooldown(Duration::ZERO)
        .build()
        .expect("build personal client");

    let page = client
        .get_group_timeline("110001000000001", None, 20)
        .expect("timeline should recover transparently via silent Sina SSO renewal");
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].post_id, "9001");

    // Retried timeline request received the refreshed XSRF token and fresh SUB.
    let api_reqs = weibo_api.requests();
    let timeline_reqs: Vec<_> = api_reqs
        .iter()
        .filter(|r| r.path == "/ajax/feed/friendstimeline")
        .collect();
    assert_eq!(timeline_reqs.len(), 2);
    assert_eq!(
        timeline_reqs[1].header("x-xsrf-token"),
        Some("FreshXsrfAfterSso")
    );
    assert!(
        timeline_reqs[1]
            .header("cookie")
            .unwrap_or("")
            .contains("SUB=_2A25FreshRenewedSub")
    );
    assert_eq!(sso_gateway.requests().len(), 1);

    // Keyring persisted the renewed SUB and preserved the long-lived Sina SCF cookie.
    let updated_raw = store
        .get(CredentialKey::WeiboCookie)
        .unwrap()
        .expect("keyring entry present");
    let updated_cookies = personal_cookies(&ResolvedCredential {
        value: Some(updated_raw),
        source: CredentialSource::Keyring,
    })
    .expect("updated keyring parses");
    assert!(
        updated_cookies.iter().any(|c| c.name == "SUB"
            && c.domain == ".weibo.com"
            && c.value == "_2A25FreshRenewedSub")
    );
    assert!(updated_cookies.iter().any(|c| {
        c.name == "SCF" && c.domain == ".sina.com.cn" && c.value == "SyntheticSinaScfToken."
    }));
    assert!(
        !CredentialKey::WeiboCookie
            .login_id("_2A25FreshRenewedSub")
            .is_rejected()
    );
}

#[test]
fn personal_sso_renewal_degrades_cleanly_on_retcode_6102_and_honors_cooldown() {
    use w2g_core::credentials::{CredentialSource, ResolvedCredential};

    let norm = normalize_weibo_cookie(sample_devtools_cookie_table())
        .unwrap()
        .unwrap();
    let store: Arc<dyn w2g_core::credentials::CredentialStore> =
        Arc::new(MemoryCredentialStore::new());
    save_credential_to(store.as_ref(), CredentialKey::WeiboCookie, &norm.serialized).unwrap();

    let weibo_api = MockHttpServer::from_queue(vec![
        MockResponse::json(json!({"ok": -100, "url": "https://weibo.com/login.php"})),
        MockResponse::json(json!({"ok": -100, "url": "https://weibo.com/login.php"})),
    ]);
    let weibo_base = weibo_api.base_url().to_owned();
    let sso_gateway = MockHttpServer::with_handler(move |_req| {
        let failed_redirect = format!("{weibo_base}/?display=0&retcode=6102");
        MockResponse::html(format!(
            r#"<html><script>location.replace("{failed_redirect}");</script></html>"#
        ))
    });

    let client = WeiboClient::builder()
        .credential_store(Arc::clone(&store))
        .resolved_weibo_cookie(ResolvedCredential {
            value: Some(norm.serialized.clone()),
            source: CredentialSource::Keyring,
        })
        .base_urls(weibo_api.base_url(), weibo_api.base_url())
        .sso_login_url(format!("{}/sso/login.php", sso_gateway.base_url()))
        .sso_renew_cooldown(Duration::from_secs(300))
        .build()
        .expect("build client");

    let err1 = client
        .get_group_timeline("110001000000001", None, 20)
        .unwrap_err();
    assert!(err1.is_login_required());
    assert!(err1.to_string().contains("copy a fresh cookie"));
    assert_eq!(sso_gateway.requests().len(), 1);
    assert_eq!(
        store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
        Some(norm.serialized.as_str())
    );

    // Second failure within cooldown skips SSO gateway and fails fast.
    let err2 = client
        .get_group_timeline("110001000000001", None, 20)
        .unwrap_err();
    assert!(err2.is_login_required());
    assert_eq!(sso_gateway.requests().len(), 1);
}

#[test]
fn personal_sso_renewal_in_credential_file_mode_renews_in_memory_without_writing_store() {
    use w2g_core::credentials::{CredentialSource, ResolvedCredential};

    let norm = normalize_weibo_cookie(sample_devtools_cookie_table())
        .unwrap()
        .unwrap();
    let store: Arc<dyn w2g_core::credentials::CredentialStore> =
        Arc::new(MemoryCredentialStore::new());
    store
        .set(CredentialKey::WeiboCookie, &norm.serialized)
        .unwrap();

    let weibo_api = MockHttpServer::with_handler(|req| match req.path.as_str() {
        "/ajax/feed/friendstimeline" => {
            if req
                .header("cookie")
                .unwrap_or("")
                .contains("SUB=_2A25FileRenewedSub")
            {
                MockResponse::json(json!({
                    "ok": 1,
                    "max_id_str": "0",
                    "statuses": [{"idstr": "9002", "user": {"idstr": "43"}, "pic_num": 1}]
                }))
            } else {
                MockResponse::json(json!({"ok": -100, "url": "https://weibo.com/login.php"}))
            }
        }
        "/wbsso/login" => MockResponse::status(302, "Found")
            .with_header("Location", "/")
            .with_header(
                "Set-Cookie",
                "SUB=_2A25FileRenewedSub; Path=/; Max-Age=31536000; HttpOnly",
            ),
        "/" => MockResponse::html("<html>ok</html>"),
        _ => MockResponse::status(404, "Not Found"),
    });
    let weibo_base = weibo_api.base_url().to_owned();
    let sso_gateway = MockHttpServer::with_handler(move |_req| {
        let redirect = format!("{weibo_base}/wbsso/login?ticket=ST-file&retcode=0");
        MockResponse::html(format!(
            r#"<html><script>location.replace("{redirect}");</script></html>"#
        ))
    });

    let client = WeiboClient::builder()
        .credential_store(Arc::clone(&store))
        .resolved_weibo_cookie(ResolvedCredential {
            value: Some(norm.serialized.clone()),
            source: CredentialSource::CredentialFile,
        })
        .base_urls(weibo_api.base_url(), weibo_api.base_url())
        .sso_login_url(format!("{}/sso/login.php", sso_gateway.base_url()))
        .sso_renew_cooldown(Duration::ZERO)
        .build()
        .expect("build credential-file client");

    let page = client
        .get_group_timeline("110001000000001", None, 20)
        .expect("credential-file session recovers in memory");
    assert_eq!(page.items.len(), 1);
    // Read-only credential file backend must never receive write-back.
    assert_eq!(
        store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
        Some(norm.serialized.as_str())
    );
}

#[test]
fn personal_sso_transient_gateway_error_preserves_login_state_and_retries() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use w2g_core::credentials::{CredentialSource, ResolvedCredential};

    let tsv = concat!(
        "SUB\t_2A25TransientTestSub\t.weibo.com\t/\t2037-12-01T00:00:00.000Z\t21\t✓\t✓\n",
        "SCF\tTransientSinaScfToken\t.sina.com.cn\t/\t2037-06-01T00:00:00.000Z\t21\t✓\t✓\n",
    );
    let norm = normalize_weibo_cookie(tsv).unwrap().unwrap();
    let store: Arc<dyn w2g_core::credentials::CredentialStore> =
        Arc::new(MemoryCredentialStore::new());
    save_credential_to(store.as_ref(), CredentialKey::WeiboCookie, &norm.serialized).unwrap();

    let (weibo_api, _) = sso_renewal_mock_servers("_2A25AfterTransientSub", "9003");
    let weibo_base = weibo_api.base_url().to_owned();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_ref = Arc::clone(&attempts);
    let sso_gateway = MockHttpServer::with_handler(move |_req| {
        if attempts_ref.fetch_add(1, Ordering::SeqCst) == 0 {
            MockResponse::status(502, "Bad Gateway")
        } else {
            let redirect = format!("{weibo_base}/wbsso/login?ticket=ST-retry&retcode=0");
            MockResponse::html(format!(
                r#"<html><script>location.replace("{redirect}");</script></html>"#
            ))
        }
    });

    let client = WeiboClient::builder()
        .credential_store(Arc::clone(&store))
        .resolved_weibo_cookie(ResolvedCredential {
            value: Some(norm.serialized),
            source: CredentialSource::Keyring,
        })
        .base_urls(weibo_api.base_url(), weibo_api.base_url())
        .sso_login_url(format!("{}/sso/login.php", sso_gateway.base_url()))
        .sso_renew_cooldown(Duration::from_secs(300))
        .build()
        .expect("build client");

    let err = client
        .get_group_timeline("110001000000001", None, 20)
        .unwrap_err();
    assert!(
        matches!(err, WeiboError::Network { .. }),
        "transient 502 from SSO must stay a retryable Network error, got: {err:?}"
    );
    assert!(
        !CredentialKey::WeiboCookie
            .login_id("_2A25TransientTestSub")
            .is_rejected(),
        "transient SSO network error must not mark the personal login rejected"
    );

    // Next attempt is not blocked by cooldown and recovers transparently.
    let page = client
        .get_group_timeline("110001000000001", None, 20)
        .expect("second attempt should retry SSO and succeed");
    assert_eq!(page.items[0].post_id, "9003");
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}

#[test]
fn credential_file_post_renewal_challenge_marks_backing_login_rejected() {
    use w2g_core::credentials::{CredentialSource, ResolvedCredential};

    let tsv = concat!(
        "SUB\t_2A25ReadOnlyRejectSub\t.weibo.com\t/\t2037-12-01T00:00:00.000Z\t22\t✓\t✓\n",
        "SCF\tReadOnlyRejectScf\t.sina.com.cn\t/\t2037-06-01T00:00:00.000Z\t17\t✓\t✓\n",
    );
    let weibo_api = MockHttpServer::with_handler(|req| match req.path.as_str() {
        "/ajax/feed/friendstimeline" => {
            MockResponse::json(json!({"ok": -100, "url": "https://weibo.com/login.php"}))
        }
        "/wbsso/login" => MockResponse::status(302, "Found")
            .with_header("Location", "/")
            .with_header(
                "Set-Cookie",
                "SUB=_2A25EphemeralStillBlocked; Path=/; Max-Age=31536000; HttpOnly",
            ),
        "/" => MockResponse::html("<html>ok</html>"),
        _ => MockResponse::status(404, "Not Found"),
    });
    let weibo_base = weibo_api.base_url().to_owned();
    let sso_gateway = MockHttpServer::with_handler(move |_req| {
        let redirect = format!("{weibo_base}/wbsso/login?ticket=ST-ro&retcode=0");
        MockResponse::html(format!(
            r#"<html><script>location.replace("{redirect}");</script></html>"#
        ))
    });

    let client = WeiboClient::builder()
        .resolved_weibo_cookie(ResolvedCredential {
            value: Some(tsv.to_owned()),
            source: CredentialSource::CredentialFile,
        })
        .base_urls(weibo_api.base_url(), weibo_api.base_url())
        .sso_login_url(format!("{}/sso/login.php", sso_gateway.base_url()))
        .sso_renew_cooldown(Duration::ZERO)
        .build()
        .expect("build credential-file client from DevTools TSV");

    let err = client
        .get_group_timeline("110001000000001", None, 20)
        .unwrap_err();
    assert!(err.is_login_required());
    assert!(
        CredentialKey::WeiboCookie
            .login_id("_2A25ReadOnlyRejectSub")
            .is_rejected(),
        "backing CredentialFile LoginId must be rejected when retry after SSO renewal still fails"
    );
}
