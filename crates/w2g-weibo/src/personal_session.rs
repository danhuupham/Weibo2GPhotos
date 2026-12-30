//! Persist only server-issued updates to the same personal keyring session.

use std::sync::{Arc, Mutex};

use reqwest::header::{HeaderMap, SET_COOKIE};
use serde::{Deserialize, Serialize};
use url::Url;
use w2g_core::credentials::{
    ConditionalSaveOutcome, CredentialBaseline, CredentialKey, CredentialSource, CredentialStore,
    LoginId, MAX_KEYRING_SECRET_BYTES, ResolvedCredential, rotate_credential_if_unchanged,
    snapshot_credential_baseline,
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

fn sso_anchor(cookies: &[StorageCookie]) -> Option<&StorageCookie> {
    cookies
        .iter()
        .filter(|c| {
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
        .min_by_key(|c| (c.name.as_str(), c.domain.as_str()))
}

pub(crate) fn is_valid_account_uid(uid: &str) -> bool {
    !uid.is_empty()
        && uid.len() <= 32
        && uid.bytes().all(|b| b.is_ascii_digit())
        && uid.bytes().any(|b| b != b'0')
        && uid != crate::feed::GUEST_TEMPLATE_UID
}

// Only automatic writes extend this run of keyring revisions. A new sign-in starts fresh.
#[derive(Clone, Copy, Serialize, Deserialize)]
struct Rotation {
    since: u64,
    at: u64,
}

/// Account evidence is keyring metadata, never an HTTP cookie or a log field.
#[derive(Serialize, Deserialize)]
pub(crate) struct StoredSession {
    pub cookies: Vec<StorageCookie>,
    pub uid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rotation: Option<Rotation>,
}

impl StoredSession {
    pub(crate) const fn new(cookies: Vec<StorageCookie>, uid: Option<String>) -> Self {
        Self {
            cookies,
            uid,
            rotation: None,
        }
    }

    fn serialize_entry(&self) -> Result<String, WeiboError> {
        // A companion refresh can precede the first authenticated feed read.
        if self.uid.is_some() || self.rotation.is_some() {
            serde_json::to_string(self)
        } else {
            serde_json::to_string(&self.cookies)
        }
        .map_err(|_| WeiboError::network("Could not encode Weibo session cookies"))
    }

    pub(crate) fn encode(&mut self) -> Result<String, WeiboError> {
        self.cookies.sort_by_key(|c| {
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

        let mut serialized = self.serialize_entry()?;
        for should_drop in drop_predicates {
            if serialized.len() <= MAX_KEYRING_SECRET_BYTES {
                break;
            }
            self.cookies.retain(|c| !should_drop(c));
            serialized = self.serialize_entry()?;
        }
        if serialized.len() > MAX_KEYRING_SECRET_BYTES {
            return Err(WeiboError::network(format!(
                "Weibo session cookies are {} bytes, exceeding the {MAX_KEYRING_SECRET_BYTES}-byte OS keyring limit",
                serialized.len()
            )));
        }
        Ok(serialized)
    }
}

/// Read an imported header or stored cookies with server-provided scope and expiration.
/// An expired personal login must never silently turn into Visitor access.
pub fn personal_cookies(resolved: &ResolvedCredential) -> Result<Vec<StorageCookie>, WeiboError> {
    Ok(stored_session(resolved)?.cookies)
}

pub(crate) fn stored_session(resolved: &ResolvedCredential) -> Result<StoredSession, WeiboError> {
    let raw = resolved.value.as_deref().unwrap_or_default();
    if matches!(
        resolved.source,
        CredentialSource::Keyring | CredentialSource::CredentialFile
    ) && raw.starts_with(['[', '{'])
    {
        let invalid =
            || WeiboError::login_required("Invalid stored WEIBO_COOKIE. Save a fresh cookie.");
        let mut session = if raw.starts_with('[') {
            StoredSession::new(serde_json::from_str(raw).map_err(|_| invalid())?, None)
        } else {
            let entry: StoredSession = serde_json::from_str(raw).map_err(|_| invalid())?;
            match entry.uid.as_deref() {
                Some(uid) if is_valid_account_uid(uid) => {}
                None if entry.rotation.is_some_and(|r| r.since < r.at) => {}
                _ => return Err(invalid()),
            }
            entry
        };
        let cookies = &mut session.cookies;
        if cookies.iter().any(|c| {
            !ESSENTIAL_WEIBO_COOKIE_NAMES.contains(&c.name.as_str())
                || !is_valid_auth_cookie_value(&c.value)
                || PersonalDomainScope::from_domain(&c.domain).is_none()
                || c.path != "/"
        }) {
            return Err(invalid());
        }
        let has_sso = |cookies: &[StorageCookie]| {
            resolved.source == CredentialSource::Keyring && sso_anchor(cookies).is_some()
        };
        let desktop_count = cookies.iter().filter(|c| is_desktop_sub_cookie(c)).count();
        if desktop_count > 1 || (desktop_count == 0 && !has_sso(cookies)) {
            return Err(invalid());
        }
        let now = current_epoch_seconds();
        cookies.retain(|c| c.expires.is_none_or(|exp| exp > now));
        // SSO alone cannot establish which account a legacy desktop login belonged to.
        let can_restore = session.uid.is_some() && has_sso(cookies);
        if !can_restore && !cookies.iter().any(is_desktop_sub_cookie) {
            return Err(WeiboError::LoginRequired {
                message: "WEIBO_COOKIE expired. Sign in to Weibo and copy a fresh cookie."
                    .to_owned(),
                expired: true,
            });
        }
        return Ok(session);
    }
    let pairs = parse_weibo_cookie_str(raw)?.unwrap_or_default();
    let cookies = pairs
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
        .collect();
    Ok(StoredSession::new(cookies, None))
}

/// Only the desktop `weibo.com` `SUB` (or recoverable SSO anchor while `SUB` awaits restoration)
/// identifies the personal login. Companion cookies can rotate on public pages.
#[must_use]
pub fn personal_login_id(cookies: &[StorageCookie]) -> Option<LoginId> {
    if let Some(sub) = cookies.iter().find(|c| is_desktop_sub_cookie(c)) {
        return Some(CredentialKey::WeiboCookie.login_id(&sub.value));
    }
    let anchor = sso_anchor(cookies)?;
    Some(CredentialKey::WeiboCookie.login_id(&format!(
        "sso:{}:{}:{}",
        anchor.domain, anchor.name, anchor.value
    )))
}

pub(crate) struct Renewal<'a> {
    pub live_jar: &'a WeiboCookieJar,
    pub stop: Option<&'a StopEvent>,
    pub uid: &'a str,
    pub recovery: bool,
}

#[derive(Debug)]
struct SavedSession {
    credential: ResolvedCredential,
    login: Option<LoginId>,
    revision: Option<u64>,
}

#[derive(Debug)]
pub(crate) struct KeyringSession {
    store: Arc<dyn CredentialStore>,
    saved: Mutex<SavedSession>,
}

impl KeyringSession {
    pub(crate) fn saved_credential(&self) -> ResolvedCredential {
        w2g_core::lock_mutex(&self.saved).credential.clone()
    }

    pub(crate) fn login_id(&self) -> Option<LoginId> {
        w2g_core::lock_mutex(&self.saved).login
    }

    pub(crate) fn new(
        store: Arc<dyn CredentialStore>,
        saved: ResolvedCredential,
        cookies: &[StorageCookie],
        allow_cookie_updates: bool,
    ) -> Result<Self, WeiboError> {
        // Only mounted files and explicit previews can run without a revision.
        let revision = if saved.source == CredentialSource::Keyring && allow_cookie_updates {
            let baseline = snapshot_credential_baseline(store.as_ref(), CredentialKey::WeiboCookie)
                .map_err(|_| {
                    WeiboError::network(
                        "Could not read the Weibo keyring revision. Retry client setup.",
                    )
                })?;
            if baseline.map_value(|v| Some(v) == saved.value.as_deref()) != Some(true) {
                return Err(WeiboError::network(
                    "WEIBO_COOKIE changed during client setup. Reload credentials and retry.",
                ));
            }
            Some(baseline.revision())
        } else {
            None
        };
        Ok(Self {
            store,
            saved: Mutex::new(SavedSession {
                credential: saved,
                login: personal_login_id(cookies),
                revision,
            }),
        })
    }

    pub(crate) fn record(
        &self,
        jar: &WeiboCookieJar,
        url: &Url,
        headers: &HeaderMap,
        ok: Option<i64>,
    ) {
        if !headers.contains_key(SET_COOKIE)
            || ok != Some(1)
            || url.scheme() != "https"
            || url.host_str() != Some("weibo.com")
            || url.port().is_some()
        {
            return;
        }
        let saved = self.saved_credential();
        if saved.source == CredentialSource::Keyring
            && let Some(baseline) = self.renewal_baseline(&saved)
        {
            self.save_updates(&baseline, None, || persistent_updates(jar, url, headers));
        }
    }

    pub(crate) fn renewal_baseline(
        &self,
        saved: &ResolvedCredential,
    ) -> Option<CredentialBaseline> {
        let baseline =
            snapshot_credential_baseline(self.store.as_ref(), CredentialKey::WeiboCookie).ok()?;
        (Some(baseline.revision()) == w2g_core::lock_mutex(&self.saved).revision
            && baseline.map_value(|v| Some(v) == saved.value.as_deref())?)
        .then_some(baseline)
    }

    /// Adopt only a verified continuation of this login, not a manual Set, QR login or Clear.
    pub(crate) fn adopt_rotation(&self, jar: &WeiboCookieJar, stop: Option<&StopEvent>) -> bool {
        let mut state = w2g_core::lock_mutex(&self.saved);
        let Some(revision) = state.revision else {
            return false;
        };
        let Ok(current) =
            snapshot_credential_baseline(self.store.as_ref(), CredentialKey::WeiboCookie)
        else {
            return false;
        };
        if current.revision() <= revision || stop.is_some_and(StopEvent::is_set) {
            return false;
        }
        let credential = ResolvedCredential {
            source: CredentialSource::Keyring,
            value: current.map_value(str::to_owned),
        };
        let Ok(next) = stored_session(&credential) else {
            return false;
        };
        let Some(rotation) = next.rotation else {
            return false;
        };
        if next.uid.is_none()
            || rotation.since > revision
            || rotation.at != current.revision()
            || !next.cookies.iter().any(is_desktop_sub_cookie)
            || stored_session(&state.credential)
                .is_ok_and(|old| old.uid.is_some() && old.uid != next.uid)
        {
            return false;
        }
        let login = personal_login_id(&next.cookies);
        let changed = login != state.login;
        if changed && login.is_some_and(LoginId::is_rejected) {
            return false;
        }
        jar.replace_personal_session(&next.cookies);
        if changed && let Some(previous) = state.login {
            previous.set_rejected(false);
        }
        *state = SavedSession {
            credential,
            login,
            revision: Some(current.revision()),
        };
        changed
    }

    pub(crate) fn save_updates(
        &self,
        baseline: &CredentialBaseline,
        renewal: Option<Renewal<'_>>,
        collect: impl FnOnce() -> Vec<StorageCookie>,
    ) -> &'static str {
        // Match passive headers against the jar under the same lock as persistence.
        let mut state = w2g_core::lock_mutex(&self.saved);
        let SavedSession {
            credential: saved,
            login,
            revision,
        } = &mut *state;
        if saved.source != CredentialSource::Keyring
            || *revision != Some(baseline.revision())
            || baseline.map_value(|v| Some(v) == saved.value.as_deref()) != Some(true)
            || renewal
                .as_ref()
                .is_some_and(|r| !r.recovery && login.is_some_and(LoginId::is_rejected))
        {
            return "superseded";
        }
        let updates = collect();
        let Ok(mut entry) = stored_session(saved) else {
            return "invalid";
        };
        let binding = entry.uid.is_none() && renewal.is_some();
        if binding && !updates.is_empty() {
            return "invalid";
        }
        if let Some(r) = &renewal {
            if entry.uid.as_deref().is_some_and(|uid| uid != r.uid) || !is_valid_account_uid(r.uid)
            {
                return "invalid";
            }
            entry.uid = Some(r.uid.to_owned());
        }
        if updates.is_empty() && !binding {
            return "unchanged";
        }
        let cookies = &mut entry.cookies;
        let old_expiry = sub_expiry(cookies);
        if !apply_updates(cookies, &updates)
            || (renewal.is_none() && personal_login_id(cookies) != *login)
        {
            return "invalid";
        }
        if !binding && entry.encode().ok() == saved.value {
            return "unchanged";
        }
        let Some(at) = baseline.revision().checked_add(1) else {
            return "invalid";
        };
        let since = entry
            .rotation
            .filter(|r| r.at == baseline.revision())
            .map_or(baseline.revision(), |r| r.since);
        entry.rotation = Some(Rotation { since, at });
        let Ok(next) = entry.encode() else {
            return "invalid";
        };
        let stop = renewal.as_ref().and_then(|r| r.stop);
        match rotate_credential_if_unchanged(self.store.as_ref(), baseline, &next, stop) {
            Ok(ConditionalSaveOutcome::Saved) => {
                if let Some(r) = renewal {
                    r.live_jar.apply_personal_updates(&updates);
                }
                let next_login = personal_login_id(&entry.cookies);
                let rotated = *login != next_login;
                let extended = old_expiry
                    .zip(sub_expiry(&entry.cookies))
                    .is_some_and(|(old, new)| new > old);
                saved.value = Some(next);
                *login = next_login;
                *revision = Some(at);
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
            Ok(ConditionalSaveOutcome::Stale) => "superseded",
            Ok(ConditionalSaveOutcome::Canceled) => "canceled",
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

fn apply_updates(cookies: &mut Vec<StorageCookie>, updates: &[StorageCookie]) -> bool {
    cookies.retain(|c| ESSENTIAL_WEIBO_COOKIE_NAMES.contains(&c.name.as_str()));
    for update in updates {
        let Some(scope) = PersonalDomainScope::from_domain(&update.domain) else {
            continue;
        };
        cookies.retain(|c| {
            c.name != update.name || PersonalDomainScope::from_domain(&c.domain) != Some(scope)
        });
        if !update.is_removal() {
            cookies.push(update.clone());
        }
    }
    cookies.iter().any(is_desktop_sub_cookie)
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
        KeyringSession::new(Arc::clone(store), saved, &cookies, true).unwrap()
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
        session.record(jar, &url, &headers, Some(ok));
    }

    #[test]
    fn startup_rejects_a_stale_resolved_cookie_and_rebuilds_from_the_current_entry() {
        let store = Arc::new(MemoryCredentialStore::new());
        store.set(KEY, ORIGINAL).unwrap();
        let resolved = credential(store.as_ref());
        let builder = WeiboClient::builder().credential_store(store.clone());
        for replacement in [Some("SUB=changed-at-startup"), None] {
            if let Some(value) = replacement {
                store.set(KEY, value).unwrap();
            } else {
                store.delete(KEY).unwrap();
            }
            let err = builder
                .clone()
                .resolved_weibo_cookie(resolved.clone())
                .build()
                .unwrap_err();
            assert!(!err.is_login_required());
            assert!(err.to_string().contains("changed"));
            assert!(!err.to_string().contains("original"));
            assert!(!err.to_string().contains("changed-at-startup"));
            assert_eq!(store.get(KEY).unwrap().as_deref(), replacement);
        }
        store.set(KEY, "SUB=current-at-startup").unwrap();
        let client = builder.build().unwrap();
        assert_eq!(client.login_id(), Some(KEY.login_id("current-at-startup")));
        assert_eq!(
            client.saved_weibo_credential(),
            Some(credential(store.as_ref()))
        );
        assert_eq!(
            client.cookie_jar().snapshot()[0].value,
            "current-at-startup"
        );
    }

    #[test]
    fn startup_surfaces_a_transient_revision_failure_without_rejecting_the_login() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use w2g_core::credentials::CredentialError;

        #[derive(Debug)]
        struct BusyStore(AtomicBool);
        impl CredentialStore for BusyStore {
            fn get(&self, _: CredentialKey) -> Result<Option<String>, CredentialError> {
                Ok(Some("SUB=busy-at-startup".into()))
            }
            fn key_revision(&self, _: CredentialKey) -> Result<u64, CredentialError> {
                if self.0.swap(false, Ordering::SeqCst) {
                    return Err(CredentialError::StoreUnavailable("busy".into()));
                }
                Ok(1)
            }
            fn set(&self, _: CredentialKey, _: &str) -> Result<(), CredentialError> {
                panic!("startup must not write")
            }
            fn delete(&self, _: CredentialKey) -> Result<(), CredentialError> {
                panic!("startup must not delete")
            }
            fn backend_label(&self) -> &'static str {
                "Busy test store"
            }
        }
        let builder =
            WeiboClient::builder().credential_store(Arc::new(BusyStore(AtomicBool::new(true))));
        let err = builder.clone().build().unwrap_err();
        assert!(!err.is_login_required());
        assert!(err.to_string().contains("revision"));
        assert!(!err.to_string().contains("busy-at-startup"));
        let client = builder.build().unwrap();
        assert!(!client.login_id().unwrap().is_rejected());
        assert_eq!(client.login_id(), Some(KEY.login_id("busy-at-startup")));
    }

    #[test]
    fn same_sub_server_expiry_and_companion_updates_survive_restart() {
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
                "SUB=original; Path=/; Max-Age=3600; HttpOnly",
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
        assert_eq!(session.login_id(), initial_login);
        let client = WeiboClient::builder()
            .credential_store(store)
            .resolved_weibo_cookie(saved)
            .build()
            .unwrap();
        assert!(!format!("{client:?}").contains("original"));
        let cookies = client.cookie_jar().snapshot();
        assert_eq!(cookies.len(), 3);
        assert!(cookies.iter().any(|c| c.value == "companion"));
        assert!(
            cookies
                .iter()
                .any(|c| c.value == "updated" && c.domain == ".weibo.com")
        );
        let sub = cookies.iter().find(|c| c.name == "SUB").unwrap();
        assert_eq!(sub.value, "original");
        assert_eq!(sub.domain, "weibo.com");
        assert!(sub.secure && sub.http_only);
        assert!(sub.expires.unwrap() > current_epoch_seconds());
    }

    #[test]
    fn extending_login_does_not_restore_a_removed_companion_cookie() {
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
                "SUB=original; Path=/; Max-Age=60",
                "SUBP=; Path=/; Max-Age=0",
            ],
        );
        let saved = credential(store.as_ref());
        let cookies = personal_cookies(&saved).unwrap();
        assert_eq!(cookies.len(), 1);
        assert_eq!(cookies[0].value, "original");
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
            (home, 1, valid),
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
    fn disconnected_watch_preview_keeps_the_resolved_session_read_only() {
        let saved = ResolvedCredential {
            source: CredentialSource::Keyring,
            value: Some(r#"{"uid":"42","cookies":[{"name":"SUB","value":"preview","domain":"weibo.com"},{"name":"SRT","value":"companion","domain":"passport.weibo.com"}]}"#.into()),
        };
        let disconnected = WeiboClient::builder()
            .credential_store(Arc::new(w2g_core::credentials::NullCredentialStore));
        assert!(
            disconnected
                .resolved_weibo_cookie(saved.clone())
                .build()
                .is_err()
        );
        let client = WeiboClient::builder()
            .build_with_read_only_cookie(saved.clone())
            .unwrap();
        assert_eq!(client.saved_weibo_credential(), Some(saved));
        assert!(
            !client
                .recover_with_transport(|_, _| panic!("preview cannot start SSO"))
                .unwrap()
        );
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
            true,
        )
        .unwrap();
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

        // An older cookie array cannot prove the original account once the desktop SUB expires.
        let unbound = ResolvedCredential {
            source: CredentialSource::Keyring,
            value: Some(stored.clone()),
        };
        assert!(matches!(
            personal_cookies(&unbound),
            Err(WeiboError::LoginRequired { expired: true, .. })
        ));
        let sso_only = ResolvedCredential {
            source: CredentialSource::Keyring,
            value: Some(
                r#"[{"name":"SRT","value":"sso-only","domain":"passport.weibo.com"}]"#.into(),
            ),
        };
        assert!(matches!(
            personal_cookies(&sso_only),
            Err(WeiboError::LoginRequired { expired: true, .. })
        ));
        let bound = format!(r#"{{"uid":"42","cookies":{stored}}}"#);
        let keyring_cookies = personal_cookies(&ResolvedCredential {
            source: CredentialSource::Keyring,
            value: Some(bound.clone()),
        })
        .unwrap();
        assert!(!keyring_cookies.iter().any(is_desktop_sub_cookie));
        assert!(sso_anchor(&keyring_cookies).is_some());
        assert!(personal_login_id(&keyring_cookies).is_some());

        // Read-only credential files cannot write back rotated SUB tokens, so expired SUB stays fatal.
        let file_err = personal_cookies(&ResolvedCredential {
            source: CredentialSource::CredentialFile,
            value: Some(bound),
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
        let encoded = StoredSession::new(cookies, Some("42".into()))
            .encode()
            .unwrap();
        assert!(encoded.len() <= MAX_KEYRING_SECRET_BYTES);
        let stored: StoredSession = serde_json::from_str(&encoded).unwrap();
        assert_eq!(stored.uid.as_deref(), Some("42"));
        let roundtrip = stored.cookies;
        assert!(roundtrip.iter().any(is_desktop_sub_cookie));
        assert!(roundtrip.iter().any(|c| c.name == "SRT"));
        assert!(roundtrip.iter().any(|c| c.name == "ALC"));
    }
}
