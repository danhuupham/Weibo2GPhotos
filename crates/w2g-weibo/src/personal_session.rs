//! Persist only server-issued updates to the same personal keyring session.

use std::sync::{Arc, Mutex};

use reqwest::header::{HeaderMap, SET_COOKIE};
use url::Url;
use w2g_core::credentials::{
    ConditionalSaveOutcome, CredentialBaseline, CredentialKey, CredentialSource, CredentialStore,
    LoginId, MAX_KEYRING_SECRET_BYTES, ResolvedCredential, rotate_credential_if_current,
    rotate_credential_if_unchanged, snapshot_credential_baseline,
};
use w2g_core::logging::{log_info, log_warn};
use w2g_core::shutdown::StopEvent;

use crate::models::WeiboError;
use crate::session::{
    ESSENTIAL_WEIBO_COOKIE_NAMES, StorageCookie, WeiboCookieJar, current_epoch_seconds,
    is_valid_auth_cookie_value, parse_weibo_cookie_str, storage_cookie_from_store,
};

pub(crate) const EXPIRED_HINT: &str =
    "WEIBO_COOKIE may have expired. Sign in to Weibo in your browser and copy a fresh cookie.";

/// Domain family for a stored personal Weibo or Sina SSO cookie.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum PersonalDomainScope {
    /// Desktop Weibo (`weibo.com` or `.weibo.com`).
    WeiboDesktop,
    /// Unified Weibo Passport (`passport.weibo.com` or `.passport.weibo.com`).
    WeiboPassport,
    /// Sina Unified SSO (`login.sina.com.cn` or `.sina.com.cn`).
    SinaSso,
    /// Mobile / cross-domain Weibo Passport (`passport.weibo.cn`, `.passport.weibo.cn`, `.weibo.cn`).
    WeiboCn,
}

impl PersonalDomainScope {
    pub(crate) fn from_domain(domain: &str) -> Option<Self> {
        match domain {
            "weibo.com" | ".weibo.com" => Some(Self::WeiboDesktop),
            "passport.weibo.com" | ".passport.weibo.com" => Some(Self::WeiboPassport),
            "login.sina.com.cn" | ".sina.com.cn" => Some(Self::SinaSso),
            "passport.weibo.cn" | ".passport.weibo.cn" | ".weibo.cn" => Some(Self::WeiboCn),
            _ => None,
        }
    }

    pub(crate) const fn store_domain_keys(self) -> &'static [&'static str] {
        match self {
            Self::WeiboDesktop => &["weibo.com"],
            Self::WeiboPassport => &["passport.weibo.com"],
            Self::SinaSso => &["login.sina.com.cn", "sina.com.cn"],
            Self::WeiboCn => &["passport.weibo.cn", "weibo.cn"],
        }
    }
}

pub(crate) fn is_desktop_sub_cookie(cookie: &StorageCookie) -> bool {
    cookie.name == "SUB"
        && !cookie.value.is_empty()
        && PersonalDomainScope::from_domain(&cookie.domain)
            == Some(PersonalDomainScope::WeiboDesktop)
}

/// Return `true` when `cookies` include long-lived Weibo Passport or Sina SSO cookies capable of
/// minting a fresh `weibo.com` `SUB` session without interactive re-login.
pub(crate) fn has_recoverable_sso_cookies(cookies: &[StorageCookie]) -> bool {
    cookies.iter().any(|c| {
        !c.value.is_empty()
            && match PersonalDomainScope::from_domain(&c.domain) {
                Some(PersonalDomainScope::WeiboPassport) => {
                    matches!(c.name.as_str(), "SRT" | "SRF" | "ALC" | "SCF" | "SUB")
                }
                Some(PersonalDomainScope::SinaSso) => {
                    matches!(c.name.as_str(), "SUP" | "ALC" | "SUB")
                }
                _ => false,
            }
    })
}

pub(crate) fn encode_personal_cookies_for_keyring(
    cookies: &[StorageCookie],
) -> Result<String, WeiboError> {
    let mut ordered = cookies.to_vec();
    ordered.sort_by_key(|c| {
        let scope_rank = PersonalDomainScope::from_domain(&c.domain);
        let name_rank = ESSENTIAL_WEIBO_COOKIE_NAMES
            .iter()
            .position(|&name| name == c.name)
            .unwrap_or(usize::MAX);
        (scope_rank, name_rank)
    });

    let drop_predicates: [&dyn Fn(&StorageCookie) -> bool; 5] = [
        &|c| c.name == "XSRF-TOKEN",
        &|c| c.name == "WBPSESS",
        &|c| c.name == "SSOLoginState",
        &|c| PersonalDomainScope::from_domain(&c.domain) == Some(PersonalDomainScope::WeiboCn),
        &|c| {
            c.name == "SUBP"
                && PersonalDomainScope::from_domain(&c.domain)
                    != Some(PersonalDomainScope::WeiboDesktop)
        },
    ];

    let mut serialized = serde_json::to_string(&ordered)
        .map_err(|_| WeiboError::network("Could not encode Weibo session cookies"))?;
    for should_drop in drop_predicates {
        if serialized.len() <= MAX_KEYRING_SECRET_BYTES {
            break;
        }
        ordered.retain(|c| !should_drop(c));
        serialized = serde_json::to_string(&ordered)
            .map_err(|_| WeiboError::network("Could not encode Weibo session cookies"))?;
    }
    if serialized.len() > MAX_KEYRING_SECRET_BYTES {
        return Err(WeiboError::network(format!(
            "Weibo session cookies are {} bytes, exceeding the {MAX_KEYRING_SECRET_BYTES}-byte OS keyring limit",
            serialized.len()
        )));
    }
    Ok(serialized)
}

/// Read an imported header or stored cookies with server-provided scope and expiration.
/// An expired personal login must never silently turn into Visitor access.
pub fn personal_cookies(resolved: &ResolvedCredential) -> Result<Vec<StorageCookie>, WeiboError> {
    let raw = resolved.value.as_deref().unwrap_or_default();
    if matches!(
        resolved.source,
        CredentialSource::Keyring | CredentialSource::CredentialFile
    ) && raw.starts_with('[')
    {
        let invalid =
            || WeiboError::login_required("Invalid stored WEIBO_COOKIE. Save a fresh cookie.");
        let Ok(mut cookies) = serde_json::from_str::<Vec<StorageCookie>>(raw) else {
            return Err(invalid());
        };
        if cookies.iter().any(|c| {
            !ESSENTIAL_WEIBO_COOKIE_NAMES.contains(&c.name.as_str())
                || !is_valid_auth_cookie_value(&c.value)
                || PersonalDomainScope::from_domain(&c.domain).is_none()
                || c.path != "/"
        }) {
            return Err(invalid());
        }
        let allow_sso_recovery = resolved.source == CredentialSource::Keyring;
        if !cookies.iter().any(is_desktop_sub_cookie)
            && !(allow_sso_recovery && has_recoverable_sso_cookies(&cookies))
        {
            return Err(invalid());
        }
        let now = current_epoch_seconds();
        cookies.retain(|c| c.expires.is_none_or(|exp| exp > now));
        if !cookies.iter().any(is_desktop_sub_cookie)
            && !(allow_sso_recovery && has_recoverable_sso_cookies(&cookies))
        {
            return Err(WeiboError::LoginRequired {
                message: "WEIBO_COOKIE expired. Sign in to Weibo and copy a fresh cookie."
                    .to_owned(),
                expired: true,
            });
        }
        return Ok(cookies);
    }
    let pairs = parse_weibo_cookie_str(raw)?.unwrap_or_default();
    Ok(pairs
        .into_iter()
        .map(|(name, value)| StorageCookie {
            name,
            value,
            domain: ".weibo.com".to_owned(),
            path: "/".to_owned(),
            expires: None,
            secure: true,
            http_only: false,
        })
        .collect())
}

/// Only the desktop `weibo.com` `SUB` (or recoverable SSO anchor while `SUB` awaits restoration)
/// identifies the personal login. Companion cookies can rotate on public pages.
#[must_use]
pub fn personal_login_id(cookies: &[StorageCookie]) -> Option<LoginId> {
    if let Some(sub) = cookies.iter().find(|c| is_desktop_sub_cookie(c)) {
        return Some(CredentialKey::WeiboCookie.login_id(&sub.value));
    }
    for name in ["SRT", "SUP", "ALC", "SRF"] {
        if let Some(sso) = cookies.iter().find(|c| {
            c.name == name
                && !c.value.is_empty()
                && matches!(
                    PersonalDomainScope::from_domain(&c.domain),
                    Some(PersonalDomainScope::WeiboPassport | PersonalDomainScope::SinaSso)
                )
        }) {
            return Some(CredentialKey::WeiboCookie.login_id(&format!("sso:{name}:{}", sso.value)));
        }
    }
    None
}

pub(crate) struct Renewal<'a> {
    pub baseline: &'a CredentialBaseline,
    pub live_jar: &'a WeiboCookieJar,
    pub stop: Option<&'a StopEvent>,
}

#[derive(Debug)]
pub(crate) struct KeyringSession {
    store: Arc<dyn CredentialStore>,
    saved: Mutex<(ResolvedCredential, Option<LoginId>)>,
}

impl KeyringSession {
    pub(crate) fn saved_credential(&self) -> ResolvedCredential {
        w2g_core::lock_mutex(&self.saved).0.clone()
    }

    pub(crate) fn login_id(&self) -> Option<LoginId> {
        w2g_core::lock_mutex(&self.saved).1
    }

    pub(crate) fn new(
        store: Arc<dyn CredentialStore>,
        saved: ResolvedCredential,
        cookies: &[StorageCookie],
    ) -> Self {
        Self {
            store,
            saved: Mutex::new((saved, personal_login_id(cookies))),
        }
    }

    pub(crate) fn record(
        &self,
        jar: &WeiboCookieJar,
        url: &Url,
        headers: &HeaderMap,
        payload: &serde_json::Value,
    ) {
        if !headers.contains_key(SET_COOKIE)
            || payload.get("ok").and_then(serde_json::Value::as_i64) != Some(1)
            || url.scheme() != "https"
            || url.host_str() != Some("weibo.com")
            || url.port().is_some()
        {
            return;
        }
        self.save_updates(None, || persistent_updates(jar, url, headers));
    }

    pub(crate) fn renewal_baseline(
        &self,
        saved: &ResolvedCredential,
    ) -> Option<CredentialBaseline> {
        let baseline =
            snapshot_credential_baseline(self.store.as_ref(), CredentialKey::WeiboCookie).ok()?;
        baseline
            .map_value(|v| Some(v) == saved.value.as_deref())?
            .then_some(baseline)
    }

    pub(crate) fn save_updates(
        &self,
        renewal: Option<Renewal<'_>>,
        collect: impl FnOnce() -> Vec<StorageCookie>,
    ) -> &'static str {
        // Match passive headers against the jar under the same lock as persistence.
        let mut state = w2g_core::lock_mutex(&self.saved);
        let (saved, login) = &mut *state;
        if saved.source != CredentialSource::Keyring
            || renewal.as_ref().is_some_and(|r| {
                r.baseline.map_value(|v| Some(v) == saved.value.as_deref()) != Some(true)
                    || login.is_some_and(LoginId::is_rejected)
            })
        {
            return "superseded";
        }
        let updates = collect();
        if updates.is_empty() {
            return "unchanged";
        }
        let Ok(mut cookies) = personal_cookies(saved) else {
            return "invalid";
        };
        let old_expiry = sub_expiry(&cookies);
        cookies.retain(|c| {
            ESSENTIAL_WEIBO_COOKIE_NAMES.contains(&c.name.as_str())
                && PersonalDomainScope::from_domain(&c.domain).is_some()
        });
        for update in &updates {
            let Some(update_scope) = PersonalDomainScope::from_domain(&update.domain) else {
                continue;
            };
            if update.is_removal() {
                if update.name == "SUB" && update_scope == PersonalDomainScope::WeiboDesktop {
                    return "invalid";
                }
                cookies.retain(|c| {
                    !(c.name == update.name
                        && PersonalDomainScope::from_domain(&c.domain) == Some(update_scope))
                });
            } else if let Some(old) = cookies.iter_mut().find(|c| {
                c.name == update.name
                    && PersonalDomainScope::from_domain(&c.domain) == Some(update_scope)
            }) {
                old.clone_from(update);
            } else {
                cookies.push(update.clone());
            }
        }
        if !cookies.iter().any(is_desktop_sub_cookie) {
            return "invalid";
        }
        let Ok(next) = encode_personal_cookies_for_keyring(&cookies) else {
            return "invalid";
        };
        let Some(previous) = saved.value.as_deref() else {
            return "superseded";
        };
        if previous == next {
            return "unchanged";
        }
        let result = if let Some(r) = &renewal {
            rotate_credential_if_unchanged(self.store.as_ref(), r.baseline, &next, r.stop)
                .map(|outcome| outcome == ConditionalSaveOutcome::Saved)
        } else {
            rotate_credential_if_current(
                self.store.as_ref(),
                CredentialKey::WeiboCookie,
                previous,
                &next,
            )
        };
        match result {
            Ok(true) => {
                if let Some(r) = renewal {
                    r.live_jar.apply_personal_updates(&updates);
                }
                let next_login = personal_login_id(&cookies);
                let rotated = *login != next_login;
                let extended = old_expiry
                    .zip(sub_expiry(&cookies))
                    .is_some_and(|(old, new)| new > old);
                saved.value = Some(next);
                *login = next_login;
                drop(state);
                log_info(
                    "weibo.session",
                    Some("weibo_cookie_updated"),
                    &[
                        ("sub_rotated", rotated.into()),
                        ("expiry_extended", extended.into()),
                    ],
                    "Saved server-issued Weibo cookie updates.",
                );
                "saved"
            }
            Ok(false) => "superseded",
            Err(_) => {
                drop(state);
                log_warn(
                    "weibo.session",
                    Some("cookie_save_failed"),
                    &[],
                    "Could not save the updated Weibo cookie to the OS keyring. The current session can continue.",
                );
                "save_failed"
            }
        }
    }
}

fn sub_expiry(cookies: &[StorageCookie]) -> Option<f64> {
    cookies
        .iter()
        .find(|c| is_desktop_sub_cookie(c))
        .and_then(|c| c.expires)
}

pub(crate) fn persistent_updates(
    jar: &WeiboCookieJar,
    url: &Url,
    headers: &HeaderMap,
) -> Vec<StorageCookie> {
    // Match this response against the jar so a delayed response cannot roll back a newer cookie.
    let store = jar.store_guard();
    headers
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|header| {
            let parsed = cookie_store::Cookie::parse(header.to_str().ok()?, url).ok()?;
            if !ESSENTIAL_WEIBO_COOKIE_NAMES.contains(&parsed.name())
                || !parsed.domain.matches(url)
                || parsed.path.as_ref() != "/"
                || parsed.partitioned() == Some(true)
            {
                return None;
            }
            let parsed_sc = storage_cookie_from_store(&parsed);
            PersonalDomainScope::from_domain(&parsed_sc.domain)?;
            let domain_key = String::from(&parsed.domain);
            let active = store.get(&domain_key, "/", parsed.name());
            if parsed.is_expired() || parsed.value().is_empty() {
                return active
                    .is_none_or(|c| c.value().is_empty())
                    .then_some(parsed_sc);
            }
            if !parsed.is_persistent() || !is_valid_auth_cookie_value(parsed.value()) {
                return None;
            }
            let active = active?;
            (active.domain == parsed.domain
                && active.value() == parsed.value()
                && active.is_persistent())
            .then(|| storage_cookie_from_store(active))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use reqwest::cookie::CookieStore as _;
    use serde_json::json;
    use w2g_core::credentials::MemoryCredentialStore;

    use super::*;
    use crate::WeiboClient;

    const KEY: CredentialKey = CredentialKey::WeiboCookie;
    const ORIGINAL: &str = "SUB=original; SUBP=companion";

    fn credential(store: &dyn CredentialStore) -> ResolvedCredential {
        ResolvedCredential {
            value: store.get(KEY).unwrap(),
            source: CredentialSource::Keyring,
        }
    }

    fn test_session(store: &Arc<dyn CredentialStore>) -> KeyringSession {
        let saved = credential(store.as_ref());
        let cookies = personal_cookies(&saved).unwrap();
        KeyringSession::new(Arc::clone(store), saved, &cookies)
    }

    fn respond(
        session: &KeyringSession,
        jar: &WeiboCookieJar,
        origin: &str,
        ok: i64,
        values: &[&str],
    ) {
        let url = Url::parse(origin).unwrap();
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append(SET_COOKIE, value.parse().unwrap());
        }
        jar.set_cookies(&mut headers.get_all(SET_COOKIE).iter(), &url);
        session.record(jar, &url, &headers, &json!({"ok": ok}));
    }

    #[test]
    fn server_rotation_survives_restart_with_its_scope_and_expiry() {
        let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
        store.set(KEY, ORIGINAL).unwrap();
        let session = test_session(&store);
        let initial_login = session.login_id();
        let jar = WeiboCookieJar::new();
        respond(
            &session,
            &jar,
            "https://weibo.com/ajax/test",
            1,
            &[
                "SUB=rotated; Path=/; Max-Age=3600; HttpOnly",
                "XSRF-TOKEN=temporary; Path=/",
                "tracker=irrelevant; Path=/; Max-Age=3600",
            ],
        );
        respond(
            &session,
            &jar,
            "https://weibo.com/ajax/test",
            1,
            &["WBPSESS=updated; Domain=.weibo.com; Path=/; Max-Age=1800"],
        );
        let saved = credential(store.as_ref());
        assert_eq!(session.saved_credential(), saved);
        assert_ne!(session.login_id(), initial_login);
        assert_eq!(session.login_id(), Some(KEY.login_id("rotated")));
        let client = WeiboClient::builder()
            .credential_store(store)
            .resolved_weibo_cookie(saved)
            .build()
            .unwrap();
        assert!(!format!("{client:?}").contains("rotated"));
        let cookies = client.cookie_jar().snapshot();
        assert_eq!(cookies.len(), 3);
        assert!(cookies.iter().any(|c| c.value == "companion"));
        assert!(
            cookies
                .iter()
                .any(|c| c.value == "updated" && c.domain == ".weibo.com")
        );
        let sub = cookies.iter().find(|c| c.name == "SUB").unwrap();
        assert_eq!(sub.value, "rotated");
        assert_eq!(sub.domain, "weibo.com");
        assert!(sub.secure && sub.http_only);
        assert!(sub.expires.unwrap() > current_epoch_seconds());
    }

    #[test]
    fn rotating_login_does_not_restore_a_removed_companion_cookie() {
        let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
        store.set(KEY, ORIGINAL).unwrap();
        let session = test_session(&store);
        let jar = WeiboCookieJar::new();
        respond(
            &session,
            &jar,
            "https://weibo.com/",
            1,
            &[
                "SUB=rotated; Path=/; Max-Age=60",
                "SUBP=; Path=/; Max-Age=0",
            ],
        );
        let saved = credential(store.as_ref());
        let cookies = personal_cookies(&saved).unwrap();
        assert_eq!(cookies.len(), 1);
        assert_eq!(cookies[0].value, "rotated");
        respond(
            &session,
            &jar,
            "https://weibo.com/",
            1,
            &["SUB=; Path=/; Max-Age=0", "SUBP=orphan; Path=/; Max-Age=60"],
        );
        assert_eq!(credential(store.as_ref()), saved);
    }

    #[test]
    fn failed_or_untrusted_responses_and_stale_clients_cannot_replace_the_entry() {
        let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
        store.set(KEY, ORIGINAL).unwrap();
        let session = test_session(&store);
        let jar = WeiboCookieJar::new();
        let home = "https://weibo.com/";
        let valid = "SUB=updated; Path=/; Max-Age=60";
        for (url, ok, header) in [
            (home, -100, valid),
            (home, 0, valid),
            ("http://weibo.com/", 1, valid),
            (
                "https://other.weibo.com/",
                1,
                "SUB=updated; Domain=.weibo.com; Path=/; Max-Age=60",
            ),
            (home, 1, "SUB=temporary; Path=/"),
            (home, 1, "SUB=removed; Path=/; Max-Age=0"),
            (home, 1, "SUB=narrow; Path=/other; Max-Age=60"),
        ] {
            respond(&session, &jar, url, ok, &[header]);
            assert_eq!(store.get(KEY).unwrap().as_deref(), Some(ORIGINAL));
        }
        store.set(KEY, "SUB=manual").unwrap();
        respond(&session, &jar, home, 1, &[valid]);
        assert_eq!(store.get(KEY).unwrap().as_deref(), Some("SUB=manual"));
        store.delete(KEY).unwrap();
        respond(&session, &jar, home, 1, &[valid]);
        assert!(store.get(KEY).unwrap().is_none());
    }

    #[test]
    fn stored_file_session_preserves_readiness_without_writing_back() {
        let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
        store.set(KEY, ORIGINAL).unwrap();
        let saved = ResolvedCredential {
            source: CredentialSource::CredentialFile,
            value: Some(ORIGINAL.to_owned()),
        };
        let client = WeiboClient::builder()
            .credential_store(Arc::clone(&store))
            .resolved_weibo_cookie(saved.clone())
            .build()
            .unwrap();
        assert_eq!(client.saved_weibo_credential().as_ref(), Some(&saved));

        let session = KeyringSession::new(
            Arc::clone(&store),
            saved.clone(),
            &personal_cookies(&saved).unwrap(),
        );
        respond(
            &session,
            client.cookie_jar(),
            "https://weibo.com/",
            1,
            &["SUB=rotated; Path=/; Max-Age=3600"],
        );
        assert_eq!(session.saved_credential(), saved);
        assert_eq!(store.get(KEY).unwrap().as_deref(), Some(ORIGINAL));
    }

    #[test]
    fn expired_saved_login_is_fatal_and_redacted() {
        for source in [CredentialSource::Keyring, CredentialSource::CredentialFile] {
            let saved = ResolvedCredential {
                source,
                value: Some(
                    r#"[{"name":"SUB","value":"old_secret","domain":"weibo.com","expires":1}]"#
                        .to_owned(),
                ),
            };
            let err = personal_cookies(&saved).unwrap_err();
            assert!(err.is_login_required());
            assert!(matches!(
                err,
                WeiboError::LoginRequired { expired: true, .. }
            ));
            assert!(!err.to_string().contains("old_secret"));
        }
    }

    #[test]
    fn keyring_sso_cookies_remain_recoverable_after_7day_sub_expiry_and_trim_within_budget() {
        let future = current_epoch_seconds() + 30.0 * 86_400.0;
        let stored = serde_json::to_string(&vec![
            StorageCookie {
                name: "SUB".into(),
                value: "expired_7d_sub".into(),
                domain: ".weibo.com".into(),
                path: "/".into(),
                expires: Some(1.0),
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
                value: "passport_srt".into(),
                domain: ".passport.weibo.com".into(),
                path: "/".into(),
                expires: Some(future),
                secure: true,
                http_only: true,
            },
            StorageCookie {
                name: "SUB".into(),
                value: "sina_sso_sub".into(),
                domain: ".sina.com.cn".into(),
                path: "/".into(),
                expires: Some(future),
                secure: true,
                http_only: true,
            },
        ])
        .unwrap();

        // Keyring sessions retain unexpired SSO cookies so WeiboClient can silently restore SUB.
        let keyring_cookies = personal_cookies(&ResolvedCredential {
            source: CredentialSource::Keyring,
            value: Some(stored.clone()),
        })
        .unwrap();
        assert!(!keyring_cookies.iter().any(is_desktop_sub_cookie));
        assert!(has_recoverable_sso_cookies(&keyring_cookies));
        assert!(personal_login_id(&keyring_cookies).is_some());

        // Read-only credential files cannot write back rotated SUB tokens, so expired SUB stays fatal.
        let file_err = personal_cookies(&ResolvedCredential {
            source: CredentialSource::CredentialFile,
            value: Some(stored),
        })
        .unwrap_err();
        assert!(matches!(
            file_err,
            WeiboError::LoginRequired { expired: true, .. }
        ));

        // Oversized auxiliary cookies (`XSRF-TOKEN`, `WBPSESS`) trim cleanly under 2,560 bytes
        // without dropping `.weibo.com` `SUB` or SSO renewal tokens.
        let big_aux = "x".repeat(1_200);
        let cookies = vec![
            StorageCookie {
                name: "SUB".into(),
                value: "_2A25desktop".into(),
                domain: ".weibo.com".into(),
                path: "/".into(),
                expires: Some(future),
                secure: true,
                http_only: true,
            },
            StorageCookie {
                name: "SRT".into(),
                value: "srt_keep".into(),
                domain: ".passport.weibo.com".into(),
                path: "/".into(),
                expires: Some(future),
                secure: true,
                http_only: true,
            },
            StorageCookie {
                name: "ALC".into(),
                value: "alc_keep".into(),
                domain: ".sina.com.cn".into(),
                path: "/".into(),
                expires: Some(future),
                secure: true,
                http_only: true,
            },
            StorageCookie {
                name: "XSRF-TOKEN".into(),
                value: big_aux.clone(),
                domain: "weibo.com".into(),
                path: "/".into(),
                expires: Some(future),
                secure: true,
                http_only: false,
            },
            StorageCookie {
                name: "WBPSESS".into(),
                value: big_aux,
                domain: "weibo.com".into(),
                path: "/".into(),
                expires: Some(future),
                secure: true,
                http_only: true,
            },
        ];
        let encoded = encode_personal_cookies_for_keyring(&cookies).unwrap();
        assert!(encoded.len() <= MAX_KEYRING_SECRET_BYTES);
        let roundtrip: Vec<StorageCookie> = serde_json::from_str(&encoded).unwrap();
        assert!(roundtrip.iter().any(is_desktop_sub_cookie));
        assert!(roundtrip.iter().any(|c| c.name == "SRT"));
        assert!(roundtrip.iter().any(|c| c.name == "ALC"));
    }
}
