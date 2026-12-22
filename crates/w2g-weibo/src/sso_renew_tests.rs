//! Offline end-to-end tests for silent Sina SSO renewal using the `#[cfg(test)]` loopback seam.

#[path = "../tests/common/mod.rs"]
mod mock_server;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, mpsc};
use std::time::Duration;

use mock_server::{MockHttpServer, MockResponse};
use serde_json::json;
use w2g_core::credentials::{
    CredentialError, CredentialKey, CredentialSource, CredentialStore, MemoryCredentialStore,
    ResolvedCredential, delete_credential_from, save_credential_to,
};

use crate::client::WeiboClient;
use crate::models::WeiboError;
use crate::personal_session::parse_personal_session;
use crate::session::{
    StorageCookie, current_epoch_seconds, is_sina_sso_domain, normalize_weibo_cookie,
};

fn sample_devtools_table(sub: &str, scf: &str) -> String {
    format!(
        concat!(
            "Name\tValue\tDomain\tPath\tExpires / Max-Age\tSize\tHttpOnly\tSecure\tSameSite\n",
            "ALF\t1900000001\t.weibo.com\t/\t2037-01-01T00:00:00.000Z\t10\t\t✓\tNone\n",
            "ALF\t1900000000\t.sina.com.cn\t/\t2037-01-01T00:00:00.000Z\t10\t\t✓\tNone\n",
            "SCF\tSyntheticWeiboScf.\t.weibo.com\t/\t2037-06-01T00:00:00.000Z\t18\t✓\t✓\tNone\n",
            "SCF\t{scf}\t.sina.com.cn\t/\t2037-06-01T00:00:00.000Z\t22\t✓\t✓\tNone\n",
            "SUB\t{sub}\t.weibo.com\t/\t2037-12-01T00:00:00.000Z\t22\t✓\t✓\tNone\n",
            "SUBP\t0033SyntheticSubp\t.weibo.com\t/\t2037-12-01T00:00:00.000Z\t17\t\t✓\tNone\n",
            "WBPSESS\tSyntheticWbpsess==\tweibo.com\t/\t2037-02-01T00:00:00.000Z\t18\t✓\t✓\t\n",
            "XSRF-TOKEN\tSyntheticXsrf\tweibo.com\t/\tSession\t13\t\t✓\t\n",
        ),
        sub = sub,
        scf = scf,
    )
}

fn all_groups_response(uid: &str) -> MockResponse {
    MockResponse::json(json!({
        "ok": 1,
        "groups": [{
            "title": "默认分组",
            "group": [
                {"gid": format!("10001{uid}"), "list_id": format!("10001{uid}"), "title": "全部关注", "uid": uid},
                {"gid": format!("11000{uid}"), "list_id": format!("11000{uid}"), "title": "最新微博", "uid": uid}
            ]
        }]
    }))
}

fn timeline_ok(post_id: &str) -> MockResponse {
    MockResponse::json(json!({
        "ok": 1,
        "max_id_str": "0",
        "statuses": [{"idstr": post_id, "user": {"idstr": "42"}, "pic_num": 2}]
    }))
}

fn sso_renewal_mock_servers(
    initial_sub: &'static str,
    fresh_sub: &'static str,
    initial_uid: &'static str,
    renewed_uid: Option<&'static str>,
    post_id: &'static str,
    expected_scf: &'static str,
) -> (MockHttpServer, MockHttpServer) {
    let weibo_api = MockHttpServer::with_handler(move |req| match req.path.as_str() {
        "/ajax/feed/allGroups" => {
            let cookie_hdr = req.header("cookie").unwrap_or("");
            if cookie_hdr.contains(&format!("SUB={fresh_sub}")) {
                match renewed_uid {
                    Some(uid) => all_groups_response(uid),
                    None => MockResponse::json(json!({
                        "ok": 1,
                        "groups": [{"title": "热门", "group": [{"gid": "102803", "title": "推荐"}]}]
                    })),
                }
            } else if cookie_hdr.contains(&format!("SUB={initial_sub}")) {
                all_groups_response(initial_uid)
            } else {
                MockResponse::json(json!({"ok": -100, "url": "https://weibo.com/login.php"}))
            }
        }
        "/ajax/feed/friendstimeline" => {
            let cookie_hdr = req.header("cookie").unwrap_or("");
            if cookie_hdr.contains(&format!("SUB={fresh_sub}")) {
                timeline_ok(post_id)
            } else {
                MockResponse::json(json!({"ok": -100, "url": "https://weibo.com/login.php"}))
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
            cookie_hdr.contains(&format!("SCF={expected_scf}")),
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

fn assert_jar_excludes_renewal_only_cookies(client: &WeiboClient) {
    let jar_cookies = client.cookie_jar().snapshot();
    assert!(
        jar_cookies
            .iter()
            .all(|c| !is_sina_sso_domain(&c.domain) && !matches!(c.name.as_str(), "SCF" | "ALF")),
        "normal request jar must never retain renewal-only cookies: {jar_cookies:?}"
    );
}

#[test]
fn personal_session_binds_account_uid_renews_same_account_and_isolates_sso_cookies() {
    let norm = normalize_weibo_cookie(&sample_devtools_table(
        "_2A25SameAcctInitialSub",
        "SyntheticSinaScfSame.",
    ))
    .unwrap()
    .unwrap();
    let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
    save_credential_to(store.as_ref(), CredentialKey::WeiboCookie, &norm.serialized).unwrap();

    let (weibo_api, sso_gateway) = sso_renewal_mock_servers(
        "_2A25SameAcctInitialSub",
        "_2A25SameAcctFreshSub",
        "1000000001",
        Some("1000000001"),
        "9001",
        "SyntheticSinaScfSame.",
    );
    let client = WeiboClient::builder()
        .credential_store(Arc::clone(&store))
        .resolved_weibo_cookie(ResolvedCredential {
            value: Some(norm.serialized),
            source: CredentialSource::Keyring,
        })
        .base_urls(weibo_api.base_url(), weibo_api.base_url())
        .test_sso_login_url(format!("{}/sso/login.php", sso_gateway.base_url()))
        .test_sso_renew_cooldown(Duration::ZERO)
        .build()
        .expect("build personal client");

    assert_jar_excludes_renewal_only_cookies(&client);

    // Step 1: First authenticated `allGroups` binds the verified account UID to the keyring.
    let groups = client.get_feed_groups().expect("bind account UID");
    assert_eq!(groups.len(), 2);
    let bound_raw = store.get(CredentialKey::WeiboCookie).unwrap().unwrap();
    let bound = parse_personal_session(&ResolvedCredential {
        value: Some(bound_raw),
        source: CredentialSource::Keyring,
    })
    .unwrap();
    assert_eq!(bound.account_uid.as_deref(), Some("1000000001"));

    // Step 2: `friendstimeline` hits `ok: -100`, silently renews, verifies matching UID, persists.
    let page = client
        .get_group_timeline("110001000000001", None, 20)
        .expect("timeline recovers transparently after same-account verification");
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].post_id, "9001");
    assert_jar_excludes_renewal_only_cookies(&client);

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
            .contains("SUB=_2A25SameAcctFreshSub")
    );
    assert_eq!(sso_gateway.requests().len(), 1);

    let updated = parse_personal_session(&ResolvedCredential {
        value: store.get(CredentialKey::WeiboCookie).unwrap(),
        source: CredentialSource::Keyring,
    })
    .expect("updated keyring parses");
    assert_eq!(updated.account_uid.as_deref(), Some("1000000001"));
    assert!(updated.cookies.iter().any(|c| {
        c.name == "SUB" && c.domain == ".weibo.com" && c.value == "_2A25SameAcctFreshSub"
    }));
    assert!(updated.cookies.iter().any(|c| {
        c.name == "SCF" && c.domain == ".sina.com.cn" && c.value == "SyntheticSinaScfSame."
    }));
}

#[test]
fn personal_sso_renewal_rejects_account_mismatch_without_mutating_jar_or_keyring() {
    let norm = normalize_weibo_cookie(&sample_devtools_table(
        "_2A25MismatchInitialSub",
        "SyntheticSinaScfMismatch.",
    ))
    .unwrap()
    .unwrap();
    let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
    save_credential_to(store.as_ref(), CredentialKey::WeiboCookie, &norm.serialized).unwrap();

    let (weibo_api, sso_gateway) = sso_renewal_mock_servers(
        "_2A25MismatchInitialSub",
        "_2A25WrongAccountSub",
        "1000000001",
        Some("1000000002"),
        "9002",
        "SyntheticSinaScfMismatch.",
    );
    let client = WeiboClient::builder()
        .credential_store(Arc::clone(&store))
        .resolved_weibo_cookie(ResolvedCredential {
            value: Some(norm.serialized),
            source: CredentialSource::Keyring,
        })
        .base_urls(weibo_api.base_url(), weibo_api.base_url())
        .test_sso_login_url(format!("{}/sso/login.php", sso_gateway.base_url()))
        .test_sso_renew_cooldown(Duration::ZERO)
        .build()
        .expect("build client");

    client
        .get_feed_groups()
        .expect("bind initial account 1000000001");
    let before_keyring = store.get(CredentialKey::WeiboCookie).unwrap().unwrap();

    let err = client
        .get_group_timeline("110001000000001", None, 20)
        .expect_err("account mismatch must be rejected");
    assert!(err.is_login_required());
    assert!(err.to_string().contains("copy a fresh cookie"));

    // Active jar and keyring must remain unchanged and the wrong-account SUB must never be used.
    assert_eq!(
        store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
        Some(before_keyring.as_str())
    );
    assert!(
        client
            .cookie_jar()
            .snapshot()
            .iter()
            .all(|c| c.value != "_2A25WrongAccountSub")
    );
    let timeline_reqs: Vec<_> = weibo_api
        .requests()
        .into_iter()
        .filter(|r| r.path == "/ajax/feed/friendstimeline")
        .collect();
    assert_eq!(
        timeline_reqs.len(),
        1,
        "must not retry timeline with a mismatched account session"
    );
}

#[test]
fn personal_sso_renewal_requires_verified_account_identity() {
    // Subcase A: Stored session never verified an account UID -> skip SSO entirely.
    let norm = normalize_weibo_cookie(&sample_devtools_table(
        "_2A25UnverifiedInitialSub",
        "SyntheticSinaScfUnverified.",
    ))
    .unwrap()
    .unwrap();
    let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
    save_credential_to(store.as_ref(), CredentialKey::WeiboCookie, &norm.serialized).unwrap();

    let (weibo_api, sso_gateway) = sso_renewal_mock_servers(
        "_2A25UnverifiedInitialSub",
        "_2A25UnverifiedFreshSub",
        "1000000001",
        Some("1000000001"),
        "9003",
        "SyntheticSinaScfUnverified.",
    );
    let client = WeiboClient::builder()
        .credential_store(Arc::clone(&store))
        .resolved_weibo_cookie(ResolvedCredential {
            value: Some(norm.serialized.clone()),
            source: CredentialSource::Keyring,
        })
        .base_urls(weibo_api.base_url(), weibo_api.base_url())
        .test_sso_login_url(format!("{}/sso/login.php", sso_gateway.base_url()))
        .test_sso_renew_cooldown(Duration::ZERO)
        .build()
        .expect("build client");

    let err = client
        .get_group_timeline("110001000000001", None, 20)
        .expect_err("must not renew without a verified initial account identity");
    assert!(err.is_login_required());
    assert_eq!(sso_gateway.requests().len(), 0);
    assert_eq!(
        store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
        Some(norm.serialized.as_str())
    );

    // Subcase B: Initial account UID is verified, but renewed `allGroups` lacks a personal UID.
    let (weibo_api_b, sso_gateway_b) = sso_renewal_mock_servers(
        "_2A25NoRenewUidInitialSub",
        "_2A25NoRenewUidFreshSub",
        "1000000001",
        None,
        "9004",
        "SyntheticSinaScfNoUid.",
    );
    let norm_b = normalize_weibo_cookie(&sample_devtools_table(
        "_2A25NoRenewUidInitialSub",
        "SyntheticSinaScfNoUid.",
    ))
    .unwrap()
    .unwrap();
    let store_b: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
    save_credential_to(
        store_b.as_ref(),
        CredentialKey::WeiboCookie,
        &norm_b.serialized,
    )
    .unwrap();
    let client_b = WeiboClient::builder()
        .credential_store(Arc::clone(&store_b))
        .resolved_weibo_cookie(ResolvedCredential {
            value: Some(norm_b.serialized),
            source: CredentialSource::Keyring,
        })
        .base_urls(weibo_api_b.base_url(), weibo_api_b.base_url())
        .test_sso_login_url(format!("{}/sso/login.php", sso_gateway_b.base_url()))
        .test_sso_renew_cooldown(Duration::ZERO)
        .build()
        .expect("build client_b");

    client_b.get_feed_groups().expect("bind initial UID");
    let before_b = store_b.get(CredentialKey::WeiboCookie).unwrap().unwrap();
    let err_b = client_b
        .get_group_timeline("110001000000001", None, 20)
        .expect_err("unverifiable renewed session must be rejected");
    assert!(err_b.is_login_required());
    assert_eq!(
        store_b.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
        Some(before_b.as_str())
    );
    assert!(
        client_b
            .cookie_jar()
            .snapshot()
            .iter()
            .all(|c| c.value != "_2A25NoRenewUidFreshSub")
    );
}

#[test]
fn personal_sso_renewal_discards_result_when_login_cleared_or_replaced_in_flight() {
    for replace_with in [None, Some("SUB=_2A25ManualReplacementSub")] {
        let initial_sub = if replace_with.is_some() {
            "_2A25InFlightReplaceOldSub"
        } else {
            "_2A25InFlightClearOldSub"
        };
        let fresh_sub = if replace_with.is_some() {
            "_2A25InFlightReplaceRenewedSub"
        } else {
            "_2A25InFlightClearRenewedSub"
        };
        let norm = normalize_weibo_cookie(&sample_devtools_table(
            initial_sub,
            "SyntheticSinaScfInFlight.",
        ))
        .unwrap()
        .unwrap();
        let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
        save_credential_to(store.as_ref(), CredentialKey::WeiboCookie, &norm.serialized).unwrap();

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Arc::new(std::sync::Mutex::new(release_rx));

        let (weibo_api, _) = sso_renewal_mock_servers(
            initial_sub,
            fresh_sub,
            "1000000001",
            Some("1000000001"),
            "9005",
            "SyntheticSinaScfInFlight.",
        );
        let weibo_base = weibo_api.base_url().to_owned();
        let sso_gateway = MockHttpServer::with_handler(move |_req| {
            let _ = entered_tx.send(());
            let _ = w2g_core::lock_mutex(&release_rx).recv_timeout(Duration::from_secs(5));
            let redirect = format!("{weibo_base}/wbsso/login?ticket=ST-inflight&retcode=0");
            MockResponse::html(format!(
                r#"<html><script>location.replace("{redirect}");</script></html>"#
            ))
        });

        let client = Arc::new(
            WeiboClient::builder()
                .credential_store(Arc::clone(&store))
                .resolved_weibo_cookie(ResolvedCredential {
                    value: Some(norm.serialized),
                    source: CredentialSource::Keyring,
                })
                .base_urls(weibo_api.base_url(), weibo_api.base_url())
                .test_sso_login_url(format!("{}/sso/login.php", sso_gateway.base_url()))
                .test_sso_renew_cooldown(Duration::ZERO)
                .build()
                .expect("build client"),
        );

        client
            .get_feed_groups()
            .expect("bind initial account 1000000001");

        let client_bg = Arc::clone(&client);
        let handle =
            std::thread::spawn(move || client_bg.get_group_timeline("110001000000001", None, 20));

        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("SSO renewal entered gateway");

        // Mutate the OS keyring while SSO renewal is pending.
        match replace_with {
            Some(replacement) => {
                save_credential_to(store.as_ref(), CredentialKey::WeiboCookie, replacement)
                    .unwrap();
            }
            None => {
                delete_credential_from(store.as_ref(), CredentialKey::WeiboCookie).unwrap();
            }
        }
        let _ = release_tx.send(());

        let err = handle
            .join()
            .unwrap()
            .expect_err("stale renewal must be discarded without retrying");
        assert!(err.is_login_required());

        // Active jar must NOT have installed the discarded renewal, and timeline was NOT retried.
        assert!(
            client
                .cookie_jar()
                .snapshot()
                .iter()
                .all(|c| c.value != fresh_sub),
            "active cookie jar must not be mutated when keyring changed during renewal"
        );
        let timeline_reqs: Vec<_> = weibo_api
            .requests()
            .into_iter()
            .filter(|r| r.path == "/ajax/feed/friendstimeline")
            .collect();
        assert_eq!(
            timeline_reqs.len(),
            1,
            "original request must not be retried with a discarded renewal"
        );
        assert_eq!(
            store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
            replace_with
        );
        if replace_with.is_some() {
            assert!(
                !CredentialKey::WeiboCookie
                    .login_id("_2A25ManualReplacementSub")
                    .is_rejected(),
                "new manual login must not be marked rejected"
            );
        }
    }
}

#[test]
fn personal_sso_shares_transient_failure_across_concurrent_callers_and_recovers() {
    let norm = normalize_weibo_cookie(&sample_devtools_table(
        "_2A25SharedTransientSub",
        "SyntheticSinaScfTransient.",
    ))
    .unwrap()
    .unwrap();
    let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
    save_credential_to(store.as_ref(), CredentialKey::WeiboCookie, &norm.serialized).unwrap();

    let (weibo_api, _) = sso_renewal_mock_servers(
        "_2A25SharedTransientSub",
        "_2A25AfterSharedTransientSub",
        "1000000001",
        Some("1000000001"),
        "9006",
        "SyntheticSinaScfTransient.",
    );
    let weibo_base = weibo_api.base_url().to_owned();
    let sso_attempts = Arc::new(AtomicUsize::new(0));
    let sso_attempts_bg = Arc::clone(&sso_attempts);
    let sso_gateway = MockHttpServer::with_handler(move |_req| {
        if sso_attempts_bg.fetch_add(1, Ordering::SeqCst) == 0 {
            // Brief delay so sibling callers queue on the single-flight SSO mutex.
            std::thread::sleep(Duration::from_millis(80));
            MockResponse::status(502, "Bad Gateway")
        } else {
            let redirect = format!("{weibo_base}/wbsso/login?ticket=ST-retry&retcode=0");
            MockResponse::html(format!(
                r#"<html><script>location.replace("{redirect}");</script></html>"#
            ))
        }
    });

    let client = Arc::new(
        WeiboClient::builder()
            .credential_store(Arc::clone(&store))
            .resolved_weibo_cookie(ResolvedCredential {
                value: Some(norm.serialized),
                source: CredentialSource::Keyring,
            })
            .base_urls(weibo_api.base_url(), weibo_api.base_url())
            .test_sso_login_url(format!("{}/sso/login.php", sso_gateway.base_url()))
            .test_sso_renew_cooldown(Duration::from_secs(300))
            .test_sso_transient_cooldown(Duration::from_millis(120))
            .build()
            .expect("build client"),
    );

    client
        .get_feed_groups()
        .expect("bind initial account 1000000001");

    let start = Arc::new(Barrier::new(3));
    let handles: Vec<_> = (0..3)
        .map(|_| {
            let c = Arc::clone(&client);
            let b = Arc::clone(&start);
            std::thread::spawn(move || {
                b.wait();
                c.get_group_timeline("110001000000001", None, 20)
            })
        })
        .collect();

    for handle in handles {
        let err = handle
            .join()
            .unwrap()
            .expect_err("concurrent callers must receive shared transient error");
        assert!(
            matches!(err, WeiboError::Network { .. }),
            "expected retryable Network error, got: {err:?}"
        );
        assert_eq!(err.status_code(), Some(502));
    }

    assert_eq!(
        sso_attempts.load(Ordering::SeqCst),
        1,
        "concurrent callers must share one transient SSO failure instead of repeating it"
    );
    assert!(
        !CredentialKey::WeiboCookie
            .login_id("_2A25SharedTransientSub")
            .is_rejected(),
        "transient SSO failure must not mark the personal login rejected"
    );

    // An immediate follow-up call within the transient cooldown still shares the retryable error.
    let cooled_err = client
        .get_group_timeline("110001000000001", None, 20)
        .expect_err("within transient cooldown");
    assert!(matches!(cooled_err, WeiboError::Network { .. }));
    assert_eq!(sso_attempts.load(Ordering::SeqCst), 1);

    // Once the short transient cooldown expires, the next call retries SSO and succeeds.
    std::thread::sleep(Duration::from_millis(150));
    let page = client
        .get_group_timeline("110001000000001", None, 20)
        .expect("caller recovers after transient SSO cooldown");
    assert_eq!(page.items[0].post_id, "9006");
    assert_eq!(sso_attempts.load(Ordering::SeqCst), 2);
}

#[test]
fn personal_sso_renewal_degrades_cleanly_on_retcode_6102_and_honors_cooldown() {
    let norm = normalize_weibo_cookie(&sample_devtools_table(
        "_2A25Retcode6102Sub",
        "SyntheticSinaScf6102.",
    ))
    .unwrap()
    .unwrap();
    let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
    save_credential_to(store.as_ref(), CredentialKey::WeiboCookie, &norm.serialized).unwrap();

    let weibo_api = MockHttpServer::with_handler(|req| match req.path.as_str() {
        "/ajax/feed/allGroups" => all_groups_response("1000000001"),
        "/ajax/feed/friendstimeline" => {
            MockResponse::json(json!({"ok": -100, "url": "https://weibo.com/login.php"}))
        }
        _ => MockResponse::status(404, "Not Found"),
    });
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
            value: Some(norm.serialized),
            source: CredentialSource::Keyring,
        })
        .base_urls(weibo_api.base_url(), weibo_api.base_url())
        .test_sso_login_url(format!("{}/sso/login.php", sso_gateway.base_url()))
        .test_sso_renew_cooldown(Duration::from_secs(300))
        .build()
        .expect("build client");

    client
        .get_feed_groups()
        .expect("bind initial account 1000000001");
    let before = store.get(CredentialKey::WeiboCookie).unwrap().unwrap();

    let err1 = client
        .get_group_timeline("110001000000001", None, 20)
        .unwrap_err();
    assert!(err1.is_login_required());
    assert!(err1.to_string().contains("copy a fresh cookie"));
    assert_eq!(sso_gateway.requests().len(), 1);
    assert_eq!(
        store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
        Some(before.as_str())
    );

    // Second failure within cooldown skips SSO gateway and fails fast.
    let err2 = client
        .get_group_timeline("110001000000001", None, 20)
        .unwrap_err();
    assert!(err2.is_login_required());
    assert_eq!(sso_gateway.requests().len(), 1);
}

#[test]
fn credential_file_renews_same_account_in_memory_and_rejects_backing_login_on_challenge() {
    let tsv = sample_devtools_table("_2A25ReadOnlyFileSub", "SyntheticSinaScfFile.");
    let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
    store
        .set(CredentialKey::WeiboCookie, "untouched_store_sentinel")
        .unwrap();

    let (weibo_api, sso_gateway) = sso_renewal_mock_servers(
        "_2A25ReadOnlyFileSub",
        "_2A25ReadOnlyRenewedSub",
        "1000000001",
        Some("1000000001"),
        "9007",
        "SyntheticSinaScfFile.",
    );
    let client = WeiboClient::builder()
        .credential_store(Arc::clone(&store))
        .resolved_weibo_cookie(ResolvedCredential {
            value: Some(tsv),
            source: CredentialSource::CredentialFile,
        })
        .base_urls(weibo_api.base_url(), weibo_api.base_url())
        .test_sso_login_url(format!("{}/sso/login.php", sso_gateway.base_url()))
        .test_sso_renew_cooldown(Duration::ZERO)
        .build()
        .expect("build credential-file client from DevTools TSV");

    client
        .get_feed_groups()
        .expect("bind account UID in memory");
    let page = client
        .get_group_timeline("110001000000001", None, 20)
        .expect("credential-file session recovers in memory after UID verification");
    assert_eq!(page.items[0].post_id, "9007");
    assert_eq!(
        store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
        Some("untouched_store_sentinel")
    );

    // If a post-renewal request on a read-only CredentialFile is still challenged, the backing
    // CredentialFile LoginId (not the ephemeral renewed SUB) is marked rejected.
    let tsv_reject = sample_devtools_table("_2A25ReadOnlyRejectSub", "SyntheticSinaScfReject.");
    let weibo_reject = MockHttpServer::with_handler(|req| match req.path.as_str() {
        "/ajax/feed/allGroups" => all_groups_response("1000000001"),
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
    let weibo_base = weibo_reject.base_url().to_owned();
    let sso_reject = MockHttpServer::with_handler(move |_req| {
        let redirect = format!("{weibo_base}/wbsso/login?ticket=ST-ro&retcode=0");
        MockResponse::html(format!(
            r#"<html><script>location.replace("{redirect}");</script></html>"#
        ))
    });

    let reject_client = WeiboClient::builder()
        .resolved_weibo_cookie(ResolvedCredential {
            value: Some(tsv_reject),
            source: CredentialSource::CredentialFile,
        })
        .base_urls(weibo_reject.base_url(), weibo_reject.base_url())
        .test_sso_login_url(format!("{}/sso/login.php", sso_reject.base_url()))
        .test_sso_renew_cooldown(Duration::ZERO)
        .build()
        .expect("build reject client");

    reject_client
        .get_feed_groups()
        .expect("bind account UID in memory");
    let err = reject_client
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

#[test]
fn try_bind_account_uid_retries_after_transient_probe_error() {
    let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
    let norm = normalize_weibo_cookie(&sample_devtools_table(
        "_2A25BindRetrySub",
        "SyntheticSinaScfBindRetry.",
    ))
    .expect("normalize DevTools table")
    .expect("non-empty normalized cookie");
    save_credential_to(store.as_ref(), CredentialKey::WeiboCookie, &norm.serialized)
        .expect("save initial cookie");

    let probe_calls = Arc::new(AtomicUsize::new(0));
    let probe_calls_srv = Arc::clone(&probe_calls);
    let weibo_api = MockHttpServer::with_handler(move |req| match req.path.as_str() {
        "/ajax/feed/friendstimeline" => timeline_ok("9010"),
        "/ajax/feed/allGroups" => {
            if probe_calls_srv.fetch_add(1, Ordering::SeqCst) == 0 {
                MockResponse::status(502, "Bad Gateway")
            } else {
                all_groups_response("1000000001")
            }
        }
        _ => MockResponse::status(404, "Not Found"),
    });

    let client = WeiboClient::builder()
        .credential_store(Arc::clone(&store))
        .base_urls(weibo_api.base_url(), weibo_api.base_url())
        .test_sso_login_url(format!("{}/sso/login.php", weibo_api.base_url()))
        .build()
        .expect("build client");

    // First timeline call triggers `try_bind_account_uid_once`, which hits transient 502.
    client
        .get_group_timeline("110001000000001", None, 20)
        .expect("first timeline succeeds");
    assert_eq!(probe_calls.load(Ordering::SeqCst), 1);

    // Second timeline call retries the probe and persists the bound account UID.
    client
        .get_group_timeline("110001000000001", None, 20)
        .expect("second timeline succeeds");
    assert_eq!(probe_calls.load(Ordering::SeqCst), 2);

    let saved = store
        .get(CredentialKey::WeiboCookie)
        .unwrap()
        .expect("saved session");
    let parsed = parse_personal_session(&ResolvedCredential {
        source: CredentialSource::Keyring,
        value: Some(saved),
    })
    .expect("parse bound session");
    assert_eq!(parsed.account_uid.as_deref(), Some("1000000001"));
}

#[test]
fn startup_with_expired_sub_and_persisted_uid_renews_through_wait_for_request() {
    let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
    let future = current_epoch_seconds() + 86_400.0;
    let payload = json!({
        "account_uid": "1000000001",
        "cookies": [
            StorageCookie {
                name: "SUB".to_owned(),
                value: "_2A25ExpiredOnDisk".to_owned(),
                domain: ".weibo.com".to_owned(),
                path: "/".to_owned(),
                expires: Some(1.0),
                http_only: true,
                secure: true,
            },
            StorageCookie {
                name: "SCF".to_owned(),
                value: "SyntheticStartupScf.".to_owned(),
                domain: ".sina.com.cn".to_owned(),
                path: "/".to_owned(),
                expires: Some(future),
                http_only: true,
                secure: true,
            },
        ],
    })
    .to_string();
    save_credential_to(store.as_ref(), CredentialKey::WeiboCookie, &payload)
        .expect("save expired-SUB payload with bound UID");

    let (weibo_api, sso_server) = sso_renewal_mock_servers(
        "_2A25ExpiredOnDisk",
        "_2A25StartupRenewedSub",
        "1000000001",
        Some("1000000001"),
        "9011",
        "SyntheticStartupScf.",
    );

    let client = WeiboClient::builder()
        .credential_store(Arc::clone(&store))
        .base_urls(weibo_api.base_url(), weibo_api.base_url())
        .test_sso_login_url(format!("{}/sso/login.php", sso_server.base_url()))
        .test_sso_renew_cooldown(Duration::ZERO)
        .build()
        .expect("build client from expired SUB + verified UID + Sina SCF");

    let page = client
        .get_group_timeline("110001000000001", None, 20)
        .expect("wait_for_request LoginRequired triggers verified SSO renewal");
    assert_eq!(page.items[0].post_id, "9011");

    let saved = store
        .get(CredentialKey::WeiboCookie)
        .unwrap()
        .expect("persisted renewal");
    assert!(saved.contains("_2A25StartupRenewedSub"));
}

#[derive(Debug)]
struct FailingSetStore {
    inner: MemoryCredentialStore,
    fail_sets: std::sync::atomic::AtomicBool,
}

impl CredentialStore for FailingSetStore {
    fn get(&self, key: CredentialKey) -> Result<Option<String>, CredentialError> {
        self.inner.get(key)
    }

    fn set(&self, key: CredentialKey, value: &str) -> Result<(), CredentialError> {
        if self.fail_sets.load(Ordering::SeqCst) {
            return Err(CredentialError::Backend {
                key: key.env_var(),
                detail: "simulated OS keyring write error".to_owned(),
            });
        }
        self.inner.set(key, value)
    }

    fn delete(&self, key: CredentialKey) -> Result<(), CredentialError> {
        self.inner.delete(key)
    }

    fn backend_label(&self) -> &'static str {
        "FailingSetStore"
    }
}

#[test]
fn keyring_persistence_failure_aborts_renewal_without_mutating_jar_or_rejecting_login() {
    let store = Arc::new(FailingSetStore {
        inner: MemoryCredentialStore::new(),
        fail_sets: std::sync::atomic::AtomicBool::new(false),
    });
    let norm = normalize_weibo_cookie(&sample_devtools_table(
        "_2A25PersistFailSub",
        "SyntheticPersistFailScf.",
    ))
    .expect("normalize DevTools table")
    .expect("non-empty normalized cookie");
    save_credential_to(store.as_ref(), CredentialKey::WeiboCookie, &norm.serialized)
        .expect("save initial cookie");

    let (weibo_api, sso_server) = sso_renewal_mock_servers(
        "_2A25PersistFailSub",
        "_2A25UnpersistedSub",
        "1000000001",
        Some("1000000001"),
        "9012",
        "SyntheticPersistFailScf.",
    );

    let cloned = Arc::clone(&store);
    let dyn_store: Arc<dyn CredentialStore> = cloned;
    let client = WeiboClient::builder()
        .credential_store(dyn_store)
        .base_urls(weibo_api.base_url(), weibo_api.base_url())
        .test_sso_login_url(format!("{}/sso/login.php", sso_server.base_url()))
        .test_sso_renew_cooldown(Duration::ZERO)
        .build()
        .expect("build client");

    client
        .get_feed_groups()
        .expect("bind account UID before write failure");
    store.fail_sets.store(true, Ordering::SeqCst);

    let err = client
        .get_group_timeline("110001000000001", None, 20)
        .unwrap_err();
    assert!(
        matches!(err, WeiboError::Network { .. }),
        "expected transient network error on keyring write failure, got {err:?}"
    );
    assert!(
        !CredentialKey::WeiboCookie
            .login_id("_2A25PersistFailSub")
            .is_rejected(),
        "keyring write failure must not mark the login rejected"
    );
    // Request was NOT retried and active jar was NOT mutated with `_2A25UnpersistedSub`.
    let timeline_reqs: Vec<_> = weibo_api
        .requests()
        .into_iter()
        .filter(|r| r.path == "/ajax/feed/friendstimeline")
        .collect();
    assert_eq!(timeline_reqs.len(), 1);
    assert!(
        !timeline_reqs[0]
            .header("cookie")
            .unwrap_or("")
            .contains("_2A25UnpersistedSub")
    );
}

#[test]
fn pre_flight_stale_keyring_skips_outbound_sso_hops() {
    let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
    let norm = normalize_weibo_cookie(&sample_devtools_table(
        "_2A25PreFlightStaleSub",
        "SyntheticPreFlightScf.",
    ))
    .expect("normalize DevTools table")
    .expect("non-empty normalized cookie");
    save_credential_to(store.as_ref(), CredentialKey::WeiboCookie, &norm.serialized)
        .expect("save initial cookie");

    let (weibo_api, sso_server) = sso_renewal_mock_servers(
        "_2A25PreFlightStaleSub",
        "_2A25ShouldNeverMint",
        "1000000001",
        Some("1000000001"),
        "9013",
        "SyntheticPreFlightScf.",
    );

    let client = WeiboClient::builder()
        .credential_store(Arc::clone(&store))
        .base_urls(weibo_api.base_url(), weibo_api.base_url())
        .test_sso_login_url(format!("{}/sso/login.php", sso_server.base_url()))
        .test_sso_renew_cooldown(Duration::ZERO)
        .build()
        .expect("build client");

    client.get_feed_groups().expect("bind initial account UID");

    // Clear the keyring BEFORE the challenged request runs.
    delete_credential_from(store.as_ref(), CredentialKey::WeiboCookie).expect("clear keyring");

    let err = client
        .get_group_timeline("110001000000001", None, 20)
        .unwrap_err();
    assert!(err.is_login_required());
    assert!(
        sso_server.requests().is_empty(),
        "stale client must not perform outbound SSO hops after keyring was cleared"
    );
}
