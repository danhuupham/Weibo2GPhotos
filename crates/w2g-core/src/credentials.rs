//! Platform-agnostic OS keyring credential store abstraction and precedence resolver.
//!
//! Process environment variables (`GP_AUTH_DATA`, `WEIBO_COOKIE`) always take precedence
//! over the OS keyring (even when empty), while persistent user credentials live in the
//! host-installed OS keyring backend rather than plaintext files.

use std::collections::{HashMap, HashSet};
use std::env::VarError;
use std::fmt;
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::lock_mutex;

/// OS keyring service namespace shared by Desktop Studio and the CLI.
pub const KEYRING_SERVICE: &str = "Weibo2GPhotos";

/// Maximum UTF-8 byte length stored per credential entry.
///
/// Matches Windows Credential Manager's `CRED_MAX_CREDENTIAL_BLOB_SIZE` (`5 * 512 = 2560`
/// bytes) when persisting raw UTF-8 secret blobs, keeping stored values portable across
/// Windows Credential Manager, macOS Keychain, and Linux Secret Service.
pub const MAX_KEYRING_SECRET_BYTES: usize = 2_560;

/// Supported secret keys persisted in the OS keyring.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialKey {
    /// Google Photos mobile authentication payload (`GP_AUTH_DATA`).
    GpAuthData,
    /// Optional personal Weibo session cookies (`WEIBO_COOKIE`).
    WeiboCookie,
}

impl CredentialKey {
    /// Opaque, process-local identity for matching a response to the credential used.
    #[must_use]
    pub fn login_id(self, value: &str) -> LoginId {
        static HASHER: LazyLock<RandomState> = LazyLock::new(RandomState::new);
        LoginId(HASHER.hash_one((self, value.trim())))
    }

    /// Process environment variable name for this credential.
    #[must_use]
    pub const fn env_var(self) -> &'static str {
        match self {
            Self::GpAuthData => "GP_AUTH_DATA",
            Self::WeiboCookie => "WEIBO_COOKIE",
        }
    }

    /// Account / entry identifier stored under [`KEYRING_SERVICE`] in the OS keyring.
    #[must_use]
    pub const fn account_name(self) -> &'static str {
        self.env_var()
    }
}

/// A rejection belongs to one credential, even when a previous request finishes late.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct LoginId(u64);

impl fmt::Debug for LoginId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LoginId(..)")
    }
}

static REJECTED: LazyLock<Mutex<HashSet<LoginId>>> = LazyLock::new(Mutex::default);
static LOGIN_REVISION: AtomicU64 = AtomicU64::new(0);

/// Invalidate readiness snapshots without restarting the watcher on an auth failure.
#[must_use]
pub fn login_revision() -> u64 {
    LOGIN_REVISION.load(Ordering::Acquire)
}

impl LoginId {
    /// Remember only definitive login results. Network errors leave the state alone.
    pub fn set_rejected(self, rejected: bool) {
        let mut ids = lock_mutex(&REJECTED);
        let changed = if rejected {
            ids.insert(self)
        } else {
            ids.remove(&self)
        };
        if changed {
            LOGIN_REVISION.fetch_add(1, Ordering::Release);
        }
    }

    #[must_use]
    pub fn is_rejected(self) -> bool {
        lock_mutex(&REJECTED).contains(&self)
    }
}

/// Origin of a resolved credential value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialSource {
    /// Neither process environment nor OS keyring contains a non-empty value.
    #[default]
    Unset,
    /// Loaded from the OS keyring.
    Keyring,
    /// Overridden by a process environment variable (including an explicit empty value).
    ProcessEnv,
}

impl CredentialSource {
    /// Human-readable short badge label for UI and CLI output.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Unset => "Unset",
            Self::Keyring => "Keyring",
            Self::ProcessEnv => "Env",
        }
    }
}

/// Credential value alongside the source that supplied it.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct ResolvedCredential {
    pub value: Option<String>,
    pub source: CredentialSource,
}

impl fmt::Debug for ResolvedCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedCredential")
            .field("has_value", &self.value.is_some())
            .field("source", &self.source)
            .finish()
    }
}

/// Errors returned by [`CredentialStore`] operations (never echoing raw secrets).
#[derive(Debug, Error)]
pub enum CredentialError {
    #[error(
        "{key} is {bytes} bytes, exceeding the OS keyring limit of {max_bytes} bytes; strip unnecessary fields or cookies before saving"
    )]
    TooLarge {
        key: &'static str,
        bytes: usize,
        max_bytes: usize,
    },
    #[error("OS keyring error for {key}: {detail}")]
    Backend { key: &'static str, detail: String },
    #[error("OS keyring store unavailable: {0}")]
    StoreUnavailable(String),
}

/// Thread-safe backend storing and retrieving secrets in the host OS keyring (or test memory).
pub trait CredentialStore: Send + Sync + fmt::Debug {
    /// Hold the shared backend's interprocess lock across a read-modify-write.
    fn lock_writes(&self) -> Result<Option<std::fs::File>, CredentialError> {
        Ok(None)
    }

    /// Read a stored secret, returning `Ok(None)` when no entry exists.
    fn get(&self, key: CredentialKey) -> Result<Option<String>, CredentialError>;

    /// Persist or replace a stored secret.
    fn set(&self, key: CredentialKey, value: &str) -> Result<(), CredentialError>;

    /// Delete a stored secret (idempotent: deleting a missing entry returns `Ok(())`).
    fn delete(&self, key: CredentialKey) -> Result<(), CredentialError>;

    /// Human-readable backend description shown in Desktop Studio and `auth status`.
    fn backend_label(&self) -> &'static str;
}

/// Safe default store used when the host binary has not installed an OS keyring adapter
/// (for example in offline unit and integration tests).
#[derive(Debug, Default)]
pub struct NullCredentialStore;

impl CredentialStore for NullCredentialStore {
    fn get(&self, _key: CredentialKey) -> Result<Option<String>, CredentialError> {
        Ok(None)
    }

    fn set(&self, _key: CredentialKey, _value: &str) -> Result<(), CredentialError> {
        Err(CredentialError::StoreUnavailable(
            "no OS keyring backend installed in this process".to_owned(),
        ))
    }

    fn delete(&self, _key: CredentialKey) -> Result<(), CredentialError> {
        Err(CredentialError::StoreUnavailable(
            "no OS keyring backend installed in this process".to_owned(),
        ))
    }

    fn backend_label(&self) -> &'static str {
        "Unavailable"
    }
}

/// Thread-safe in-memory [`CredentialStore`] for offline tests.
#[derive(Default)]
pub struct MemoryCredentialStore {
    entries: Mutex<HashMap<CredentialKey, String>>,
}

impl fmt::Debug for MemoryCredentialStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = lock_mutex(&self.entries).len();
        f.debug_struct("MemoryCredentialStore")
            .field("entry_count", &count)
            .finish()
    }
}

impl MemoryCredentialStore {
    /// Construct an empty in-memory credential store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl CredentialStore for MemoryCredentialStore {
    fn get(&self, key: CredentialKey) -> Result<Option<String>, CredentialError> {
        Ok(lock_mutex(&self.entries).get(&key).cloned())
    }

    fn set(&self, key: CredentialKey, value: &str) -> Result<(), CredentialError> {
        validate_secret_size(key, value)?;
        lock_mutex(&self.entries).insert(key, value.to_owned());
        Ok(())
    }

    fn delete(&self, key: CredentialKey) -> Result<(), CredentialError> {
        lock_mutex(&self.entries).remove(&key);
        Ok(())
    }

    fn backend_label(&self) -> &'static str {
        "In-memory keyring"
    }
}

static DEFAULT_STORE: OnceLock<Arc<dyn CredentialStore>> = OnceLock::new();
static CREDENTIAL_GENERATION: AtomicU64 = AtomicU64::new(1);
static CREDENTIAL_WRITE: Mutex<()> = Mutex::new(());

/// Register the process-wide OS keyring backend once at binary startup.
///
/// Subsequent calls are ignored so the first installed store stays active for the process.
pub fn install_default_credential_store(store: Arc<dyn CredentialStore>) {
    let _ = DEFAULT_STORE.set(store);
    bump_credential_generation();
}

/// Return the process-wide credential store, or [`NullCredentialStore`] if uninstalled.
#[must_use]
pub fn default_credential_store() -> Arc<dyn CredentialStore> {
    DEFAULT_STORE
        .get()
        .cloned()
        .unwrap_or_else(|| Arc::new(NullCredentialStore))
}

/// Monotonic counter incremented whenever credentials are saved or cleared in this process.
#[must_use]
pub fn credential_generation() -> u64 {
    CREDENTIAL_GENERATION.load(Ordering::Acquire)
}

/// Increment [`credential_generation`] to notify caches and watchers of a credential mutation.
pub fn bump_credential_generation() -> u64 {
    CREDENTIAL_GENERATION.fetch_add(1, Ordering::AcqRel) + 1
}

/// Validate that `value` fits within [`MAX_KEYRING_SECRET_BYTES`].
pub fn validate_secret_size(key: CredentialKey, value: &str) -> Result<(), CredentialError> {
    if value.len() > MAX_KEYRING_SECRET_BYTES {
        return Err(CredentialError::TooLarge {
            key: key.env_var(),
            bytes: value.len(),
            max_bytes: MAX_KEYRING_SECRET_BYTES,
        });
    }
    Ok(())
}

/// Resolve `key` with explicit precedence: `env_override` (or process env) first, then `store`.
///
/// An explicit empty environment variable suppresses the keyring entry and yields
/// [`CredentialSource::ProcessEnv`] with `value: None`.
pub fn resolve_credential_with(
    key: CredentialKey,
    env_override: Option<&HashMap<String, String>>,
    store: &dyn CredentialStore,
) -> Result<ResolvedCredential, CredentialError> {
    if let Some(env_map) = env_override {
        if let Some(raw) = env_map.get(key.env_var()) {
            return Ok(ResolvedCredential {
                value: (!raw.is_empty()).then(|| raw.clone()),
                source: CredentialSource::ProcessEnv,
            });
        }
    } else {
        match std::env::var(key.env_var()) {
            Ok(raw) => {
                return Ok(ResolvedCredential {
                    value: (!raw.is_empty()).then_some(raw),
                    source: CredentialSource::ProcessEnv,
                });
            }
            Err(VarError::NotPresent) => {}
            Err(VarError::NotUnicode(_)) => {
                return Err(CredentialError::Backend {
                    key: key.env_var(),
                    detail: "environment variable contains invalid Unicode".to_owned(),
                });
            }
        }
    }

    match store.get(key)? {
        Some(raw) if !raw.is_empty() => Ok(ResolvedCredential {
            value: Some(raw),
            source: CredentialSource::Keyring,
        }),
        Some(_) | None => Ok(ResolvedCredential {
            value: None,
            source: CredentialSource::Unset,
        }),
    }
}

/// Resolve `key` from process environment or [`default_credential_store`].
pub fn resolve_credential(key: CredentialKey) -> Result<ResolvedCredential, CredentialError> {
    resolve_credential_with(key, None, default_credential_store().as_ref())
}

/// Save (or delete when empty) `key` in `store`, enforcing [`MAX_KEYRING_SECRET_BYTES`].
pub fn save_credential_to(
    store: &dyn CredentialStore,
    key: CredentialKey,
    value: &str,
) -> Result<(), CredentialError> {
    let _guard = lock_mutex(&CREDENTIAL_WRITE);
    let _file = store.lock_writes()?;
    if value.is_empty() {
        store.delete(key)?;
    } else {
        validate_secret_size(key, value)?;
        store.set(key, value)?;
    }
    bump_credential_generation();
    Ok(())
}

/// Save a server rotation only while the original entry is still current.
/// A rotation keeps the same session, so it must not restart the live watcher.
pub fn rotate_credential_if_current(
    store: &dyn CredentialStore,
    key: CredentialKey,
    expected: &str,
    replacement: &str,
) -> Result<bool, CredentialError> {
    let _guard = lock_mutex(&CREDENTIAL_WRITE);
    let _file = store.lock_writes()?;
    if replacement.is_empty() || store.get(key)?.as_deref() != Some(expected) {
        return Ok(false);
    }
    validate_secret_size(key, replacement)?;
    store.set(key, replacement)?;
    LOGIN_REVISION.fetch_add(1, Ordering::Release);
    Ok(true)
}

/// Delete `key` from `store` and advance [`credential_generation`].
pub fn delete_credential_from(
    store: &dyn CredentialStore,
    key: CredentialKey,
) -> Result<(), CredentialError> {
    save_credential_to(store, key, "")
}

/// Return `true` when `store` currently holds a non-empty entry for `key`.
pub fn has_keyring_credential(
    store: &dyn CredentialStore,
    key: CredentialKey,
) -> Result<bool, CredentialError> {
    Ok(store.get(key)?.is_some_and(|v| !v.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precedence_prefers_env_override_even_when_empty_over_keyring() {
        let store = MemoryCredentialStore::new();
        save_credential_to(&store, CredentialKey::GpAuthData, "keyring-gp").unwrap();
        save_credential_to(&store, CredentialKey::WeiboCookie, "keyring-wb").unwrap();

        let empty_env = HashMap::new();
        let from_keyring =
            resolve_credential_with(CredentialKey::GpAuthData, Some(&empty_env), &store).unwrap();
        assert_eq!(from_keyring.value.as_deref(), Some("keyring-gp"));
        assert_eq!(from_keyring.source, CredentialSource::Keyring);

        let override_env = HashMap::from([
            ("GP_AUTH_DATA".to_owned(), "env-gp".to_owned()),
            ("WEIBO_COOKIE".to_owned(), String::new()),
        ]);
        let env_gp =
            resolve_credential_with(CredentialKey::GpAuthData, Some(&override_env), &store)
                .unwrap();
        assert_eq!(env_gp.value.as_deref(), Some("env-gp"));
        assert_eq!(env_gp.source, CredentialSource::ProcessEnv);

        let suppressed_wb =
            resolve_credential_with(CredentialKey::WeiboCookie, Some(&override_env), &store)
                .unwrap();
        assert_eq!(suppressed_wb.value, None);
        assert_eq!(suppressed_wb.source, CredentialSource::ProcessEnv);
    }

    #[test]
    fn save_empty_deletes_entry_and_bumps_generation() {
        let store = MemoryCredentialStore::new();
        let gen0 = credential_generation();
        save_credential_to(&store, CredentialKey::WeiboCookie, "SUB=_2A25tok").unwrap();
        let gen1 = credential_generation();
        assert!(gen1 > gen0);
        assert!(has_keyring_credential(&store, CredentialKey::WeiboCookie).unwrap());

        save_credential_to(&store, CredentialKey::WeiboCookie, "").unwrap();
        let gen2 = credential_generation();
        assert!(gen2 > gen1);
        assert!(!has_keyring_credential(&store, CredentialKey::WeiboCookie).unwrap());
    }

    #[test]
    fn oversized_secret_fails_without_echoing_secret_material() {
        let store = MemoryCredentialStore::new();
        let secret = format!("SuperSecretToken_{}", "x".repeat(MAX_KEYRING_SECRET_BYTES));
        let err = save_credential_to(&store, CredentialKey::WeiboCookie, &secret)
            .expect_err("oversized secret must fail");
        let msg = err.to_string();
        assert!(msg.contains("WEIBO_COOKIE"), "{msg}");
        assert!(!msg.contains("SuperSecretToken"), "leaked secret: {msg}");
    }

    #[test]
    fn null_store_reads_empty_and_rejects_writes() {
        let store = NullCredentialStore;
        assert_eq!(store.get(CredentialKey::GpAuthData).unwrap(), None);
        assert!(store.set(CredentialKey::GpAuthData, "x").is_err());
        assert!(store.delete(CredentialKey::GpAuthData).is_err());
    }

    #[test]
    fn debug_redacts_resolved_credential_value() {
        let resolved = ResolvedCredential {
            value: Some("top-secret-token".to_owned()),
            source: CredentialSource::Keyring,
        };
        let dbg = format!("{resolved:?}");
        assert!(!dbg.contains("top-secret-token"), "{dbg}");
        assert!(dbg.contains("has_value: true"), "{dbg}");
    }
}
