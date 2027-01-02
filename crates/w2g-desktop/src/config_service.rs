//! Cached configuration service, atomic TOML CRUD, and DTO projection for Desktop Studio.

mod library;
pub use library::ConfigGroup;

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use crate::types::{
    AlbumConfigDto, AlbumUpsertReq, BackendError, CleanupScheduleChange, ConfigViewDto,
    ScheduleUpdateReq, WatchSyncSnapshot,
};
use w2g_core::config::{
    LoadSettingsArgs, Settings, load_config_doc, load_settings_with_albums_and_store,
    resolve_lock_path_with_root,
};
use w2g_core::config_profiles::{AlbumEntry, ConfigDocument, ConfigError, validate_config_doc};
use w2g_core::credentials::CredentialStore;
use w2g_db::{DbError, ReadOnlyDb, SyncDatabase};

use crate::app_ops::{
    sync_search_trash_after_album_remove, sync_search_trash_after_album_rename,
    warn_config_sync_failed,
};
use w2g_platform::desktop_config::{
    CleanupModeSettings, DesktopSettings, edit_schedule_before_commit, validate_hhmm,
    validate_interval_hours, validate_watch_interval_minutes,
};
use w2g_platform::lock::{ProcessLock, acquire_config_lock, acquire_run_lock_for_db};

/// A General save never copies values from a schedule snapshot. A Schedule
/// save holds the same locks and can leave the current tray preference alone.
#[derive(Clone, Copy)]
pub(super) enum SettingsEdit<'a> {
    General {
        close_to_tray: Option<bool>,
    },
    ToggleWatch,
    Schedule {
        expected: &'a WatchSyncSnapshot,
        desktop: &'a DesktopSettings,
        cleanup: Option<&'a CleanupScheduleChange>,
        close_to_tray: Option<bool>,
    },
}

pub const CLEANUP_SETTINGS_CHANGED: &str = "Cleanup settings changed on disk.";
pub const SYNC_CLOCK_CHANGED: &str = "Sync timing changed on disk.";
pub const WATCH_INTERVAL_CHANGED: &str = "Live Feed Watch interval changed on disk.";

#[derive(Clone, Copy)]
pub(crate) enum AlbumSave {
    Create,
    Upsert,
}

fn db_err_to_backend(err: DbError) -> BackendError {
    match err {
        DbError::InvalidInput(msg) => BackendError::bad_request(msg),
        other => BackendError::internal(other.to_string()),
    }
}

/// Cheap filesystem fingerprint for invalidating cached config and credential reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileStamp {
    exists: bool,
    len: u64,
    modified_ns: u128,
}

impl FileStamp {
    pub(crate) fn of(path: &Path) -> Self {
        match std::fs::metadata(path) {
            Ok(meta) => Self {
                exists: true,
                len: meta.len(),
                modified_ns: meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_nanos()),
            },
            Err(_) => Self {
                exists: false,
                len: 0,
                modified_ns: 0,
            },
        }
    }
}

struct CachedConfigMeta {
    config_stamp: FileStamp,
    doc: ConfigDocument,
    config_error: Option<String>,
}

#[derive(Clone, Copy)]
pub(super) enum RuntimeMode {
    Live,
    #[cfg(feature = "demo")]
    Demo(w2g_db::demo::Scenario),
}

/// Thread-safe configuration reader/writer with file-stamp caching for Desktop Studio.
pub(crate) struct ConfigService {
    pub(super) mode: RuntimeMode,
    app_home: PathBuf,
    config_path: PathBuf,
    db_path: PathBuf,
    credentials: Arc<dyn CredentialStore>,
    write_lock: Mutex<()>,
    cache: Mutex<Option<CachedConfigMeta>>,
    album_count_cache: Mutex<Option<(String, usize)>>,
    close_to_tray: AtomicBool,
}

impl ConfigService {
    #[cfg(test)]
    pub(crate) fn new(app_home: PathBuf, config_path: PathBuf, db_path: PathBuf) -> Self {
        Self::with_credential_store(
            app_home,
            config_path,
            db_path,
            Arc::new(w2g_core::credentials::MemoryCredentialStore::new()),
        )
    }

    pub(crate) fn with_credential_store(
        app_home: PathBuf,
        config_path: PathBuf,
        db_path: PathBuf,
        credentials: Arc<dyn CredentialStore>,
    ) -> Self {
        let initial_close_to_tray = load_config_doc(&config_path).map_or_else(
            |_| ConfigDocument::default().desktop.close_to_tray,
            |doc| doc.desktop.close_to_tray,
        );
        Self {
            mode: RuntimeMode::Live,
            app_home,
            config_path,
            db_path,
            credentials,
            write_lock: Mutex::new(()),
            cache: Mutex::new(None),
            album_count_cache: Mutex::new(None),
            close_to_tray: AtomicBool::new(initial_close_to_tray),
        }
    }

    pub(super) fn require_live(&self) -> Result<(), BackendError> {
        if !matches!(self.mode, RuntimeMode::Live) {
            return Err(BackendError::unavailable(
                "Unavailable in the offline Studio demo.",
            ));
        }
        Ok(())
    }

    pub(crate) fn invalidate_cache(&self) {
        *w2g_core::lock_mutex(&self.cache) = None;
    }

    pub(crate) fn load_cached(&self) -> (ConfigDocument, Option<String>) {
        let stamp = FileStamp::of(&self.config_path);
        let guard = w2g_core::lock_mutex(&self.cache);
        if let Some(ref cached) = *guard
            && cached.config_stamp == stamp
        {
            return (cached.doc.clone(), cached.config_error.clone());
        }
        drop(guard);
        let parsed = load_config_doc(&self.config_path);
        let stamp = FileStamp::of(&self.config_path);
        let (doc, config_error) = match parsed {
            Ok(doc) => match validate_config_doc(&doc) {
                Ok(_) => (doc, None),
                Err(err) => (doc, Some(err.to_string())),
            },
            Err(err) => (ConfigDocument::default(), Some(err.to_string())),
        };
        self.close_to_tray
            .store(doc.desktop.close_to_tray, Ordering::Relaxed);
        let mut guard = w2g_core::lock_mutex(&self.cache);
        *guard = Some(CachedConfigMeta {
            config_stamp: stamp,
            doc: doc.clone(),
            config_error: config_error.clone(),
        });
        (doc, config_error)
    }

    pub(crate) fn lock_path_default(&self) -> PathBuf {
        resolve_lock_path_with_root(&self.db_path, &self.app_home)
    }

    /// The scheduler claim ledger follows the same database workspace across restarts.
    pub(crate) fn schedule_claims_path(&self) -> PathBuf {
        let db = w2g_core::paths::resolve_path_from_root(&self.app_home, &self.db_path);
        let mut path = db.into_os_string();
        path.push(".schedule-claims.json");
        PathBuf::from(path)
    }

    fn config_os_lock(&self) -> Result<ProcessLock, BackendError> {
        acquire_config_lock(&self.config_path)
            .map_err(|e| BackendError::conflict(format!("config.toml update is locked: {e}")))
    }

    /// Fail-fast run lock. Album-write callers hold the config mutex and
    /// config OS lock first; sync/watch callers take it alone.
    pub(super) fn acquire_run_lock(&self) -> Result<ProcessLock, BackendError> {
        acquire_run_lock_for_db(&self.db_path, &self.app_home)
            .map_err(|e| BackendError::conflict(e.to_string()))
    }

    /// Refuse a DB write when an existing config.toml cannot be read or validated.
    fn preload_config(&self) -> Result<(), BackendError> {
        if !self.config_path.exists() {
            return Ok(());
        }
        let doc = load_config_doc(&self.config_path)
            .map_err(|e| BackendError::bad_request(format!("Invalid config.toml: {e}")))?;
        validate_config_doc(&doc)
            .map_err(|e| BackendError::bad_request(format!("Invalid config.toml: {e}")))?;
        Ok(())
    }

    fn read_albums(&self) -> (Vec<AlbumEntry>, Option<String>) {
        if !self.db_path.is_file() {
            return (Vec::new(), None);
        }
        match ReadOnlyDb::open(&self.db_path) {
            Ok(ro) => match ro.list_configured_albums() {
                Ok(albums) => (albums, None),
                Err(err) => (Vec::new(), Some(err.to_string())),
            },
            Err(err) => (Vec::new(), Some(err.to_string())),
        }
    }

    /// Count configured albums, reusing the cached count while `db_version` is unchanged.
    ///
    /// Avoids reopening `ReadOnlyDb` (schema verification plus a full album scan) on every
    /// 450 ms Desktop Studio state tick.
    pub(crate) fn album_count_for_version(&self, db_version: &str) -> usize {
        if !self.db_path.is_file() || db_version.is_empty() {
            *w2g_core::lock_mutex(&self.album_count_cache) = None;
            return 0;
        }
        {
            let cache = w2g_core::lock_mutex(&self.album_count_cache);
            if let Some((cached_version, count)) = cache.as_ref()
                && cached_version == db_version
            {
                return *count;
            }
        }
        let count = self.read_albums().0.len();
        *w2g_core::lock_mutex(&self.album_count_cache) = Some((db_version.to_owned(), count));
        count
    }

    pub(crate) fn load_runtime_settings(
        &self,
        album: Option<String>,
        uids: Option<String>,
        wall_pages: Option<u32>,
        dry_run: bool,
        maintenance: bool,
    ) -> Result<Settings, BackendError> {
        self.require_live()?;
        let configured_albums = if self.db_path.is_file() {
            ReadOnlyDb::open(&self.db_path)
                .and_then(|ro| ro.list_configured_albums())
                .map_err(db_err_to_backend)?
        } else {
            Vec::new()
        };
        let args = LoadSettingsArgs {
            config: self.config_path.clone(),
            db: self.db_path.clone(),
            album,
            uids,
            wall_pages: wall_pages.map(i64::from),
            dry_run,
            maintenance,
        };
        load_settings_with_albums_and_store(
            &args,
            &self.app_home,
            &configured_albums,
            self.credentials.as_ref(),
        )
        .map_err(|e| BackendError::bad_request(e.to_string()))
    }

    pub(crate) fn should_close_to_tray(&self) -> bool {
        self.close_to_tray.load(Ordering::Relaxed)
    }

    /// Recheck the file at dispatch, even when its timestamp and size still match the cache.
    pub(crate) fn load_validated_cleanup(
        &self,
    ) -> Result<w2g_core::config_profiles::SearchTrashConfig, BackendError> {
        load_config_doc(&self.config_path)
            .and_then(|doc| validate_config_doc(&doc))
            .map(|validated| validated.search_trash)
            .map_err(|error| BackendError::bad_request(error.to_string()))
    }

    pub(crate) fn has_trash_targets(&self, doc: &ConfigDocument) -> bool {
        self.db_path.is_file() && doc.search_trash.has_scheduled_targets()
    }

    pub(crate) fn build_config_view(&self) -> ConfigViewDto {
        let config_path_str = self.config_path.display().to_string();
        let (_doc, cfg_err) = self.load_cached();
        let (albums, db_err) = self.read_albums();
        config_doc_to_view(config_path_str, cfg_err.or(db_err), &albums)
    }

    pub(crate) fn save_album(
        &self,
        req: AlbumUpsertReq,
        mode: AlbumSave,
    ) -> Result<ConfigViewDto, BackendError> {
        let entry = AlbumEntry {
            name: req.name,
            han: req.han,
            uids: req.uids,
            overrides: req.overrides,
        };
        let _cfg_guard = w2g_core::lock_mutex(&self.write_lock);
        let _os_guard = self.config_os_lock()?;
        let _run_lock = self.acquire_run_lock()?;
        self.preload_config()?;
        let db = SyncDatabase::open(&self.db_path).map_err(db_err_to_backend)?;
        match mode {
            AlbumSave::Create => {
                db.albums
                    .create_album_entry(&entry)
                    .map_err(db_err_to_backend)?;
            }
            AlbumSave::Upsert => {
                let saved = db
                    .albums
                    .upsert_album_entry(req.original_name.as_deref(), entry)
                    .map_err(db_err_to_backend)?;
                if let Err(err) = sync_search_trash_after_album_rename(
                    &self.config_path,
                    req.original_name.as_deref(),
                    &saved.name,
                ) {
                    warn_config_sync_failed("desktop.config", "album rename", err);
                }
            }
        }
        self.invalidate_cache();
        drop(db);
        Ok(self.build_config_view())
    }

    pub(crate) fn delete_album(&self, name: &str) -> Result<ConfigViewDto, BackendError> {
        let _cfg_guard = w2g_core::lock_mutex(&self.write_lock);
        let _os_guard = self.config_os_lock()?;
        let _run_lock = self.acquire_run_lock()?;
        self.preload_config()?;
        let db = SyncDatabase::open(&self.db_path).map_err(db_err_to_backend)?;
        let removed = db
            .albums
            .remove_configured_album(name)
            .map_err(db_err_to_backend)?;
        if !removed {
            return Err(BackendError::not_found(format!(
                "Album '{name}' not found in state.sqlite3."
            )));
        }
        if let Err(err) = sync_search_trash_after_album_remove(&self.config_path, name, removed) {
            warn_config_sync_failed("desktop.config", "album remove", err);
        }
        self.invalidate_cache();
        drop(db);
        Ok(self.build_config_view())
    }

    pub(super) fn save_settings(
        &self,
        edit: SettingsEdit<'_>,
        before_commit: impl FnOnce() -> Result<(), ConfigError>,
    ) -> Result<DesktopSettings, BackendError> {
        let _cfg_guard = w2g_core::lock_mutex(&self.write_lock);
        let _os_guard = self.config_os_lock()?;
        let (saved, _, _) = edit_schedule_before_commit(
            &self.config_path,
            |old, old_cleanup| {
                let mut next = old.clone();
                let (desktop, cleanup) = match edit {
                    SettingsEdit::General { close_to_tray } => {
                        next.close_to_tray = close_to_tray.unwrap_or(old.close_to_tray);
                        return Ok((next, old_cleanup));
                    }
                    SettingsEdit::ToggleWatch => {
                        next.live_watch_enabled = !old.live_watch_enabled;
                        return Ok((next, old_cleanup));
                    }
                    SettingsEdit::Schedule {
                        expected,
                        desktop,
                        cleanup,
                        close_to_tray,
                    } => {
                        next.close_to_tray = close_to_tray.unwrap_or(old.close_to_tray);
                        merge_watch_sync(&mut next, expected, desktop)?;
                        (desktop, cleanup)
                    }
                };
                let mut next_cleanup = old_cleanup;
                if let Some(change) = cleanup {
                    if change.expected.mode != old_cleanup
                        || change.expected.enabled != old.auto_trash_enabled
                        || change.expected.times != old.auto_trash_times
                        || change.expected.interval_hours != old.auto_trash_interval_hours
                        || change.expected.interval_start != old.auto_trash_interval_start
                    {
                        return Err(ConfigError::Validation(CLEANUP_SETTINGS_CHANGED.to_owned()));
                    }
                    if let Some(mode) = change.mode {
                        next_cleanup = CleanupModeSettings::selected(mode);
                    }
                    if let Some(enabled) = change.enabled {
                        next.auto_trash_enabled = enabled;
                    }
                    if change.update_times {
                        next.auto_trash_times.clone_from(&desktop.auto_trash_times);
                        preserve_unedited_times(&old.auto_trash_times, &mut next.auto_trash_times);
                    }
                    if change.update_interval {
                        next.auto_trash_interval_hours = desktop.auto_trash_interval_hours;
                        next.auto_trash_interval_start
                            .clone_from(&desktop.auto_trash_interval_start);
                    }
                    validate_schedule_trigger(
                        "Scheduled Cleanup",
                        next.auto_trash_enabled,
                        &next.auto_trash_times,
                        next.auto_trash_interval_hours,
                    )?;
                }
                Ok((next, next_cleanup))
            },
            before_commit,
        )
        .map_err(|error| match error {
            ConfigError::Validation(message)
                if matches!(
                    message.as_str(),
                    CLEANUP_SETTINGS_CHANGED | SYNC_CLOCK_CHANGED | WATCH_INTERVAL_CHANGED
                ) =>
            {
                // Review and Revert must see the competing write even if the
                // filesystem stamp was too coarse for the status cache.
                self.invalidate_cache();
                BackendError::conflict(message)
            }
            other => BackendError::bad_request(other.to_string()),
        })?;
        self.close_to_tray
            .store(saved.close_to_tray, Ordering::Relaxed);
        self.invalidate_cache();
        Ok(saved)
    }

    pub(crate) fn uid_to_album_map(&self) -> BTreeMap<String, String> {
        if !self.db_path.is_file() {
            return BTreeMap::new();
        }
        ReadOnlyDb::open(&self.db_path)
            .and_then(|ro| ro.uid_to_album_map())
            .unwrap_or_default()
    }
}

/// Project an error and DB-configured [`AlbumEntry`] slice into [`ConfigViewDto`].
#[must_use]
pub(crate) fn config_doc_to_view(
    config_path: String,
    error: Option<String>,
    album_entries: &[AlbumEntry],
) -> ConfigViewDto {
    let albums = album_entries
        .iter()
        .map(|a| AlbumConfigDto {
            name: a.name.clone(),
            han: a.han.clone(),
            uids: a.uids.clone(),
            overrides: a.overrides.clone(),
        })
        .collect();
    ConfigViewDto {
        config_path,
        error,
        albums,
    }
}

pub fn normalize_schedule_times(raw_times: &[String]) -> Result<Vec<String>, String> {
    let mut valid_times = Vec::with_capacity(raw_times.len());
    let mut seen = HashSet::new();
    for raw in raw_times {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let validated = validate_hhmm(trimmed).map_err(|e| e.to_string())?;
        if seen.insert(validated.clone()) {
            valid_times.push(validated);
        }
    }
    Ok(valid_times)
}

/// Apply only the groups edited in Studio. A concurrent edit to the same
/// group is harmless if both writers chose the same value.
fn merge_watch_sync(
    current: &mut DesktopSettings,
    expected: &WatchSyncSnapshot,
    draft: &DesktopSettings,
) -> Result<(), ConfigError> {
    if draft.live_watch_enabled != expected.live_watch_enabled {
        current.live_watch_enabled = draft.live_watch_enabled;
    }
    if draft.live_watch_interval_minutes != expected.live_watch_interval_minutes {
        if current.live_watch_interval_minutes != expected.live_watch_interval_minutes
            && current.live_watch_interval_minutes != draft.live_watch_interval_minutes
        {
            return Err(ConfigError::Validation(WATCH_INTERVAL_CHANGED.to_owned()));
        }
        current.live_watch_interval_minutes = draft.live_watch_interval_minutes;
    }
    if draft.auto_sync_enabled != expected.auto_sync_enabled {
        current.auto_sync_enabled = draft.auto_sync_enabled;
    }

    // The request is normalized, but a saved clock can have duplicate slots or
    // a non-UTC offset. Neither changes its meaning or warrants rewriting it.
    let clock = |times: &[String], hours: u32, start: Option<&str>| {
        let times = normalize_schedule_times(times).map_err(ConfigError::Validation)?;
        let start = w2g_core::config_profiles::validate_interval_start(&times, hours, start)?;
        Ok::<_, ConfigError>((times, hours, start))
    };
    let baseline = clock(
        &expected.auto_sync_times,
        expected.auto_sync_interval_hours,
        expected.auto_sync_interval_start.as_deref(),
    )?;
    let saved = clock(
        &current.auto_sync_times,
        current.auto_sync_interval_hours,
        current.auto_sync_interval_start.as_deref(),
    )?;
    let matches_draft = |(times, hours, start): &(Vec<String>, u32, Option<String>)| {
        *times == draft.auto_sync_times
            && *hours == draft.auto_sync_interval_hours
            && *start == draft.auto_sync_interval_start
    };
    if !matches_draft(&baseline) && !matches_draft(&saved) {
        if saved != baseline {
            return Err(ConfigError::Validation(SYNC_CLOCK_CHANGED.to_owned()));
        }
        if saved.0 != draft.auto_sync_times {
            current.auto_sync_times.clone_from(&draft.auto_sync_times);
        }
        current.auto_sync_interval_hours = draft.auto_sync_interval_hours;
        if saved.2 != draft.auto_sync_interval_start {
            current
                .auto_sync_interval_start
                .clone_from(&draft.auto_sync_interval_start);
        }
    }
    validate_schedule_trigger(
        "Sync",
        current.auto_sync_enabled,
        &current.auto_sync_times,
        current.auto_sync_interval_hours,
    )
}

fn preserve_unedited_times(old: &[String], next: &mut Vec<String>) {
    if normalize_schedule_times(old)
        .as_ref()
        .is_ok_and(|times| times == next)
    {
        next.clear();
        next.extend_from_slice(old);
    }
}

/// For schedule edits, require an execution time only when the job is enabled.
pub fn validate_schedule_trigger(
    label: &str,
    enabled: bool,
    times: &[String],
    interval_hours: u32,
) -> Result<(), ConfigError> {
    if enabled && times.is_empty() && interval_hours == 0 {
        return Err(ConfigError::Validation(format!(
            "{label} needs at least one fixed time or a nonzero interval when enabled. Add a time or turn it off."
        )));
    }
    Ok(())
}

/// Validate and normalize schedule times and intervals into [`DesktopSettings`] and [`ScheduleUpdateReq`].
pub fn validate_schedule_req(
    req: &ScheduleUpdateReq,
) -> Result<(DesktopSettings, ScheduleUpdateReq), String> {
    let auto_sync_times = normalize_schedule_times(&req.auto_sync_times)?;
    let auto_trash_times = normalize_schedule_times(&req.auto_trash_times)?;
    let auto_sync_interval_hours =
        validate_interval_hours(req.auto_sync_interval_hours).map_err(|e| e.to_string())?;
    let auto_trash_interval_hours =
        validate_interval_hours(req.auto_trash_interval_hours).map_err(|e| e.to_string())?;
    validate_schedule_trigger(
        "Sync",
        req.auto_sync_enabled,
        &auto_sync_times,
        auto_sync_interval_hours,
    )
    .map_err(|e| e.to_string())?;
    let live_watch_interval_minutes =
        validate_watch_interval_minutes(req.live_watch_interval_minutes)
            .map_err(|e| e.to_string())?;

    let auto_sync_interval_start = w2g_core::config_profiles::validate_interval_start(
        &auto_sync_times,
        auto_sync_interval_hours,
        req.auto_sync_interval_start.as_deref(),
    )
    .map_err(|e| e.to_string())?;
    let auto_trash_interval_start = w2g_core::config_profiles::validate_interval_start(
        &auto_trash_times,
        auto_trash_interval_hours,
        req.auto_trash_interval_start.as_deref(),
    )
    .map_err(|e| e.to_string())?;
    let desktop = DesktopSettings {
        // The locked config edit supplies the current value when omitted.
        close_to_tray: req.close_to_tray.unwrap_or_default(),
        auto_sync_enabled: req.auto_sync_enabled,
        auto_sync_times: auto_sync_times.clone(),
        auto_sync_interval_hours,
        auto_sync_interval_start: auto_sync_interval_start.clone(),
        auto_trash_enabled: req.auto_trash_enabled,
        auto_trash_times: auto_trash_times.clone(),
        auto_trash_interval_hours,
        auto_trash_interval_start: auto_trash_interval_start.clone(),
        live_watch_enabled: req.live_watch_enabled,
        live_watch_interval_minutes,
    };
    let normalized = ScheduleUpdateReq {
        expected: req.expected.clone(),
        auto_sync_enabled: req.auto_sync_enabled,
        auto_sync_times,
        auto_sync_interval_hours,
        auto_sync_interval_start,
        auto_trash_enabled: req.auto_trash_enabled,
        auto_trash_times,
        auto_trash_interval_hours,
        auto_trash_interval_start,
        cleanup_change: req.cleanup_change.clone(),
        live_watch_enabled: req.live_watch_enabled,
        live_watch_interval_minutes,
        run_at_login: req.run_at_login,
        close_to_tray: req.close_to_tray,
    };
    Ok((desktop, normalized))
}

#[cfg(test)]
mod tests {
    use super::*;
    use w2g_core::config_profiles::ScheduledCleanup;

    #[test]
    fn album_count_for_version_caches_until_version_changes() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_path = dir.path().join("state.sqlite3");
        let svc = ConfigService::new(
            dir.path().to_path_buf(),
            dir.path().join("config.toml"),
            db_path.clone(),
        );

        assert_eq!(svc.album_count_for_version("missing"), 0);

        let db = SyncDatabase::open(&db_path).unwrap();
        db.albums
            .upsert_album_entry(None, AlbumEntry::new("A", vec!["100".to_owned()]))
            .unwrap();
        drop(db);

        assert_eq!(svc.album_count_for_version("v1"), 1);

        let db = SyncDatabase::open(&db_path).unwrap();
        db.albums
            .upsert_album_entry(None, AlbumEntry::new("B", vec!["200".to_owned()]))
            .unwrap();
        drop(db);

        // Same token: the cached count is returned without reopening the database.
        assert_eq!(svc.album_count_for_version("v1"), 1);
        // New token: cache miss recomputes from the database.
        assert_eq!(svc.album_count_for_version("v2"), 2);
        // Empty token: cache is cleared and zero is returned.
        assert_eq!(svc.album_count_for_version(""), 0);
        assert_eq!(svc.album_count_for_version("v2"), 2);
    }

    #[test]
    fn test_config_view_projects_albums_and_errors() {
        let entry = AlbumEntry::new("Alb", vec!["10001".to_owned()]);
        let view = config_doc_to_view("config.toml".to_owned(), None, &[entry]);
        assert_eq!(view.config_path, "config.toml");
        assert!(view.error.is_none());
        assert_eq!(view.albums.len(), 1);
        assert_eq!(view.albums[0].name, "Alb");
        assert_eq!(view.albums[0].uids, vec!["10001".to_owned()]);

        let empty =
            config_doc_to_view("config.toml".to_owned(), Some("bad config".to_owned()), &[]);
        assert_eq!(empty.error.as_deref(), Some("bad config"));
        assert_eq!(empty.albums.len(), 0);
    }

    #[test]
    fn save_schedule_settings_preserves_comments_and_updates_cleanup_mode() {
        let dir = tempfile::TempDir::new().unwrap();
        let cfg_path = dir.path().join("config.toml");
        let db_path = dir.path().join("state.sqlite3");
        std::fs::write(
            &cfg_path,
            "# user comment\n[desktop]\nauto_trash_enabled = true\nauto_trash_interval_hours = 1\n\n[search_trash.keywords]\nposter = \"all\"\n",
        )
        .unwrap();
        let svc = ConfigService::new(dir.path().to_path_buf(), cfg_path.clone(), db_path);
        let (doc, err) = svc.load_cached();
        assert!(err.is_none());
        assert_eq!(
            doc.search_trash.scheduled_cleanup,
            ScheduledCleanup::SearchAndTrash
        );

        svc.save_settings(
            SettingsEdit::Schedule {
                expected: &WatchSyncSnapshot::default(),
                desktop: &doc.desktop,
                close_to_tray: None,
                cleanup: Some(&CleanupScheduleChange {
                    expected: crate::types::CleanupScheduleSnapshot {
                        mode: CleanupModeSettings::from_config(&doc.search_trash),
                        enabled: true,
                        interval_hours: 1,
                        interval_start: None,
                        ..Default::default()
                    },
                    mode: Some(ScheduledCleanup::Both),
                    enabled: None,
                    update_times: false,
                    update_interval: false,
                }),
            },
            || Ok(()),
        )
        .unwrap();
        let rendered = std::fs::read_to_string(&cfg_path).unwrap();
        assert!(rendered.contains("# user comment"));
        assert!(rendered.contains("poster = \"all\""));
        assert!(rendered.contains("scheduled_cleanup = \"both\""));
        assert!(rendered.contains("scheduled_archive_allow_all_albums = true"));
        assert!(!rendered.contains("\nscheduled_search_allow_all_albums = true"));

        let (reloaded, err) = svc.load_cached();
        assert!(err.is_none());
        assert_eq!(
            reloaded.search_trash.scheduled_cleanup,
            ScheduledCleanup::Both
        );
    }
}
