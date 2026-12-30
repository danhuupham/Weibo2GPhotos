//! Platform-agnostic OS keyring credential store abstraction and resolver.
//!
//! Persistent user credentials live in the host-installed OS keyring backend
//! rather than plaintext files or process environment variables.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::lock_mutex;
use crate::shutdown::StopEvent;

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

    /// Keyring entry name for this credential (historically the process environment variable name).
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

    const fn index(self) -> usize {
        match self {
            Self::GpAuthData => 0,
            Self::WeiboCookie => 1,
        }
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
    /// No non-empty credential value is available.
    #[default]
    Unset,
    /// Loaded from the OS keyring.
    Keyring,
    /// Loaded from a read-only mounted credential file.
    CredentialFile,
    /// Explicitly injected in-memory credential (never resolved; no keyring write-back).
    Explicit,
}

impl CredentialSource {
    /// Human-readable short badge label for UI and CLI output.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Unset => "Unset",
            Self::Keyring => "Keyring",
            Self::CredentialFile => "Credential file",
            Self::Explicit => "Explicit",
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
    #[error("Credential backend error for {key}: {detail}")]
    Backend { key: &'static str, detail: String },
    #[error("Credential store unavailable: {0}")]
    StoreUnavailable(String),
}

/// Thread-safe backend for credentials supplied by the host.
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

    /// Source reported for non-empty values read from this backend.
    fn source(&self) -> CredentialSource {
        CredentialSource::Keyring
    }

    /// Read the mutation counter for a conditional save; untracked backends cannot start one.
    fn key_revision(&self, key: CredentialKey) -> Result<u64, CredentialError> {
        Err(CredentialError::Backend {
            key: key.env_var(),
            detail: "credential revisions are unavailable".to_owned(),
        })
    }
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

    fn source(&self) -> CredentialSource {
        CredentialSource::Unset
    }
}

#[derive(Default)]
struct MemoryStoreState {
    entries: HashMap<CredentialKey, String>,
    revisions: [u64; 2],
}

/// Thread-safe in-memory [`CredentialStore`] for offline tests.
#[derive(Default)]
pub struct MemoryCredentialStore {
    state: Mutex<MemoryStoreState>,
}

impl fmt::Debug for MemoryCredentialStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = lock_mutex(&self.state).entries.len();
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
        Ok(lock_mutex(&self.state).entries.get(&key).cloned())
    }

    fn set(&self, key: CredentialKey, value: &str) -> Result<(), CredentialError> {
        validate_secret_size(key, value)?;
        let mut state = lock_mutex(&self.state);
        state.entries.insert(key, value.to_owned());
        state.revisions[key.index()] = state.revisions[key.index()].wrapping_add(1);
        Ok(())
    }

    fn delete(&self, key: CredentialKey) -> Result<(), CredentialError> {
        let mut state = lock_mutex(&self.state);
        state.entries.remove(&key);
        state.revisions[key.index()] = state.revisions[key.index()].wrapping_add(1);
        Ok(())
    }

    fn backend_label(&self) -> &'static str {
        "In-memory keyring"
    }

    fn key_revision(&self, key: CredentialKey) -> Result<u64, CredentialError> {
        Ok(lock_mutex(&self.state).revisions[key.index()])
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

/// Resolve `key` from `store` and include its source when the value is non-empty.
pub fn resolve_credential_with(
    key: CredentialKey,
    store: &dyn CredentialStore,
) -> Result<ResolvedCredential, CredentialError> {
    match store.get(key)? {
        Some(raw) if !raw.is_empty() => Ok(ResolvedCredential {
            value: Some(raw),
            source: store.source(),
        }),
        Some(_) | None => Ok(ResolvedCredential {
            value: None,
            source: CredentialSource::Unset,
        }),
    }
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

/// Secret-redacted snapshot of a credential entry captured when a multi-step sign-in starts.
#[derive(Clone)]
pub struct CredentialBaseline {
    key: CredentialKey,
    value: Option<String>,
    revision: u64,
}

impl CredentialBaseline {
    /// Return `true` when a non-empty credential value was present in the snapshot.
    #[must_use]
    pub const fn has_value(&self) -> bool {
        self.value.is_some()
    }

    /// Return the monotonic store revision captured in this snapshot (`0` means untouched).
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Project non-secret metadata (such as an account email) from the snapshotted value without
    /// re-reading the store outside the write lock.
    #[must_use]
    pub fn map_value<T>(&self, f: impl FnOnce(&str) -> T) -> Option<T> {
        self.value.as_deref().map(f)
    }
}

impl fmt::Debug for CredentialBaseline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialBaseline")
            .field("key", &self.key)
            .field("has_value", &self.value.is_some())
            .field("revision", &self.revision)
            .finish()
    }
}

/// Result of a conditional credential commit checked under the shared write lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConditionalSaveOutcome {
    /// Baseline still matched and the new value was written.
    Saved,
    /// The stored credential changed since the baseline was captured; write skipped.
    Stale,
    /// A stop request arrived before persistence completed; write skipped.
    Canceled,
}

/// Capture the current state of `key` in `store` under the shared write lock.
pub fn snapshot_credential_baseline(
    store: &dyn CredentialStore,
    key: CredentialKey,
) -> Result<CredentialBaseline, CredentialError> {
    let _guard = lock_mutex(&CREDENTIAL_WRITE);
    let _file = store.lock_writes()?;
    let value = store.get(key)?.filter(|v| !v.is_empty());
    Ok(CredentialBaseline {
        key,
        value,
        revision: store.key_revision(key)?,
    })
}

/// Save `value` for `key` only if `store` still matches `baseline` under the shared write lock
/// and `stop_event` has not been set.
pub fn save_credential_if_unchanged(
    store: &dyn CredentialStore,
    key: CredentialKey,
    baseline: &CredentialBaseline,
    value: &str,
    stop_event: Option<&StopEvent>,
) -> Result<ConditionalSaveOutcome, CredentialError> {
    write_if_unchanged(store, key, baseline, value, stop_event, false)
}

/// Commit a verified server rotation without restarting the watcher. A manual
/// replacement (including Clear + restoring the same value) wins over a slow request.
pub fn rotate_credential_if_unchanged(
    store: &dyn CredentialStore,
    baseline: &CredentialBaseline,
    replacement: &str,
    stop_event: Option<&StopEvent>,
) -> Result<ConditionalSaveOutcome, CredentialError> {
    if !baseline.has_value() || replacement.is_empty() {
        return Ok(ConditionalSaveOutcome::Stale);
    }
    write_if_unchanged(store, baseline.key, baseline, replacement, stop_event, true)
}

fn write_if_unchanged(
    store: &dyn CredentialStore,
    key: CredentialKey,
    baseline: &CredentialBaseline,
    value: &str,
    stop_event: Option<&StopEvent>,
    rotation: bool,
) -> Result<ConditionalSaveOutcome, CredentialError> {
    if stop_event.is_some_and(StopEvent::is_set) {
        return Ok(ConditionalSaveOutcome::Canceled);
    }
    let _guard = lock_mutex(&CREDENTIAL_WRITE);
    let _file = store.lock_writes()?;
    if stop_event.is_some_and(StopEvent::is_set) {
        return Ok(ConditionalSaveOutcome::Canceled);
    }
    if baseline.key != key || store.key_revision(key)? != baseline.revision {
        return Ok(ConditionalSaveOutcome::Stale);
    }
    let current = store.get(key)?.filter(|v| !v.is_empty());
    if current != baseline.value {
        return Ok(ConditionalSaveOutcome::Stale);
    }
    if value.is_empty() {
        store.delete(key)?;
    } else {
        validate_secret_size(key, value)?;
        store.set(key, value)?;
    }
    if rotation {
        LOGIN_REVISION.fetch_add(1, Ordering::Release);
    } else {
        bump_credential_generation();
    }
    Ok(ConditionalSaveOutcome::Saved)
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
    fn resolution_comes_from_the_store_only() {
        let store = MemoryCredentialStore::new();
        save_credential_to(&store, CredentialKey::GpAuthData, "keyring-gp").unwrap();

        let from_keyring = resolve_credential_with(CredentialKey::GpAuthData, &store).unwrap();
        assert_eq!(from_keyring.value.as_deref(), Some("keyring-gp"));
        assert_eq!(from_keyring.source, CredentialSource::Keyring);

        let unset = resolve_credential_with(CredentialKey::WeiboCookie, &store).unwrap();
        assert_eq!(unset.value, None);
        assert_eq!(unset.source, CredentialSource::Unset);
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

    #[test]
    fn conditional_save_rejects_clear_replace_aba_and_cancellation() {
        let store = MemoryCredentialStore::new();
        save_credential_to(&store, CredentialKey::WeiboCookie, "SUB=_2A25Initial").unwrap();
        let baseline = snapshot_credential_baseline(&store, CredentialKey::WeiboCookie).unwrap();
        assert!(!format!("{baseline:?}").contains("_2A25Initial"));

        // Unrelated Google Photos updates must not invalidate a Weibo baseline.
        save_credential_to(&store, CredentialKey::GpAuthData, "Email=test@example.com").unwrap();
        let stop = StopEvent::new();
        stop.set();
        assert_eq!(
            save_credential_if_unchanged(
                &store,
                CredentialKey::WeiboCookie,
                &baseline,
                "SUB=_2A25Canceled",
                Some(&stop),
            )
            .unwrap(),
            ConditionalSaveOutcome::Canceled
        );
        assert_eq!(
            store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
            Some("SUB=_2A25Initial")
        );

        // Clear during pending sign-in marks baseline stale.
        delete_credential_from(&store, CredentialKey::WeiboCookie).unwrap();
        assert_eq!(
            save_credential_if_unchanged(
                &store,
                CredentialKey::WeiboCookie,
                &baseline,
                "SUB=_2A25StaleAfterClear",
                None,
            )
            .unwrap(),
            ConditionalSaveOutcome::Stale
        );
        assert_eq!(store.get(CredentialKey::WeiboCookie).unwrap(), None);

        // Replace during pending sign-in marks baseline stale.
        let empty_baseline =
            snapshot_credential_baseline(&store, CredentialKey::WeiboCookie).unwrap();
        save_credential_to(&store, CredentialKey::WeiboCookie, "SUB=_2A25ManualNew").unwrap();
        assert_eq!(
            save_credential_if_unchanged(
                &store,
                CredentialKey::WeiboCookie,
                &empty_baseline,
                "SUB=_2A25StaleAfterReplace",
                None,
            )
            .unwrap(),
            ConditionalSaveOutcome::Stale
        );
        assert_eq!(
            store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
            Some("SUB=_2A25ManualNew")
        );

        // Same-store ABA (Replace then Clear back to empty) is also rejected via key_revision.
        delete_credential_from(&store, CredentialKey::WeiboCookie).unwrap();
        assert_eq!(
            save_credential_if_unchanged(
                &store,
                CredentialKey::WeiboCookie,
                &empty_baseline,
                "SUB=_2A25StaleAfterAba",
                None,
            )
            .unwrap(),
            ConditionalSaveOutcome::Stale
        );
        assert_eq!(store.get(CredentialKey::WeiboCookie).unwrap(), None);

        // Fresh baseline commits cleanly when unchanged (including switching accounts).
        save_credential_to(&store, CredentialKey::WeiboCookie, "SUB=_2A25AccountA").unwrap();
        let fresh = snapshot_credential_baseline(&store, CredentialKey::WeiboCookie).unwrap();
        assert_eq!(
            save_credential_if_unchanged(
                &store,
                CredentialKey::WeiboCookie,
                &fresh,
                "SUB=_2A25AccountB",
                None,
            )
            .unwrap(),
            ConditionalSaveOutcome::Saved
        );
        assert_eq!(
            store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
            Some("SUB=_2A25AccountB")
        );
    }

    #[test]
    fn conditional_save_honors_cancellation_arriving_while_acquiring_write_lock() {
        #[derive(Debug)]
        struct CancelOnLockStore {
            inner: MemoryCredentialStore,
            stop: StopEvent,
        }

        impl CredentialStore for CancelOnLockStore {
            fn lock_writes(&self) -> Result<Option<std::fs::File>, CredentialError> {
                self.stop.set();
                Ok(None)
            }

            fn get(&self, key: CredentialKey) -> Result<Option<String>, CredentialError> {
                self.inner.get(key)
            }

            fn set(&self, key: CredentialKey, value: &str) -> Result<(), CredentialError> {
                self.inner.set(key, value)
            }

            fn delete(&self, key: CredentialKey) -> Result<(), CredentialError> {
                self.inner.delete(key)
            }

            fn backend_label(&self) -> &'static str {
                self.inner.backend_label()
            }

            fn key_revision(&self, key: CredentialKey) -> Result<u64, CredentialError> {
                self.inner.key_revision(key)
            }
        }

        let stop = StopEvent::new();
        let store = CancelOnLockStore {
            inner: MemoryCredentialStore::new(),
            stop: stop.clone(),
        };
        store
            .set(CredentialKey::WeiboCookie, "SUB=_2A25Initial")
            .unwrap();
        let baseline =
            snapshot_credential_baseline(&store.inner, CredentialKey::WeiboCookie).unwrap();
        assert!(!stop.is_set());
        assert_eq!(
            save_credential_if_unchanged(
                &store,
                CredentialKey::WeiboCookie,
                &baseline,
                "SUB=_2A25CanceledUnderLock",
                Some(&stop),
            )
            .unwrap(),
            ConditionalSaveOutcome::Canceled
        );
        assert!(stop.is_set());
        assert_eq!(
            store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
            Some("SUB=_2A25Initial")
        );
    }
}
