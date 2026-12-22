//! Persist only server-issued updates to the same personal keyring session.

use std::sync::{Arc, Mutex};

use reqwest::header::{HeaderMap, SET_COOKIE};
use url::Url;
use w2g_core::credentials::{
    CredentialKey, CredentialSource, CredentialStore, LoginId, MAX_KEYRING_SECRET_BYTES,
    ResolvedCredential, rotate_credential_if_current,
};
use w2g_core::logging::{log_info, log_warn};

use crate::models::WeiboError;
use crate::session::{
    ESSENTIAL_WEIBO_COOKIE_NAMES, StorageCookie, WeiboCookieJar, current_epoch_seconds,
    filter_essential_cookie_records, has_sina_sso_renewal_at, is_allowed_personal_cookie,
    is_cookie_expired, is_devtools_cookie_table, is_sina_sso_domain, is_valid_auth_cookie_value,
    is_weibo_personal_domain, parse_devtools_tsv_cookies, parse_weibo_cookie_str,
    personal_domain_scope, sort_personal_cookies, storage_cookie_from_store,
};

pub(crate) const EXPIRED_HINT: &str =
    "WEIBO_COOKIE may have expired. Sign in to Weibo in your browser and copy a fresh cookie.";

fn finalize_structured_personal_cookies(
    mut cookies: Vec<StorageCookie>,
) -> Result<Vec<StorageCookie>, WeiboError> {
    if !cookies
        .iter()
        .any(|c| c.name == "SUB" && is_weibo_personal_domain(&c.domain))
    {
        return Err(WeiboError::login_required(
            "Invalid stored WEIBO_COOKIE. Save a fresh cookie.",
        ));
    }
    let now = current_epoch_seconds();
    cookies.retain(|c| c.expires.is_none_or(|exp| exp > now));
    let mut deduped: Vec<StorageCookie> = Vec::with_capacity(cookies.len());
    for cookie in cookies {
        let Some(scope) = personal_domain_scope(&cookie.domain) else {
            continue;
        };
        if let Some(existing) = deduped.iter_mut().find(|existing| {
            personal_domain_scope(&existing.domain) == Some(scope) && existing.name == cookie.name
        }) {
            *existing = cookie;
        } else {
            deduped.push(cookie);
        }
    }
    let has_weibo_sub = deduped
        .iter()
        .any(|c| c.name == "SUB" && is_weibo_personal_domain(&c.domain));
    if !has_weibo_sub && !has_sina_sso_renewal_at(&deduped, now) {
        return Err(WeiboError::LoginRequired {
            message: "WEIBO_COOKIE expired. Sign in to Weibo and copy a fresh cookie.".to_owned(),
            expired: true,
        });
    }
    sort_personal_cookies(&mut deduped);
    Ok(deduped)
}

/// Read an imported header or stored cookies with server-provided scope and expiration.
/// An expired personal login must never silently turn into Visitor access.
pub fn personal_cookies(resolved: &ResolvedCredential) -> Result<Vec<StorageCookie>, WeiboError> {
    let raw = resolved.value.as_deref().unwrap_or_default();
    let trimmed = raw.trim_start_matches('\u{FEFF}').trim();
    if resolved.source == CredentialSource::Keyring && trimmed.starts_with('[') {
        let invalid =
            || WeiboError::login_required("Invalid stored WEIBO_COOKIE. Save a fresh cookie.");
        let Ok(cookies) = serde_json::from_str::<Vec<StorageCookie>>(trimmed) else {
            return Err(invalid());
        };
        if cookies.iter().any(|c| !is_allowed_personal_cookie(c)) {
            return Err(invalid());
        }
        return finalize_structured_personal_cookies(cookies);
    }
    if resolved.source == CredentialSource::CredentialFile
        && (trimmed.starts_with('[') || is_devtools_cookie_table(trimmed))
    {
        if trimmed
            .chars()
            .any(|c| c.is_ascii_control() && !matches!(c, '\t' | '\r' | '\n'))
        {
            return Err(WeiboError::login_required(
                "Invalid stored WEIBO_COOKIE. Save a fresh cookie.",
            ));
        }
        let records = if trimmed.starts_with('[') {
            serde_json::from_str::<Vec<StorageCookie>>(trimmed).map_err(|_err| {
                WeiboError::login_required("Invalid stored WEIBO_COOKIE. Save a fresh cookie.")
            })?
        } else {
            parse_devtools_tsv_cookies(trimmed)?
        };
        let filtered = filter_essential_cookie_records(records)?;
        return finalize_structured_personal_cookies(filtered);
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

/// Only the `.weibo.com` `SUB` identifies the personal login (falling back to `.sina.com.cn` `SCF`
/// only when a locally expired `SUB` is awaiting immediate SSO renewal).
#[must_use]
pub fn personal_login_id(cookies: &[StorageCookie]) -> Option<LoginId> {
    cookies
        .iter()
        .find(|c| c.name == "SUB" && is_weibo_personal_domain(&c.domain))
        .or_else(|| {
            cookies
                .iter()
                .find(|c| c.name == "SCF" && is_sina_sso_domain(&c.domain))
        })
        .map(|c| CredentialKey::WeiboCookie.login_id(&c.value))
}

fn parse_stored_cookies_for_merge(saved: &ResolvedCredential) -> Option<Vec<StorageCookie>> {
    let raw = saved.value.as_deref().unwrap_or_default();
    if raw.starts_with('[') {
        let mut cookies = serde_json::from_str::<Vec<StorageCookie>>(raw).ok()?;
        cookies.retain(is_allowed_personal_cookie);
        let now = current_epoch_seconds();
        cookies.retain(|c| !is_cookie_expired(c, now));
        return Some(cookies);
    }
    personal_cookies(saved).ok()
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
        cookies.retain(is_allowed_personal_cookie);
        for update in updates {
            if update.value.is_empty()
                || update
                    .expires
                    .is_some_and(|exp| exp <= current_epoch_seconds())
            {
                if update.name == "SUB" {
                    return;
                }
                cookies.retain(|c| !(is_weibo_personal_domain(&c.domain) && c.name == update.name));
            } else if let Some(old) = cookies
                .iter_mut()
                .find(|c| is_weibo_personal_domain(&c.domain) && c.name == update.name)
            {
                *old = update;
            } else {
                cookies.push(update);
            }
        }
        if !cookies
            .iter()
            .any(|c| c.name == "SUB" && is_weibo_personal_domain(&c.domain))
        {
            return;
        }
        sort_personal_cookies(&mut cookies);
        let Ok(next) = serde_json::to_string(&cookies) else {
            return;
        };
        if next.len() > MAX_KEYRING_SECRET_BYTES {
            return;
        }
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

    pub(crate) fn record_sso_renewal(&self, refreshed: &[StorageCookie]) {
        let (saved, login) = &mut *w2g_core::lock_mutex(&self.saved);
        if saved.source != CredentialSource::Keyring {
            // Keep `*login` aligned with the immutable backing credential so a post-renewal
            // rejection marks the mounted credential's LoginId instead of an ephemeral in-memory SUB.
            return;
        }
        let Some(mut cookies) = parse_stored_cookies_for_merge(saved) else {
            return;
        };
        let now = current_epoch_seconds();
        for update in refreshed {
            if !is_allowed_personal_cookie(update) || is_cookie_expired(update, now) {
                continue;
            }
            let Some(scope) = personal_domain_scope(&update.domain) else {
                continue;
            };
            if let Some(old) = cookies
                .iter_mut()
                .find(|c| personal_domain_scope(&c.domain) == Some(scope) && c.name == update.name)
            {
                *old = update.clone();
            } else {
                cookies.push(update.clone());
            }
        }
        if !cookies
            .iter()
            .any(|c| c.name == "SUB" && is_weibo_personal_domain(&c.domain))
        {
            return;
        }
        sort_personal_cookies(&mut cookies);
        let Ok(next) = serde_json::to_string(&cookies) else {
            return;
        };
        if next.len() > MAX_KEYRING_SECRET_BYTES {
            log_warn(
                "weibo.session",
                Some("cookie_save_failed"),
                &[],
                "Renewed Weibo cookies exceeded the OS keyring size limit. The current session can continue.",
            );
            return;
        }
        let Some(previous) = saved.value.as_deref() else {
            return;
        };
        if previous == next {
            *login = personal_login_id(&cookies);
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
                log_info(
                    "weibo.session",
                    Some("personal_sso_renewed"),
                    &[],
                    "Renewed personal Weibo session via Sina SSO and updated the OS keyring.",
                );
            }
            Ok(false) => {}
            Err(_) => {
                log_warn(
                    "weibo.session",
                    Some("cookie_save_failed"),
                    &[],
                    "Could not save the SSO-renewed Weibo cookie to the OS keyring. The current session can continue.",
                );
            }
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

    fn test_cookie(name: &str, value: &str, domain: &str, expires: Option<f64>) -> StorageCookie {
        StorageCookie {
            name: name.to_owned(),
            value: value.to_owned(),
            domain: domain.to_owned(),
            path: "/".to_owned(),
            expires,
            secure: true,
            http_only: true,
        }
    }

    #[test]
    fn weibo_rotation_preserves_sina_sso_cookies_and_sso_renewal_merges_both_domains() {
        let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
        let future = current_epoch_seconds() + 86_400.0;
        let initial = serde_json::to_string(&vec![
            test_cookie("SUB", "old_weibo_sub", ".weibo.com", Some(future)),
            test_cookie("SCF", "long_weibo_scf", ".weibo.com", Some(future)),
            test_cookie("SCF", "long_sina_scf", ".sina.com.cn", Some(future)),
            test_cookie("SUB", "old_sina_sub", ".sina.com.cn", Some(future)),
        ])
        .unwrap();
        store.set(KEY, &initial).unwrap();
        let session = test_session(&store);
        assert_eq!(session.login_id(), Some(KEY.login_id("old_weibo_sub")));
        let jar = WeiboCookieJar::new();

        // Passive weibo.com WBPSESS rotation must never drop or overwrite `.sina.com.cn` cookies.
        respond(
            &session,
            &jar,
            "https://weibo.com/ajax/test",
            1,
            &["WBPSESS=rotated_sess; Path=/; Max-Age=86400; HttpOnly"],
        );
        let after_wbpsess = personal_cookies(&credential(store.as_ref())).unwrap();
        assert!(after_wbpsess.iter().any(|c| {
            c.name == "SCF" && c.domain == ".sina.com.cn" && c.value == "long_sina_scf"
        }));
        assert!(after_wbpsess.iter().any(|c| {
            c.name == "SUB" && c.domain == ".sina.com.cn" && c.value == "old_sina_sub"
        }));
        assert!(
            after_wbpsess
                .iter()
                .any(|c| c.name == "WBPSESS" && c.value == "rotated_sess")
        );

        // Silent SSO renewal merges fresh `.weibo.com` + `.sina.com.cn` cookies while keeping SCF.
        session.record_sso_renewal(&[
            test_cookie("SUB", "new_weibo_sub", ".weibo.com", Some(future)),
            test_cookie("ALF", "1900000001", ".sina.com.cn", Some(future)),
        ]);
        let after_sso = personal_cookies(&credential(store.as_ref())).unwrap();
        assert_eq!(session.login_id(), Some(KEY.login_id("new_weibo_sub")));
        assert!(after_sso.iter().any(|c| {
            c.name == "SUB" && c.domain == ".weibo.com" && c.value == "new_weibo_sub"
        }));
        assert!(after_sso.iter().any(|c| {
            c.name == "SCF" && c.domain == ".sina.com.cn" && c.value == "long_sina_scf"
        }));
        assert!(
            after_sso.iter().any(|c| {
                c.name == "ALF" && c.domain == ".sina.com.cn" && c.value == "1900000001"
            })
        );
    }

    #[test]
    fn expired_sub_still_loads_when_unexpired_sina_scf_is_available() {
        let future = current_epoch_seconds() + 86_400.0;
        let expired_sub_with_scf = ResolvedCredential {
            source: CredentialSource::Keyring,
            value: Some(
                serde_json::to_string(&vec![
                    test_cookie("SUB", "expired_sub", ".weibo.com", Some(1.0)),
                    test_cookie("SCF", "valid_sina_scf", ".sina.com.cn", Some(future)),
                ])
                .unwrap(),
            ),
        };
        let loaded = personal_cookies(&expired_sub_with_scf).expect("valid Sina SCF allows load");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].domain, ".sina.com.cn");

        // Passive WBPSESS rotation while SUB is locally expired must never overwrite the keyring
        // with a SUB-less JSON array.
        let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
        let raw = expired_sub_with_scf.value.unwrap();
        store.set(KEY, &raw).unwrap();
        let session = test_session(&store);
        let jar = WeiboCookieJar::new();
        respond(
            &session,
            &jar,
            "https://weibo.com/ajax/test",
            1,
            &["WBPSESS=passive_update; Path=/; Max-Age=86400; HttpOnly"],
        );
        assert_eq!(store.get(KEY).unwrap().as_deref(), Some(raw.as_str()));
        assert!(personal_cookies(&credential(store.as_ref())).is_ok());
    }

    #[test]
    fn credential_file_accepts_devtools_tsv_and_bom_json_exports() {
        let tsv = concat!(
            "\u{FEFF}Name\tValue\tDomain\tPath\tExpires / Max-Age\tSize\tHttpOnly\tSecure\n",
            "SUB\t_2A25LinuxSub\t.weibo.com\t/\t2037-01-01T00:00:00.000Z\t13\t✓\t✓\n",
            "SCF\tLinuxSinaScf\t.sina.com.cn\t/\t2037-06-01T00:00:00.000Z\t12\t✓\t✓\n",
            "UOR\t,,example.invalid\t.weibo.com\t/\t2037-01-01T00:00:00.000Z\t17\t\t\n",
        );
        let from_tsv = personal_cookies(&ResolvedCredential {
            source: CredentialSource::CredentialFile,
            value: Some(tsv.to_owned()),
        })
        .expect("mounted DevTools TSV table");
        assert_eq!(from_tsv.len(), 2);
        assert!(
            from_tsv
                .iter()
                .any(|c| c.name == "SUB" && c.domain == ".weibo.com")
        );
        assert!(
            from_tsv
                .iter()
                .any(|c| c.name == "SCF" && c.domain == ".sina.com.cn")
        );

        let future = current_epoch_seconds() + 86_400.0;
        let bom_json = format!(
            "\u{FEFF}[{{\"name\":\"SUB\",\"value\":\"_2A25JsonSub\",\"domain\":\".weibo.com\",\"expirationDate\":{future}}},{{\"name\":\"SCF\",\"value\":\"JsonSinaScf\",\"domain\":\".sina.com.cn\",\"expirationDate\":{future}}},{{\"name\":\"SINAGLOBAL\",\"value\":\"123.456\",\"domain\":\".weibo.com\"}}]"
        );
        let from_json = personal_cookies(&ResolvedCredential {
            source: CredentialSource::CredentialFile,
            value: Some(bom_json),
        })
        .expect("mounted BOM-prefixed browser JSON export");
        assert_eq!(from_json.len(), 2);
        assert!(from_json.iter().all(|c| c.name != "SINAGLOBAL"));
    }
}
