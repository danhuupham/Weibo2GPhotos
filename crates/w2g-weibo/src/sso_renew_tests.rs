//! Offline end-to-end tests for silent Sina SSO renewal using the `#[cfg(test)]` loopback seam.

#[path = "../tests/common/mod.rs"]
mod mock_server;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, mpsc};
use std::time::Duration;

use mock_server::{MockHttpServer, MockResponse};
use serde_json::json;
use w2g_core::credentials::{
    CredentialError, CredentialKey, CredentialSource, CredentialStore, MAX_KEYRING_SECRET_BYTES,
    MemoryCredentialStore, ResolvedCredential, delete_credential_from, save_credential_to,
};

use crate::client::WeiboClient;
use crate::models::WeiboError;
use crate::personal_session::parse_personal_session;
use crate::session::{
    StorageCookie, current_epoch_seconds, is_sina_sso_domain, normalize_weibo_cookie,
};
use crate::sso_renew::{TestSsoEndpoints, prepare_weibo_cookie_for_save_with_endpoints};

fn sample_devtools_table(sub: &str, alc: &str) -> String {
    format!(
        concat!(
            "Name\tValue\tDomain\tPath\tExpires / Max-Age\tSize\tHttpOnly\tSecure\tSameSite\n",
            "ALF\t1900000001\t.weibo.com\t/\t2037-01-01T00:00:00.000Z\t10\t\t✓\tNone\n",
            "ALF\t1900000000\t.sina.com.cn\t/\t2037-01-01T00:00:00.000Z\t10\t\t✓\tNone\n",
            "SCF\tSyntheticWeiboScf.\t.weibo.com\t/\t2037-06-01T00:00:00.000Z\t18\t✓\t✓\tNone\n",
            "SCF\tSyntheticSinaScf.\t.sina.com.cn\t/\t2037-06-01T00:00:00.000Z\t17\t✓\t✓\tNone\n",
            "SUB\t{sub}\t.weibo.com\t/\t2037-12-01T00:00:00.000Z\t22\t✓\t✓\tNone\n",
            "SUBP\t0033SyntheticSubp\t.weibo.com\t/\t2037-12-01T00:00:00.000Z\t17\t\t✓\tNone\n",
            "WBPSESS\tSyntheticWbpsess==\tweibo.com\t/\t2037-02-01T00:00:00.000Z\t18\t✓\t✓\t\n",
            "XSRF-TOKEN\tSyntheticXsrf\tweibo.com\t/\tSession\t13\t\t✓\t\n",
            "Name\tValue\tDomain\tPath\tExpires / Max-Age\tSize\tHttpOnly\tSecure\tSameSite\n",
            "ALC\t{alc}\t.login.sina.com.cn\t/\t2037-01-21T00:00:00.000Z\t26\t✓\t✓\tNone\n",
            "SVB\t_2AkSyntheticSvb\t.login.sina.com.cn\t/\t2037-09-23T00:00:00.000Z\t16\t\t✓\t\n",
        ),
        sub = sub,
        alc = alc,
    )
}

fn desktop_home_html(uid: Option<&str>) -> MockResponse {
    match uid {
        Some(id) => MockResponse::html(format!(
            r#"<html><script>window.$CONFIG = {{"uid":{id},"user":{{"id":{id},"idstr":"{id}"}}}};</script><script>location.replace('https://evil.example/ignored');</script></html>"#
        )),
        None => MockResponse::html("<html><title>Weibo</title><body>guest</body></html>"),
    }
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
    expected_alc: &'static str,
) -> (MockHttpServer, MockHttpServer) {
    let weibo_api = MockHttpServer::with_handler(move |req| match req.path.as_str() {
        "/" => {
            let cookie_hdr = req.header("cookie").unwrap_or("");
            if cookie_hdr.contains(&format!("SUB={fresh_sub}")) {
                desktop_home_html(renewed_uid)
                    .with_header("Set-Cookie", "XSRF-TOKEN=FreshXsrfAfterSso; Path=/")
                    .with_header(
                        "Set-Cookie",
                        "WBPSESS=FreshWbpsessAfterSso; Path=/; Max-Age=86400; HttpOnly",
                    )
            } else if cookie_hdr.contains(&format!("SUB={initial_sub}")) {
                desktop_home_html(Some(initial_uid))
            } else {
                MockResponse::status(302, "Found")
                    .with_header("Location", "https://passport.weibo.com/visitor/visitor")
            }
        }
        "/ajax/feed/allGroups" => {
            let cookie_hdr = req.header("cookie").unwrap_or("");
            if cookie_hdr.contains(&format!("SUB={fresh_sub}"))
                || cookie_hdr.contains(&format!("SUB={initial_sub}"))
            {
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
        _ => MockResponse::status(404, "Not Found"),
    });

    let weibo_base = weibo_api.base_url().to_owned();
    let sso_gateway = MockHttpServer::with_handler(move |req| {
        let cookie_hdr = req.header("cookie").unwrap_or("");
        assert!(
            cookie_hdr.contains(&format!("ALC={expected_alc}")),
            "SSO gateway must receive Sina ALC cookie"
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
            "ALC=ALC-RotatedSynthetic; Path=/; Max-Age=2592000; HttpOnly",
        )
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
        jar_cookies.iter().all(|c| !is_sina_sso_domain(&c.domain)
            && !matches!(c.name.as_str(), "ALC" | "SVB" | "SCF" | "ALF")),
        "normal request jar must never retain renewal-only cookies"
    );
}

#[test]
fn personal_session_binds_account_uid_renews_same_account_and_isolates_sso_cookies() {
    let norm = normalize_weibo_cookie(&sample_devtools_table(
        "_2A25SameAcctInitialSub",
        "ALC-SameAcctInitial",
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
        "ALC-SameAcctInitial",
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

    // Step 1: Authenticated personal request binds the verified UID via `GET /` `window.$CONFIG`.
    let groups = client.get_feed_groups().expect("bind account UID");
    assert_eq!(groups.len(), 2);
    let bound_raw = store.get(CredentialKey::WeiboCookie).unwrap().unwrap();
    let bound = parse_personal_session(&ResolvedCredential {
        value: Some(bound_raw),
        source: CredentialSource::Keyring,
    })
    .unwrap();
    assert_eq!(bound.account_uid.as_deref(), Some("1000000001"));

    // Step 2: `friendstimeline` hits `ok: -100`, silently renews via ALC, verifies `window.$CONFIG`.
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
        c.name == "ALC" && c.domain == ".login.sina.com.cn" && c.value == "ALC-RotatedSynthetic"
    }));
    assert!(updated.cookies.iter().any(|c| {
        c.name == "SVB" && c.domain == ".login.sina.com.cn" && c.value == "_2AkSyntheticSvb"
    }));
}

#[test]
fn personal_sso_renewal_rejects_account_mismatch_without_mutating_jar_or_keyring() {
    let norm = normalize_weibo_cookie(&sample_devtools_table(
        "_2A25MismatchInitialSub",
        "ALC-MismatchInitial",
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
        "ALC-MismatchInitial",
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
        "ALC-UnverifiedInitial",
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
        "ALC-UnverifiedInitial",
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

    // Subcase B: Initial account UID is verified, but renewed `GET /` lacks `window.$CONFIG`.
    let (weibo_api_b, sso_gateway_b) = sso_renewal_mock_servers(
        "_2A25NoRenewUidInitialSub",
        "_2A25NoRenewUidFreshSub",
        "1000000001",
        None,
        "9004",
        "ALC-NoRenewUidInitial",
    );
    let norm_b = normalize_weibo_cookie(&sample_devtools_table(
        "_2A25NoRenewUidInitialSub",
        "ALC-NoRenewUidInitial",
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
        let norm = normalize_weibo_cookie(&sample_devtools_table(initial_sub, "ALC-InFlightToken"))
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
            "ALC-InFlightToken",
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
        assert!(
            client
                .cookie_jar()
                .snapshot()
                .iter()
                .all(|c| c.value != fresh_sub)
        );
        let timeline_reqs: Vec<_> = weibo_api
            .requests()
            .into_iter()
            .filter(|r| r.path == "/ajax/feed/friendstimeline")
            .collect();
        assert_eq!(timeline_reqs.len(), 1);
        assert_eq!(
            store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
            replace_with
        );
        if replace_with.is_some() {
            assert!(
                !CredentialKey::WeiboCookie
                    .login_id("_2A25ManualReplacementSub")
                    .is_rejected()
            );
        }
    }
}

#[derive(Clone, Copy)]
enum PostWriteMutationWindow {
    AfterPersistBeforeAdopt,
    AfterAdoptBeforeRetry,
}

fn assert_no_superseded_logins_rejected(
    initial_sub: &str,
    fresh_sub: &str,
    replace_with: Option<&str>,
    context: &str,
) {
    assert!(
        !CredentialKey::WeiboCookie
            .login_id(initial_sub)
            .is_rejected(),
        "initial/same-SUB login must not be rejected ({context})"
    );
    assert!(
        !CredentialKey::WeiboCookie.login_id(fresh_sub).is_rejected(),
        "renewed login must not be rejected ({context})"
    );
    if let Some(replacement) = replace_with
        && let Some(sub) = replacement.strip_prefix("SUB=")
    {
        assert!(
            !CredentialKey::WeiboCookie.login_id(sub).is_rejected(),
            "replacement login must not be rejected ({context})"
        );
    }
}

fn run_post_write_invalidation_case(
    window: PostWriteMutationWindow,
    replace_with: Option<&'static str>,
) {
    let tag = match (window, replace_with.is_some()) {
        (PostWriteMutationWindow::AfterPersistBeforeAdopt, false) => "PostWriteClear",
        (PostWriteMutationWindow::AfterPersistBeforeAdopt, true) => "PostWriteReplace",
        (PostWriteMutationWindow::AfterAdoptBeforeRetry, false) => "PreRetryClear",
        (PostWriteMutationWindow::AfterAdoptBeforeRetry, true) => "PreRetryReplace",
    };
    let initial_sub: &'static str = Box::leak(format!("_2A25{tag}OldSub").into_boxed_str());
    let fresh_sub: &'static str = Box::leak(format!("_2A25{tag}FreshSub").into_boxed_str());
    let alc: &'static str = Box::leak(format!("ALC-{tag}Token").into_boxed_str());

    let norm = normalize_weibo_cookie(&sample_devtools_table(initial_sub, alc))
        .unwrap()
        .unwrap();
    let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
    save_credential_to(store.as_ref(), CredentialKey::WeiboCookie, &norm.serialized).unwrap();

    let (weibo_api, sso_gateway) = sso_renewal_mock_servers(
        initial_sub,
        fresh_sub,
        "1000000001",
        Some("1000000001"),
        "9099",
        alc,
    );

    let store_for_hook = Arc::clone(&store);
    let mutated_once = Arc::new(AtomicBool::new(false));
    let mutate_store = move || {
        if mutated_once.swap(true, Ordering::SeqCst) {
            return;
        }
        match replace_with {
            Some(replacement) => {
                save_credential_to(
                    store_for_hook.as_ref(),
                    CredentialKey::WeiboCookie,
                    replacement,
                )
                .unwrap();
            }
            None => {
                delete_credential_from(store_for_hook.as_ref(), CredentialKey::WeiboCookie)
                    .unwrap();
            }
        }
    };

    let mut builder = WeiboClient::builder()
        .credential_store(Arc::clone(&store))
        .resolved_weibo_cookie(ResolvedCredential {
            value: Some(norm.serialized),
            source: CredentialSource::Keyring,
        })
        .base_urls(weibo_api.base_url(), weibo_api.base_url())
        .test_sso_login_url(format!("{}/sso/login.php", sso_gateway.base_url()))
        .test_sso_renew_cooldown(Duration::ZERO);
    builder = match window {
        PostWriteMutationWindow::AfterPersistBeforeAdopt => {
            builder.test_after_sso_persist_hook(mutate_store)
        }
        PostWriteMutationWindow::AfterAdoptBeforeRetry => {
            builder.test_before_sso_retry_hook(mutate_store)
        }
    };
    let client = Arc::new(builder.build().expect("build client"));
    client
        .get_feed_groups()
        .expect("bind initial account 1000000001");

    // First call hits the deterministic Clear/Replace hook in the exact post-write window.
    let err = client
        .get_group_timeline("110001000000001", None, 20)
        .expect_err("post-write Clear/Replace must discard renewal with zero retry");
    assert!(err.is_login_required());

    // Superseded renewed session must not remain in the active jar and must never be retried.
    assert!(
        client.cookie_jar().snapshot().is_empty(),
        "superseded session cookies must be wiped from active jar ({tag})"
    );
    let timeline_reqs: Vec<_> = weibo_api
        .requests()
        .into_iter()
        .filter(|r| r.path == "/ajax/feed/friendstimeline")
        .collect();
    assert_eq!(
        timeline_reqs.len(),
        1,
        "must not retry challenged request with superseded session ({tag})"
    );
    assert!(
        timeline_reqs[0]
            .header("cookie")
            .unwrap_or("")
            .contains(&format!("SUB={initial_sub}"))
    );

    // Subsequent call on this stale client must NOT reuse any cached `Renewed` outcome, retry,
    // or mark any login rejected (including a replacement keeping the same SUB with a fresh ALC).
    let err_second = client
        .get_group_timeline("110001000000001", None, 20)
        .expect_err("cached renewal must never authorize reuse of a superseded session");
    assert!(err_second.is_login_required());
    assert!(
        err_second
            .to_string()
            .contains("Weibo credential changed during session renewal"),
        "follow-up call must report stale credential without hint rejection ({tag})"
    );
    let timeline_reqs_after: Vec<_> = weibo_api
        .requests()
        .into_iter()
        .filter(|r| r.path == "/ajax/feed/friendstimeline")
        .collect();
    assert_eq!(timeline_reqs_after.len(), 1);
    assert_eq!(sso_gateway.requests().len(), 1);
    assert_eq!(
        store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
        replace_with
    );
    assert_no_superseded_logins_rejected(initial_sub, fresh_sub, replace_with, tag);
}

#[test]
fn post_write_pre_adoption_and_pre_retry_clear_and_replace_never_retry_old_session() {
    run_post_write_invalidation_case(PostWriteMutationWindow::AfterPersistBeforeAdopt, None);
    run_post_write_invalidation_case(
        PostWriteMutationWindow::AfterPersistBeforeAdopt,
        Some("SUB=_2A25AfterWriteReplacementSub"),
    );
    run_post_write_invalidation_case(PostWriteMutationWindow::AfterAdoptBeforeRetry, None);
    run_post_write_invalidation_case(
        PostWriteMutationWindow::AfterAdoptBeforeRetry,
        Some("SUB=_2A25BeforeRetryReplacementSub"),
    );
}

fn run_concurrent_sibling_invalidation_case(
    initial_sub: &'static str,
    fresh_sub: &'static str,
    replace_with: Option<&str>,
    label: &str,
) {
    let norm = normalize_weibo_cookie(&sample_devtools_table(initial_sub, "ALC-SiblingWindow"))
        .unwrap()
        .unwrap();
    let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
    save_credential_to(store.as_ref(), CredentialKey::WeiboCookie, &norm.serialized).unwrap();

    let (weibo_api, _) = sso_renewal_mock_servers(
        initial_sub,
        fresh_sub,
        "1000000001",
        Some("1000000001"),
        "9098",
        "ALC-SiblingWindow",
    );
    let weibo_base = weibo_api.base_url().to_owned();
    let (entered_sso_tx, entered_sso_rx) = mpsc::channel();
    let (release_sso_tx, release_sso_rx) = mpsc::channel();
    let release_sso_rx = Arc::new(std::sync::Mutex::new(release_sso_rx));
    let sso_gateway = MockHttpServer::with_handler(move |_req| {
        let _ = entered_sso_tx.send(());
        let _ = w2g_core::lock_mutex(&release_sso_rx).recv_timeout(Duration::from_secs(5));
        let redirect = format!("{weibo_base}/wbsso/login?ticket=ST-sibling&retcode=0");
        MockResponse::html(format!(
            r#"<html><script>location.replace("{redirect}");</script></html>"#
        ))
    });

    let store_hook = Arc::clone(&store);
    let mutate_once = Arc::new(std::sync::Once::new());
    let replace_for_hook = replace_with.map(str::to_owned);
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
            .test_before_sso_retry_hook(move || {
                mutate_once.call_once(|| match replace_for_hook.as_deref() {
                    Some(replacement) => {
                        save_credential_to(
                            store_hook.as_ref(),
                            CredentialKey::WeiboCookie,
                            replacement,
                        )
                        .unwrap();
                    }
                    None => {
                        delete_credential_from(store_hook.as_ref(), CredentialKey::WeiboCookie)
                            .unwrap();
                    }
                });
            })
            .build()
            .expect("build client"),
    );
    client
        .get_feed_groups()
        .expect("bind initial account 1000000001");

    let c1 = Arc::clone(&client);
    let t1 = std::thread::spawn(move || c1.get_group_timeline("110001000000001", None, 20));
    entered_sso_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("leader entered SSO gateway");

    let c2 = Arc::clone(&client);
    let t2 = std::thread::spawn(move || c2.get_group_timeline("110001000000001", None, 20));
    for _ in 0..100 {
        let count = weibo_api
            .requests()
            .into_iter()
            .filter(|r| r.path == "/ajax/feed/friendstimeline")
            .count();
        if count >= 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = release_sso_tx.send(());

    let err1 = t1
        .join()
        .unwrap()
        .expect_err("leader must fail without retrying superseded session");
    let err2 = t2
        .join()
        .unwrap()
        .expect_err("waiting sibling must not reuse cached Renewed after Clear/Replace");
    assert!(err1.is_login_required());
    assert!(err2.is_login_required());
    assert_no_superseded_logins_rejected(initial_sub, fresh_sub, replace_with, label);

    let timeline_reqs: Vec<_> = weibo_api
        .requests()
        .into_iter()
        .filter(|r| r.path == "/ajax/feed/friendstimeline")
        .collect();
    assert_eq!(timeline_reqs.len(), 2);
    assert!(
        timeline_reqs
            .iter()
            .all(|r| !r.header("cookie").unwrap_or("").contains(fresh_sub))
    );
    assert_eq!(sso_gateway.requests().len(), 1);
}

#[test]
fn concurrent_sibling_cannot_reuse_cached_renewal_after_post_write_clear_or_replace() {
    let same_sub_replacement = normalize_weibo_cookie(&sample_devtools_table(
        "_2A25SiblingSameSubOld",
        "ALC-SiblingSameSubRotated",
    ))
    .unwrap()
    .unwrap()
    .serialized;
    run_concurrent_sibling_invalidation_case(
        "_2A25SiblingClearOldSub",
        "_2A25SiblingClearFreshSub",
        None,
        "sibling-clear",
    );
    run_concurrent_sibling_invalidation_case(
        "_2A25SiblingReplaceOldSub",
        "_2A25SiblingReplaceFreshSub",
        Some("SUB=_2A25SiblingReplacementSub"),
        "sibling-replace",
    );
    run_concurrent_sibling_invalidation_case(
        "_2A25SiblingSameSubOld",
        "_2A25SiblingSameSubFresh",
        Some(same_sub_replacement.as_str()),
        "sibling-same-sub-replace",
    );
}

#[test]
fn personal_sso_shares_transient_failure_across_concurrent_callers_and_recovers() {
    let norm = normalize_weibo_cookie(&sample_devtools_table(
        "_2A25SharedTransientSub",
        "ALC-SharedTransient",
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
        "ALC-SharedTransient",
    );
    let weibo_base = weibo_api.base_url().to_owned();
    let sso_attempts = Arc::new(AtomicUsize::new(0));
    let sso_attempts_bg = Arc::clone(&sso_attempts);
    let sso_gateway = MockHttpServer::with_handler(move |_req| {
        if sso_attempts_bg.fetch_add(1, Ordering::SeqCst) == 0 {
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
        assert!(matches!(err, WeiboError::Network { .. }));
        assert_eq!(err.status_code(), Some(502));
    }

    assert_eq!(sso_attempts.load(Ordering::SeqCst), 1);
    assert!(
        !CredentialKey::WeiboCookie
            .login_id("_2A25SharedTransientSub")
            .is_rejected()
    );

    let cooled_err = client
        .get_group_timeline("110001000000001", None, 20)
        .expect_err("within transient cooldown");
    assert!(matches!(cooled_err, WeiboError::Network { .. }));
    assert_eq!(sso_attempts.load(Ordering::SeqCst), 1);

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
        "ALC-Retcode6102",
    ))
    .unwrap()
    .unwrap();
    let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
    save_credential_to(store.as_ref(), CredentialKey::WeiboCookie, &norm.serialized).unwrap();

    let weibo_api = MockHttpServer::with_handler(|req| match req.path.as_str() {
        "/" => desktop_home_html(Some("1000000001")),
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

    let err2 = client
        .get_group_timeline("110001000000001", None, 20)
        .unwrap_err();
    assert!(err2.is_login_required());
    assert_eq!(sso_gateway.requests().len(), 1);
}

#[test]
fn credential_file_renews_same_account_in_memory_and_rejects_backing_login_on_challenge() {
    let tsv = sample_devtools_table("_2A25ReadOnlyFileSub", "ALC-ReadOnlyFile");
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
        "ALC-ReadOnlyFile",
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

    let tsv_reject = sample_devtools_table("_2A25ReadOnlyRejectSub", "ALC-ReadOnlyReject");
    let weibo_reject = MockHttpServer::with_handler(|req| match req.path.as_str() {
        "/" => desktop_home_html(Some("1000000001")),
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
    let norm = normalize_weibo_cookie(&sample_devtools_table("_2A25BindRetrySub", "ALC-BindRetry"))
        .expect("normalize DevTools table")
        .expect("non-empty normalized cookie");
    save_credential_to(store.as_ref(), CredentialKey::WeiboCookie, &norm.serialized)
        .expect("save initial cookie");

    let probe_calls = Arc::new(AtomicUsize::new(0));
    let probe_calls_srv = Arc::clone(&probe_calls);
    let weibo_api = MockHttpServer::with_handler(move |req| match req.path.as_str() {
        "/ajax/feed/friendstimeline" => timeline_ok("9010"),
        "/" => {
            if probe_calls_srv.fetch_add(1, Ordering::SeqCst) == 0 {
                MockResponse::status(502, "Bad Gateway")
            } else {
                desktop_home_html(Some("1000000001"))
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

    client
        .get_group_timeline("110001000000001", None, 20)
        .expect("first timeline succeeds");
    assert_eq!(probe_calls.load(Ordering::SeqCst), 1);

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
                name: "ALC".to_owned(),
                value: "ALC-StartupRenewal".to_owned(),
                domain: ".login.sina.com.cn".to_owned(),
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
        "ALC-StartupRenewal",
    );

    let client = WeiboClient::builder()
        .credential_store(Arc::clone(&store))
        .base_urls(weibo_api.base_url(), weibo_api.base_url())
        .test_sso_login_url(format!("{}/sso/login.php", sso_server.base_url()))
        .test_sso_renew_cooldown(Duration::ZERO)
        .build()
        .expect("build client from expired SUB + verified UID + Sina ALC");

    let page = client
        .get_group_timeline("110001000000001", None, 20)
        .expect("wait_for_request LoginRequired triggers verified SSO renewal");
    assert_eq!(page.items[0].post_id, "9011");

    let saved = store
        .get(CredentialKey::WeiboCookie)
        .unwrap()
        .expect("persisted renewal");
    assert!(saved.contains("_2A25StartupRenewedSub"));
    assert!(saved.contains("ALC-RotatedSynthetic"));
}

#[derive(Debug)]
struct FailingSetStore {
    inner: MemoryCredentialStore,
    fail_sets: AtomicBool,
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
        fail_sets: AtomicBool::new(false),
    });
    let norm = normalize_weibo_cookie(&sample_devtools_table(
        "_2A25PersistFailSub",
        "ALC-PersistFail",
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
        "ALC-PersistFail",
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
    assert!(matches!(err, WeiboError::Network { .. }));
    assert!(
        !CredentialKey::WeiboCookie
            .login_id("_2A25PersistFailSub")
            .is_rejected()
    );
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
        "ALC-PreFlightStale",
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
        "ALC-PreFlightStale",
    );

    let client = WeiboClient::builder()
        .credential_store(Arc::clone(&store))
        .base_urls(weibo_api.base_url(), weibo_api.base_url())
        .test_sso_login_url(format!("{}/sso/login.php", sso_server.base_url()))
        .test_sso_renew_cooldown(Duration::ZERO)
        .build()
        .expect("build client");

    client.get_feed_groups().expect("bind initial account UID");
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

#[test]
fn try_bind_account_uid_rejects_redirect_without_mutating_cookie_jar() {
    let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
    let norm = normalize_weibo_cookie(&sample_devtools_table(
        "_2A25RedirectBindSub",
        "ALC-RedirectBind",
    ))
    .expect("normalize DevTools table")
    .expect("non-empty normalized cookie");
    save_credential_to(store.as_ref(), CredentialKey::WeiboCookie, &norm.serialized)
        .expect("save initial cookie");

    let weibo_api = MockHttpServer::with_handler(move |req| match req.path.as_str() {
        "/ajax/feed/allGroups" => MockResponse::json(serde_json::json!({
            "ok": 1,
            "groups": [{ "group": [{ "gid": "110001000000001", "title": "最新微博" }] }]
        })),
        "/" => MockResponse::status(302, "Found")
            .with_header("Location", "/login-target")
            .with_header("Set-Cookie", "SUB=_2A25HijackedByRedirect; Path=/"),
        "/login-target" => desktop_home_html(Some("1000000001")),
        _ => MockResponse::status(404, "Not Found"),
    });

    let client = WeiboClient::builder()
        .credential_store(Arc::clone(&store))
        .base_urls(weibo_api.base_url(), weibo_api.base_url())
        .build()
        .expect("build client");

    client
        .get_feed_groups()
        .expect("feed groups succeeds while home probe redirects");

    assert!(
        weibo_api
            .requests()
            .iter()
            .all(|r| r.path != "/login-target"),
        "account binding probe must never follow HTTP redirects"
    );
    assert!(
        client
            .cookie_jar()
            .snapshot()
            .iter()
            .all(|c| c.value != "_2A25HijackedByRedirect"),
        "redirect response must never mutate the active cookie jar"
    );
    let stored = store
        .get(CredentialKey::WeiboCookie)
        .unwrap()
        .expect("stored cookie remains");
    assert!(
        !stored.contains("\"account_uid\""),
        "redirected desktop home probe must not persist an account UID"
    );
}

fn sample_sina_login_only_devtools_table(alc: &str, expires: &str) -> String {
    format!(
        concat!(
            "Name\tValue\tDomain\tPath\tExpires / Max-Age\tSize\tHttpOnly\tSecure\tSameSite\n",
            "ALC\t{alc}\t.login.sina.com.cn\t/\t{expires}\t26\t✓\t✓\tNone\n",
            "ALF\t1900000000\t.sina.com.cn\t/\t2037-01-21T00:00:00.000Z\t10\t\t✓\tNone\n",
            "SCF\tSyntheticSinaLoginScf.\t.sina.com.cn\t/\t2037-10-28T00:00:00.000Z\t22\t✓\t✓\tNone\n",
            "SUB\t_2A25SinaDomainOnlySub\t.sina.com.cn\t/\t2037-12-22T00:00:00.000Z\t22\t✓\t✓\tNone\n",
            "SUBP\t0033SinaDomainSubp\t.sina.com.cn\t/\t2037-12-22T00:00:00.000Z\t18\t\t✓\tNone\n",
            "SVB\t_2AkSyntheticLoginSvb\t.login.sina.com.cn\t/\t2037-09-23T00:00:00.000Z\t21\t\t✓\t\n",
            "U_TRS1\t0000001d.ignored\t.sina.com.cn\t/\t2037-11-22T00:00:00.000Z\t16\t\t\t\n",
            "ULV\t1792323922812:1:1:1::\t.sina.com.cn\t/\t2037-10-13T00:00:00.000Z\t21\t\t\t\n",
        ),
        alc = alc,
        expires = expires,
    )
}

#[test]
fn alc_only_single_table_bootstraps_verified_session_with_bound_uid() {
    let alc_table = sample_sina_login_only_devtools_table(
        "ALC-SingleTableBootstrap",
        "2037-01-21T00:00:00.000Z",
    );

    // Pure offline normalization rejects ALC-only tables without issuing network calls.
    assert!(
        normalize_weibo_cookie(&alc_table)
            .expect_err("offline normalize_weibo_cookie must require weibo.com SUB")
            .is_login_required()
    );

    let (weibo_api, sso_gateway) = sso_renewal_mock_servers(
        "_2A25UnusedOldSub",
        "_2A25BootstrappedWeiboSub",
        "1000000001",
        Some("1000000001"),
        "9021",
        "ALC-SingleTableBootstrap",
    );
    let endpoints = TestSsoEndpoints {
        weibo_base_url: weibo_api.base_url().to_owned(),
        sso_login_url: format!("{}/sso/login.php", sso_gateway.base_url()),
    };

    let norm = prepare_weibo_cookie_for_save_with_endpoints(&alc_table, &endpoints)
        .expect("single-table ALC bootstrap succeeds")
        .expect("non-empty bootstrapped cookie");
    assert!(norm.sso_auto_renew);
    assert_eq!(norm.dropped_count, 2);
    assert!(norm.kept_names.iter().any(|n| n == "SUB"));
    assert!(norm.kept_names.iter().any(|n| n == "SUBP"));
    assert!(norm.serialized.len() <= MAX_KEYRING_SECRET_BYTES);
    assert_eq!(sso_gateway.requests().len(), 1);

    // Persisted payload already binds account_uid and retains fresh weibo.com + rotated ALC cookies.
    let parsed = parse_personal_session(&ResolvedCredential {
        value: Some(norm.serialized.clone()),
        source: CredentialSource::Keyring,
    })
    .expect("parse bootstrapped personal session");
    assert_eq!(parsed.account_uid.as_deref(), Some("1000000001"));
    assert!(parsed.cookies.iter().any(|c| c.domain == ".weibo.com"
        && c.name == "SUB"
        && c.value == "_2A25BootstrappedWeiboSub"));
    assert!(
        parsed
            .cookies
            .iter()
            .any(|c| c.domain == ".login.sina.com.cn"
                && c.name == "ALC"
                && c.value == "ALC-RotatedSynthetic")
    );
    assert!(
        parsed
            .cookies
            .iter()
            .any(|c| c.domain == ".login.sina.com.cn"
                && c.name == "SVB"
                && c.value == "_2AkSyntheticLoginSvb")
    );

    // Client loaded from the bootstrapped keyring entry immediately serves personal feed requests
    // without needing an extra desktop-home UID binding probe.
    let home_reqs_before = weibo_api
        .requests()
        .into_iter()
        .filter(|r| r.path == "/")
        .count();
    let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
    save_credential_to(store.as_ref(), CredentialKey::WeiboCookie, &norm.serialized).unwrap();
    let client = WeiboClient::builder()
        .credential_store(Arc::clone(&store))
        .base_urls(weibo_api.base_url(), weibo_api.base_url())
        .test_sso_login_url(format!("{}/sso/login.php", sso_gateway.base_url()))
        .build()
        .expect("build client from bootstrapped session");
    let page = client
        .get_group_timeline("110001000000001", None, 20)
        .expect("bootstrapped session serves personal timeline");
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].post_id, "9021");
    let home_reqs_after = weibo_api
        .requests()
        .into_iter()
        .filter(|r| r.path == "/")
        .count();
    assert_eq!(
        home_reqs_after, home_reqs_before,
        "account_uid already bound at bootstrap must skip redundant desktop home probe"
    );
}

#[test]
fn alc_only_bootstrap_offline_shortcuts_and_rejection_guards() {
    let unused_api = MockHttpServer::with_handler(|_| MockResponse::status(500, "unexpected call"));
    let unused_sso = MockHttpServer::with_handler(|_| MockResponse::status(500, "unexpected call"));
    let unused_ep = TestSsoEndpoints {
        weibo_base_url: unused_api.base_url().to_owned(),
        sso_login_url: format!("{}/sso/login.php", unused_sso.base_url()),
    };

    // 1. Fresh weibo.com SUB + ALC stays 100% offline with zero network calls.
    let combined = sample_devtools_table("_2A25AlreadyHasSub", "ALC-AlreadyHasSub");
    let norm = prepare_weibo_cookie_for_save_with_endpoints(&combined, &unused_ep)
        .expect("combined table succeeds offline")
        .expect("non-empty cookie");
    assert!(norm.sso_auto_renew);
    assert!(unused_api.requests().is_empty());
    assert!(unused_sso.requests().is_empty());

    // 2. Expired ALC-only table fails locally as expired with zero network calls.
    let expired_alc =
        sample_sina_login_only_devtools_table("ALC-ExpiredOnly", "2020-01-01T00:00:00.000Z");
    let exp_err = prepare_weibo_cookie_for_save_with_endpoints(&expired_alc, &unused_ep)
        .expect_err("expired ALC-only table must fail locally");
    assert!(matches!(
        exp_err,
        WeiboError::LoginRequired { expired: true, .. }
    ));
    assert!(unused_sso.requests().is_empty());

    // 3. `.sina.com.cn` SCF-only table (no weibo.com SUB, no ALC) fails locally with zero network calls.
    let scf_only =
        "SCF\tSyntheticSinaScf.\t.sina.com.cn\t/\t2037-06-01T00:00:00.000Z\t17\t✓\t✓\tNone\n";
    assert!(
        prepare_weibo_cookie_for_save_with_endpoints(scf_only, &unused_ep)
            .expect_err("SCF-only table without ALC or SUB must fail locally")
            .is_login_required()
    );
    assert!(unused_sso.requests().is_empty());

    // 4. Revoked ALC (retcode=6102) fails closed with LoginRequired.
    let valid_alc =
        sample_sina_login_only_devtools_table("ALC-RevokedBootstrap", "2037-01-21T00:00:00.000Z");
    let revoked_sso = MockHttpServer::with_handler(|_| {
        MockResponse::html(
            r#"<html><script>location.replace("https://weibo.com/?retcode=6102");</script></html>"#,
        )
    });
    let revoked_ep = TestSsoEndpoints {
        weibo_base_url: unused_api.base_url().to_owned(),
        sso_login_url: format!("{}/sso/login.php", revoked_sso.base_url()),
    };
    assert!(
        prepare_weibo_cookie_for_save_with_endpoints(&valid_alc, &revoked_ep)
            .expect_err("retcode=6102 must reject bootstrap")
            .is_login_required()
    );

    // 5. Hop JSON uniqueid disagreeing with desktop window.$CONFIG fails closed.
    let mismatch_api = MockHttpServer::with_handler(|req| {
        match req.path.as_str() {
        "/" => desktop_home_html(Some("1000000001")),
        "/wbsso/login" => MockResponse::html(
            r#"<html><script>parent.sinaSSOController.feedBackUrlCallBack({"result":true,"userinfo":{"uniqueid":"1000000002"}});</script></html>"#,
        )
        .with_header(
            "Set-Cookie",
            "SUB=_2A25MismatchSub; Path=/; Max-Age=31536000; HttpOnly",
        ),
        _ => MockResponse::status(404, "Not Found"),
    }
    });
    let mismatch_base = mismatch_api.base_url().to_owned();
    let mismatch_sso = MockHttpServer::with_handler(move |_| {
        let redirect = format!("{mismatch_base}/wbsso/login?ticket=ST-mismatch&retcode=0");
        MockResponse::html(format!(
            r#"<html><script>location.replace("{redirect}");</script></html>"#
        ))
    });
    let mismatch_ep = TestSsoEndpoints {
        weibo_base_url: mismatch_api.base_url().to_owned(),
        sso_login_url: format!("{}/sso/login.php", mismatch_sso.base_url()),
    };
    assert!(
        prepare_weibo_cookie_for_save_with_endpoints(&valid_alc, &mismatch_ep)
            .expect_err("mismatched hop uniqueid vs desktop config must fail closed")
            .is_login_required()
    );
}
