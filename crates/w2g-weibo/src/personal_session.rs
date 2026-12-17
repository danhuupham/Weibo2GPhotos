//! Persist only server-issued updates to the same personal keyring session.

use std::sync::{Arc, Mutex};

use reqwest::header::{HeaderMap, SET_COOKIE};
use url::Url;
use w2g_core::credentials::{
    CredentialKey, CredentialSource, CredentialStore, LoginId, ResolvedCredential,
    rotate_credential_if_current,
};
use w2g_core::logging::log_warn;

use crate::models::WeiboError;
use crate::session::{
    ESSENTIAL_WEIBO_COOKIE_NAMES, StorageCookie, WeiboCookieJar, current_epoch_seconds,
    is_valid_auth_cookie_value, parse_weibo_cookie_str, storage_cookie_from_store,
};

pub(crate) const EXPIRED_HINT: &str =
    "WEIBO_COOKIE may have expired. Sign in to Weibo in your browser and copy a fresh cookie.";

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
                || !matches!(c.domain.as_str(), "weibo.com" | ".weibo.com")
                || c.path != "/"
        }) {
            return Err(invalid());
        }
        if !cookies.iter().any(|c| c.name == "SUB") {
            return Err(invalid());
        }
        let now = current_epoch_seconds();
        cookies.retain(|c| c.expires.is_none_or(|exp| exp > now));
        if !cookies.iter().any(|c| c.name == "SUB") {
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

/// Only SUB identifies the personal login. Companion cookies can rotate on public pages.
#[must_use]
pub fn personal_login_id(cookies: &[StorageCookie]) -> Option<LoginId> {
    cookies
        .iter()
        .find(|c| c.name == "SUB")
        .map(|c| CredentialKey::WeiboCookie.login_id(&c.value))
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
        let (saved, login) = &mut *w2g_core::lock_mutex(&self.saved);
        if saved.source != CredentialSource::Keyring {
            // Mounted credentials still use the stored-cookie expiry checks, but cannot be saved.
            return;
        }
        let updates = persistent_updates(jar, url, headers);
        if updates.is_empty() {
            return;
        }
        let Ok(mut cookies) = personal_cookies(saved) else {
            return;
        };
        cookies.retain(|c| ESSENTIAL_WEIBO_COOKIE_NAMES.contains(&c.name.as_str()));
        for update in updates {
            if update.value.is_empty()
                || update
                    .expires
                    .is_some_and(|exp| exp <= current_epoch_seconds())
            {
                if update.name == "SUB" {
                    return;
                }
                cookies.retain(|c| c.name != update.name);
            } else if let Some(old) = cookies.iter_mut().find(|c| c.name == update.name) {
                *old = update;
            } else {
                cookies.push(update);
            }
        }
        let Ok(next) = serde_json::to_string(&cookies) else {
            return;
        };
        let Some(previous) = saved.value.as_deref() else {
            return;
        };
        if previous == next {
            return;
        }
        match rotate_credential_if_current(
            self.store.as_ref(),
            CredentialKey::WeiboCookie,
            previous,
            &next,
        ) {
            Ok(true) => {
                saved.value = Some(next);
                *login = personal_login_id(&cookies);
            }
            Ok(false) => {}
            Err(_) => log_warn(
                "weibo.session",
                Some("cookie_save_failed"),
                &[],
                "Could not save the updated Weibo cookie to the OS keyring. The current session can continue.",
            ),
        }
    }
}

fn persistent_updates(jar: &WeiboCookieJar, url: &Url, headers: &HeaderMap) -> Vec<StorageCookie> {
    // Match this response against the jar so a delayed response cannot roll back a newer cookie.
    let store = jar.store_guard();
    headers
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|header| {
            let parsed = cookie_store::Cookie::parse(header.to_str().ok()?, url).ok()?;
            if !ESSENTIAL_WEIBO_COOKIE_NAMES.contains(&parsed.name())
                || !parsed.domain.host_is_identical(url)
                || parsed.path.as_ref() != "/"
                || parsed.partitioned() == Some(true)
            {
                return None;
            }
            let active = store.get("weibo.com", "/", parsed.name());
            if parsed.is_expired() || parsed.value().is_empty() {
                return active
                    .is_none_or(|c| c.value().is_empty())
                    .then(|| storage_cookie_from_store(&parsed));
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
}
