//! Cached credential readiness probe for Weibo Visitor / `WEIBO_COOKIE` access and mobile `GP_AUTH_DATA`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use w2g_core::credentials::{
    CredentialError, CredentialKey, CredentialSource, CredentialStore, LoginId, ResolvedCredential,
    credential_generation, login_revision,
};
use w2g_gphotos::auth::{LocalTokenStatus, inspect_gp_auth_locally};
use w2g_weibo::models::WeiboError;
use w2g_weibo::session::{
    ESSENTIAL_WEIBO_COOKIE_NAMES, load_visitor_cache, personal_cookies, personal_login_id,
    resolve_visitor_cache_path,
};

use crate::config_service::FileStamp;
use crate::types::{AuthStatusDto, ConnectionStatus, JobText};

const AUTH_CACHE_TTL: Duration = Duration::from_secs(60);

struct CachedAuthMeta {
    checked_at: Instant,
    cred_gen: u64,
    login_rev: u64,
    visitor_stamp: FileStamp,
    auth: AuthStatusDto,
}

/// Probes local credential readiness from the configured backend.
pub struct AuthProbe {
    app_home: PathBuf,
    credentials: Arc<dyn CredentialStore>,
    cache: Mutex<Option<CachedAuthMeta>>,
}

impl std::fmt::Debug for AuthProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthProbe")
            .field("app_home", &self.app_home)
            .finish_non_exhaustive()
    }
}

impl AuthProbe {
    #[cfg(any(test, all(feature = "test-support", debug_assertions)))]
    #[must_use]
    pub fn new(app_home: PathBuf) -> Self {
        Self::with_credential_store(
            app_home,
            Arc::new(w2g_core::credentials::MemoryCredentialStore::new()),
        )
    }

    pub fn with_credential_store(app_home: PathBuf, credentials: Arc<dyn CredentialStore>) -> Self {
        Self {
            app_home,
            credentials,
            cache: Mutex::new(None),
        }
    }

    #[must_use]
    pub fn credential_store(&self) -> Arc<dyn CredentialStore> {
        Arc::clone(&self.credentials)
    }

    pub fn invalidate(&self) {
        if let Ok(mut guard) = self.cache.lock() {
            *guard = None;
        }
    }

    pub fn check_cached(&self) -> AuthStatusDto {
        let visitor_path = resolve_visitor_cache_path(&self.app_home);
        let cred_gen = credential_generation();
        let login_rev = login_revision();
        let visitor_stamp = FileStamp::of(&visitor_path);
        let now = Instant::now();

        let guard = w2g_core::lock_mutex(&self.cache);
        if let Some(ref cached) = *guard
            && now.saturating_duration_since(cached.checked_at) < AUTH_CACHE_TTL
            && cached.cred_gen == cred_gen
            && cached.login_rev == login_rev
            && cached.visitor_stamp == visitor_stamp
        {
            return cached.auth.clone();
        }
        drop(guard);

        let auth = self.probe_uncached(&visitor_path);
        let mut guard = w2g_core::lock_mutex(&self.cache);
        *guard = Some(CachedAuthMeta {
            checked_at: now,
            cred_gen,
            login_rev,
            visitor_stamp,
            auth: auth.clone(),
        });
        auth
    }

    fn probe_uncached(&self, visitor_path: &Path) -> AuthStatusDto {
        let store = self.credentials.as_ref();
        let (weibo_res, weibo_keyring_configured) =
            probe_single_credential(CredentialKey::WeiboCookie, store);
        let (gp_res, gp_auth_keyring_configured) =
            probe_single_credential(CredentialKey::GpAuthData, store);

        let (weibo_status, weibo_detail, weibo_local_detail, weibo_source) = match weibo_res {
            Ok(resolved) => {
                let (status, detail, local_detail) = format_weibo_status(&resolved, visitor_path);
                (status, detail, local_detail, resolved.source)
            }
            Err(err) => (
                ConnectionStatus::ReadError,
                err.to_string(),
                None,
                CredentialSource::Unset,
            ),
        };

        let (gp_auth_status, gp_auth_detail, gp_auth_local_detail, gp_auth_source) = match gp_res {
            Ok(resolved) => {
                let raw = resolved.value.as_deref().unwrap_or("");
                let (status, detail, local_detail) = format_gp_status(raw);
                (status, detail, local_detail, resolved.source)
            }
            Err(err) => (
                ConnectionStatus::ReadError,
                err.to_string(),
                None,
                CredentialSource::Unset,
            ),
        };

        AuthStatusDto {
            weibo_status,
            weibo_ok: matches!(
                weibo_status,
                ConnectionStatus::Configured | ConnectionStatus::Visitor
            ),
            weibo_personal: matches!(
                weibo_status,
                ConnectionStatus::Configured | ConnectionStatus::LoginRequired
            ),
            weibo_detail,
            weibo_local_detail,
            weibo_source,
            weibo_keyring_configured,
            gp_auth_status,
            gp_auth_ok: gp_auth_status == ConnectionStatus::Configured,
            gp_auth_detail,
            gp_auth_local_detail,
            gp_auth_source,
            gp_auth_keyring_configured,
            keyring_backend: store.backend_label().to_owned(),
        }
    }
}

/// Read `store.get(key)` once per probe, returning both the effective credential resolution
/// and whether a keyring entry exists (treating backend decode errors as clearable entries).
fn probe_single_credential(
    key: CredentialKey,
    store: &dyn CredentialStore,
) -> (Result<ResolvedCredential, CredentialError>, bool) {
    let read = store.get(key);
    let source = store.source();
    let keyring_configured = source == CredentialSource::Keyring
        && match &read {
            Ok(Some(raw)) => !raw.is_empty(),
            Ok(None) | Err(CredentialError::StoreUnavailable(_)) => false,
            Err(CredentialError::Backend { .. } | CredentialError::TooLarge { .. }) => true,
        };

    let resolved = read.map(|opt| match opt {
        Some(raw) if !raw.is_empty() => ResolvedCredential {
            value: Some(raw),
            source,
        },
        Some(_) | None => ResolvedCredential {
            value: None,
            source: CredentialSource::Unset,
        },
    });
    (resolved, keyring_configured)
}

fn format_gp_status(raw: &str) -> (ConnectionStatus, String, Option<JobText>) {
    match inspect_gp_auth_locally(raw) {
        LocalTokenStatus::NotConfigured => (
            ConnectionStatus::Missing,
            "GP_AUTH_DATA not configured".to_owned(),
            None,
        ),
        LocalTokenStatus::MissingFields(keys) => {
            let text = JobText::new("GP_AUTH_DATA missing: {}", [keys.join(", ")]);
            (ConnectionStatus::Invalid, text.english(), Some(text))
        }
        LocalTokenStatus::Configured { .. }
            if CredentialKey::GpAuthData.login_id(raw).is_rejected() =>
        {
            (
                ConnectionStatus::LoginRequired,
                "Google Photos rejected these credentials. Update GP_AUTH_DATA.".to_owned(),
                None,
            )
        }
        LocalTokenStatus::Configured { email: Some(addr) } => (
            ConnectionStatus::Configured,
            format!("Token configured ({addr}). Checked locally."),
            Some(JobText::new(
                "Token configured on this device ({}).",
                [addr],
            )),
        ),
        LocalTokenStatus::Configured { email: None } => (
            ConnectionStatus::Configured,
            "Mobile auth token configured. Checked locally.".to_owned(),
            Some(JobText::from(
                "Mobile auth token configured on this device.",
            )),
        ),
    }
}

fn format_weibo_status(
    resolved: &ResolvedCredential,
    visitor_path: &Path,
) -> (ConnectionStatus, String, Option<JobText>) {
    match personal_cookies(resolved) {
        Ok(cookies) if !cookies.is_empty() => {
            if personal_login_id(&cookies).is_some_and(LoginId::is_rejected) {
                return (
                    ConnectionStatus::LoginRequired,
                    "Weibo requested sign-in. Please update your cookie.".to_owned(),
                    None,
                );
            }
            let names: Vec<&str> = ESSENTIAL_WEIBO_COOKIE_NAMES
                .iter()
                .copied()
                .filter(|&name| cookies.iter().any(|c| c.name == name))
                .collect();
            let names = names.join(", ");
            (
                ConnectionStatus::Configured,
                format!("Personal cookie configured ({names}). Checked locally."),
                Some(JobText::new(
                    "Personal cookie configured on this device ({}).",
                    [names],
                )),
            )
        }
        Ok(_) => {
            if load_visitor_cache(visitor_path).is_some() {
                (
                    ConnectionStatus::Visitor,
                    "Visitor cookies cached for public posts.".to_owned(),
                    None,
                )
            } else {
                (
                    ConnectionStatus::Visitor,
                    "Visitor cookies will be requested on demand for public posts.".to_owned(),
                    None,
                )
            }
        }
        Err(err @ WeiboError::LoginRequired { expired: true, .. }) => {
            (ConnectionStatus::Expired, err.to_string(), None)
        }
        Err(err) => (ConnectionStatus::InvalidCookie, err.to_string(), None),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn personal_cookie_status_reports_local_checks_without_showing_secrets() {
        let dir = tempfile::TempDir::new().unwrap();
        let credential = ResolvedCredential {
            source: CredentialSource::Keyring,
            value: Some("SUB=synthetic; unrelated=tracking".to_owned()),
        };
        let (status, detail, local_detail) = format_weibo_status(&credential, dir.path());
        assert_eq!(status, ConnectionStatus::Configured);
        assert!(detail.contains("Checked locally"));
        assert_eq!(
            local_detail.unwrap().english(),
            "Personal cookie configured on this device (SUB)."
        );
        assert!(!detail.contains("7 days"));
        assert!(!detail.contains("synthetic"));
        assert!(!detail.contains("unrelated"));
    }

    #[derive(Debug)]
    struct CorruptedReadCountingStore {
        reads: AtomicUsize,
    }

    impl CredentialStore for CorruptedReadCountingStore {
        fn get(&self, key: CredentialKey) -> Result<Option<String>, CredentialError> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            Err(CredentialError::Backend {
                key: key.env_var(),
                detail: "stored keyring secret is not valid UTF-8".to_owned(),
            })
        }

        fn set(&self, _key: CredentialKey, _value: &str) -> Result<(), CredentialError> {
            Ok(())
        }

        fn delete(&self, _key: CredentialKey) -> Result<(), CredentialError> {
            Ok(())
        }

        fn backend_label(&self) -> &'static str {
            "Corrupted Mock Keyring"
        }
    }

    #[test]
    fn probe_reads_each_key_once_and_marks_corrupted_backend_entries_clearable() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Arc::new(CorruptedReadCountingStore {
            reads: AtomicUsize::new(0),
        });
        let cloned = Arc::clone(&store);
        let dyn_store: Arc<dyn CredentialStore> = cloned;
        let probe = AuthProbe::with_credential_store(dir.path().to_path_buf(), dyn_store);
        let auth = probe.check_cached();
        assert_eq!(store.reads.load(Ordering::SeqCst), 2);
        assert!(auth.weibo_keyring_configured);
        assert!(auth.gp_auth_keyring_configured);
        if std::env::var_os("WEIBO_COOKIE").is_none() {
            assert!(!auth.weibo_ok);
            assert_eq!(auth.weibo_status, ConnectionStatus::ReadError);
        }
        if std::env::var_os("GP_AUTH_DATA").is_none() {
            assert!(!auth.gp_auth_ok);
            assert_eq!(auth.gp_auth_status, ConnectionStatus::ReadError);
        }
    }

    #[test]
    fn local_status_distinguishes_absent_invalid_and_expired() {
        let dir = tempfile::tempdir().unwrap();
        let status = |raw: &str| {
            let resolved = ResolvedCredential {
                value: Some(raw.to_owned()),
                source: CredentialSource::Keyring,
            };
            format_weibo_status(&resolved, dir.path()).0
        };
        assert_eq!(status(""), ConnectionStatus::Visitor);
        assert_eq!(status("SUBP=only"), ConnectionStatus::InvalidCookie);
        assert_eq!(status("[]"), ConnectionStatus::InvalidCookie);
        assert_eq!(
            status(r#"[{"name":"SUB","value":"old","domain":"weibo.com","expires":1}]"#),
            ConnectionStatus::Expired
        );
        assert_eq!(format_gp_status("").0, ConnectionStatus::Missing);
        assert_eq!(
            format_gp_status("Token=partial").0,
            ConnectionStatus::Invalid
        );
    }

    #[test]
    fn cached_probe_tracks_only_rejections_of_the_current_login() {
        use ConnectionStatus::{Configured, LoginRequired};

        if std::env::var_os("WEIBO_COOKIE").is_some() || std::env::var_os("GP_AUTH_DATA").is_some()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let probe = AuthProbe::new(dir.path().to_path_buf());
        let store = probe.credential_store();
        let key = CredentialKey::WeiboCookie;
        let gp = CredentialKey::GpAuthData;
        let first = "first_probe";
        let second = "second_probe";
        let token = w2g_gphotos::auth::REQUIRED_AUTH_KEYS
            .iter()
            .map(|k| format!("{k}=probe"))
            .collect::<Vec<_>>()
            .join("&");
        store.set(key, first).unwrap();
        store.set(gp, &token).unwrap();
        assert_eq!(probe.check_cached().weibo_status, Configured);
        key.login_id(first).set_rejected(true);
        assert_eq!(probe.check_cached().weibo_status, LoginRequired);
        let rotated = r#"[{"name":"SUB","value":"first_probe","domain":"weibo.com"},{"name":"SUBP","value":"updated","domain":"weibo.com"}]"#;
        assert!(
            w2g_core::credentials::rotate_credential_if_current(
                store.as_ref(),
                key,
                first,
                rotated
            )
            .unwrap()
        );
        assert_eq!(probe.check_cached().weibo_status, LoginRequired);
        w2g_core::credentials::save_credential_to(store.as_ref(), key, second).unwrap();
        assert_eq!(probe.check_cached().weibo_status, Configured);
        key.login_id(second).set_rejected(true);
        key.login_id(first).set_rejected(false);
        gp.login_id(&token).set_rejected(true);
        let rejected = probe.check_cached();
        assert_eq!(rejected.weibo_status, LoginRequired);
        assert_eq!(rejected.gp_auth_status, LoginRequired);
        assert!(!rejected.weibo_ok && !rejected.gp_auth_ok);
        key.login_id(first).set_rejected(true);
        key.login_id(second).set_rejected(false);
        assert_eq!(probe.check_cached().weibo_status, Configured);
        assert_eq!(probe.check_cached().gp_auth_status, LoginRequired);
        gp.login_id(&token).set_rejected(false);
        assert_eq!(probe.check_cached().gp_auth_status, Configured);
    }

    #[test]
    fn expired_desktop_sub_needs_a_verified_uid_for_sso_readiness() {
        let dir = tempfile::tempdir().unwrap();
        let probe = AuthProbe::new(dir.path().to_owned());
        let store = probe.credential_store();
        let key = CredentialKey::WeiboCookie;
        let cookies = r#"[{"name":"SUB","value":"expired_sub","domain":".weibo.com","expires":1},{"name":"SUBP","value":"0033subp","domain":".weibo.com"},{"name":"SRT","value":"srt_tok","domain":".passport.weibo.com"},{"name":"SUB","value":"sina_sub","domain":".sina.com.cn"}]"#;
        store.set(key, cookies).unwrap();
        let expired = probe.check_cached();
        assert_eq!(expired.weibo_status, ConnectionStatus::Expired);
        assert!(!expired.weibo_ok && !expired.weibo_personal);
        assert!(expired.weibo_keyring_configured);
        assert!(!expired.weibo_detail.contains("srt_tok"));

        let bound = format!(r#"{{"uid":"42","cookies":{cookies}}}"#);
        store.set(key, &bound).unwrap();
        probe.invalidate();
        let ready = probe.check_cached();
        assert_eq!(ready.weibo_status, ConnectionStatus::Configured);
        assert!(ready.weibo_ok && ready.weibo_personal);
        assert_eq!(
            ready.weibo_detail,
            "Personal cookie configured (SUB, SUBP, SRT). Checked locally."
        );
    }
}
