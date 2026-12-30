use std::cell::Cell;

use w2g_core::credentials::{
    CredentialKey, CredentialStore, MemoryCredentialStore, ResolvedCredential,
};
use w2g_core::shutdown::StopEvent;

use super::*;
use crate::session::current_epoch_seconds;

const KEY: CredentialKey = CredentialKey::WeiboCookie;
const GROUPS: &str = r#"{"ok":1,"groups":[{"gid":"123","uid":"42"}]}"#;
const REPLACEMENT: &str = "SUB=renewed; Domain=.weibo.com; Path=/; Max-Age=3600; HttpOnly";

fn fixture(original: &str) -> (WeiboClient, Arc<dyn CredentialStore>, StopEvent) {
    let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
    store.set(KEY, original).unwrap();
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
                assert_eq!(
                    store.get(KEY).unwrap().as_deref(),
                    Some("SUB=renewable; SUBP=initial; WBPSESS=previous")
                );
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
        "not JSON",
        r#"{"ok":0}"#,
    ]
    .into_iter()
    .enumerate()
    {
        let original = format!("SUB=proof{i}");
        let (client, store, _) = fixture(&original);
        let before = client.cookie_jar().snapshot();
        let result = attempt(&client, &Mutex::new(None), Instant::now(), |url, _| {
            Ok(if url.as_str() == DESKTOP_HOME_URL {
                response("<html></html>", &[REPLACEMENT])
            } else {
                response(proof, &["SUB=untrusted; Path=/; Max-Age=300"])
            })
        });
        assert_eq!(result.is_err(), i == 0);
        assert_eq!(client.login_id().unwrap().is_rejected(), i == 0);
        assert_eq!(store.get(KEY).unwrap().as_ref(), Some(&original));
        assert_eq!(client.cookie_jar().snapshot(), before);
    }
}

#[test]
fn manual_replacement_clear_aba_and_stop_win_during_verification() {
    for action in ["replace", "clear", "restore", "stop"] {
        let original = "SUB=guarded";
        let (client, store, stop) = fixture(original);
        let before = client.cookie_jar().snapshot();
        attempt(&client, &Mutex::new(None), Instant::now(), |url, _| {
            if url.as_str() == DESKTOP_HOME_URL {
                return Ok(response("<html></html>", &[REPLACEMENT]));
            }
            match action {
                "replace" => store.set(KEY, "SUB=manual").unwrap(),
                "clear" => store.delete(KEY).unwrap(),
                "restore" => {
                    store.delete(KEY).unwrap();
                    store.set(KEY, original).unwrap();
                }
                _ => stop.set(),
            }
            Ok(response(GROUPS, &[]))
        })
        .unwrap();
        let expected = match action {
            "replace" => Some("SUB=manual"),
            "clear" => None,
            _ => Some(original),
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
        let (headers, _) = response(GROUPS, &["SUB=newer; Path=/; Max-Age=600"]);
        client
            .cookie_jar
            .set_cookies(&mut headers.get_all(SET_COOKIE).iter(), url);
        client.keyring_session.as_ref().unwrap().record(
            &client.cookie_jar,
            url,
            &headers,
            &serde_json::json!({"ok": 1}),
        );
        Ok(response(GROUPS, &[]))
    })
    .unwrap();
    assert_eq!(client.login_id(), Some(KEY.login_id("newer")));
    assert_eq!(client.cookie_jar.snapshot()[0].value, "newer");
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
            builder = builder.base_urls("https://other.invalid", "https://other.invalid");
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
        assert_eq!(
            result.is_err(),
            matches!(invalid, "visitor" | "delete" | "rejected")
        );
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
        Some(initial.as_str())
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
        Some(initial.as_str())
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
    let (client, _store, _) = fixture(&initial);
    let old_login = client.login_id().unwrap();

    // Simulate a sibling worker completing SSO recovery while `execute_personal_request` sees ok=-100:
    // the second attempt sees the rotated SUB and clears any rejection flag.
    let attempts = Cell::new(0);
    let out = client
        .execute_personal_request(|| {
            let n = attempts.get() + 1;
            attempts.set(n);
            if n == 1 {
                // Recovery succeeds before retry:
                client
                    .recover_with_transport(|req, _| {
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
                    .unwrap();
                w2g_core::lock_mutex(&client.personal_recovery).generation += 1;
                return Err(WeiboError::login_required(
                    "Weibo login required (ok: -100)",
                ));
            }
            Ok("ok_after_sso_recovery")
        })
        .unwrap();
    assert_eq!(out, "ok_after_sso_recovery");
    assert_eq!(attempts.get(), 2);
    assert!(!old_login.is_rejected());
    assert!(!client.login_id().unwrap().is_rejected());
}
