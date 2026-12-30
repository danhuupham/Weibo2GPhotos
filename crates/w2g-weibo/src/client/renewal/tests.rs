#[path = "../../../tests/it/common.rs"]
mod common;

use std::cell::Cell;

use common::{MockHttpServer, MockResponse};
use serde_json::json;

use w2g_core::credentials::{
    CredentialKey, CredentialStore, MemoryCredentialStore, ResolvedCredential,
};
use w2g_core::shutdown::StopEvent;

use super::*;
use crate::personal_session::{StoredSession, personal_cookies};
use crate::session::current_epoch_seconds;

const KEY: CredentialKey = CredentialKey::WeiboCookie;
const GROUPS: &str = r#"{"ok":1,"groups":[{"gid":"123","uid":"42"}]}"#;
const REPLACEMENT: &str = "SUB=renewed; Domain=.weibo.com; Path=/; Max-Age=3600; HttpOnly";

fn bound(original: &str, uid: &str) -> String {
    let cookies = if original.starts_with('[') {
        serde_json::from_str(original).unwrap()
    } else {
        personal_cookies(&ResolvedCredential {
            value: Some(original.to_owned()),
            source: CredentialSource::Keyring,
        })
        .unwrap()
    };
    StoredSession::new(cookies, Some(uid.to_owned()))
        .encode()
        .unwrap()
}

fn fixture(original: &str) -> (WeiboClient, Arc<dyn CredentialStore>, StopEvent) {
    let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
    store.set(KEY, &bound(original, "42")).unwrap();
    let stop = StopEvent::new();
    let client = WeiboClient::builder()
        .credential_store(Arc::clone(&store))
        .stop_event(stop.clone())
        .build()
        .unwrap();
    (client, store, stop)
}

fn response(body: &str, cookies: &[&str]) -> (HeaderMap, String) {
    let mut headers = HeaderMap::new();
    for value in cookies {
        headers.append(SET_COOKIE, value.parse().unwrap());
    }
    (headers, body.to_owned())
}

fn attempt(
    client: &WeiboClient,
    next: &Mutex<Option<Instant>>,
    now: Instant,
    get: impl FnMut(&Url, HeaderValue) -> Result<(HeaderMap, String), WeiboError>,
) -> Result<(), WeiboError> {
    client.renew_if_due(client.login_id().unwrap(), next, now, get)
}

#[test]
fn verified_rotation_updates_active_and_restarted_clients_once_per_interval() {
    let (client, store, _) = fixture("SUB=renewable; SUBP=initial; WBPSESS=previous");
    let original = store.get(KEY).unwrap();
    let now = Instant::now();
    let next = Mutex::new(None);
    let calls = Cell::new(0);
    attempt(&client, &next, now, |url, header| {
        assert!(header.is_sensitive());
        let sent = header.to_str().unwrap();
        calls.set(calls.get() + 1);
        match url.as_str() {
            DESKTOP_HOME_URL => {
                assert!(sent.contains("SUB=renewable"));
                Ok(response(
                    "<html></html>",
                    &[
                        REPLACEMENT,
                        "ALF=1800000000; Path=/; Max-Age=7200",
                        "WBPSESS=; Path=/; Max-Age=0",
                        "XSRF-TOKEN=temporary; Path=/",
                        "tracking=ignored; Path=/; Max-Age=90",
                    ],
                ))
            }
            GROUPS_URL => {
                assert!(sent.contains("SUB=renewed") && sent.contains("ALF=1800000000"));
                assert!(
                    !sent.contains("WBPSESS")
                        && !sent.contains("temporary")
                        && !sent.contains("tracking")
                );
                assert_eq!(client.login_id(), Some(KEY.login_id("renewable")));
                assert_eq!(store.get(KEY).unwrap(), original);
                Ok(response(GROUPS, &["SUBP=confirmed; Path=/; Max-Age=3600"]))
            }
            _ => panic!("unexpected renewal endpoint"),
        }
    })
    .unwrap();
    assert_eq!(calls.get(), 2);
    let restarted = WeiboClient::builder()
        .credential_store(store)
        .build()
        .unwrap();
    for current in [&client, &restarted] {
        assert_eq!(current.login_id(), Some(KEY.login_id("renewed")));
        let cookies = current.cookie_jar().snapshot();
        assert_eq!(cookies.len(), 3);
        assert!(cookies.iter().any(|c| c.value == "confirmed"));
        assert!(cookies.iter().any(|c| c.name == "SUB"
            && c.value == "renewed"
            && c.http_only
            && c.secure
            && c.expires.is_some()));
        assert!(
            cookies
                .iter()
                .any(|c| c.name == "ALF" && c.expires.is_some())
        );
    }
    attempt(
        &restarted,
        &next,
        now + INTERVAL - Duration::from_secs(1),
        |_, _| panic!("duplicate renewal"),
    )
    .unwrap();
    attempt(&restarted, &next, now + INTERVAL, |url, _| {
        assert_eq!(url.as_str(), DESKTOP_HOME_URL);
        calls.set(calls.get() + 1);
        Ok(response("<html></html>", &[]))
    })
    .unwrap();
    assert_eq!(calls.get(), 3);
}

#[test]
fn unchanged_sub_can_receive_a_later_server_expiry() {
    let (client, store, _) = fixture("SUB=extended");
    let next = Mutex::new(None);
    let now = Instant::now();
    let extend = |time, seconds| {
        attempt(&client, &next, time, |url, _| {
            Ok(if url.as_str() == DESKTOP_HOME_URL {
                response(
                    "<html></html>",
                    &[&format!("SUB=extended; Path=/; Max-Age={seconds}")],
                )
            } else {
                response(GROUPS, &[])
            })
        })
        .unwrap();
        let saved = client.saved_weibo_credential().unwrap();
        assert_eq!(store.get(KEY).unwrap(), saved.value);
        personal_cookies(&saved).unwrap()[0].expires.unwrap()
    };
    let first = extend(now, 3600);
    assert!(extend(now + INTERVAL, 7200) > first);
    assert_eq!(client.login_id(), Some(KEY.login_id("extended")));
}

#[test]
fn rejected_or_unverified_responses_never_replace_the_working_session() {
    for (i, proof) in [
        r#"{"ok":-100}"#,
        r#"{"ok":1,"groups":[]}"#,
        r#"{"ok":1,"groups":[{"gid":"123","uid":"43"}]}"#,
        r#"{"ok":1,"groups":[{"gid":"123","uid":"42"},{"gid":"123","uid":"43"}]}"#,
        r#"{"ok":1,"groups":[{"gid":"11000123456"}]}"#,
        "not JSON",
        r#"{"ok":0}"#,
    ]
    .into_iter()
    .enumerate()
    {
        let original = format!("SUB=proof{i}");
        let (client, store, _) = fixture(&original);
        let original = store.get(KEY).unwrap().unwrap();
        let before = client.cookie_jar().snapshot();
        let result = attempt(&client, &Mutex::new(None), Instant::now(), |url, _| {
            Ok(if url.as_str() == DESKTOP_HOME_URL {
                response("<html></html>", &[REPLACEMENT])
            } else {
                response(proof, &["SUB=untrusted; Path=/; Max-Age=300"])
            })
        });
        result.expect("a failed proposal cannot discard an authenticated read");
        assert!(!client.login_id().unwrap().is_rejected());
        assert_eq!(store.get(KEY).unwrap().as_ref(), Some(&original));
        assert_eq!(client.cookie_jar().snapshot(), before);
    }
}

#[test]
fn manual_replacement_clear_aba_and_stop_win_during_verification() {
    for action in ["replace", "clear", "restore", "stop"] {
        let (client, store, stop) = fixture("SUB=guarded");
        let original = store.get(KEY).unwrap().unwrap();
        let before = client.cookie_jar().snapshot();
        let result = attempt(&client, &Mutex::new(None), Instant::now(), |url, _| {
            if url.as_str() == DESKTOP_HOME_URL {
                return Ok(response("<html></html>", &[REPLACEMENT]));
            }
            match action {
                "replace" => store.set(KEY, "SUB=manual").unwrap(),
                "clear" => store.delete(KEY).unwrap(),
                "restore" => {
                    store.delete(KEY).unwrap();
                    store.set(KEY, &original).unwrap();
                }
                _ => stop.set(),
            }
            Ok(response(GROUPS, &[]))
        });
        if action == "stop" {
            assert!(result.unwrap_err().is_aborted());
        } else {
            result.unwrap();
        }
        let expected = match action {
            "replace" => Some("SUB=manual"),
            "clear" => None,
            _ => Some(original.as_str()),
        };
        assert_eq!(store.get(KEY).unwrap().as_deref(), expected);
        assert_eq!(client.cookie_jar().snapshot(), before);
    }
}

#[test]
fn a_newer_passive_rotation_wins_while_verifying_the_home_response() {
    let (client, store, _) = fixture("SUB=inflight");
    let next = Mutex::new(None);
    let now = Instant::now();
    attempt(&client, &next, now, |url, _| {
        if url.as_str() == DESKTOP_HOME_URL {
            attempt(&client, &next, now, |_, _| panic!("concurrent refresh")).unwrap();
            return Ok(response("<html></html>", &[REPLACEMENT]));
        }
        let (headers, _) = response(
            GROUPS,
            &[
                "SUB=unverified; Path=/; Max-Age=600",
                "SUBP=newer; Path=/; Max-Age=600",
            ],
        );
        client
            .cookie_jar
            .set_cookies(&mut headers.get_all(SET_COOKIE).iter(), url);
        client
            .keyring_session
            .as_ref()
            .unwrap()
            .record(&client.cookie_jar, url, &headers, Some(1));
        Ok(response(GROUPS, &[]))
    })
    .unwrap();
    assert_eq!(client.login_id(), Some(KEY.login_id("inflight")));
    assert!(
        client
            .cookie_jar
            .snapshot()
            .iter()
            .any(|c| c.name == "SUBP" && c.value == "newer")
    );
    assert!(
        !client
            .cookie_jar
            .snapshot()
            .iter()
            .any(|c| c.value == "unverified")
    );
    assert_eq!(
        client.saved_weibo_credential().unwrap().value,
        store.get(KEY).unwrap()
    );
}

#[test]
fn no_renewal_for_read_only_or_explicit_sessions_and_custom_hosts() {
    for source in [
        CredentialSource::CredentialFile,
        CredentialSource::Explicit,
        CredentialSource::Keyring,
    ] {
        let mut builder = WeiboClient::builder().resolved_weibo_cookie(ResolvedCredential {
            value: Some("SUB=excluded".to_string()),
            source,
        });
        if source == CredentialSource::Keyring {
            let store = Arc::new(MemoryCredentialStore::new());
            store.set(KEY, "SUB=excluded").unwrap();
            builder = builder
                .credential_store(store)
                .base_urls("https://other.invalid", "https://other.invalid");
        }
        let client = builder.build().unwrap();
        let next = Mutex::new(None);
        attempt(&client, &next, Instant::now(), |_, _| {
            panic!("unexpected request")
        })
        .unwrap();
        assert!(next.into_inner().unwrap().is_none());
    }
}

#[test]
fn no_proof_request_after_challenge_deletion_or_transient_failure() {
    for (i, invalid) in [
        "visitor",
        "delete",
        "outage",
        "temporary",
        "narrow",
        "rejected",
    ]
    .into_iter()
    .enumerate()
    {
        let original = format!("SUB=skip{i}");
        let (client, store, _) = fixture(&original);
        let original = store.get(KEY).unwrap().unwrap();
        let result = attempt(&client, &Mutex::new(None), Instant::now(), |url, _| {
            assert_eq!(url.as_str(), DESKTOP_HOME_URL);
            match invalid {
                "visitor" => Ok(response("Sina Visitor System", &[REPLACEMENT])),
                "rejected" => Ok(response(r#"{"ok":-100}"#, &[REPLACEMENT])),
                "delete" => Ok(response("", &["SUB=; Path=/; Max-Age=0"])),
                "outage" => Err(WeiboError::network("temporary failure")),
                "temporary" => Ok(response("", &["SUB=temporary; Path=/"])),
                _ => Ok(response("", &["SUB=narrow; Path=/private; Max-Age=900"])),
            }
        });
        result.unwrap();
        assert!(!client.login_id().unwrap().is_rejected());
        assert_eq!(store.get(KEY).unwrap().as_ref(), Some(&original));
    }
}

#[test]
fn passport_visitor_restore_recovers_expired_7day_sub_and_ignores_anonymous_genvisitor2() {
    let future = current_epoch_seconds() + 30.0 * 86_400.0;
    let initial = serde_json::to_string(&vec![
        StorageCookie {
            name: "SUB".into(),
            value: "_2A25expired7d".into(),
            domain: ".weibo.com".into(),
            path: "/".into(),
            expires: Some(1.0), // Already past 7-day expiry
            secure: true,
            http_only: true,
        },
        StorageCookie {
            name: "SUBP".into(),
            value: "0033subp".into(),
            domain: ".weibo.com".into(),
            path: "/".into(),
            expires: Some(future),
            secure: true,
            http_only: false,
        },
        StorageCookie {
            name: "SRT".into(),
            value: "srt_valid_30d".into(),
            domain: ".passport.weibo.com".into(),
            path: "/".into(),
            expires: Some(future),
            secure: true,
            http_only: true,
        },
        StorageCookie {
            name: "SRF".into(),
            value: "1700000".into(),
            domain: ".passport.weibo.com".into(),
            path: "/".into(),
            expires: Some(future),
            secure: true,
            http_only: false,
        },
    ])
    .unwrap();

    // First verify that an anonymous Visitor `genvisitor2` response (`alt: ""`) and guest
    // `allGroups` (`GUEST_TEMPLATE_UID`) can NEVER overwrite or downgrade the personal session.
    let (client_anon, store_anon, _) = fixture(&initial);
    let recovered_anon = client_anon
        .recover_with_transport(|req, _| {
            let url = match req {
                SsoRequest::Get(u) | SsoRequest::PostForm(u, _) => u,
            };
            let (headers, body) = match url.as_str() {
                PASSPORT_VISITOR_RESTORE_URL => response(
                    r#"window.restore_back && restore_back({"retcode":20000000,"data":null});"#,
                    &[],
                ),
                PASSPORT_GENVISITOR2_URL => response(
                    r#"visitor_gray_callback({"retcode":20000000,"data":{"sub":"_2AkVisitorMustIgnore","subp":"0033vis","alt":"","tid":"t1"}});"#,
                    &["SUB=_2AkVisitorHeader; Domain=.weibo.com; Path=/; Max-Age=3600"],
                ),
                _ => panic!("unexpected endpoint after empty alt: {url}"),
            };
            Ok(SsoResponse {
                status: StatusCode::OK,
                headers,
                body,
            })
        })
        .unwrap_err();
    assert!(recovered_anon.is_login_required());
    assert_eq!(
        store_anon.get(KEY).unwrap().as_deref(),
        Some(bound(&initial, "42").as_str())
    );

    // Now verify real `visitor?a=restore` -> `data.alt` -> `sso/v2/login` (302 + Set-Cookie)
    // + `crossDomainUrlList` mints a fresh `.weibo.com` `SUB` and updates both jar and keyring.
    let (client, store, _) = fixture(&initial);
    assert!(
        client
            .cookie_jar()
            .store_guard()
            .get("weibo.com", "/", "SUB")
            .is_none(),
        "expired 7-day SUB starts absent from live jar"
    );
    let recovered = client
        .recover_with_transport(|req, cookie| {
            let url = match req {
                SsoRequest::Get(u) | SsoRequest::PostForm(u, _) => u,
            };
            let sent = cookie
                .as_ref()
                .and_then(|h| h.to_str().ok())
                .unwrap_or_default();
            match url.as_str() {
                PASSPORT_VISITOR_RESTORE_URL => {
                    assert!(sent.contains("SRT=srt_valid_30d") && !sent.contains("_2A25expired7d"));
                    let (headers, body) = response(
                        r#"window.restore_back && restore_back({"retcode":20000000,"msg":"succ","data":{"alt":"ALT-restored-ticket"}});"#,
                        &[],
                    );
                    Ok(SsoResponse {
                        status: StatusCode::OK,
                        headers,
                        body,
                    })
                }
                u if u.starts_with(PASSPORT_SSO_V2_LOGIN_URL) => {
                    assert!(u.contains("alt=ALT-restored-ticket") && u.contains("savestate=365"));
                    let (mut headers, _) = response(
                        "",
                        &[
                            "SUB=_2A25RestoredAfter7Days; Domain=.weibo.com; Path=/; Max-Age=604800; HttpOnly",
                            "SUBP=0033RestoredSubp; Domain=.weibo.com; Path=/; Max-Age=31536000",
                            "SRT=srt_rotated_30d; Domain=.passport.weibo.com; Path=/; Max-Age=2592000; HttpOnly",
                        ],
                    );
                    headers.insert(LOCATION, DESKTOP_HOME_URL.parse().unwrap());
                    Ok(SsoResponse {
                        status: StatusCode::FOUND,
                        headers,
                        body: String::new(),
                    })
                }
                DESKTOP_HOME_URL => {
                    let (headers, body) = response("<html><body>authenticated</body></html>", &[]);
                    Ok(SsoResponse {
                        status: StatusCode::OK,
                        headers,
                        body,
                    })
                }
                GROUPS_URL => {
                    assert!(sent.contains("SUB=_2A25RestoredAfter7Days"));
                    let (headers, body) = response(GROUPS, &[]);
                    Ok(SsoResponse {
                        status: StatusCode::OK,
                        headers,
                        body,
                    })
                }
                other => panic!("unexpected URL during passport restore: {other}"),
            }
        })
        .unwrap();
    assert!(recovered);
    assert_eq!(
        client.login_id(),
        Some(KEY.login_id("_2A25RestoredAfter7Days"))
    );
    assert_eq!(
        client
            .cookie_jar()
            .store_guard()
            .get("weibo.com", "/", "SUB")
            .unwrap()
            .value(),
        "_2A25RestoredAfter7Days"
    );

    let restarted = WeiboClient::builder()
        .credential_store(store)
        .build()
        .unwrap();
    let snap = restarted.cookie_jar().snapshot();
    assert!(
        snap.iter()
            .any(|c| c.name == "SUB" && c.value == "_2A25RestoredAfter7Days")
    );
    assert!(
        snap.iter()
            .any(|c| c.name == "SRT" && c.value == "srt_rotated_30d")
    );
}

#[test]
fn sina_sso_rolling_renewal_exchanges_service_ticket_and_rejects_guest_template_feed() {
    let future = current_epoch_seconds() + 30.0 * 86_400.0;
    let initial = serde_json::to_string(&vec![
        StorageCookie {
            name: "SUB".into(),
            value: "_2A25day6".into(),
            domain: ".weibo.com".into(),
            path: "/".into(),
            expires: Some(current_epoch_seconds() + 86_400.0),
            secure: true,
            http_only: true,
        },
        StorageCookie {
            name: "SUP".into(),
            value: "cv%3D1%26uid%3D42".into(),
            domain: ".sina.com.cn".into(),
            path: "/".into(),
            expires: Some(future),
            secure: true,
            http_only: false,
        },
        StorageCookie {
            name: "ALC".into(),
            value: "alc_sina_token".into(),
            domain: ".sina.com.cn".into(),
            path: "/".into(),
            expires: Some(future),
            secure: true,
            http_only: true,
        },
    ])
    .unwrap();

    // Guest template UID (`GUEST_TEMPLATE_UID`) on `allGroups` must reject the staged rotation.
    let guest_uid = crate::feed::GUEST_TEMPLATE_UID;
    let guest_groups = format!(
        r#"{{"ok":1,"groups":[{{"gid":"11000{guest_uid}","uid":"{guest_uid}","title":"最新微博"}}]}}"#
    );
    let (guest_client, guest_store, _) = fixture(&initial);
    attempt(
        &guest_client,
        &Mutex::new(None),
        Instant::now(),
        |url, _| {
            Ok(match url.as_str() {
                SINA_UPDATETGT_URL => response("cb({\"retcode\":0});", &[]),
                SINA_AUTOLOGIN_URL => {
                    response(r#"{"retcode":0,"uid":"42","ticket":"ST-guest-test"}"#, &[])
                }
                u if u.starts_with(PASSPORT_WBSSO_LOGIN_URL) => response(
                    "cb({\"retcode\":0});",
                    &["SUB=_2AkGuestSpoof; Domain=.weibo.com; Path=/; Max-Age=604800"],
                ),
                DESKTOP_HOME_URL => response("<html></html>", &[]),
                GROUPS_URL => response(&guest_groups, &[]),
                other => panic!("unexpected guest renewal URL: {other}"),
            })
        },
    )
    .unwrap();
    assert_eq!(
        guest_store.get(KEY).unwrap().as_deref(),
        Some(bound(&initial, "42").as_str())
    );

    // Valid personal `allGroups` (`uid: "42"`) commits both rotated `.sina.com.cn` ALC and new `.weibo.com` SUB.
    let (client, store, _) = fixture(&initial);
    attempt(&client, &Mutex::new(None), Instant::now(), |url, header| {
        let sent = header.to_str().unwrap_or_default();
        Ok(match url.as_str() {
            SINA_UPDATETGT_URL => {
                assert!(sent.contains("ALC=alc_sina_token"));
                response(
                    "cb({\"retcode\":0});",
                    &["ALC=alc_rolled_365d; Domain=.sina.com.cn; Path=/; Max-Age=31536000; HttpOnly"],
                )
            }
            SINA_AUTOLOGIN_URL => {
                assert!(sent.contains("ALC=alc_rolled_365d"));
                response(r#"{"retcode":0,"uid":"42","ticket":"ST-rolled-ticket"}"#, &[])
            }
            u if u.starts_with(PASSPORT_WBSSO_LOGIN_URL) => {
                assert!(u.contains("ticket=ST-rolled-ticket"));
                response(
                    "cb({\"retcode\":0});",
                    &["SUB=_2A25RolledBeforeDay7; Domain=.weibo.com; Path=/; Max-Age=604800; HttpOnly"],
                )
            }
            DESKTOP_HOME_URL => response("<html></html>", &[]),
            GROUPS_URL => {
                assert!(sent.contains("SUB=_2A25RolledBeforeDay7"));
                response(GROUPS, &[])
            }
            other => panic!("unexpected sina renewal URL: {other}"),
        })
    })
    .unwrap();
    assert_eq!(
        client.login_id(),
        Some(KEY.login_id("_2A25RolledBeforeDay7"))
    );
    let saved_cookies = personal_cookies(&ResolvedCredential {
        source: CredentialSource::Keyring,
        value: store.get(KEY).unwrap(),
    })
    .unwrap();
    assert!(
        saved_cookies
            .iter()
            .any(|c| c.name == "SUB" && c.value == "_2A25RolledBeforeDay7")
    );
    assert!(
        saved_cookies
            .iter()
            .any(|c| c.name == "ALC" && c.value == "alc_rolled_365d")
    );
}

#[test]
fn legacy_login_needs_a_trusted_read_and_rejects_another_personal_account() {
    let store = Arc::new(MemoryCredentialStore::new());
    let original = r#"[{"name":"SUB","value":"account-a","domain":".weibo.com"},{"name":"SRT","value":"other-sso","domain":"passport.weibo.com"}]"#;
    store.set(KEY, original).unwrap();
    let build = || {
        WeiboClient::builder()
            .credential_store(store.clone())
            .build()
            .unwrap()
    };
    let client = build();
    assert!(
        !client
            .recover_with_transport(|_, _| panic!("no identity evidence"))
            .unwrap()
    );
    attempt(&client, &Mutex::new(None), Instant::now(), |_, _| {
        panic!("unbound login")
    })
    .unwrap();
    assert_eq!(store.get(KEY).unwrap().as_deref(), Some(original));

    let login = client.login_id().unwrap();
    client.confirm_feed_account(login, "42").unwrap();
    let client = build();
    let before = store.get(KEY).unwrap();
    let mut calls = 0;
    let result = client.recover_with_transport(|req, cookie| {
        calls += 1;
        let SsoRequest::Get(url) = req else {
            panic!("unexpected POST")
        };
        let sent = cookie
            .as_ref()
            .and_then(|c| c.to_str().ok())
            .unwrap_or_default();
        let (headers, body) = match (calls, url.as_str()) {
            (1, PASSPORT_VISITOR_RESTORE_URL) => {
                assert!(sent.contains("SRT=other-sso") && !sent.contains("SUB=account-a"));
                response(
                    r#"restore_back({"retcode":20000000,"data":{"alt":"other-account"}});"#,
                    &[],
                )
            }
            (2, u) if u.starts_with(PASSPORT_SSO_V2_LOGIN_URL) => response(
                "{}",
                &["SUB=account-b; Domain=.weibo.com; Path=/; Max-Age=3600"],
            ),
            (3, DESKTOP_HOME_URL) => response("<html></html>", &[]),
            (4, GROUPS_URL) => {
                assert!(sent.contains("SUB=account-b"));
                response(r#"{"ok":1,"groups":[{"gid":"123","uid":"43"}]}"#, &[])
            }
            _ => panic!("unexpected identity check"),
        };
        Ok(SsoResponse {
            status: StatusCode::OK,
            headers,
            body,
        })
    });
    assert!(result.is_err());
    assert_eq!(calls, 4);
    assert_eq!(store.get(KEY).unwrap(), before);
    assert_eq!(client.login_id(), Some(login));
    assert!(
        client
            .cookie_jar
            .snapshot()
            .iter()
            .any(|c| c.value == "account-a")
    );
}

#[test]
fn final_groups_rotation_requires_its_own_proof_and_never_discards_a_read() {
    for final_proof in ["challenge", "rotate_again", "verified"] {
        let (client, store, _) = fixture("SUB=active-read");
        let before = store.get(KEY).unwrap();
        let login = client.login_id().unwrap();
        let mut calls = 0;
        let read = || -> Result<_, WeiboError> {
            let groups = parse_all_groups_response(&serde_json::from_str(GROUPS).unwrap())?;
            client.confirm_feed_account(login, personal_group_uid(&groups).unwrap())?;
            attempt(&client, &Mutex::new(None), Instant::now(), |url, header| {
                calls += 1;
                let sent = header.to_str().unwrap();
                Ok(match (calls, url.as_str()) {
                    (1, DESKTOP_HOME_URL) => response("<html></html>", &[REPLACEMENT]),
                    (2, GROUPS_URL) => {
                        assert!(sent.contains("SUB=renewed"));
                        response(GROUPS, &["SUB=last; Path=/; Max-Age=3600"])
                    }
                    (3, GROUPS_URL) => {
                        assert!(sent.contains("SUB=last"));
                        match final_proof {
                            "challenge" => response(r#"{"ok":-100}"#, &[]),
                            "rotate_again" => response(GROUPS, &[REPLACEMENT]),
                            _ => response(GROUPS, &[]),
                        }
                    }
                    _ => panic!("verification must be bounded"),
                })
            })?;
            Ok(groups)
        };
        let groups = client
            .execute_personal_read(read, || panic!("active login was not challenged"))
            .unwrap();
        assert_eq!(personal_group_uid(&groups), Some("42"));
        assert_eq!(calls, 3);
        assert!(!login.is_rejected());
        if final_proof == "verified" {
            assert_eq!(client.login_id(), Some(KEY.login_id("last")));
        } else {
            assert_eq!(client.login_id(), Some(login));
            assert_eq!(store.get(KEY).unwrap(), before);
            assert_eq!(client.cookie_jar.snapshot()[0].value, "active-read");
        }
    }
}

#[test]
fn get_feed_groups_rechecks_the_login_after_a_guest_response() {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::feed::GUEST_TEMPLATE_UID;

    for outcome in ["personal", "guest", "other", "unknown"] {
        let (first, store, _) = fixture(&format!("SUB=before-{outcome}"));
        let reader = Arc::new(OnceLock::<WeiboClient>::new());
        let during_request = Arc::clone(&reader);
        let calls = AtomicUsize::new(0);
        let server = MockHttpServer::with_handler(move |_| {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                // Another read finishes adopting a verified sibling rotation while this GET is in flight.
                let client = during_request.get().unwrap();
                assert!(
                    client
                        .keyring_session
                        .as_ref()
                        .unwrap()
                        .adopt_rotation(&client.cookie_jar, None)
                );
                return MockResponse::json(
                    json!({"ok":1,"groups":[{"gid":"123","uid":GUEST_TEMPLATE_UID}]}),
                );
            }
            let group = match outcome {
                "personal" => json!({"gid":"110001000000042","uid":"42"}),
                "guest" => json!({"gid":"123","list_id":format!("11000{GUEST_TEMPLATE_UID}")}),
                "other" => json!({"gid":"110001000000043","uid":"43"}),
                _ => json!({"gid":"110001000000042"}),
            };
            MockResponse::json(json!({"ok":1,"groups":[group]}))
        });
        reader
            .set(
                WeiboClient::builder()
                    .credential_store(Arc::clone(&store))
                    .base_urls(server.base_url(), server.base_url())
                    .build()
                    .unwrap(),
            )
            .unwrap();
        let reader = reader.get().unwrap();
        let sub = format!("after-{outcome}");
        attempt(&first, &Mutex::new(None), Instant::now(), |url, _| {
            Ok(match url.as_str() {
                DESKTOP_HOME_URL => response(
                    "<html></html>",
                    &[&format!("SUB={sub}; Path=/; Max-Age=600")],
                ),
                GROUPS_URL => response(GROUPS, &[]),
                _ => panic!("unexpected renewal request"),
            })
        })
        .unwrap();
        let rotated = store.get(KEY).unwrap();
        let result = reader.get_feed_groups();
        let requests = server.requests();
        assert_eq!(requests.len(), 2, "{outcome}");
        assert!(
            requests
                .iter()
                .all(|r| r.method == "GET" && r.path == "/ajax/feed/allGroups")
        );
        let login = KEY.login_id(&sub);
        assert_eq!(reader.login_id(), Some(login));
        if outcome == "personal" {
            assert_eq!(personal_group_uid(&result.unwrap()), Some("42"));
            assert!(!login.is_rejected());
        } else {
            assert!(result.unwrap_err().is_login_required());
            assert!(login.is_rejected());
            login.set_rejected(false);
        }
        assert_eq!(store.get(KEY).unwrap(), rotated);
    }
}

#[test]
fn stale_client_adopts_only_a_verified_sibling_rotation() {
    let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
    let legacy = r#"[{"name":"SUB","value":"shared-old","domain":".weibo.com"},{"name":"WBPSESS","value":"obsolete","domain":".weibo.com"},{"name":"XSRF-TOKEN","value":"old","domain":".weibo.com"}]"#;
    store.set(KEY, legacy).unwrap();
    let build = || {
        WeiboClient::builder()
            .credential_store(Arc::clone(&store))
            .build()
            .unwrap()
    };
    let first = build();
    let sibling = build();
    let stale = build();
    let url = Url::parse(GROUPS_URL).unwrap();
    let (headers, _) = response(
        GROUPS,
        &[
            "SUBP=refreshed; Path=/; Max-Age=600",
            "SUB=unverified; Path=/; Max-Age=600",
        ],
    );
    first
        .cookie_jar
        .set_cookies(&mut headers.get_all(SET_COOKIE).iter(), &url);
    first
        .keyring_session
        .as_ref()
        .unwrap()
        .record(&first.cookie_jar, &url, &headers, Some(1));
    let passive = stored_session(&first.saved_weibo_credential().unwrap()).unwrap();
    assert!(passive.uid.is_none());
    assert!(passive.cookies.iter().any(|c| c.value == "refreshed"));
    assert_eq!(first.login_id(), Some(KEY.login_id("shared-old")));
    assert!(
        !stale
            .keyring_session
            .as_ref()
            .unwrap()
            .adopt_rotation(&stale.cookie_jar, None)
    );
    assert_eq!(
        stale.saved_weibo_credential().unwrap().value.as_deref(),
        Some(legacy)
    );
    // Reload so lineage must survive serialization, not just the original client.
    let first = build();
    first
        .confirm_feed_account(first.login_id().unwrap(), "42")
        .unwrap();
    attempt(&first, &Mutex::new(None), Instant::now(), |url, _| {
        Ok(match url.as_str() {
            DESKTOP_HOME_URL => response(
                "<html></html>",
                &[
                    "SUB=shared-new; Path=/; Max-Age=3600",
                    "WBPSESS=; Path=/; Max-Age=0",
                    "XSRF-TOKEN=fresh; Path=/; Max-Age=3600",
                ],
            ),
            GROUPS_URL => response(GROUPS, &[]),
            _ => panic!("unexpected renewal"),
        })
    })
    .unwrap();
    let rotated = store.get(KEY).unwrap().unwrap();
    let revision = store.key_revision(KEY).unwrap();
    assert_eq!(first.login_id(), Some(KEY.login_id("shared-new")));
    // Keep recovery eligible but direct both requests to loopback. Only the read may adopt.
    let server = MockHttpServer::from_queue(vec![
        MockResponse::json(json!({"ok": -100})),
        MockResponse::json(json!({"ok": -100})),
        MockResponse::json(json!({"ok": 1})),
    ]);
    let mut headers = HeaderMap::new();
    headers.insert("X-XSRF-TOKEN", HeaderValue::from_static("old"));
    let err = sibling
        .post_json_with_headers(
            &format!("{}/ajax/friendships/create", server.base_url()),
            &json!({"friend_uid": "42"}),
            headers,
            "follow",
        )
        .unwrap_err();
    assert!(err.is_login_required());
    assert_eq!(server.requests().len(), 1);
    assert_eq!(sibling.login_id(), Some(KEY.login_id("shared-old")));
    sibling
        .get_json_with_xsrf(
            &format!("{}/ajax/feed/friendstimeline", server.base_url()),
            &[],
            None,
            true,
            "timeline",
        )
        .unwrap();
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    for (request, (method, token)) in
        requests
            .iter()
            .zip([("POST", "old"), ("GET", "old"), ("GET", "fresh")])
    {
        assert_eq!(request.method, method);
        assert_eq!(request.header("x-xsrf-token"), Some(token));
    }
    assert_eq!(sibling.login_id(), Some(KEY.login_id("shared-new")));
    assert!(
        sibling
            .cookie_jar
            .snapshot()
            .iter()
            .any(|c| c.value == "refreshed")
    );
    assert!(
        !sibling
            .cookie_jar
            .snapshot()
            .iter()
            .any(|c| c.name == "WBPSESS")
    );
    assert_eq!(store.key_revision(KEY).unwrap(), revision);
    assert_eq!(
        sibling.saved_weibo_credential(),
        first.saved_weibo_credential()
    );
    for replacement in [
        None,
        Some(bound("SUB=manual", "42")),
        Some(bound("SUB=other", "43")),
        Some(rotated),
    ] {
        store.delete(KEY).unwrap();
        if let Some(raw) = &replacement {
            store.set(KEY, raw).unwrap();
        }
        assert!(
            !stale
                .recover_with_transport(|_, _| panic!("manual change wins"))
                .unwrap()
        );
        assert_eq!(stale.login_id(), Some(KEY.login_id("shared-old")));
        assert_eq!(store.get(KEY).unwrap(), replacement);
    }
}

#[test]
fn every_sso_only_anchor_throttles_failed_recovery() {
    let mut ids = Vec::new();
    for (name, domain) in [
        ("SCF", "passport.weibo.com"),
        ("SUB", "passport.weibo.com"),
        ("SUB", ".sina.com.cn"),
    ] {
        let raw = format!(
            r#"[{{"name":"SUB","value":"expired","domain":"weibo.com","expires":1}},{{"name":"{name}","domain":"{domain}","value":"only-anchor"}}]"#
        );
        let (client, store, _) = fixture(&raw);
        let login = client.login_id().unwrap();
        assert!(!ids.contains(&login));
        ids.push(login);
        let mut attempts = 0;
        for _ in 0..2 {
            let result = client.execute_personal_read(
                || Err::<(), _>(WeiboError::login_required("missing SUB")),
                || {
                    attempts += 1;
                    client.recover_with_transport(|_, _| Err(WeiboError::network("offline")))
                },
            );
            assert!(result.unwrap_err().is_login_required());
        }
        assert_eq!(attempts, 1);
        assert_eq!(store.key_revision(KEY).unwrap(), 1);
        login.set_rejected(false);
    }
}

#[test]
fn reactive_challenge_recovery_retries_once_and_honors_failure_cooldown() {
    let future = current_epoch_seconds() + 30.0 * 86_400.0;
    let initial = serde_json::to_string(&vec![
        StorageCookie {
            name: "SUB".into(),
            value: "_2A25stale7d".into(),
            domain: ".weibo.com".into(),
            path: "/".into(),
            expires: Some(future),
            secure: true,
            http_only: true,
        },
        StorageCookie {
            name: "SRT".into(),
            value: "srt_token".into(),
            domain: ".passport.weibo.com".into(),
            path: "/".into(),
            expires: Some(future),
            secure: true,
            http_only: true,
        },
    ])
    .unwrap();
    let (client, store, _) = fixture(&initial);
    let original = store.get(KEY).unwrap();
    let old_login = client.login_id().unwrap();
    let challenge = || Err::<(), _>(WeiboError::login_required("read challenged"));
    let first = client.execute_personal_read(challenge, || {
        client.recover_with_transport(|_, _| Err(WeiboError::network("transient outage")))
    });
    assert!(first.unwrap_err().is_login_required());
    assert!(old_login.is_rejected());
    assert_eq!(store.get(KEY).unwrap(), original);
    let blocked = client.execute_personal_read(challenge, || panic!("ignored cooldown"));
    assert!(blocked.unwrap_err().is_login_required());
    let cooldown = client.visitor_remint_cooldown;
    w2g_core::lock_mutex(&client.personal_recovery)
        .last_failed
        .as_mut()
        .unwrap()
        .1 -= cooldown;

    let attempts = Cell::new(0);
    let out = client
        .execute_personal_read(
            || {
                attempts.set(attempts.get() + 1);
                if attempts.get() == 1 {
                    return Err(WeiboError::login_required("read challenged again"));
                }
                assert_eq!(client.login_id(), Some(KEY.login_id("_2A25FreshRetry")));
                Ok("ok_after_sso_recovery")
            },
            || {
                client.recover_with_transport(|req, _| {
                    let url = match req {
                        SsoRequest::Get(u) | SsoRequest::PostForm(u, _) => u,
                    };
                    let (headers, body) = match url.as_str() {
                        PASSPORT_VISITOR_RESTORE_URL => response(
                            r#"restore_back({"retcode":20000000,"data":{"alt":"ALT-retry"}});"#,
                            &[],
                        ),
                        u if u.starts_with(PASSPORT_SSO_V2_LOGIN_URL) => response(
                            "{}",
                            &["SUB=_2A25FreshRetry; Domain=.weibo.com; Path=/; Max-Age=604800"],
                        ),
                        DESKTOP_HOME_URL => response("<html></html>", &[]),
                        GROUPS_URL => response(GROUPS, &[]),
                        other => panic!("unexpected URL: {other}"),
                    };
                    Ok(SsoResponse {
                        status: StatusCode::OK,
                        headers,
                        body,
                    })
                })
            },
        )
        .unwrap();
    assert_ne!(store.get(KEY).unwrap(), original);
    assert_eq!(out, "ok_after_sso_recovery");
    assert_eq!(attempts.get(), 2);
    assert!(!old_login.is_rejected());
    assert!(!client.login_id().unwrap().is_rejected());
}
