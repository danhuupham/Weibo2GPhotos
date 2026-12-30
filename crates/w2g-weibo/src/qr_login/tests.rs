use serde_json::Value;
use url::Url;

use super::handoff::{
    extract_crossdomain_url, extract_html_redirect_url, parse_desktop_config_account_uid,
};
use super::url_validation::{
    validate_common_handoff_url, validate_production_handoff_url, validate_qr_image_url,
};

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write as _};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;

use serde_json::json;
use w2g_core::credentials::{CredentialSource, ResolvedCredential};

use super::*;
use crate::session::personal_cookies;

struct TestReq {
    path: String,
    headers: HashMap<String, String>,
}

impl TestReq {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }
}

struct TestResp {
    status: u16,
    reason: &'static str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl TestResp {
    fn json(val: &Value) -> Self {
        Self {
            status: 200,
            reason: "OK",
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: val.to_string().into_bytes(),
        }
    }

    fn html(html: impl Into<String>) -> Self {
        Self {
            status: 200,
            reason: "OK",
            headers: vec![("Content-Type".into(), "text/html; charset=utf-8".into())],
            body: html.into().into_bytes(),
        }
    }

    fn bytes(content_type: &str, body: Vec<u8>) -> Self {
        Self {
            status: 200,
            reason: "OK",
            headers: vec![("Content-Type".into(), content_type.to_owned())],
            body,
        }
    }

    fn status(status: u16, reason: &'static str) -> Self {
        Self {
            status,
            reason,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn with_header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_owned(), value.into()));
        self
    }
}

struct TestHttpServer {
    base_url: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl TestHttpServer {
    fn start<F>(handler: F) -> Self
    where
        F: Fn(&TestReq) -> TestResp + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("set nonblocking");
        let port = listener.local_addr().expect("local addr").port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
                let mut first_line = String::new();
                if reader.read_line(&mut first_line).unwrap_or(0) == 0 {
                    continue;
                }
                let target = first_line.split_whitespace().nth(1).unwrap_or("/");
                let path = target.split('?').next().unwrap_or(target).to_owned();
                let mut headers = HashMap::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0
                        || line == "\r\n"
                        || line == "\n"
                    {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
                    }
                }
                let resp = handler(&TestReq { path, headers });
                let mut head = format!(
                    "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    resp.status,
                    resp.reason,
                    resp.body.len()
                );
                for (k, v) in &resp.headers {
                    use std::fmt::Write as _;
                    let _ = write!(head, "{k}: {v}\r\n");
                }
                head.push_str("\r\n");
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&resp.body);
                let _ = stream.flush();
            }
        });
        Self {
            base_url: format!("http://127.0.0.1:{port}"),
            stop,
            handle: Some(handle),
        }
    }

    fn base_url(&self) -> &str {
        &self.base_url
    }
}

impl Drop for TestHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

const TINY_PNG: &[u8] = &[
    0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D', b'R',
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE, 0x00, 0x00, 0x00, 0x0C, b'I', b'D', b'A', b'T', 0x08, 0xD7, 0x63, 0xF8, 0xFF, 0xFF, 0x3F,
    0x00, 0x05, 0xFE, 0x02, 0xFE, 0xDC, 0xCC, 0x59, 0xE7, 0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N',
    b'D', 0xAE, 0x42, 0x60, 0x82,
];

fn desktop_config_html(uid: &str) -> String {
    format!(
        r#"<html><script>window.$CONFIG = {{"uid":{uid},"user":{{"id":{uid},"idstr":"{uid}"}}}};</script></html>"#
    )
}

#[test]
fn qr_signin_full_lifecycle_waiting_scanned_confirmed_persists_valid_personal_cookies() {
    let weibo_server = TestHttpServer::start(|req| match req.path.as_str() {
        "/wbsso/login" => TestResp::html(r#"<html><script>location.replace("/");</script></html>"#)
            .with_header(
                "Set-Cookie",
                "SUB=_2A25QrSyntheticSub; Path=/; Max-Age=31536000; HttpOnly",
            )
            .with_header(
                "Set-Cookie",
                "SUBP=0033QrSyntheticSubp; Path=/; Max-Age=31536000",
            )
            .with_header("Set-Cookie", "ALF=1800000000; Path=/; Max-Age=86400"),
        "/" => {
            let cookie_hdr = req.header("cookie").unwrap_or("");
            if cookie_hdr.contains("SUB=_2A25QrSyntheticSub") {
                TestResp::html(desktop_config_html("1000000001"))
                    .with_header("Set-Cookie", "XSRF-TOKEN=QrSyntheticXsrf; Path=/")
                    .with_header(
                        "Set-Cookie",
                        "WBPSESS=QrSyntheticWbpsess; Path=/; Max-Age=86400; HttpOnly",
                    )
            } else {
                TestResp::status(302, "Found")
                    .with_header("Location", "https://passport.weibo.com/visitor/visitor")
            }
        }
        _ => TestResp::status(404, "Not Found"),
    });
    let weibo_base = weibo_server.base_url().to_owned();
    let poll_count = Arc::new(AtomicUsize::new(0));
    let poll_count_bg = Arc::clone(&poll_count);

    let passport_server = TestHttpServer::start(move |req| match req.path.as_str() {
        "/sso/signin" => TestResp::html("<html>signin</html>")
            .with_header("Set-Cookie", "X-CSRF-TOKEN=PassportCsrf123; Path=/"),
        "/sso/v2/qrcode/image" => {
            let host = req.header("host").unwrap_or("127.0.0.1");
            TestResp::json(&json!({
                "retcode": 20_000_000,
                "msg": "succ",
                "data": {
                    "qrid": "3SyntheticQrIdValue..",
                    "image": format!("http://{host}/qr.png")
                }
            }))
        }
        "/qr.png" => TestResp::bytes("image/png", TINY_PNG.to_vec()),
        "/sso/v2/qrcode/check" => {
            assert_eq!(req.header("x-csrf-token"), Some("PassportCsrf123"));
            assert_eq!(req.header("x-requested-with"), Some("XMLHttpRequest"));
            match poll_count_bg.fetch_add(1, Ordering::SeqCst) {
                0 => {
                    TestResp::json(&json!({"retcode": 50_114_001, "msg": "waiting", "data": null}))
                }
                1 => {
                    TestResp::json(&json!({"retcode": 50_114_002, "msg": "scanned", "data": null}))
                }
                _ => TestResp::json(&json!({
                    "retcode": 20_000_000,
                    "msg": "succ",
                    "data": { "url": format!("{weibo_base}/wbsso/login?ticket=ST-qr&retcode=0") }
                })),
            }
        }
        _ => TestResp::status(404, "Not Found"),
    });

    let session =
        WeiboQrSession::start_for_test(passport_server.base_url(), weibo_server.base_url(), None)
            .expect("start QR session");
    assert_eq!(session.qr_image_bytes(), TINY_PNG);
    assert_eq!(session.poll(None).unwrap(), QrPollOutcome::Waiting);
    assert_eq!(session.poll(None).unwrap(), QrPollOutcome::Scanned);

    let QrPollOutcome::Confirmed(result) = session.poll(None).unwrap() else {
        panic!("expected Confirmed outcome on third poll");
    };
    assert_eq!(
        result.kept_names(),
        &["SUB", "SUBP", "XSRF-TOKEN", "WBPSESS", "ALF"]
    );
    let stored: Value = serde_json::from_str(result.serialized()).unwrap();
    assert_eq!(stored["uid"], "1000000001");
    let debug_text = format!("{result:?}");
    assert!(!debug_text.contains("1000000001"));
    assert!(
        !debug_text.contains("_2A25QrSyntheticSub"),
        "Debug output must never expose serialized session contents"
    );

    let parsed = personal_cookies(&ResolvedCredential {
        source: CredentialSource::Keyring,
        value: Some(result.serialized().to_owned()),
    })
    .expect("serialized QR session must round-trip through personal_cookies");
    assert!(
        parsed
            .iter()
            .any(|c| c.name == "SUB" && c.domain == ".weibo.com" && c.expires.is_some())
    );
    assert!(
        parsed
            .iter()
            .any(|c| c.name == "WBPSESS" && c.domain == "weibo.com")
    );
}

#[test]
fn qr_signin_handles_expired_canceled_and_visitor_rejection() {
    let weibo_server = TestHttpServer::start(|req| match req.path.as_str() {
        "/wbsso/login" => TestResp::html(r#"<html><script>location.replace("/");</script></html>"#)
            .with_header(
                "Set-Cookie",
                "SUB=_2AkVisitorOnlySub; Path=/; Max-Age=31536000",
            ),
        "/" => TestResp::html("<html><title>Sina Visitor System</title></html>"),
        _ => TestResp::status(404, "Not Found"),
    });
    let weibo_base = weibo_server.base_url().to_owned();
    let step = Arc::new(AtomicUsize::new(0));
    let step_bg = Arc::clone(&step);

    let passport_server = TestHttpServer::start(move |req| match req.path.as_str() {
        "/sso/signin" => TestResp::html("<html>signin</html>"),
        "/sso/v2/qrcode/image" => {
            let host = req.header("host").unwrap_or("127.0.0.1");
            TestResp::json(&json!({
                "retcode": 20_000_000,
                "data": { "qrid": "3ExpiredQrId..", "image": format!("http://{host}/qr.png") }
            }))
        }
        "/qr.png" => TestResp::bytes("image/png", TINY_PNG.to_vec()),
        "/sso/v2/qrcode/check" => match step_bg.fetch_add(1, Ordering::SeqCst) {
            0 => TestResp::json(&json!({"retcode": 50_114_003, "msg": "expired"})),
            _ => TestResp::json(&json!({
                "retcode": 20_000_000,
                "data": { "url": format!("{weibo_base}/wbsso/login?ticket=ST-vis&retcode=0") }
            })),
        },
        _ => TestResp::status(404, "Not Found"),
    });

    let session =
        WeiboQrSession::start_for_test(passport_server.base_url(), weibo_server.base_url(), None)
            .expect("start QR session");
    assert_eq!(session.poll(None).unwrap(), QrPollOutcome::Expired);

    let err = session
        .poll(None)
        .expect_err("visitor home page must reject QR sign-in");
    assert!(err.is_login_required());

    let cancel_event = StopEvent::new();
    cancel_event.set();
    assert!(session.poll(Some(&cancel_event)).unwrap_err().is_aborted());
}

#[test]
fn qr_signin_allowlists_enforce_https_and_reject_untrusted_hosts() {
    let ok_img = Url::parse("https://v2.qr.weibo.cn/inf/gen?size=180").unwrap();
    assert!(validate_qr_image_url(&ok_img, false).is_ok());

    for bad in [
        "http://v2.qr.weibo.cn/inf/gen",
        "https://evil.example/qr.png",
        "https://v2.qr.weibo.cn:8443/inf/gen",
        "https://user@v2.qr.weibo.cn/inf/gen",
    ] {
        let u = Url::parse(bad).unwrap();
        assert!(validate_qr_image_url(&u, false).is_err(), "image url {bad}");
    }

    let ok_hop = Url::parse("https://passport.weibo.com/wbsso/login?retcode=0").unwrap();
    assert!(validate_production_handoff_url(&ok_hop, "/wbsso/login", true).is_ok());

    for bad in [
        "http://passport.weibo.com/wbsso/login",
        "https://evil.example/wbsso/login",
        "https://weibo.com:8443/",
        "https://passport.weibo.com/sso/signin",
        "https://passport.weibo.com/visitor/visitor",
        "https://weibo.com/?retcode=6102",
    ] {
        let u = Url::parse(bad).unwrap();
        let res = validate_common_handoff_url(&u)
            .and_then(|p| validate_production_handoff_url(&u, &p, false));
        assert!(res.is_err(), "handoff url {bad}");
    }
}

#[test]
fn qr_signin_extracts_html_redirects_crossdomain_and_desktop_config() {
    let base = Url::parse("https://passport.weibo.com/wbsso/login").unwrap();
    assert_eq!(
        extract_html_redirect_url(
            r#"<script>window.location.href = "https://weibo.com/?retcode=0";</script>"#,
            &base
        )
        .unwrap()
        .as_str(),
        "https://weibo.com/?retcode=0"
    );
    assert_eq!(
        extract_html_redirect_url(
            r#"<meta http-equiv="refresh" content="0; url=&#39;https://weibo.com/&#39;">"#,
            &base
        )
        .unwrap()
        .as_str(),
        "https://weibo.com/"
    );
    assert_eq!(
            extract_crossdomain_url(
                r#"cb({"retcode":0,"crossDomainUrlList":["https://login.sina.com.cn/a","https://weibo.com/ajaxlogin.php?ticket=1"]});"#,
                "https://weibo.com"
            )
            .unwrap()
            .as_str(),
            "https://weibo.com/ajaxlogin.php?ticket=1"
        );
    assert_eq!(
        parse_desktop_config_account_uid(&desktop_config_html("1000000001")).as_deref(),
        Some("1000000001")
    );
    assert_eq!(
        parse_desktop_config_account_uid(
            r#"<script>window.$CONFIG = {"uid":1000000001,"user":{"idstr":"1000000002"}};</script>"#
        ),
        None
    );
}

#[test]
fn qr_signin_allgroups_fallback_accepts_personal_groups_and_rejects_empty_groups() {
    let return_empty_groups = Arc::new(AtomicBool::new(false));
    let empty_bg = Arc::clone(&return_empty_groups);

    let weibo_server = TestHttpServer::start(move |req| match req.path.as_str() {
        "/wbsso/login" => TestResp::status(302, "Found")
            .with_header("Location", "/u/1000000001")
            .with_header(
                "Set-Cookie",
                "SUB=_2A25FallbackSub; Path=/; Max-Age=31536000; HttpOnly",
            )
            .with_header(
                "Set-Cookie",
                "SUBP=0033FallbackSubp; Path=/; Max-Age=31536000",
            ),
        // Non-root desktop SPA page with a decoy unexecuted redirect branch in JS:
        // once SUB is set on a Weibo landing route, handoff must stop without scraping it.
        "/u/1000000001" => TestResp::html(
            r#"<html><script>if(false){location.href="https://passport.weibo.com/sso/signin";}</script></html>"#,
        ),
        // Home page without window.$CONFIG triggers the /ajax/feed/allGroups fallback.
        "/" => TestResp::html("<html><body>Weibo SPA shell</body></html>")
            .with_header("Set-Cookie", "XSRF-TOKEN=FallbackXsrf; Path=/"),
        "/ajax/feed/allGroups" => {
            assert!(
                req.header("cookie")
                    .unwrap_or_default()
                    .contains("SUB=_2A25FallbackSub")
            );
            if empty_bg.load(Ordering::SeqCst) {
                TestResp::json(&json!({"ok": 1, "groups": []}))
            } else {
                TestResp::json(&json!({
                    "ok": 1,
                    "data": {
                        "groups": [
                            {"gid": "110001000000001", "title": "最新微博", "uid": "1000000001"}
                        ]
                    }
                }))
                .with_header("Set-Cookie", "SUB=not-verified; Path=/; Max-Age=3600")
            }
        }
        _ => TestResp::status(404, "Not Found"),
    });
    let weibo_base = weibo_server.base_url().to_owned();

    let passport_server = TestHttpServer::start(move |req| match req.path.as_str() {
        "/sso/signin" => TestResp::html("<html>signin</html>"),
        "/sso/v2/qrcode/image" => {
            let host = req.header("host").unwrap_or("127.0.0.1");
            TestResp::json(&json!({
                "retcode": 20_000_000,
                "data": { "qrid": "3FallbackQrId..", "image": format!("http://{host}/qr.png") }
            }))
        }
        "/qr.png" => TestResp::bytes("image/png", TINY_PNG.to_vec()),
        "/sso/v2/qrcode/check" => TestResp::json(&json!({
            "retcode": 20_000_000,
            "data": { "url": format!("{weibo_base}/wbsso/login?ticket=ST-fb&retcode=0") }
        })),
        _ => TestResp::status(404, "Not Found"),
    });

    let session =
        WeiboQrSession::start_for_test(passport_server.base_url(), weibo_server.base_url(), None)
            .expect("start QR session");
    let confirmed = session.poll(None).expect("fallback verification succeeds");
    let QrPollOutcome::Confirmed(result) = confirmed else {
        panic!("expected confirmed login")
    };
    let stored: Value = serde_json::from_str(result.serialized()).unwrap();
    assert_eq!(stored["uid"], "1000000001");
    assert_eq!(stored["cookies"][0]["value"], "_2A25FallbackSub");

    return_empty_groups.store(true, Ordering::SeqCst);
    let session2 =
        WeiboQrSession::start_for_test(passport_server.base_url(), weibo_server.base_url(), None)
            .expect("start second QR session");
    let err = session2
        .poll(None)
        .expect_err("empty allGroups must not validate a personal session");
    assert!(err.is_login_required());
}

#[test]
fn qr_signin_captures_multidomain_sso_cookies_and_rejects_guest_template_allgroups() {
    let guest_mode = Arc::new(AtomicBool::new(false));
    let guest_bg = Arc::clone(&guest_mode);
    let crossdomain_hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = Arc::clone(&crossdomain_hits);

    let weibo_server = TestHttpServer::start(move |req| match req.path.as_str() {
        "/sso/v2/login" => {
            let host = req.header("host").unwrap_or("127.0.0.1");
            TestResp::json(&json!({
                "retcode": 20_000_000,
                "crossDomainUrlList": [
                    format!("http://{host}/sso/crossdomain"),
                    format!("http://{host}/")
                ]
            }))
            .with_header(
                "Set-Cookie",
                "SUB=_2A25QrSsoSub; Path=/; Max-Age=604800; HttpOnly",
            )
            .with_header("Set-Cookie", "SUBP=0033QrSsoSubp; Path=/; Max-Age=31536000")
            .with_header("Set-Cookie", "SCF=QrScfToken; Path=/; Max-Age=315360000")
            .with_header(
                "Set-Cookie",
                "SRT=PassportSrtToken; Path=/; Max-Age=31536000",
            )
            .with_header("Set-Cookie", "SRF=1700000; Path=/; Max-Age=31536000")
        }
        "/sso/crossdomain" => {
            hits_bg.fetch_add(1, Ordering::SeqCst);
            TestResp::html("ok")
                .with_header("Set-Cookie", "ALC=SinaAlcToken; Path=/; Max-Age=31536000")
                .with_header(
                    "Set-Cookie",
                    "SUP=cv%3D1%26uid%3D1000000001; Path=/; Max-Age=86400",
                )
        }
        "/" => TestResp::html("<html><body>SPA shell</body></html>"),
        "/ajax/feed/allGroups" => {
            let uid = if guest_bg.load(Ordering::SeqCst) {
                crate::feed::GUEST_TEMPLATE_UID
            } else {
                "1000000001"
            };
            TestResp::json(&json!({
                "ok": 1,
                "groups": [{"gid": format!("11000{uid}"), "title": "最新微博", "uid": uid}]
            }))
        }
        _ => TestResp::status(404, "Not Found"),
    });
    let weibo_base = weibo_server.base_url().to_owned();

    let passport_server = TestHttpServer::start(move |req| match req.path.as_str() {
        "/sso/signin" => TestResp::html("<html>signin</html>"),
        "/sso/v2/qrcode/image" => {
            let host = req.header("host").unwrap_or("127.0.0.1");
            TestResp::json(&json!({
                "retcode": 20_000_000,
                "data": { "qrid": "3SsoQrId..", "image": format!("http://{host}/qr.png") }
            }))
        }
        "/qr.png" => TestResp::bytes("image/png", TINY_PNG.to_vec()),
        "/sso/v2/qrcode/check" => TestResp::json(&json!({
            "retcode": 20_000_000,
            "data": { "url": format!("{weibo_base}/sso/v2/login?alt=ALT-1") }
        })),
        _ => TestResp::status(404, "Not Found"),
    });

    let session =
        WeiboQrSession::start_for_test(passport_server.base_url(), weibo_server.base_url(), None)
            .unwrap();
    let QrPollOutcome::Confirmed(result) = session.poll(None).unwrap() else {
        panic!("expected Confirmed");
    };
    assert!(crossdomain_hits.load(Ordering::SeqCst) >= 1);
    for expected in ["SUB", "SUBP", "SCF", "SRT", "SRF", "ALC", "SUP"] {
        assert!(
            result.kept_names().iter().any(|n| n == expected),
            "missing {expected} in {:?}",
            result.kept_names()
        );
    }

    guest_mode.store(true, Ordering::SeqCst);
    let guest_session =
        WeiboQrSession::start_for_test(passport_server.base_url(), weibo_server.base_url(), None)
            .unwrap();
    let err = guest_session
        .poll(None)
        .expect_err("guest template UID must not verify as a personal login");
    assert!(err.is_login_required());
}
