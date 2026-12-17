//! Read-only credentials mounted by a cloud secret manager or systemd.

use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;

use w2g_core::credentials::{CredentialError, CredentialKey, CredentialSource, CredentialStore};

const MAX_SECRET_BYTES: u64 = 64 * 1024;
const READ_ONLY: &str = "Linux credentials are read-only; update the files in W2G_CREDENTIALS_DIR or CREDENTIALS_DIRECTORY";
const PRIVATE_FILE: &str = "Expected a regular credential file readable only by its owner";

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
        // Do not follow a final symlink or block opening a FIFO. Validate the opened file.
        let file = match File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
                return Err(fail(PRIVATE_FILE.to_owned()));
            }
            Err(error) => return Err(fail(error.to_string())),
        };
        let metadata = file.metadata().map_err(|error| fail(error.to_string()))?;
        if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
            return Err(fail(PRIVATE_FILE.to_owned()));
        }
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

    fn source(&self) -> CredentialSource {
        CredentialSource::CredentialFile
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::symlink;

    const KEY: CredentialKey = CredentialKey::GpAuthData;

    #[test]
    fn reads_the_current_private_file_after_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let store = LinuxCredentialFiles {
            directory: Some(dir.path().to_owned()),
        };
        let path = dir.path().join(KEY.account_name());
        assert_eq!(store.get(KEY).unwrap(), None);

        for (value, mode) in [("first fixture", 0o400), ("rotated fixture", 0o600)] {
            let mut replacement = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
            writeln!(replacement, "{value}").unwrap();
            replacement
                .as_file()
                .set_permissions(fs::Permissions::from_mode(mode))
                .unwrap();
            replacement.persist(&path).unwrap();
            assert_eq!(store.get(KEY).unwrap().as_deref(), Some(value));
        }
    }

    #[test]
    fn rejects_symlinks_and_non_private_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = LinuxCredentialFiles {
            directory: Some(dir.path().to_owned()),
        };
        let path = dir.path().join(KEY.account_name());
        let fixture = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        symlink(fixture.path(), &path).unwrap();
        let rejects_path = || {
            assert!(matches!(
                store.get(KEY),
                Err(CredentialError::Backend { detail, .. }) if detail == PRIVATE_FILE
            ));
        };
        rejects_path();

        fs::remove_file(&path).unwrap();
        fixture.persist(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        rejects_path();

        fs::remove_file(&path).unwrap();
        fs::create_dir_all(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        rejects_path();
    }
}
