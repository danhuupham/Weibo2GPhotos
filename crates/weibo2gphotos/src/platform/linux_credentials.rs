//! Read-only credentials mounted by a cloud secret manager or systemd.

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use w2g_core::credentials::{CredentialError, CredentialKey, CredentialStore};

const MAX_SECRET_BYTES: u64 = 64 * 1024;
const READ_ONLY: &str = "Linux credentials are read-only; update the files in W2G_CREDENTIALS_DIR or CREDENTIALS_DIRECTORY";

#[derive(Debug)]
pub(super) struct LinuxCredentialFiles {
    pub(super) directory: Option<PathBuf>,
}

impl CredentialStore for LinuxCredentialFiles {
    fn get(&self, key: CredentialKey) -> Result<Option<String>, CredentialError> {
        let Some(directory) = &self.directory else {
            return Ok(None);
        };
        let path = directory.join(key.account_name());
        let fail = |detail: String| CredentialError::Backend {
            key: key.env_var(),
            detail,
        };
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(fail(error.to_string())),
        };
        if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
            return Err(fail(
                "Expected a regular credential file readable only by its owner".to_owned(),
            ));
        }
        let file = File::open(path).map_err(|error| fail(error.to_string()))?;
        let mut secret = String::new();
        let size = file
            .take(MAX_SECRET_BYTES + 1)
            .read_to_string(&mut secret)
            .map_err(|error| fail(error.to_string()))?;
        if size as u64 > MAX_SECRET_BYTES {
            return Err(fail("Credential file exceeds 64 KiB".to_owned()));
        }
        let trimmed = secret.trim();
        Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
    }

    fn set(&self, _key: CredentialKey, _value: &str) -> Result<(), CredentialError> {
        Err(CredentialError::StoreUnavailable(READ_ONLY.to_owned()))
    }

    fn delete(&self, _key: CredentialKey) -> Result<(), CredentialError> {
        Err(CredentialError::StoreUnavailable(READ_ONLY.to_owned()))
    }

    fn backend_label(&self) -> &'static str {
        "Linux credential files"
    }
}
