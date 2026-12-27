//! Shared application operations used by both CLI dispatch and Desktop Studio jobs.

use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

use w2g_core::config::{sync_search_trash_album_remove, sync_search_trash_album_rename};
use w2g_core::config_profiles::{AlbumEntry, ConfigError};
use w2g_core::credentials::{
    CredentialKey, CredentialStore, default_credential_store, resolve_credential_with,
};
use w2g_core::logging::{LogFieldValue, log_error};
use w2g_db::{DbError, ReadOnlyDb, SyncDatabase};
use w2g_platform::lock::LockError;
use w2g_sync::sync_run::FaceFilterError;

/// Error returned when checking or applying a startup schema upgrade.
#[derive(Debug, thiserror::Error)]
pub enum StartupUpgradeError {
    #[error("Lock error: {0}")]
    Lock(#[from] LockError),
    #[error("Database error: {0}")]
    Db(#[from] DbError),
}

/// Register the OS thread-priority hook for sync worker threads.
pub fn install_sync_thread_priority_hook() {
    w2g_sync::cpu::install_thread_priority_hook(w2g_platform::cpu::lower_current_thread_priority);
}

fn needs_upgrade(db_path: &Path) -> bool {
    w2g_db::read_user_version(db_path) == Some(w2g_core::constants::SCHEMA_VERSION - 1)
}

/// Upgrade before a resident host opens its first read-only handle.
pub fn upgrade_state_for_startup(
    db_path: &Path,
    app_home: &Path,
) -> Result<(), StartupUpgradeError> {
    if needs_upgrade(db_path) {
        let _run_lock = w2g_platform::lock::acquire_run_lock_for_db(db_path, app_home)?;
        SyncDatabase::open_existing_for_upgrade(db_path)?;
    }
    Ok(())
}

/// Sync holds the run lock here, so it can retry an upgrade deferred at startup.
/// Leave a missing database absent until settings have passed validation.
pub fn load_sync_albums(db_path: &Path) -> Result<Vec<AlbumEntry>, DbError> {
    if !db_path.is_file() {
        return Ok(Vec::new());
    }
    match ReadOnlyDb::open(db_path) {
        Ok(db) => db.list_configured_albums(),
        Err(DbError::SchemaVersion(_)) if needs_upgrade(db_path) => {
            SyncDatabase::open_existing_for_upgrade(db_path)?
                .albums
                .list_configured_albums()
        }
        Err(err) => Err(err),
    }
}

/// Load `GP_AUTH_DATA` from an explicit [`CredentialStore`].
pub fn load_gp_auth_data_with_store(store: &dyn CredentialStore) -> Result<String, io::Error> {
    let resolved =
        resolve_credential_with(CredentialKey::GpAuthData, store).map_err(io::Error::other)?;
    Ok(resolved.value.unwrap_or_default())
}

/// Load `GP_AUTH_DATA` from the default OS keyring store.
pub fn load_gp_auth_data() -> Result<String, io::Error> {
    let store = default_credential_store();
    load_gp_auth_data_with_store(store.as_ref())
}

/// Download the `YuNet` ONNX model over blocking HTTP when missing on disk.
pub fn download_yunet_model(url: &str, out: &mut dyn Write) -> Result<(), FaceFilterError> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| FaceFilterError::DownloadFailed(e.to_string()))?;
    let mut resp = client
        .get(url)
        .send()
        .map_err(|e| FaceFilterError::DownloadFailed(e.to_string()))?;
    if !resp.status().is_success() {
        return Err(FaceFilterError::DownloadFailed(format!(
            "HTTP {} for {url}",
            resp.status()
        )));
    }
    io::copy(&mut resp, out)?;
    Ok(())
}

/// Log that `state.sqlite3` was updated but `[search_trash]` in `config.toml` needs a manual sync.
pub fn warn_config_sync_failed(log_target: &str, operation: &str, err: impl std::fmt::Display) {
    log_error(
        log_target,
        Some("config_sync_after_db_commit_failed"),
        &[("operation", LogFieldValue::from(operation))],
        &format!(
            "state.sqlite3 was updated but config.toml [search_trash] needs a manual sync ({operation}): {err}"
        ),
    );
}

/// Sync `[search_trash]` album references after `rename_from` was saved as `saved_name`.
///
/// No-op when nothing was renamed or the name did not actually change.
pub fn sync_search_trash_after_album_rename(
    config_path: &Path,
    rename_from: Option<&str>,
    saved_name: &str,
) -> Result<(), ConfigError> {
    let Some(old_name) = rename_from
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != saved_name)
    else {
        return Ok(());
    };
    sync_search_trash_album_rename(config_path, old_name, saved_name)
}

/// Sync `[search_trash]` album references after `name` was removed from `state.sqlite3`.
///
/// No-op when nothing was removed.
pub fn sync_search_trash_after_album_remove(
    config_path: &Path,
    name: &str,
    removed: bool,
) -> Result<(), ConfigError> {
    if !removed {
        return Ok(());
    }
    sync_search_trash_album_remove(config_path, name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use w2g_core::config::{load_config_doc, save_config_doc};
    use w2g_core::config_profiles::ConfigDocument;

    #[test]
    fn load_gp_auth_data_reads_the_store() {
        use w2g_core::credentials::{MemoryCredentialStore, save_credential_to};

        let store = MemoryCredentialStore::new();
        save_credential_to(&store, CredentialKey::GpAuthData, "from-keyring").unwrap();
        assert_eq!(
            load_gp_auth_data_with_store(&store).unwrap(),
            "from-keyring".to_owned()
        );
    }

    #[test]
    fn load_gp_auth_data_defaults_to_empty_without_a_keyring_entry() {
        use w2g_core::credentials::MemoryCredentialStore;

        let store = MemoryCredentialStore::new();
        assert_eq!(load_gp_auth_data_with_store(&store).unwrap(), String::new());
    }

    #[test]
    fn search_trash_sync_tracks_album_renames_and_removals() {
        use w2g_core::config_profiles::{KeywordScope, SearchTrashConfig};

        let dir = tempfile::TempDir::new().unwrap();
        let config_path = dir.path().join("config.toml");
        let doc = ConfigDocument {
            search_trash: SearchTrashConfig {
                include_albums: Some(vec!["Old".to_owned(), "Keep".to_owned()]),
                keywords: [(
                    "kw".to_owned(),
                    KeywordScope::Filtered {
                        only: Some(vec!["Old".to_owned()]),
                        except: vec![],
                    },
                )]
                .into(),
                ..SearchTrashConfig::default()
            },
            ..ConfigDocument::default()
        };
        save_config_doc(&config_path, &doc).unwrap();

        // Unchanged names are a no-op.
        sync_search_trash_after_album_rename(&config_path, Some("Old"), "Old").unwrap();
        assert_eq!(
            load_config_doc(&config_path)
                .unwrap()
                .search_trash
                .include_albums
                .as_deref()
                .unwrap(),
            vec!["Old".to_owned(), "Keep".to_owned()]
        );

        sync_search_trash_after_album_rename(&config_path, Some(" Old "), "New").unwrap();
        let synced = load_config_doc(&config_path).unwrap();
        assert_eq!(
            synced.search_trash.include_albums.as_deref().unwrap(),
            vec!["New".to_owned(), "Keep".to_owned()]
        );
        assert_eq!(
            synced.search_trash.keywords["kw"],
            KeywordScope::Filtered {
                only: Some(vec!["New".to_owned()]),
                except: vec![]
            }
        );

        // A failed removal leaves the config untouched.
        sync_search_trash_after_album_remove(&config_path, "New", false).unwrap();
        assert_eq!(
            load_config_doc(&config_path)
                .unwrap()
                .search_trash
                .include_albums
                .as_deref()
                .unwrap(),
            vec!["New".to_owned(), "Keep".to_owned()]
        );

        sync_search_trash_after_album_remove(&config_path, "New", true).unwrap();
        let synced = load_config_doc(&config_path).unwrap();
        assert_eq!(
            synced.search_trash.include_albums.as_deref().unwrap(),
            vec!["Keep".to_owned()]
        );
        assert_eq!(
            synced.search_trash.keywords["kw"],
            KeywordScope::Filtered {
                only: Some(vec![]),
                except: vec![]
            }
        );
    }
}
