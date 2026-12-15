//! Cached credential readiness probe for Weibo Visitor / `WEIBO_COOKIE` access and mobile `GP_AUTH_DATA`.

use std::env::VarError;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use w2g_core::credentials::{
    CredentialError, CredentialKey, CredentialSource, CredentialStore, ResolvedCredential,
    credential_generation,
};
use w2g_gphotos::auth::validate_gp_auth_locally;
use w2g_weibo::session::{
    ESSENTIAL_WEIBO_COOKIE_NAMES, load_visitor_cache, personal_cookies, resolve_visitor_cache_path,
};

use crate::desktop::config_service::FileStamp;
use crate::desktop::types::AuthStatusDto;

const AUTH_CACHE_TTL: Duration = Duration::from_secs(60);

struct CachedAuthMeta {
    checked_at: Instant,
    cred_gen: u64,
    visitor_stamp: FileStamp,
    auth: AuthStatusDto,
}

/// Probes local credential readiness from process environment and the OS keyring.
pub(crate) struct AuthProbe {
    app_home: PathBuf,
    credentials: Arc<dyn CredentialStore>,
    cache: Mutex<Option<CachedAuthMeta>>,
}

impl AuthProbe {
    #[cfg(test)]
    pub(crate) fn new(app_home: PathBuf) -> Self {
        Self::with_credential_store(
            app_home,
            Arc::new(w2g_core::credentials::MemoryCredentialStore::new()),
        )
    }

    pub(crate) fn with_credential_store(
        app_home: PathBuf,
        credentials: Arc<dyn CredentialStore>,
    ) -> Self {
        Self {
            app_home,
            credentials,
            cache: Mutex::new(None),
        }
    }

    pub(crate) fn credential_store(&self) -> Arc<dyn CredentialStore> {
        Arc::clone(&self.credentials)
    }

    pub(crate) fn invalidate(&self) {
        if let Ok(mut guard) = self.cache.lock() {
            *guard = None;
        }
    }

    pub(crate) fn check_cached(&self) -> AuthStatusDto {
        let visitor_path = resolve_visitor_cache_path(&self.app_home);
        let cred_gen = credential_generation();
        let visitor_stamp = FileStamp::of(&visitor_path);
        let now = Instant::now();

        let guard = w2g_core::lock_mutex(&self.cache);
        if let Some(ref cached) = *guard
            && now.saturating_duration_since(cached.checked_at) < AUTH_CACHE_TTL
            && cached.cred_gen == cred_gen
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

        let (weibo_ok, weibo_personal, weibo_detail, weibo_source) = match weibo_res {
            Ok(resolved) => {
                let (ok, personal, detail) = format_weibo_status(&resolved, visitor_path);
                (ok, personal, detail, resolved.source)
            }
            Err(err) => (false, false, err.to_string(), CredentialSource::Unset),
        };

        let (gp_auth_ok, gp_auth_detail, gp_auth_source) = match gp_res {
            Ok(resolved) => {
                let raw = resolved.value.as_deref().unwrap_or("");
                let (ok, detail) = validate_gp_auth_locally(raw);
                (ok, detail, resolved.source)
            }
            Err(err) => (false, err.to_string(), CredentialSource::Unset),
        };

        AuthStatusDto {
            weibo_ok,
            weibo_personal,
            weibo_detail,
            weibo_source,
            weibo_keyring_configured,
            gp_auth_ok,
            gp_auth_detail,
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
    let keyring_read = store.get(key);
    let keyring_configured = match &keyring_read {
        Ok(Some(raw)) => !raw.is_empty(),
        Ok(None) | Err(CredentialError::StoreUnavailable(_)) => false,
        Err(CredentialError::Backend { .. } | CredentialError::TooLarge { .. }) => true,
    };

    match std::env::var(key.env_var()) {
        Ok(raw) => (
            Ok(ResolvedCredential {
                value: (!raw.is_empty()).then_some(raw),
                source: CredentialSource::ProcessEnv,
            }),
            keyring_configured,
        ),
        Err(VarError::NotUnicode(_)) => (
            Err(CredentialError::Backend {
                key: key.env_var(),
                detail: "environment variable contains invalid Unicode".to_owned(),
            }),
            keyring_configured,
        ),
        Err(VarError::NotPresent) => {
            let resolved = keyring_read.map(|opt| match opt {
                Some(raw) if !raw.is_empty() => ResolvedCredential {
                    value: Some(raw),
                    source: CredentialSource::Keyring,
                },
                Some(_) | None => ResolvedCredential {
                    value: None,
                    source: CredentialSource::Unset,
                },
            });
            (resolved, keyring_configured)
        }
    }
}

fn format_weibo_status(resolved: &ResolvedCredential, visitor_path: &Path) -> (bool, bool, String) {
    match personal_cookies(resolved) {
        Ok(cookies) if !cookies.is_empty() => {
            let names: Vec<&str> = cookies
                .iter()
                .map(|c| c.name.as_str())
                .filter(|name| ESSENTIAL_WEIBO_COOKIE_NAMES.contains(name))
                .collect();
            (
                true,
                true,
                format!(
                    "Personal session ({}). Local checks only. Expiry has been reported after about 7 days. If prompted to log in, copy a fresh cookie from your browser.",
                    names.join(", ")
                ),
            )
        }
        Ok(_) => {
            if load_visitor_cache(visitor_path).is_some() {
                (
                    true,
                    false,
                    "Visitor mode active (cached SUB/SUBP — optional personal cookie)".to_owned(),
                )
            } else {
                (
                    true,
                    false,
                    "Visitor mode ready (auto-minted on demand — optional personal cookie)"
                        .to_owned(),
                )
            }
        }
        Err(err) => (false, false, err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn personal_cookie_status_warns_without_showing_secrets() {
        let dir = tempfile::TempDir::new().unwrap();
        let credential = ResolvedCredential {
            source: CredentialSource::ProcessEnv,
            value: Some("SUB=synthetic; unrelated=tracking".to_owned()),
        };
        let (ok, personal, detail) = format_weibo_status(&credential, dir.path());
        assert!(ok && personal);
        assert!(detail.contains("copy a fresh cookie"));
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
        }
        if std::env::var_os("GP_AUTH_DATA").is_none() {
            assert!(!auth.gp_auth_ok);
        }
    }
}
