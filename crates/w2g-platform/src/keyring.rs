//! Cross-platform OS keyring adapter backed by `keyring-core` (Windows Credential Manager on Windows).
//!
//! Credentials are stored as raw UTF-8 secret blobs (`set_secret`/`get_secret`) rather than
//! UTF-16LE passwords so Windows Credential Manager provides its full 2,560-byte capacity.
//! The headless Linux host uses a separate read-only backend for mounted credential files.

use std::fmt;
use std::fs::File;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use keyring_core::{CredentialStore as KeyringCoreStore, Entry, Error as KeyringError};
use w2g_core::credentials::{
    CredentialError, CredentialKey, CredentialStore, KEYRING_SERVICE,
    install_default_credential_store, validate_secret_size,
};
use w2g_core::lock_mutex;

/// Thread-serialized [`CredentialStore`] backed by a `keyring-core` store.
pub struct OsKeyringStore {
    store: Arc<KeyringCoreStore>,
    write_lock: Option<PathBuf>,
    io_lock: Mutex<()>,
    backend_label: &'static str,
}

impl fmt::Debug for OsKeyringStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OsKeyringStore")
            .field("backend_label", &self.backend_label)
            .finish_non_exhaustive()
    }
}

#[cfg(windows)]
fn build_native_store() -> Result<(Arc<KeyringCoreStore>, &'static str), CredentialError> {
    let store = windows_native_keyring_store::Store::new()
        .map_err(|e| CredentialError::StoreUnavailable(format_keyring_error(&e)))?;
    Ok((store, "Windows Credential Manager"))
}

#[cfg(not(windows))]
fn build_native_store() -> Result<(Arc<KeyringCoreStore>, &'static str), CredentialError> {
    Err(CredentialError::StoreUnavailable(
        "no native OS keyring backend configured for this platform".to_owned(),
    ))
}

fn format_keyring_error(err: &KeyringError) -> String {
    match err {
        KeyringError::NoEntry => "credential entry not found".to_owned(),
        KeyringError::TooLong(attr, max) => {
            format!("{attr} exceeds the OS keyring limit of {max} bytes")
        }
        KeyringError::BadEncoding(_) => "stored credential bytes are not valid UTF-8".to_owned(),
        KeyringError::Ambiguous(_) => "multiple matching keyring entries found".to_owned(),
        KeyringError::Invalid(attr, reason) => format!("invalid keyring {attr}: {reason}"),
        KeyringError::NoStorageAccess(src) => format!("OS keyring storage inaccessible: {src}"),
        KeyringError::PlatformFailure(src) => format!("OS keyring platform error: {src}"),
        KeyringError::NoDefaultStore => "no OS keyring store installed".to_owned(),
        other => format!("OS keyring error: {other}"),
    }
}

fn keyring_error(key: CredentialKey, error: &KeyringError) -> CredentialError {
    CredentialError::Backend {
        key: key.env_var(),
        detail: format_keyring_error(error),
    }
}

impl OsKeyringStore {
    /// Construct an adapter backed by the host OS native credential manager.
    pub fn new_native() -> Result<Self, CredentialError> {
        let (store, backend_label) = build_native_store()?;
        let mut adapter = Self::from_store(store, backend_label);
        // The same Windows user may run Studio and the CLI with different app homes.
        let root = std::env::var_os("LOCALAPPDATA").map_or_else(std::env::temp_dir, PathBuf::from);
        adapter.write_lock = Some(root.join(".weibo2gphotos-keyring.lock"));
        Ok(adapter)
    }

    /// Wrap any `keyring-core` store (used with `keyring_core::mock::Store` in offline tests).
    #[must_use]
    pub fn from_store(store: Arc<KeyringCoreStore>, backend_label: &'static str) -> Self {
        Self {
            store,
            write_lock: None,
            io_lock: Mutex::new(()),
            backend_label,
        }
    }

    fn entry_for(&self, key: CredentialKey) -> Result<Entry, CredentialError> {
        self.named_entry(key, key.account_name())
    }

    fn revision_entry(&self, key: CredentialKey) -> Result<Entry, CredentialError> {
        self.named_entry(key, &format!("{}.revision", key.account_name()))
    }

    fn named_entry(&self, key: CredentialKey, account: &str) -> Result<Entry, CredentialError> {
        Entry::new_in_store(&self.store, KEYRING_SERVICE, account)
            .map_err(|e| keyring_error(key, &e))
    }

    fn read_revision(entry: &Entry, key: CredentialKey) -> Result<u64, CredentialError> {
        match entry.get_secret() {
            Ok(bytes) => bytes
                .as_slice()
                .try_into()
                .map(u64::from_le_bytes)
                .map_err(|e| CredentialError::Backend {
                    key: key.env_var(),
                    detail: format!("invalid keyring revision: {e}"),
                }),
            Err(KeyringError::NoEntry) => Ok(0),
            Err(err) => Err(keyring_error(key, &err)),
        }
    }

    // Called under the shared write lock. Invalidate older attempts before touching the secret,
    // so even a failed write or interrupted Clear cannot make an older attempt valid again.
    fn advance_revision(&self, key: CredentialKey) -> Result<(), CredentialError> {
        let entry = self.revision_entry(key)?;
        let next = Self::read_revision(&entry, key)?
            .checked_add(1)
            .ok_or_else(|| CredentialError::Backend {
                key: key.env_var(),
                detail: "keyring revision exhausted".to_owned(),
            })?;
        entry
            .set_secret(&next.to_le_bytes())
            .map_err(|e| keyring_error(key, &e))
    }
}

impl CredentialStore for OsKeyringStore {
    fn lock_writes(&self) -> Result<Option<File>, CredentialError> {
        let Some(path) = &self.write_lock else {
            return Ok(None);
        };
        let lock_error = |err: std::io::Error| {
            CredentialError::StoreUnavailable(format!("Could not lock keyring updates: {err}"))
        };
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .map_err(lock_error)?;
        file.lock().map_err(lock_error)?;
        Ok(Some(file))
    }

    fn get(&self, key: CredentialKey) -> Result<Option<String>, CredentialError> {
        let _guard = lock_mutex(&self.io_lock);
        let entry = self.entry_for(key)?;
        match entry.get_secret() {
            Ok(bytes) => {
                let text = String::from_utf8(bytes).map_err(|err| CredentialError::Backend {
                    key: key.env_var(),
                    detail: format!(
                        "stored keyring secret is not valid UTF-8: {}",
                        err.utf8_error()
                    ),
                })?;
                Ok((!text.is_empty()).then_some(text))
            }
            Err(KeyringError::NoEntry) => Ok(None),
            Err(err) => Err(keyring_error(key, &err)),
        }
    }

    fn set(&self, key: CredentialKey, value: &str) -> Result<(), CredentialError> {
        validate_secret_size(key, value)?;
        let _guard = lock_mutex(&self.io_lock);
        let entry = self.entry_for(key)?;
        self.advance_revision(key)?;
        entry
            .set_secret(value.as_bytes())
            .map_err(|e| keyring_error(key, &e))
    }

    fn delete(&self, key: CredentialKey) -> Result<(), CredentialError> {
        let _guard = lock_mutex(&self.io_lock);
        let entry = self.entry_for(key)?;
        self.advance_revision(key)?;
        match entry.delete_credential() {
            Ok(()) | Err(KeyringError::NoEntry) => Ok(()),
            Err(err) => Err(keyring_error(key, &err)),
        }
    }

    fn backend_label(&self) -> &'static str {
        self.backend_label
    }

    fn key_revision(&self, key: CredentialKey) -> Result<u64, CredentialError> {
        let _guard = lock_mutex(&self.io_lock);
        Self::read_revision(&self.revision_entry(key)?, key)
    }
}

/// Fallback store installed if initializing the native OS keyring fails at startup.
#[cfg(not(target_os = "linux"))]
#[derive(Debug)]
struct UnavailableKeyringStore {
    reason: String,
}

#[cfg(not(target_os = "linux"))]
impl CredentialStore for UnavailableKeyringStore {
    fn get(&self, _key: CredentialKey) -> Result<Option<String>, CredentialError> {
        Ok(None)
    }

    fn set(&self, _key: CredentialKey, _value: &str) -> Result<(), CredentialError> {
        Err(CredentialError::StoreUnavailable(self.reason.clone()))
    }

    fn delete(&self, _key: CredentialKey) -> Result<(), CredentialError> {
        Err(CredentialError::StoreUnavailable(self.reason.clone()))
    }

    fn backend_label(&self) -> &'static str {
        "Unavailable"
    }

    fn source(&self) -> w2g_core::credentials::CredentialSource {
        w2g_core::credentials::CredentialSource::Unset
    }
}

/// Register the host credential backend as the process-wide store in `w2g-core`.
///
/// Called once from the real host binary entrypoint (`main.rs`), leaving offline unit and
/// integration tests completely isolated from the machine's live Credential Manager.
#[cfg(not(target_os = "linux"))]
pub fn install_os_keyring_store() {
    match OsKeyringStore::new_native() {
        Ok(store) => install_default_credential_store(Arc::new(store)),
        Err(err) => install_default_credential_store(Arc::new(UnavailableKeyringStore {
            reason: err.to_string(),
        })),
    }
}

/// Register the Linux mounted-secret backend. Environment variables name only a directory.
#[cfg(target_os = "linux")]
pub fn install_os_keyring_store() {
    let directory = ["W2G_CREDENTIALS_DIR", "CREDENTIALS_DIRECTORY"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|path| !path.is_empty())
        .map(PathBuf::from);
    let store = super::linux_credentials::LinuxCredentialFiles { directory };
    install_default_credential_store(Arc::new(store));
}

#[cfg(test)]
mod tests {
    use super::*;
    use w2g_core::credentials::{
        ConditionalSaveOutcome, MAX_KEYRING_SECRET_BYTES, delete_credential_from,
        save_credential_if_unchanged, save_credential_to, snapshot_credential_baseline,
    };

    #[test]
    fn separate_keyring_handles_serialize_writes_without_storing_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keyring.lock");
        let mut adapter =
            OsKeyringStore::from_store(keyring_core::mock::Store::new().unwrap(), "Mock");
        adapter.write_lock = Some(path.clone());
        let guard = adapter.lock_writes().unwrap();
        let other = File::options().write(true).open(path).unwrap();
        assert!(matches!(
            other.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        drop(guard);
        other.try_lock().unwrap();
        assert_eq!(other.metadata().unwrap().len(), 0);
    }

    #[test]
    fn another_adapter_can_clear_an_empty_login_and_supersede_pending_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let backend: Arc<KeyringCoreStore> = keyring_core::mock::Store::new().unwrap();
        let make_adapter = || {
            let mut adapter = OsKeyringStore::from_store(Arc::clone(&backend), "Mock");
            adapter.write_lock = Some(dir.path().join("keyring.lock"));
            adapter
        };
        let studio = make_adapter();
        let cli = make_adapter();
        let key = CredentialKey::WeiboCookie;
        for replace_first in [false, true] {
            let pending = snapshot_credential_baseline(&studio, key).unwrap();
            if replace_first {
                save_credential_to(&cli, key, "manual-login").unwrap();
            }
            delete_credential_from(&cli, key).unwrap();
            assert_eq!(
                save_credential_if_unchanged(&studio, key, &pending, "late-login", None).unwrap(),
                ConditionalSaveOutcome::Stale
            );
            assert_eq!(cli.get(key).unwrap(), None);
        }

        let fresh = snapshot_credential_baseline(&studio, key).unwrap();
        save_credential_to(&cli, CredentialKey::GpAuthData, "unrelated").unwrap();
        assert_eq!(
            save_credential_if_unchanged(&studio, key, &fresh, "new-login", None).unwrap(),
            ConditionalSaveOutcome::Saved
        );
        assert_eq!(cli.get(key).unwrap().as_deref(), Some("new-login"));
    }

    #[test]
    fn invalid_revision_never_changes_the_stored_credential() {
        let backend = keyring_core::mock::Store::new().unwrap();
        let adapter = OsKeyringStore::from_store(backend, "Mock");
        let key = CredentialKey::WeiboCookie;
        save_credential_to(&adapter, key, "original-login").unwrap();
        let pending = snapshot_credential_baseline(&adapter, key).unwrap();
        let marker = adapter.revision_entry(key).unwrap();
        marker.set_secret(b"invalid").unwrap();
        assert!(snapshot_credential_baseline(&adapter, key).is_err());
        assert!(save_credential_if_unchanged(&adapter, key, &pending, "late-login", None).is_err());
        assert!(delete_credential_from(&adapter, key).is_err());
        marker.set_secret(&u64::MAX.to_le_bytes()).unwrap();
        assert!(save_credential_to(&adapter, key, "replacement").is_err());
        assert_eq!(adapter.get(key).unwrap().as_deref(), Some("original-login"));
    }

    #[test]
    fn os_keyring_adapter_roundtrips_utf8_secrets_against_keyring_core_mock_store() {
        let mock_store = keyring_core::mock::Store::new().unwrap();
        let adapter = OsKeyringStore::from_store(mock_store, "Mock Keyring");

        assert_eq!(adapter.backend_label(), "Mock Keyring");
        assert_eq!(adapter.get(CredentialKey::GpAuthData).unwrap(), None);
        assert_eq!(adapter.get(CredentialKey::WeiboCookie).unwrap(), None);

        // Idempotent delete when entry does not exist still advances that key's revision only.
        assert_eq!(adapter.key_revision(CredentialKey::WeiboCookie).unwrap(), 0);
        assert_eq!(adapter.key_revision(CredentialKey::GpAuthData).unwrap(), 0);
        adapter.delete(CredentialKey::WeiboCookie).unwrap();
        assert_eq!(adapter.key_revision(CredentialKey::WeiboCookie).unwrap(), 1);
        assert_eq!(adapter.key_revision(CredentialKey::GpAuthData).unwrap(), 0);

        adapter
            .set(CredentialKey::WeiboCookie, "SUB=_2A25tok; SUBP=0033xyz")
            .unwrap();
        assert_eq!(adapter.key_revision(CredentialKey::WeiboCookie).unwrap(), 2);
        assert_eq!(
            adapter.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
            Some("SUB=_2A25tok; SUBP=0033xyz")
        );

        // Full 2560-byte UTF-8 payload fits cleanly under set_secret.
        let exact_max = "a".repeat(MAX_KEYRING_SECRET_BYTES);
        adapter.set(CredentialKey::GpAuthData, &exact_max).unwrap();
        assert_eq!(adapter.key_revision(CredentialKey::GpAuthData).unwrap(), 1);
        assert_eq!(adapter.key_revision(CredentialKey::WeiboCookie).unwrap(), 2);
        assert_eq!(
            adapter.get(CredentialKey::GpAuthData).unwrap().as_deref(),
            Some(exact_max.as_str())
        );

        // Exceeding the limit fails without echoing secret bytes or advancing revision.
        let oversized = format!("SecretToken_{}", "b".repeat(MAX_KEYRING_SECRET_BYTES));
        let err = adapter
            .set(CredentialKey::GpAuthData, &oversized)
            .expect_err("oversized secret must fail");
        assert!(!err.to_string().contains("SecretToken"));
        assert_eq!(adapter.key_revision(CredentialKey::GpAuthData).unwrap(), 1);

        adapter.delete(CredentialKey::WeiboCookie).unwrap();
        assert_eq!(adapter.key_revision(CredentialKey::WeiboCookie).unwrap(), 3);
        assert_eq!(adapter.get(CredentialKey::WeiboCookie).unwrap(), None);
    }
}
