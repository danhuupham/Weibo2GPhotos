//! CLI formatting and stdio runner tests for `find-uid` and `weibo-follow`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::json;
use w2g_core::config::AlbumUidMap;
use w2g_weibo::find_uid::FIND_UID_PACE;
use w2g_weibo::{User, VerificationKind, WeiboClient, WeiboError};
use weibo2gphotos::cli::OutputFormat;
use weibo2gphotos::cli::weibo::{
    FindUidCliOptions, WeiboFollowCliOptions, display_width, format_user,
    render_find_uid_init_error, render_weibo_follow_init_error, resolve_post_limit,
    run_find_uid_cli, run_weibo_follow_cli,
};

struct MockResp {
    status: u16,
    content_type: &'static str,
    headers: Vec<(String, String)>,
    body: String,
}

impl MockResp {
    fn json(val: impl std::borrow::Borrow<serde_json::Value>) -> Self {
        Self {
            status: 200,
            content_type: "application/json; charset=utf-8",
            headers: Vec::new(),
            body: val.borrow().to_string(),
        }
    }

    fn html(body: &str) -> Self {
        Self {
            status: 200,
            content_type: "text/html; charset=utf-8",
            headers: Vec::new(),
            body: body.to_owned(),
        }
    }

    fn status(status: u16, body: &str) -> Self {
        Self {
            status,
            content_type: "text/plain; charset=utf-8",
            headers: Vec::new(),
            body: body.to_owned(),
        }
    }

    fn with_header(mut self, k: &str, v: &str) -> Self {
        self.headers.push((k.to_owned(), v.to_owned()));
        self
    }
}

struct MockServer {
    base_url: String,
    _handle: thread::JoinHandle<()>,
}

impl MockServer {
    fn start(responses: Vec<MockResp>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let queue = Arc::new(Mutex::new(responses));
        let handle = thread::spawn(move || {
            loop {
                let next_resp = {
                    let mut q = queue.lock().unwrap();
                    if q.is_empty() {
                        break;
                    }
                    q.remove(0)
                };
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut content_len = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':')
                        && k.eq_ignore_ascii_case("content-length")
                    {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                }
                if content_len > 0 {
                    let mut sink = vec![0u8; content_len];
                    let _ = reader.read_exact(&mut sink);
                }
                let mut head = format!(
                    "HTTP/1.1 {} OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    next_resp.status,
                    next_resp.content_type,
                    next_resp.body.len()
                );
                for (k, v) in next_resp.headers {
                    let _ = std::fmt::Write::write_fmt(&mut head, format_args!("{k}: {v}\r\n"));
                }
                head.push_str("\r\n");
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(next_resp.body.as_bytes());
                let _ = stream.flush();
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(200)));
                let mut drain = [0u8; 64];
                while let Ok(n) = stream.read(&mut drain) {
                    if n == 0 {
                        break;
                    }
                }
            }
        });
        Self {
            base_url: format!("http://127.0.0.1:{port}"),
            _handle: handle,
        }
    }
}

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

fn client_for(server: &MockServer) -> WeiboClient {
    WeiboClient::builder()
        .load_cookies(false)
        .base_urls(&server.base_url, &server.base_url)
        .build()
        .expect("client")
}

#[test]
fn format_user_aligns_cjk_names_collapses_newlines_and_shows_badges() {
    let empty_albums = AlbumUidMap::new();
    let cjk_line = format_user(
        &User {
            id: "123".into(),
            screen_name: "示例艺人".into(),
            followers_count: 1000,
            verified_reason: "Actor\nStudio".into(),
            description: "Line 1\n\nLine 2".into(),
            ..Default::default()
        },
        &empty_albums,
    );
    let zwj_line = format_user(
        &User {
            id: "789".into(),
            screen_name: "示例艺人\u{fe0f}\u{200d}".into(),
            followers_count: 1000,
            ..Default::default()
        },
        &empty_albums,
    );
    let ascii_line = format_user(
        &User {
            id: "456".into(),
            screen_name: "Artist".into(),
            followers_count: 1000,
            ..Default::default()
        },
        &empty_albums,
    );

    assert!(!cjk_line.contains('\n'));
    assert!(cjk_line.contains("Actor Studio"));
    assert!(cjk_line.contains("Line 1 Line 2"));

    let cjk_col = display_width(cjk_line.split("followers").next().unwrap());
    let zwj_col = display_width(zwj_line.split("followers").next().unwrap());
    let ascii_col = display_width(ascii_line.split("followers").next().unwrap());
    assert_eq!(cjk_col, zwj_col);
    assert_eq!(zwj_col, ascii_col);

    let albums = AlbumUidMap::from([("1".into(), "Sample Album".into())]);
    let org = format_user(
        &User {
            id: "1".into(),
            screen_name: "Studio".into(),
            followers_count: 100,
            verification: VerificationKind::Org,
            verified_reason: "Official".into(),
            ..Default::default()
        },
        &albums,
    );
    assert!(org.contains("[org] Official"));
    assert!(org.contains("[album: Sample Album]"));
}

#[test]
fn run_find_uid_cli_handles_visitor_restricted_without_aborting_remaining_targets() {
    let visitor_cb = r#"window.visitor_gray_callback && visitor_gray_callback({"retcode":20000000,"msg":"succ","data":{"sub":"_2AkVis","subp":"0033Vis"}});"#;
    let server = MockServer::start(vec![
        // Initial visitor mint (sets last_mint_at, so immediate ok:-100 skips redundant remint)
        MockResp::status(200, visitor_cb),
        // UID 111 is login-gated -> VisitorRestricted
        MockResp::json(json!({"ok": -100, "url": "https://weibo.com/login.php"})),
        // UID 222 succeeds in the same CLI invocation without early abort!
        MockResp::json(json!({
            "ok": 1,
            "data": {"user": {
                "idstr": "222",
                "screen_name": "PublicArtist",
                "followers_count": 1200
            }}
        })),
    ]);

    let dir = tempfile::TempDir::new().unwrap();
    let client = WeiboClient::builder()
        .app_home(dir.path())
        .weibo_cookie("")
        .visitor_urls([format!("{}/genvisitor2", server.base_url)])
        .base_urls(&server.base_url, &server.base_url)
        .build()
        .expect("visitor client");

    let opts = FindUidCliOptions {
        queries: Vec::new(),
        uids: vec!["111,222".into()],
        limit: 10,
        org_only: false,
        post_keywords: Vec::new(),
        post_limit: 10,
        format: Some(OutputFormat::Json),
    };
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_find_uid_cli(
        &client,
        &opts,
        &AlbumUidMap::new(),
        &mut out,
        &mut err,
        &mut |_| {},
    );
    assert_eq!(code, 1);
    let payload: serde_json::Value = serde_json::from_slice(&out).expect("valid json");
    assert_eq!(payload["uids"].as_array().unwrap().len(), 1);
    assert_eq!(payload["uids"][0]["uid"], "222");
    assert_eq!(payload["errors"][0]["target"], "111");
    let stderr_text = String::from_utf8(err).unwrap();
    assert!(stderr_text.contains("Configure WEIBO_COOKIE in Settings -> Accounts"));
}

#[test]
fn run_find_uid_cli_reports_html_retry_after_instead_of_a_visitor_login_hint() {
    for status in [429, 503] {
        let run = |format| -> serde_json::Value {
            let home = tempfile::tempdir().unwrap();
            let server = MockServer::start(vec![
                MockResp::html(
                    r#"visitor_gray_callback({"retcode":20000000,"data":{"sub":"_2AkVis","subp":"0033Vis"}});"#,
                ),
                MockResp::json(json!({"ok": -100})),
                MockResp::status(status, "Throttled").with_header("Retry-After", "30"),
            ]);
            let client = WeiboClient::builder()
                .app_home(home.path())
                .weibo_cookie("")
                .visitor_urls([format!("{}/genvisitor2", server.base_url)])
                .base_urls(&server.base_url, &server.base_url)
                .build()
                .unwrap();
            let opts = FindUidCliOptions {
                queries: vec!["Fixture".into()],
                format: Some(format),
                ..Default::default()
            };
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = run_find_uid_cli(
                &client,
                &opts,
                &AlbumUidMap::new(),
                &mut out,
                &mut err,
                &mut |_| panic!("retried a throttled search"),
            );
            assert_eq!(code, 1);
            assert!(err.is_empty(), "{}", String::from_utf8_lossy(&err));
            match format {
                OutputFormat::Json => serde_json::from_slice(&out).unwrap(),
                OutputFormat::Toon => {
                    toon_format::decode_strict(std::str::from_utf8(&out).unwrap()).unwrap()
                }
            }
        };
        let report = run(OutputFormat::Json);
        assert_eq!(report, run(OutputFormat::Toon));
        let message = report["errors"][0]["error"].as_str().unwrap();
        assert!(message.contains(&status.to_string()), "{message}");
        assert!(message.contains("Retry-After: 30s"), "{message}");
    }
}

#[test]
fn run_find_uid_cli_post_search_requires_uid_and_resolve_post_limit() {
    assert_eq!(resolve_post_limit(None), 200);
    assert_eq!(resolve_post_limit(Some(0)), 1);
    assert_eq!(resolve_post_limit(Some(50)), 50);
    assert_eq!(resolve_post_limit(Some(999_999)), 1000);

    let server = MockServer::start(vec![]);
    let client = client_for(&server);
    let opts = FindUidCliOptions {
        queries: Vec::new(),
        uids: Vec::new(),
        limit: 10,
        org_only: false,
        post_keywords: vec!["名字".into()],
        post_limit: 10,
        format: Some(OutputFormat::Json),
    };

    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_find_uid_cli(
        &client,
        &opts,
        &AlbumUidMap::new(),
        &mut out,
        &mut err,
        &mut |_| {},
    );
    assert_eq!(code, 1);
    let payload: serde_json::Value = serde_json::from_slice(&out).expect("valid json");
    assert_eq!(payload["errors"][0]["target"], "--search-posts");
    assert_eq!(
        payload["errors"][0]["error"],
        "--search-posts requires --uid"
    );
    assert_eq!(payload["post_searches"], json!([]));
}

#[test]
fn run_find_uid_cli_renders_json_text_and_login_hints() {
    let long_bio = "A".repeat(120);
    let server = MockServer::start(vec![
        MockResp::json(json!({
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
        MockResp::status(500, "Server Error"),
        MockResp::json(json!({
            "ok": 1,
            "data": {"users": [
                {"idstr": "333", "screen_name": "Artist Fans", "followers_count": 5000},
                {"idstr": "222", "screen_name": "Artist", "followers_count": 900, "description": long_bio}
            ]}
        })),
        MockResp::html("<html><body></body></html>"),
    ]);

    let client = client_for(&server);

    let opts = FindUidCliOptions {
        queries: vec!["Artist".into(), "Artist".into()],
        uids: vec!["111,999".into(), "111".into()],
        limit: 10,
        org_only: false,
        post_keywords: Vec::new(),
        post_limit: 10,
        format: Some(OutputFormat::Json),
    };

    let albums = AlbumUidMap::from([("111".into(), "Album One".into())]);
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut sleeps = Vec::new();
    let code = run_find_uid_cli(&client, &opts, &albums, &mut out, &mut err, &mut |d| {
        sleeps.push(d);
    });

    assert_eq!(code, 1);
    assert_eq!(sleeps, vec![FIND_UID_PACE, FIND_UID_PACE]);
    let payload: serde_json::Value = serde_json::from_slice(&out).expect("valid json");
    assert_eq!(payload["uids"][0]["uid"], "111");
    assert_eq!(payload["uids"][0]["verification"], "personal");
    assert_eq!(payload["uids"][0]["album"], "Album One");
    assert_eq!(payload["uids"][0]["description"], long_bio);
    assert_eq!(payload["searches"][0]["query"], "Artist");
    assert_eq!(payload["searches"][0]["users"][0]["uid"], "222");
    assert_eq!(payload["searches"][0]["users"][1]["uid"], "333");
    assert_eq!(payload["errors"][0]["target"], "999");

    // Org text mode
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
    let org_server = MockServer::start(vec![MockResp::html(org_html)]);
    let org_client = client_for(&org_server);

    let org_opts = FindUidCliOptions {
        queries: vec!["示例艺人".into()],
        uids: Vec::new(),
        limit: 1,
        org_only: true,
        post_keywords: Vec::new(),
        post_limit: 10,
        format: None,
    };
    let mut org_out = Vec::new();
    let mut org_err = Vec::new();
    let org_code = run_find_uid_cli(
        &org_client,
        &org_opts,
        &AlbumUidMap::new(),
        &mut org_out,
        &mut org_err,
        &mut |_| {},
    );
    assert_eq!(org_code, 0);
    let text = String::from_utf8(org_out).unwrap();
    assert!(text.contains("Search (org): 示例艺人"));
    assert!(text.contains("1000000001"));
    assert!(text.contains("[org] 示例艺人工作室官方微博"));
    assert!(!text.contains("999999"));
}

fn assert_follow_failure_and_login_hint() {
    let fail_server = MockServer::start(vec![
        MockResp::json(
            json!({"ok": 1, "data": {"user": {"idstr": "200", "screen_name": "Bob", "following": false}}}),
        ),
        MockResp::json(
            json!({"ok": 1, "data": {"user": {"idstr": "300", "screen_name": "Carol", "following": false}}}),
        ),
        MockResp::json(json!({"ok": 1, "data": {}}))
            .with_header("Set-Cookie", "XSRF-TOKEN=warmed_xsrf; Path=/"),
        MockResp::json(json!({"ok": 0, "message": "verification required"})),
    ]);
    let fail_client = client_for(&fail_server);
    let small_albums = make_album_map(&[("A2", &["200"]), ("A3", &["300"])]);
    let mut fail_out = Vec::new();
    let mut fail_err = Vec::new();
    let fail_code = run_weibo_follow_cli(
        &fail_client,
        &WeiboFollowCliOptions {
            follow: true,
            ..Default::default()
        },
        &small_albums,
        &mut fail_out,
        &mut fail_err,
        &mut |_| {},
    );
    assert_eq!(fail_code, 1);
    let fail_text = String::from_utf8(fail_out).unwrap();
    assert!(fail_text.contains("200\tFAILED (verification required)"));
    assert!(!fail_text.contains("300\tfollowed"));

    let login_server = MockServer::start(vec![MockResp::json(
        json!({"ok": -100, "url": "https://weibo.com/login.php"}),
    )]);
    let login_client = client_for(&login_server);
    let six_albums = make_album_map(&[("A1", &["100", "200", "300", "400", "500", "600"])]);
    let mut login_out = Vec::new();
    let mut login_err = Vec::new();
    let login_code = run_weibo_follow_cli(
        &login_client,
        &WeiboFollowCliOptions::default(),
        &six_albums,
        &mut login_out,
        &mut login_err,
        &mut |_| {},
    );
    assert_eq!(login_code, 1);
    let login_text = String::from_utf8(login_out).unwrap();
    assert!(login_text.contains("Configure WEIBO_COOKIE in Settings -> Accounts"));
}

#[test]
fn run_weibo_follow_cli_renders_tsv_json_and_failure_details() {
    let server = MockServer::start(vec![
        MockResp::json(
            json!({"ok": 1, "data": {"user": {"idstr": "100", "screen_name": "Alice", "following": true}}}),
        ),
        MockResp::json(
            json!({"ok": 1, "data": {"user": {"idstr": "200", "screen_name": "Bob", "following": false}}}),
        ),
        MockResp::json(json!({"ok": 0, "message": "用户不存在"})),
        MockResp::json(
            json!({"ok": 1, "data": {"user": {"idstr": "400", "screen_name": "", "following": false}}}),
        ),
    ]);
    let client = client_for(&server);

    let albums = make_album_map(&[
        ("Album 1", &["100"]),
        ("Album 2", &["200"]),
        ("Album 3", &["300"]),
        ("Album 4", &["400"]),
    ]);
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_weibo_follow_cli(
        &client,
        &WeiboFollowCliOptions::default(),
        &albums,
        &mut out,
        &mut err,
        &mut |_| {},
    );
    assert_eq!(code, 1);
    let text = String::from_utf8(out).unwrap();
    let tsv_lines: Vec<&str> = text.lines().filter(|l| l.contains('\t')).collect();
    assert_eq!(
        tsv_lines,
        vec![
            "100\tAlice\tfollowed\tAlbum 1",
            "200\tBob\tnot followed\tAlbum 2",
            "300\t-\tunavailable\tAlbum 3",
            "400\t-\tunavailable\tAlbum 4",
        ]
    );

    assert_follow_failure_and_login_hint();
}

#[test]
fn weibo_follow_keeps_success_exit_code_when_stdout_is_closed() {
    for format in [OutputFormat::Json, OutputFormat::Toon] {
        let server = MockServer::start(vec![MockResp::json(json!({
            "ok": 1, "data": {"user": {"idstr": "100", "screen_name": "Alice", "following": true}}
        }))]);
        let mut closed: &mut [u8] = &mut [];
        let code = run_weibo_follow_cli(
            &client_for(&server),
            &WeiboFollowCliOptions {
                format: Some(format),
                ..Default::default()
            },
            &make_album_map(&[("A1", &["100"])]),
            &mut closed,
            &mut Vec::new(),
            &mut |_| {},
        );
        assert_eq!(code, 0, "{format:?}");
    }
}

#[test]
fn run_weibo_follow_cli_reports_followed_and_not_attempted_after_failure() {
    for format in [None, Some(OutputFormat::Json), Some(OutputFormat::Toon)] {
        let server = MockServer::start(vec![
            MockResp::json(
                json!({"ok": 1, "data": {"user": {"idstr": "100", "screen_name": "Alice", "following": false}}}),
            ),
            MockResp::json(
                json!({"ok": 1, "data": {"user": {"idstr": "200", "screen_name": "Bob", "following": false}}}),
            ),
            MockResp::json(json!({"ok": 1, "data": {}}))
                .with_header("Set-Cookie", "XSRF-TOKEN=tok; Path=/"),
            MockResp::json(json!({"ok": 0, "message": "rate limit"})),
        ]);
        let client = client_for(&server);
        let albums = make_album_map(&[("A1", &["100"]), ("A2", &["200"])]);
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_weibo_follow_cli(
            &client,
            &WeiboFollowCliOptions {
                follow: true,
                format,
                ..Default::default()
            },
            &albums,
            &mut out,
            &mut err,
            &mut |_| {},
        );
        assert_eq!(code, 1);
        let text = String::from_utf8(out).unwrap();
        if let Some(format) = format {
            let report: serde_json::Value = match format {
                OutputFormat::Json => serde_json::from_str(&text).unwrap(),
                OutputFormat::Toon => toon_format::decode_strict(&text).unwrap(),
            };
            assert_eq!(report["follow_attempts"], 1);
            assert_eq!(report["deferred_follows"], 1);
            assert_eq!(report["followed"].as_array().unwrap().len(), 1);
        } else {
            assert!(text.contains("Following 2 account(s)..."), "{text}");
            assert!(text.contains("100\tFAILED"), "{text}");
            assert!(
                text.contains(
                    "Followed 0/1 attempted; 1 not attempted (max 9 per run; re-run to continue)."
                ),
                "{text}"
            );
        }
    }
}

#[test]
fn run_weibo_follow_cli_emits_login_hint_on_per_uid_csrf_and_json_errors() {
    let small_albums = make_album_map(&[("A1", &["100"])]);

    // Per-UID LoginRequired emits WEIBO_LOGIN_HINT in text output or on stderr for structured reports.
    for format in [None, Some(OutputFormat::Json), Some(OutputFormat::Toon)] {
        let server = MockServer::start(vec![MockResp::json(
            json!({"ok": -100, "url": "https://weibo.com/login.php"}),
        )]);
        let client = WeiboClient::builder()
            .weibo_cookie("SUB=synthetic")
            .base_urls(&server.base_url, &server.base_url)
            .build()
            .unwrap();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_weibo_follow_cli(
            &client,
            &WeiboFollowCliOptions {
                format,
                ..Default::default()
            },
            &small_albums,
            &mut out,
            &mut err,
            &mut |_| {},
        );
        assert_eq!(code, 1);
        let hint_stream = if let Some(format) = format {
            let report: serde_json::Value = match format {
                OutputFormat::Json => serde_json::from_slice(&out).unwrap(),
                OutputFormat::Toon => {
                    toon_format::decode_strict(std::str::from_utf8(&out).unwrap()).unwrap()
                }
            };
            assert!(
                report["errors"][0]["error"]
                    .as_str()
                    .unwrap()
                    .contains("copy a fresh cookie")
            );
            String::from_utf8(err).unwrap()
        } else {
            String::from_utf8(out).unwrap()
        };
        assert!(
            hint_stream.contains("Configure WEIBO_COOKIE in Settings -> Accounts"),
            "missing login hint for {format:?}: {hint_stream}"
        );
        assert!(hint_stream.contains("WEIBO_COOKIE may have expired"));
        assert!(!hint_stream.contains("synthetic"));
    }

    // CSRF warmup LoginRequired emits WEIBO_LOGIN_HINT instead of csrf_missing.
    let csrf_server = MockServer::start(vec![
        MockResp::json(
            json!({"ok": 1, "data": {"user": {"idstr": "100", "screen_name": "Alice", "following": false}}}),
        ),
        MockResp::json(json!({"ok": -100, "url": "https://weibo.com/login.php"})),
    ]);
    let csrf_client = client_for(&csrf_server);
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_weibo_follow_cli(
        &csrf_client,
        &WeiboFollowCliOptions {
            follow: true,
            format: Some(OutputFormat::Json),
            ..Default::default()
        },
        &small_albums,
        &mut out,
        &mut err,
        &mut |_| {},
    );
    assert_eq!(code, 1);
    let stderr_text = String::from_utf8(err).unwrap();
    assert!(stderr_text.contains("Configure WEIBO_COOKIE in Settings -> Accounts"));
    assert!(!stderr_text.contains("Could not fetch desktop CSRF token"));
}

#[test]
fn init_errors_emit_valid_json_reports_and_preserve_empty_input_checks() {
    let albums = make_album_map(&[("A1", &["100"])]);
    let login_err = WeiboError::login_required(
        "weibo-follow requires a logged-in Weibo session; configure WEIBO_COOKIE in Settings -> Accounts.",
    );

    // 1) `weibo-follow --json` with missing WEIBO_COOKIE emits valid JSON on stdout + hint on stderr
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = render_weibo_follow_init_error(
        &WeiboFollowCliOptions {
            uids: vec!["100".into()],
            format: Some(OutputFormat::Json),
            ..Default::default()
        },
        &albums,
        &login_err,
        &mut out,
        &mut err,
    );
    assert_eq!(code, 1);
    let follow_json: serde_json::Value = serde_json::from_slice(&out).expect("follow json");
    assert_eq!(follow_json["checked"], json!([]));
    assert_eq!(follow_json["followed"], json!([]));
    assert_eq!(follow_json["errors"].as_array().unwrap().len(), 1);
    assert!(
        String::from_utf8(err)
            .unwrap()
            .contains("Configure WEIBO_COOKIE in Settings -> Accounts")
    );

    // 2) `weibo-follow` with empty UID selection reports "No UIDs selected." before cookie error
    let mut empty_out = Vec::new();
    let mut empty_err = Vec::new();
    let empty_code = render_weibo_follow_init_error(
        &WeiboFollowCliOptions::default(),
        &AlbumUidMap::new(),
        &login_err,
        &mut empty_out,
        &mut empty_err,
    );
    assert_eq!(empty_code, 1);
    assert_eq!(String::from_utf8(empty_out).unwrap(), "No UIDs selected.\n");

    // 2b) `weibo-follow --json` with empty UID selection emits valid JSON report on stdout
    let mut empty_json_out = Vec::new();
    let mut empty_json_err = Vec::new();
    let empty_json_code = render_weibo_follow_init_error(
        &WeiboFollowCliOptions {
            format: Some(OutputFormat::Json),
            ..Default::default()
        },
        &AlbumUidMap::new(),
        &login_err,
        &mut empty_json_out,
        &mut empty_json_err,
    );
    assert_eq!(empty_json_code, 1);
    let empty_follow_json: serde_json::Value =
        serde_json::from_slice(&empty_json_out).expect("empty follow json");
    assert_eq!(empty_follow_json["checked"], json!([]));
    assert_eq!(empty_follow_json["followed"], json!([]));
    assert_eq!(
        empty_follow_json["errors"],
        json!([{"uid": "", "error": "No UIDs selected."}])
    );
    assert_eq!(
        String::from_utf8(empty_json_err).unwrap(),
        "No UIDs selected.\n"
    );

    // 2c) `find-uid --json` with empty input emits valid JSON report on stdout
    let mut empty_find_out = Vec::new();
    let mut empty_find_err = Vec::new();
    let empty_find_code = render_find_uid_init_error(
        &FindUidCliOptions {
            format: Some(OutputFormat::Json),
            ..Default::default()
        },
        &login_err,
        &mut empty_find_out,
        &mut empty_find_err,
    );
    assert_eq!(empty_find_code, 1);
    let empty_find_json: serde_json::Value =
        serde_json::from_slice(&empty_find_out).expect("empty find-uid json");
    assert_eq!(empty_find_json["uids"], json!([]));
    assert_eq!(empty_find_json["searches"], json!([]));
    assert_eq!(
        empty_find_json["errors"],
        json!([{"target": "", "error": "Give a name to search for, or a --uid to look up."}])
    );
    assert!(
        String::from_utf8(empty_find_err)
            .unwrap()
            .contains("Give a name to search for, or a --uid to look up.")
    );

    // 3) `find-uid --json` with malformed WEIBO_COOKIE emits valid JSON on stdout + hint on stderr
    let bad_cookie_err = WeiboError::login_required("Invalid WEIBO_COOKIE: SUB cookie empty.");
    let mut f_out = Vec::new();
    let mut f_err = Vec::new();
    let f_code = render_find_uid_init_error(
        &FindUidCliOptions {
            uids: vec!["100".into()],
            format: Some(OutputFormat::Json),
            ..Default::default()
        },
        &bad_cookie_err,
        &mut f_out,
        &mut f_err,
    );
    assert_eq!(f_code, 1);
    let find_json: serde_json::Value = serde_json::from_slice(&f_out).expect("find-uid json");
    assert_eq!(find_json["uids"], json!([]));
    assert_eq!(find_json["searches"], json!([]));
    assert_eq!(find_json["errors"].as_array().unwrap().len(), 1);
    assert!(
        String::from_utf8(f_err)
            .unwrap()
            .contains("Configure WEIBO_COOKIE in Settings -> Accounts")
    );
}
