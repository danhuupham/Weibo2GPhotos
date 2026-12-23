//! Persist only server-issued updates to the same personal keyring session.

use std::sync::{Arc, Mutex};

use reqwest::header::{HeaderMap, SET_COOKIE};
use serde::{Deserialize, Serialize};
use url::Url;
use w2g_core::credentials::{
    CredentialKey, CredentialSource, CredentialStore, LoginId, MAX_KEYRING_SECRET_BYTES,
    ResolvedCredential, rotate_credential_if_current,
};
use w2g_core::logging::{log_info, log_warn};

use crate::models::WeiboError;
use crate::session::{
    ESSENTIAL_WEIBO_COOKIE_NAMES, PersonalDomainScope, StorageCookie, WeiboCookieJar,
    current_epoch_seconds, filter_essential_cookie_records, has_sina_sso_renewal_at,
    is_allowed_personal_cookie, is_cookie_expired, is_devtools_cookie_table, is_sina_login_domain,
    is_sina_sso_domain, is_valid_auth_cookie_value, is_weibo_personal_domain,
    parse_devtools_tsv_cookies, parse_weibo_cookie_str, personal_domain_scope,
    sort_personal_cookies, storage_cookie_from_store,
};

pub(crate) const EXPIRED_HINT: &str =
    "WEIBO_COOKIE may have expired. Sign in to Weibo in your browser and copy a fresh cookie.";

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct StoredPersonalSession {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account_uid: Option<String>,
    cookies: Vec<StorageCookie>,
}

#[derive(Clone, PartialEq)]
pub(crate) struct ParsedPersonalSession {
    pub(crate) account_uid: Option<String>,
    pub(crate) cookies: Vec<StorageCookie>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SsoPersistOutcome {
    /// Keyring entry was verified current and updated atomically.
    Persisted,
    /// Read-only `CredentialFile` session updated in memory only.
    InMemoryOnly,
    /// Backing keyring entry was cleared or replaced while renewal was in flight.
    StaleCredential,
    /// Account identity check or keyring persistence failed.
    Failed,
}

pub(crate) fn is_valid_account_uid(uid: &str) -> bool {
    !uid.is_empty()
        && uid.len() <= 32
        && uid.bytes().all(|b| b.is_ascii_digit())
        && uid.bytes().any(|b| b != b'0')
}

/// Return `true` for runtime desktop `weibo.com` session cookies loaded into the normal request jar.
pub(crate) fn is_runtime_weibo_cookie(cookie: &StorageCookie) -> bool {
    is_weibo_personal_domain(&cookie.domain)
        && matches!(
            cookie.name.as_str(),
            "SUB" | "SUBP" | "XSRF-TOKEN" | "WBPSESS"
        )
}

/// Return `true` for renewal-only cookies kept outside the normal `WeiboCookieJar`.
pub(crate) fn is_sso_renewal_cookie(cookie: &StorageCookie) -> bool {
    is_sina_sso_domain(&cookie.domain)
        || (is_weibo_personal_domain(&cookie.domain)
            && matches!(cookie.name.as_str(), "SCF" | "ALF"))
}

pub(crate) fn serialize_personal_session(
    account_uid: Option<&str>,
    cookies: &[StorageCookie],
) -> Option<String> {
    if let Some(uid) = account_uid {
        if !is_valid_account_uid(uid) {
            return None;
        }
        serde_json::to_string(&StoredPersonalSession {
            account_uid: Some(uid.to_owned()),
            cookies: cookies.to_vec(),
        })
        .ok()
    } else {
        serde_json::to_string(cookies).ok()
    }
}

/// Sort and serialize personal cookies within [`MAX_KEYRING_SECRET_BYTES`].
///
/// When the full cookie set exceeds the OS keyring size limit and an unexpired
/// `.login.sina.com.cn` `ALC` token is present, drops optional `.sina.com.cn` companion cookies
/// first so `.weibo.com` and `.login.sina.com.cn` credentials remain within budget.
pub(crate) fn serialize_personal_session_within_limit(
    account_uid: Option<&str>,
    cookies: &mut Vec<StorageCookie>,
) -> Option<String> {
    sort_personal_cookies(cookies);
    let serialized = serialize_personal_session(account_uid, cookies)?;
    if serialized.len() <= MAX_KEYRING_SECRET_BYTES {
        return Some(serialized);
    }
    if has_sina_sso_renewal_at(cookies, current_epoch_seconds()) {
        cookies.retain(|c| personal_domain_scope(&c.domain) != Some(PersonalDomainScope::SinaSso));
        sort_personal_cookies(cookies);
        let trimmed = serialize_personal_session(account_uid, cookies)?;
        if trimmed.len() <= MAX_KEYRING_SECRET_BYTES {
            return Some(trimmed);
        }
    }
    None
}

fn finalize_structured_personal_session(
    account_uid: Option<String>,
    mut cookies: Vec<StorageCookie>,
) -> Result<ParsedPersonalSession, WeiboError> {
    if let Some(ref uid) = account_uid
        && !is_valid_account_uid(uid)
    {
        return Err(WeiboError::login_required(
            "Invalid stored WEIBO_COOKIE. Save a fresh cookie.",
        ));
    }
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
    let can_verify_sso_renewal = account_uid.is_some() && has_sina_sso_renewal_at(&deduped, now);
    if !has_weibo_sub && !can_verify_sso_renewal {
        return Err(WeiboError::LoginRequired {
            message: "WEIBO_COOKIE expired. Sign in to Weibo and copy a fresh cookie.".to_owned(),
            expired: true,
        });
    }
    sort_personal_cookies(&mut deduped);
    Ok(ParsedPersonalSession {
        account_uid,
        cookies: deduped,
    })
}

fn decode_structured_json(
    trimmed: &str,
) -> Result<(Option<String>, Vec<StorageCookie>), WeiboError> {
    let invalid =
        || WeiboError::login_required("Invalid stored WEIBO_COOKIE. Save a fresh cookie.");
    if trimmed.starts_with('{') {
        let parsed =
            serde_json::from_str::<StoredPersonalSession>(trimmed).map_err(|_err| invalid())?;
        Ok((parsed.account_uid, parsed.cookies))
    } else {
        let cookies =
            serde_json::from_str::<Vec<StorageCookie>>(trimmed).map_err(|_err| invalid())?;
        Ok((None, cookies))
    }
}

pub(crate) fn parse_personal_session(
    resolved: &ResolvedCredential,
) -> Result<ParsedPersonalSession, WeiboError> {
    let raw = resolved.value.as_deref().unwrap_or_default();
    let trimmed = raw.trim_start_matches('\u{FEFF}').trim();
    if resolved.source == CredentialSource::Keyring
        && (trimmed.starts_with('[') || trimmed.starts_with('{'))
    {
        let (account_uid, cookies) = decode_structured_json(trimmed)?;
        if cookies.iter().any(|c| !is_allowed_personal_cookie(c)) {
            return Err(WeiboError::login_required(
                "Invalid stored WEIBO_COOKIE. Save a fresh cookie.",
            ));
        }
        return finalize_structured_personal_session(account_uid, cookies);
    }
    if resolved.source == CredentialSource::CredentialFile
        && (trimmed.starts_with('[')
            || trimmed.starts_with('{')
            || is_devtools_cookie_table(trimmed))
    {
        if trimmed
            .chars()
            .any(|c| c.is_ascii_control() && !matches!(c, '\t' | '\r' | '\n'))
        {
            return Err(WeiboError::login_required(
                "Invalid stored WEIBO_COOKIE. Save a fresh cookie.",
            ));
        }
        let (account_uid, records) = if trimmed.starts_with('[') || trimmed.starts_with('{') {
            decode_structured_json(trimmed)?
        } else {
            (None, parse_devtools_tsv_cookies(trimmed)?)
        };
        let filtered = filter_essential_cookie_records(records)?;
        return finalize_structured_personal_session(account_uid, filtered);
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
    Ok(ParsedPersonalSession {
        account_uid: None,
        cookies,
    })
}

/// Read an imported header or stored cookies with server-provided scope and expiration.
/// An expired personal login must never silently turn into Visitor access.
pub fn personal_cookies(resolved: &ResolvedCredential) -> Result<Vec<StorageCookie>, WeiboError> {
    parse_personal_session(resolved).map(|session| session.cookies)
}

/// Only the `.weibo.com` `SUB` identifies the personal login (falling back to `.login.sina.com.cn`
/// `ALC` only when a locally expired `SUB` is awaiting verified same-account SSO renewal).
#[must_use]
pub fn personal_login_id(cookies: &[StorageCookie]) -> Option<LoginId> {
    cookies
        .iter()
        .find(|c| c.name == "SUB" && is_weibo_personal_domain(&c.domain))
        .or_else(|| {
            cookies
                .iter()
                .find(|c| c.name == "ALC" && is_sina_login_domain(&c.domain))
        })
        .map(|c| CredentialKey::WeiboCookie.login_id(&c.value))
}

fn parse_stored_cookies_for_merge(saved: &ResolvedCredential) -> Option<Vec<StorageCookie>> {
    let raw = saved.value.as_deref().unwrap_or_default();
    let trimmed = raw.trim_start_matches('\u{FEFF}').trim();
    if trimmed.starts_with('[') || trimmed.starts_with('{') {
        let (_, mut cookies) = decode_structured_json(trimmed).ok()?;
        cookies.retain(is_allowed_personal_cookie);
        let now = current_epoch_seconds();
        cookies.retain(|c| !is_cookie_expired(c, now));
        return Some(cookies);
    }
    personal_cookies(saved).ok()
}

#[derive(Debug)]
struct KeyringSessionState {
    saved: ResolvedCredential,
    login_id: Option<LoginId>,
    account_uid: Option<String>,
}

#[derive(Debug)]
pub(crate) struct KeyringSession {
    store: Arc<dyn CredentialStore>,
    state: Mutex<KeyringSessionState>,
}

impl KeyringSession {
    pub(crate) fn saved_credential(&self) -> ResolvedCredential {
        w2g_core::lock_mutex(&self.state).saved.clone()
    }

    pub(crate) fn login_id(&self) -> Option<LoginId> {
        w2g_core::lock_mutex(&self.state).login_id
    }

    pub(crate) fn account_uid(&self) -> Option<String> {
        w2g_core::lock_mutex(&self.state).account_uid.clone()
    }

    pub(crate) fn new(
        store: Arc<dyn CredentialStore>,
        saved: ResolvedCredential,
        cookies: &[StorageCookie],
        account_uid: Option<String>,
    ) -> Self {
        Self {
            store,
            state: Mutex::new(KeyringSessionState {
                saved,
                login_id: personal_login_id(cookies),
                account_uid: account_uid.filter(|uid| is_valid_account_uid(uid)),
            }),
        }
    }

    /// Bind the verified Weibo account UID observed on an authenticated first-party response.
    ///
    /// Never overwrites an already-bound different account UID. When an unexpired
    /// `.login.sina.com.cn` `ALC` renewal token is present in a writable keyring entry, persists
    /// `account_uid` atomically so restarts can verify same-account continuity before renewing an
    /// expired `SUB`.
    pub(crate) fn record_verified_account_uid(&self, uid: &str) {
        if !is_valid_account_uid(uid) {
            return;
        }
        let mut state = w2g_core::lock_mutex(&self.state);
        if let Some(existing) = state.account_uid.as_deref() {
            if existing != uid {
                log_warn(
                    "weibo.session",
                    Some("account_uid_mismatch"),
                    &[],
                    "Observed Weibo account UID did not match the session's bound account; keeping existing binding.",
                );
            }
            return;
        }
        if state.saved.source != CredentialSource::Keyring {
            state.account_uid = Some(uid.to_owned());
            return;
        }
        let Some(mut cookies) = parse_stored_cookies_for_merge(&state.saved) else {
            state.account_uid = Some(uid.to_owned());
            return;
        };
        if !has_sina_sso_renewal_at(&cookies, current_epoch_seconds())
            || !cookies
                .iter()
                .any(|c| c.name == "SUB" && is_weibo_personal_domain(&c.domain))
        {
            state.account_uid = Some(uid.to_owned());
            return;
        }
        let Some(next) = serialize_personal_session_within_limit(Some(uid), &mut cookies) else {
            state.account_uid = Some(uid.to_owned());
            return;
        };
        let Some(previous) = state.saved.value.as_deref() else {
            state.account_uid = Some(uid.to_owned());
            return;
        };
        if previous == next {
            state.account_uid = Some(uid.to_owned());
            return;
        }
        match rotate_credential_if_current(
            self.store.as_ref(),
            CredentialKey::WeiboCookie,
            previous,
            &next,
        ) {
            Ok(true) => {
                state.account_uid = Some(uid.to_owned());
                state.saved.value = Some(next);
            }
            Ok(false) => {
                // If a sibling client starting from the same keyring entry just persisted the
                // identical UID-bound payload, adopt it so this client does not falsely trip
                // stale-credential checks later. Otherwise the entry was cleared or replaced.
                if let Ok(Some(cur)) = self.store.get(CredentialKey::WeiboCookie)
                    && cur == next
                {
                    state.account_uid = Some(uid.to_owned());
                    state.saved.value = Some(next);
                }
            }
            Err(_) => {
                state.account_uid = Some(uid.to_owned());
                log_warn(
                    "weibo.session",
                    Some("cookie_save_failed"),
                    &[],
                    "Could not persist verified Weibo account UID to the OS keyring; keeping binding in memory.",
                );
            }
        }
    }

    /// Check whether the backing keyring entry still matches this session's loaded credential.
    ///
    /// Returns `Ok(true)` for read-only `CredentialFile` sessions, `Ok(false)` if the OS keyring
    /// entry was cleared or replaced, and `Err(WeiboError::Network)` on a transient keyring error.
    pub(crate) fn is_backing_credential_current(&self) -> Result<bool, WeiboError> {
        let state = w2g_core::lock_mutex(&self.state);
        if state.saved.source != CredentialSource::Keyring {
            return Ok(true);
        }
        match self.store.get(CredentialKey::WeiboCookie) {
            Ok(current) => Ok(current.as_deref() == state.saved.value.as_deref()),
            Err(_) => Err(WeiboError::network(
                "Could not verify OS keyring entry before Sina SSO renewal",
            )),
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
        let mut state = w2g_core::lock_mutex(&self.state);
        if state.saved.source != CredentialSource::Keyring {
            // Mounted credentials still use the stored-cookie expiry checks, but cannot be saved.
            return;
        }
        let updates = persistent_updates(jar, url, headers);
        if updates.is_empty() {
            return;
        }
        let Ok(mut cookies) = personal_cookies(&state.saved) else {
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
        let Some(next) =
            serialize_personal_session_within_limit(state.account_uid.as_deref(), &mut cookies)
        else {
            return;
        };
        let Some(previous) = state.saved.value.as_deref() else {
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
                state.saved.value = Some(next);
                state.login_id = personal_login_id(&cookies);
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

    pub(crate) fn record_sso_renewal(
        &self,
        refreshed: &[StorageCookie],
        verified_uid: &str,
    ) -> SsoPersistOutcome {
        let mut state = w2g_core::lock_mutex(&self.state);
        if !is_valid_account_uid(verified_uid) || state.account_uid.as_deref() != Some(verified_uid)
        {
            return SsoPersistOutcome::Failed;
        }
        if state.saved.source != CredentialSource::Keyring {
            // Keep `state.login_id` aligned with the immutable backing credential so a post-renewal
            // rejection marks the mounted credential's LoginId instead of an ephemeral in-memory SUB.
            return SsoPersistOutcome::InMemoryOnly;
        }
        let Some(mut cookies) = parse_stored_cookies_for_merge(&state.saved) else {
            return SsoPersistOutcome::Failed;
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
            return SsoPersistOutcome::Failed;
        }
        let Some(next) = serialize_personal_session_within_limit(Some(verified_uid), &mut cookies)
        else {
            log_warn(
                "weibo.session",
                Some("cookie_save_failed"),
                &[],
                "Renewed Weibo cookies exceeded the OS keyring size limit.",
            );
            return SsoPersistOutcome::Failed;
        };
        let Some(previous) = state.saved.value.as_deref() else {
            return SsoPersistOutcome::Failed;
        };
        match rotate_credential_if_current(
            self.store.as_ref(),
            CredentialKey::WeiboCookie,
            previous,
            &next,
        ) {
            Ok(true) => {
                state.saved.value = Some(next);
                state.login_id = personal_login_id(&cookies);
                log_info(
                    "weibo.session",
                    Some("personal_sso_renewed"),
                    &[],
                    "Renewed personal Weibo session via Sina SSO and updated the OS keyring.",
                );
                SsoPersistOutcome::Persisted
            }
            Ok(false) => {
                log_info(
                    "weibo.session",
                    Some("personal_sso_discarded_stale"),
                    &[],
                    "Discarded Sina SSO renewal because WEIBO_COOKIE was cleared or replaced.",
                );
                SsoPersistOutcome::StaleCredential
            }
            Err(_) => {
                log_warn(
                    "weibo.session",
                    Some("cookie_save_failed"),
                    &[],
                    "Could not save the SSO-renewed Weibo cookie to the OS keyring.",
                );
                SsoPersistOutcome::Failed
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
        let parsed = parse_personal_session(&saved).unwrap();
        KeyringSession::new(
            Arc::clone(store),
            saved,
            &parsed.cookies,
            parsed.account_uid,
        )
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

        let parsed = parse_personal_session(&saved).unwrap();
        let session = KeyringSession::new(
            Arc::clone(&store),
            saved.clone(),
            &parsed.cookies,
            parsed.account_uid,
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
            test_cookie("ALC", "old_login_alc", ".login.sina.com.cn", Some(future)),
            test_cookie("SVB", "long_login_svb", ".login.sina.com.cn", Some(future)),
            test_cookie("SCF", "long_sina_scf", ".sina.com.cn", Some(future)),
            test_cookie("SUB", "old_sina_sub", ".sina.com.cn", Some(future)),
        ])
        .unwrap();
        store.set(KEY, &initial).unwrap();
        let session = test_session(&store);
        assert_eq!(session.login_id(), Some(KEY.login_id("old_weibo_sub")));
        let jar = WeiboCookieJar::new();

        // Passive weibo.com WBPSESS rotation must never drop or overwrite Sina SSO cookies.
        respond(
            &session,
            &jar,
            "https://weibo.com/ajax/test",
            1,
            &["WBPSESS=rotated_sess; Path=/; Max-Age=86400; HttpOnly"],
        );
        let after_wbpsess = personal_cookies(&credential(store.as_ref())).unwrap();
        assert!(after_wbpsess.iter().any(|c| {
            c.name == "ALC" && c.domain == ".login.sina.com.cn" && c.value == "old_login_alc"
        }));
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

        // Binding a verified account UID persists it alongside the SSO cookies.
        session.record_verified_account_uid("1000000001");
        assert_eq!(session.account_uid().as_deref(), Some("1000000001"));
        let after_bind = parse_personal_session(&credential(store.as_ref())).unwrap();
        assert_eq!(after_bind.account_uid.as_deref(), Some("1000000001"));

        // Mismatched account UID cannot overwrite an existing verified binding or persist renewal.
        session.record_verified_account_uid("1000000002");
        assert_eq!(session.account_uid().as_deref(), Some("1000000001"));
        assert_eq!(
            session.record_sso_renewal(
                &[test_cookie(
                    "SUB",
                    "wrong_acct_sub",
                    ".weibo.com",
                    Some(future)
                )],
                "1000000002",
            ),
            SsoPersistOutcome::Failed
        );

        // Silent SSO renewal merges fresh `.weibo.com`, rotated `.login.sina.com.cn` ALC, and
        // `.sina.com.cn` cookies while keeping SVB and SCF.
        assert_eq!(
            session.record_sso_renewal(
                &[
                    test_cookie("SUB", "new_weibo_sub", ".weibo.com", Some(future)),
                    test_cookie(
                        "ALC",
                        "rotated_login_alc",
                        ".login.sina.com.cn",
                        Some(future)
                    ),
                    test_cookie("ALF", "1900000001", ".sina.com.cn", Some(future)),
                ],
                "1000000001",
            ),
            SsoPersistOutcome::Persisted
        );
        let after_sso = parse_personal_session(&credential(store.as_ref())).unwrap();
        assert_eq!(after_sso.account_uid.as_deref(), Some("1000000001"));
        assert_eq!(session.login_id(), Some(KEY.login_id("new_weibo_sub")));
        assert!(after_sso.cookies.iter().any(|c| {
            c.name == "SUB" && c.domain == ".weibo.com" && c.value == "new_weibo_sub"
        }));
        assert!(after_sso.cookies.iter().any(|c| {
            c.name == "ALC" && c.domain == ".login.sina.com.cn" && c.value == "rotated_login_alc"
        }));
        assert!(after_sso.cookies.iter().any(|c| {
            c.name == "SVB" && c.domain == ".login.sina.com.cn" && c.value == "long_login_svb"
        }));
        assert!(after_sso.cookies.iter().any(|c| {
            c.name == "SCF" && c.domain == ".sina.com.cn" && c.value == "long_sina_scf"
        }));
        assert!(
            after_sso.cookies.iter().any(|c| {
                c.name == "ALF" && c.domain == ".sina.com.cn" && c.value == "1900000001"
            })
        );
    }

    #[test]
    fn expired_sub_loads_only_when_verified_account_uid_and_unexpired_sina_alc_are_present() {
        let future = current_epoch_seconds() + 86_400.0;
        let unverified = ResolvedCredential {
            source: CredentialSource::Keyring,
            value: Some(
                serde_json::to_string(&vec![
                    test_cookie("SUB", "expired_sub", ".weibo.com", Some(1.0)),
                    test_cookie("ALC", "valid_login_alc", ".login.sina.com.cn", Some(future)),
                ])
                .unwrap(),
            ),
        };
        let err = personal_cookies(&unverified)
            .expect_err("expired SUB without verified account UID must require manual sign-in");
        assert!(matches!(
            err,
            WeiboError::LoginRequired { expired: true, .. }
        ));

        // `.sina.com.cn` SCF alone without `.login.sina.com.cn` ALC cannot renew an expired SUB.
        let scf_only = ResolvedCredential {
            source: CredentialSource::Keyring,
            value: Some(
                serde_json::to_string(&StoredPersonalSession {
                    account_uid: Some("1000000001".to_owned()),
                    cookies: vec![
                        test_cookie("SUB", "expired_sub", ".weibo.com", Some(1.0)),
                        test_cookie("SCF", "valid_sina_scf", ".sina.com.cn", Some(future)),
                    ],
                })
                .unwrap(),
            ),
        };
        let err = personal_cookies(&scf_only)
            .expect_err("expired SUB with SCF only and no ALC must require manual sign-in");
        assert!(matches!(
            err,
            WeiboError::LoginRequired { expired: true, .. }
        ));

        let verified = ResolvedCredential {
            source: CredentialSource::Keyring,
            value: Some(
                serde_json::to_string(&StoredPersonalSession {
                    account_uid: Some("1000000001".to_owned()),
                    cookies: vec![
                        test_cookie("SUB", "expired_sub", ".weibo.com", Some(1.0)),
                        test_cookie("ALC", "valid_login_alc", ".login.sina.com.cn", Some(future)),
                    ],
                })
                .unwrap(),
            ),
        };
        let loaded =
            parse_personal_session(&verified).expect("verified UID + Sina ALC allows load");
        assert_eq!(loaded.account_uid.as_deref(), Some("1000000001"));
        assert_eq!(loaded.cookies.len(), 1);
        assert_eq!(loaded.cookies[0].domain, ".login.sina.com.cn");

        // Passive WBPSESS rotation while SUB is locally expired must never overwrite the keyring
        // with a SUB-less JSON payload.
        let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
        let raw = verified.value.unwrap();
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
            "ALC\tALC-LinuxTestToken\t.login.sina.com.cn\t/\t2037-01-21T00:00:00.000Z\t18\t✓\t✓\n",
            "SCF\tLinuxSinaScf\t.sina.com.cn\t/\t2037-06-01T00:00:00.000Z\t12\t✓\t✓\n",
            "UOR\t,,example.invalid\t.weibo.com\t/\t2037-01-01T00:00:00.000Z\t17\t\t\n",
        );
        let from_tsv = personal_cookies(&ResolvedCredential {
            source: CredentialSource::CredentialFile,
            value: Some(tsv.to_owned()),
        })
        .expect("mounted DevTools TSV table");
        assert_eq!(from_tsv.len(), 3);
        assert!(
            from_tsv
                .iter()
                .any(|c| c.name == "SUB" && c.domain == ".weibo.com")
        );
        assert!(
            from_tsv
                .iter()
                .any(|c| c.name == "ALC" && c.domain == ".login.sina.com.cn")
        );
        assert!(
            from_tsv
                .iter()
                .any(|c| c.name == "SCF" && c.domain == ".sina.com.cn")
        );

        let future = current_epoch_seconds() + 86_400.0;
        let bom_json = format!(
            "\u{FEFF}[{{\"name\":\"SUB\",\"value\":\"_2A25JsonSub\",\"domain\":\".weibo.com\",\"expirationDate\":{future}}},{{\"name\":\"ALC\",\"value\":\"ALC-JsonToken\",\"domain\":\".login.sina.com.cn\",\"expirationDate\":{future}}},{{\"name\":\"SINAGLOBAL\",\"value\":\"123.456\",\"domain\":\".weibo.com\"}}]"
        );
        let from_json = personal_cookies(&ResolvedCredential {
            source: CredentialSource::CredentialFile,
            value: Some(bom_json),
        })
        .expect("mounted BOM-prefixed browser JSON export");
        assert_eq!(from_json.len(), 2);
        assert!(from_json.iter().all(|c| c.name != "SINAGLOBAL"));
    }

    #[test]
    fn concurrent_clients_racing_on_first_account_uid_bind_adopt_shared_entry() {
        let store: Arc<dyn CredentialStore> = Arc::new(MemoryCredentialStore::new());
        let future = current_epoch_seconds() + 86_400.0;
        let initial = serde_json::to_string(&vec![
            test_cookie("SUB", "shared_sub", ".weibo.com", Some(future)),
            test_cookie(
                "ALC",
                "shared_login_alc",
                ".login.sina.com.cn",
                Some(future),
            ),
        ])
        .unwrap();
        store.set(KEY, &initial).unwrap();

        let client_a = test_session(&store);
        let client_b = test_session(&store);
        let client_c = test_session(&store);

        client_a.record_verified_account_uid("1000000001");
        assert_eq!(client_a.account_uid().as_deref(), Some("1000000001"));

        // Client B started from the same V0 entry and observes the identical UID bind; it must
        // adopt V1 instead of remaining pinned to V0 and failing later CAS checks.
        client_b.record_verified_account_uid("1000000001");
        assert_eq!(client_b.account_uid().as_deref(), Some("1000000001"));
        assert!(client_b.is_backing_credential_current().unwrap());
        assert_eq!(
            client_b.record_sso_renewal(
                &[test_cookie(
                    "SUB",
                    "renewed_sub",
                    ".weibo.com",
                    Some(future)
                )],
                "1000000001",
            ),
            SsoPersistOutcome::Persisted
        );

        // Client C started from V0, but the keyring now holds a newer renewed entry rather than
        // the exact V1 bind payload, so Client C must stay unbound and detect staleness.
        client_c.record_verified_account_uid("1000000001");
        assert_eq!(client_c.account_uid(), None);
        assert!(!client_c.is_backing_credential_current().unwrap());
    }

    #[test]
    fn serialize_personal_session_within_limit_trims_optional_sina_sso_cookies_when_oversized() {
        let future = current_epoch_seconds() + 86_400.0;
        let large_pad = "a".repeat(900);

        // 1. Oversized with unexpired ALC: drops optional `.sina.com.cn` cookies and keeps
        // `.weibo.com` + `.login.sina.com.cn` within MAX_KEYRING_SECRET_BYTES.
        let mut with_alc = vec![
            test_cookie("SUB", &large_pad, ".weibo.com", Some(future)),
            test_cookie("SUBP", &large_pad, ".weibo.com", Some(future)),
            test_cookie("ALC", "ALC-KeepMe", ".login.sina.com.cn", Some(future)),
            test_cookie("SVB", "SVB-KeepMe", ".login.sina.com.cn", Some(future)),
            test_cookie("SCF", &large_pad, ".sina.com.cn", Some(future)),
        ];
        let trimmed = serialize_personal_session_within_limit(Some("1000000001"), &mut with_alc)
            .expect("trimming optional .sina.com.cn cookies brings payload within keyring limit");
        assert!(trimmed.len() <= MAX_KEYRING_SECRET_BYTES);
        assert!(with_alc.iter().all(|c| c.domain != ".sina.com.cn"));
        assert!(
            with_alc
                .iter()
                .any(|c| c.name == "SUB" && c.domain == ".weibo.com")
        );
        assert!(
            with_alc
                .iter()
                .any(|c| c.name == "ALC" && c.domain == ".login.sina.com.cn")
        );
        assert!(
            with_alc
                .iter()
                .any(|c| c.name == "SVB" && c.domain == ".login.sina.com.cn")
        );

        // 2. Oversized without ALC: does not trim and returns None.
        let mut without_alc = vec![
            test_cookie("SUB", &large_pad, ".weibo.com", Some(future)),
            test_cookie("SUBP", &large_pad, ".weibo.com", Some(future)),
            test_cookie("SCF", &large_pad, ".sina.com.cn", Some(future)),
        ];
        assert!(serialize_personal_session_within_limit(None, &mut without_alc).is_none());

        // 3. Still oversized even after dropping optional `.sina.com.cn` cookies: returns None.
        let mut still_too_big = vec![
            test_cookie("SUB", &"b".repeat(1400), ".weibo.com", Some(future)),
            test_cookie("SUBP", &"c".repeat(1400), ".weibo.com", Some(future)),
            test_cookie("ALC", "ALC-KeepMe", ".login.sina.com.cn", Some(future)),
            test_cookie("SCF", "short_scf", ".sina.com.cn", Some(future)),
        ];
        assert!(serialize_personal_session_within_limit(None, &mut still_too_big).is_none());
    }
}
