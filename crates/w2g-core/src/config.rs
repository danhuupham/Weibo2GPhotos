//! Runtime settings, `config.toml` loading/CRUD, and per-album profile resolution.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config_profiles::{
    AlbumConfig, AlbumEntry, ConfigDocument, ConfigError, DiscoveryConfig, FavoritesConfig,
    KeywordScope, PhashConfig, RuntimeConfig, ScreeningConfig, SearchTrashConfig, parse_csv_values,
    parse_uid_list_str, validate_album_entry, validate_config_doc,
};
use crate::constants::{DEFAULT_PHOTOS_PER_BATCH, DEFAULT_PIPELINE_DEPTH};
use crate::credentials::{
    CredentialKey, CredentialStore, ResolvedCredential, default_credential_store,
    resolve_credential_with,
};
use crate::paths::{
    DEFAULT_CONFIG_FILENAME, DEFAULT_DB_FILENAME, YUNET_DEFAULT_REL_PATH, resolve_path_from_root,
    write_bytes_atomic,
};

/// Header comment written at the top of generated `config.toml` files.
pub const CONFIG_TOML_HEADER: &str = "\
# ------------------------------------------------------------------
# Weibo2GPhotos settings -- config.toml
#
# Structured TOML configuration:
#   [runtime]      download, upload, and CPU worker pools
#   [discovery]    wall pacing and fast-feed trigger discovery
#   [screening]    photo selection mode and face filters
#   [phash]        perceptual deduplication thresholds and UID overrides
#   [favorites]    aesthetic scoring thresholds
#   [desktop]      tray behavior, built-in schedules, and Live Feed Watch
#   [search_trash] Google Photos utility collections and keyword trash rules
#
# Albums live in state.sqlite3 — manage them via `weibo2gphotos album`.
# Secrets (GP_AUTH_DATA, optional WEIBO_COOKIE) live in the OS keyring, never here.
# ------------------------------------------------------------------

";

/// CLI arguments subset consumed by [`load_settings_with_albums`].
#[derive(Debug, Clone)]
pub struct LoadSettingsArgs {
    pub config: PathBuf,
    pub db: PathBuf,
    pub album: Option<String>,
    pub uids: Option<String>,
    pub wall_pages: Option<i64>,
    pub dry_run: bool,
    pub maintenance: bool,
}

impl Default for LoadSettingsArgs {
    fn default() -> Self {
        Self {
            config: PathBuf::from(DEFAULT_CONFIG_FILENAME),
            db: PathBuf::from(DEFAULT_DB_FILENAME),
            album: None,
            uids: None,
            wall_pages: None,
            dry_run: false,
            maintenance: false,
        }
    }
}

/// Return true when the CLI arguments represent a maintenance command or script.
#[must_use]
pub const fn is_maintenance_mode(args: &LoadSettingsArgs) -> bool {
    args.maintenance
}

/// Whether the configured roster or an explicit destination/UID selection supplied the sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncSourceSelection {
    AllConfigured,
    Albums,
    Uids,
}

/// Immutable runtime configuration settings composed from typed TOML sections.
#[derive(Clone, PartialEq)]
pub struct Settings {
    /// Ordered list of `(album_name, uids)` preserving `config.toml` tie-breaker order.
    pub albums: Vec<(String, Vec<String>)>,
    pub app_home: PathBuf,
    pub yunet_model_path: PathBuf,
    pub db_path: PathBuf,
    pub dry_run: bool,
    pub scoped: bool,
    pub source_selection: Option<SyncSourceSelection>,
    pub gp_auth_data: String,
    pub weibo_cookie: ResolvedCredential,
    pub max_wall_pages: u32,
    pub pipeline_depth: usize,
    pub photos_per_batch: usize,
    pub runtime: RuntimeConfig,
    pub discovery: DiscoveryConfig,
    pub screening: ScreeningConfig,
    pub phash: PhashConfig,
    pub favorites: FavoritesConfig,
    pub search_trash: SearchTrashConfig,
    /// Explicit CLI scope applies to every Search & Trash source for this invocation only.
    pub search_trash_cli_albums: Option<(Option<Vec<String>>, Vec<String>)>,
    pub album_configs: HashMap<String, AlbumConfig>,
}

impl fmt::Debug for Settings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn secret(value: &str) -> &str {
            if value.is_empty() { "" } else { "<redacted>" }
        }
        f.debug_struct("Settings")
            .field("albums", &self.albums)
            .field("app_home", &self.app_home)
            .field("yunet_model_path", &self.yunet_model_path)
            .field("db_path", &self.db_path)
            .field("dry_run", &self.dry_run)
            .field("scoped", &self.scoped)
            .field("source_selection", &self.source_selection)
            .field("gp_auth_data", &secret(&self.gp_auth_data))
            .field("weibo_cookie", &self.weibo_cookie)
            .field("max_wall_pages", &self.max_wall_pages)
            .field("pipeline_depth", &self.pipeline_depth)
            .field("photos_per_batch", &self.photos_per_batch)
            .field("runtime", &self.runtime)
            .field("discovery", &self.discovery)
            .field("screening", &self.screening)
            .field("phash", &self.phash)
            .field("favorites", &self.favorites)
            .field("search_trash", &self.search_trash)
            .field("album_configs", &self.album_configs)
            .finish()
    }
}

impl Settings {
    /// Construct a `Settings` instance with all shipped defaults for the given albums and DB path.
    #[must_use]
    pub fn with_defaults(albums: Vec<(String, Vec<String>)>, db_path: PathBuf) -> Self {
        let doc = ConfigDocument::default();
        Self {
            albums,
            app_home: PathBuf::from("."),
            yunet_model_path: PathBuf::from(YUNET_DEFAULT_REL_PATH),
            db_path,
            dry_run: false,
            scoped: false,
            source_selection: None,
            gp_auth_data: String::new(),
            weibo_cookie: ResolvedCredential::default(),
            max_wall_pages: 0,
            pipeline_depth: DEFAULT_PIPELINE_DEPTH,
            photos_per_batch: DEFAULT_PHOTOS_PER_BATCH,
            runtime: doc.runtime,
            discovery: doc.discovery,
            screening: doc.screening,
            phash: PhashConfig::default(),
            favorites: doc.favorites,
            search_trash: doc.search_trash,
            search_trash_cli_albums: None,
            album_configs: HashMap::new(),
        }
    }

    /// Resolve one album's profile onto the run-wide settings.
    #[must_use]
    pub fn settings_for_album(&self, album_name: Option<&str>) -> Cow<'_, Self> {
        let Some(name) = album_name else {
            return Cow::Borrowed(self);
        };
        let Some(cfg) = self.album_configs.get(name) else {
            return Cow::Borrowed(self);
        };
        if !cfg.has_overrides() {
            return Cow::Borrowed(self);
        }
        let mut view = self.clone();
        cfg.overrides
            .apply_to(&mut view.screening, &mut view.favorites);
        Cow::Owned(view)
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self::with_defaults(Vec::new(), PathBuf::from(DEFAULT_DB_FILENAME))
    }
}

/// Parse a TOML [`ConfigDocument`] from text (stripping UTF-8 BOM; empty text yields defaults).
pub fn parse_config_doc_str(raw: &str) -> Result<ConfigDocument, ConfigError> {
    parse_config_doc_with_context(raw, "config.toml")
}

fn parse_config_doc_with_context(raw: &str, context: &str) -> Result<ConfigDocument, ConfigError> {
    let text = raw.strip_prefix('\u{FEFF}').unwrap_or(raw).trim();
    if text.is_empty() {
        return Ok(ConfigDocument::default());
    }
    toml::from_str::<ConfigDocument>(text).map_err(|source| ConfigError::TomlParse {
        context: context.to_owned(),
        source,
    })
}

/// Load a [`ConfigDocument`] from `path`, returning `Default` when missing or blank.
pub fn load_config_doc(path: &Path) -> Result<ConfigDocument, ConfigError> {
    if !path.exists() {
        return Ok(ConfigDocument::default());
    }
    let raw = fs::read_to_string(path).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    parse_config_doc_with_context(&raw, &path.display().to_string())
}

/// Apply explicit section.key=TOML assignments to a typed snapshot.
pub fn apply_config_fields(
    doc: &ConfigDocument,
    assignments: &[String],
    unset: &[String],
) -> Result<ConfigDocument, ConfigError> {
    let mut table =
        toml::Table::try_from(doc).map_err(|e| ConfigError::Validation(e.to_string()))?;
    let mut seen = HashSet::new();
    let invalid = || {
        ConfigError::Validation(
            "Use section.key=value with a TOML value or --unset section.key.".into(),
        )
    };
    for (arg, clear) in assignments
        .iter()
        .map(|arg| (arg, false))
        .chain(unset.iter().map(|arg| (arg, true)))
    {
        let (path, raw) = if clear {
            (arg.as_str(), "")
        } else {
            arg.split_once('=').ok_or_else(invalid)?
        };
        let path = path.trim();
        if !seen.insert(path) {
            return Err(ConfigError::Validation(format!(
                "Duplicate setting {path}."
            )));
        }
        let (section, key) = path.split_once('.').ok_or_else(invalid)?;
        let fields = table
            .get_mut(section)
            .and_then(toml::Value::as_table_mut)
            .ok_or_else(invalid)?;
        if !fields.contains_key(key)
            && !matches!(
                path,
                "search_trash.include_albums" | "search_trash.exclude_albums"
            )
        {
            return Err(ConfigError::Validation(format!("Unknown setting {path}.")));
        }
        if path == "search_trash.collections" && !clear {
            return Err(ConfigError::Validation(
                "Select collections with --collection, or use --unset search_trash.collections."
                    .into(),
            ));
        }
        if clear {
            fields.remove(key);
        } else {
            let mut parsed =
                toml::from_str::<toml::Table>(&format!("value = {raw}")).map_err(|err| {
                    ConfigError::Validation(format!("Invalid {path} value. {}", err.message()))
                })?;
            if parsed.len() != 1 {
                return Err(invalid());
            }
            fields.insert(key.to_owned(), parsed.remove("value").ok_or_else(invalid)?);
        }
    }
    table
        .try_into()
        .map_err(|e: toml::de::Error| ConfigError::Validation(e.to_string()))
}

/// Serialize a [`ConfigDocument`] to a formatted TOML string with header documentation.
pub fn render_config_toml(doc: &ConfigDocument) -> Result<String, ConfigError> {
    let mut body = toml_edit::ser::to_document(doc)?;
    // Expand sections and their subtables, keeping each keyword's scope on the same line.
    for (_, item) in body.iter_mut() {
        if let Some(section) = item.as_inline_table_mut() {
            let mut table = std::mem::take(section).into_table();
            for (name, field) in table.iter_mut() {
                if let Some(child) = field.as_inline_table_mut() {
                    if name == "keywords" {
                        wrap_keyword_album_lists(child);
                    }
                    *field = toml_edit::Item::Table(std::mem::take(child).into_table());
                }
            }
            *item = toml_edit::Item::Table(table);
        }
    }
    Ok(format!("{CONFIG_TOML_HEADER}{body}"))
}

fn wrap_keyword_album_lists(keywords: &mut toml_edit::InlineTable) {
    for (_, scope) in keywords.iter_mut() {
        let Some(filters) = scope.as_inline_table_mut() else {
            continue;
        };
        for (_, filter) in filters.iter_mut() {
            if let Some(albums) = filter.as_array_mut()
                && albums.to_string().len() > 80
            {
                for album in albums.iter_mut() {
                    album.decor_mut().set_prefix("\n    ");
                }
                albums.set_trailing_comma(true);
                albums.set_trailing("\n");
            }
        }
    }
}

/// Validate and atomically write a [`ConfigDocument`] to `path` via a sibling temp file and rename.
pub fn save_config_doc(path: &Path, doc: &ConfigDocument) -> Result<(), ConfigError> {
    validate_config_doc(doc)?;
    let rendered = render_config_toml(doc)?;
    // Re-parse rendered TOML as an additional round-trip guard before replacing the file.
    let parsed = parse_config_doc_str(&rendered)?;
    if parsed != *doc
        || !parsed
            .search_trash
            .keywords
            .keys()
            .eq(doc.search_trash.keywords.keys())
    {
        return Err(ConfigError::Validation(
            "Saving would change settings or keyword order.".to_owned(),
        ));
    }

    write_bytes_atomic(path, rendered.as_bytes()).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn rename_album_in_list(list: &mut Vec<String>, old_name: &str, new_name: &str) {
    let mut seen = HashSet::new();
    for item in list.iter_mut() {
        if item.trim() == old_name {
            item.clone_from(&new_name.to_owned());
        }
    }
    list.retain(|a| seen.insert(a.clone()));
}

fn rename_album_in_search_trash(st: &mut SearchTrashConfig, old_name: &str, new_name: &str) {
    if let Some(albums) = &mut st.include_albums {
        rename_album_in_list(albums, old_name, new_name);
    }
    rename_album_in_list(&mut st.exclude_albums, old_name, new_name);
    for scope in st.keywords.values_mut() {
        if let KeywordScope::Filtered { only, except } = scope {
            if let Some(albums) = only {
                rename_album_in_list(albums, old_name, new_name);
            }
            rename_album_in_list(except, old_name, new_name);
        }
    }
}

fn remove_album_from_search_trash(st: &mut SearchTrashConfig, target: &str) {
    if let Some(albums) = &mut st.include_albums {
        albums.retain(|a| a.trim() != target);
    }
    for scope in st.keywords.values_mut() {
        if let KeywordScope::Filtered {
            only: Some(albums), ..
        } = scope
        {
            albums.retain(|a| a.trim() != target);
        }
    }
    // Removing an album from sync keeps its tracked uploads. Keep explicit exclusions.
}

/// Update `[search_trash]` album references in `config_path` after an album rename.
pub fn sync_search_trash_album_rename(
    config_path: &Path,
    old_name: &str,
    new_name: &str,
) -> Result<(), ConfigError> {
    if !config_path.exists() {
        return Ok(());
    }
    let old_trimmed = old_name.trim();
    let new_trimmed = new_name.trim();
    if old_trimmed.is_empty() || new_trimmed.is_empty() || old_trimmed == new_trimmed {
        return Ok(());
    }
    let mut doc = load_config_doc(config_path)?;
    let before = doc.search_trash.clone();
    rename_album_in_search_trash(&mut doc.search_trash, old_trimmed, new_trimmed);
    if doc.search_trash != before {
        save_config_doc(config_path, &doc)?;
    }
    Ok(())
}

/// Remove `[search_trash]` album references in `config_path` after an album removal.
pub fn sync_search_trash_album_remove(config_path: &Path, target: &str) -> Result<(), ConfigError> {
    if !config_path.exists() {
        return Ok(());
    }
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let mut doc = load_config_doc(config_path)?;
    let before = doc.search_trash.clone();
    remove_album_from_search_trash(&mut doc.search_trash, trimmed);
    if doc.search_trash != before {
        save_config_doc(config_path, &doc)?;
    }
    Ok(())
}

/// Deterministic `uid -> album_name` mapping used by album-aware helpers and Weibo reports.
pub type AlbumUidMap = BTreeMap<String, String>;

/// Resolve the effective ordered mapping of album names to UID lists based on CLI overrides.
pub fn resolve_albums(
    all_albums: &[(String, Vec<String>)],
    album: Option<&str>,
    uids: Option<&str>,
) -> Result<Vec<(String, Vec<String>)>, ConfigError> {
    let requested_albums = match album {
        Some(raw) => {
            let names = parse_csv_values(&[raw.to_owned()]);
            if names.is_empty() {
                return Err(ConfigError::Validation(format!(
                    "'--album' was given but contains no album name after parsing: {raw:?}."
                )));
            }
            Some(names)
        }
        None => None,
    };

    if let Some(raw_uids) = uids {
        let parsed_uids = parse_uid_list_str(raw_uids)?;
        if parsed_uids.is_empty() {
            return Err(ConfigError::Validation(format!(
                "'--uids' was given but contains no UID after parsing: {raw_uids:?}."
            )));
        }
        let target_album = match requested_albums.as_deref() {
            None => "Weibo Photos".to_owned(),
            Some([name]) => name.clone(),
            Some(_) => {
                return Err(ConfigError::Validation(
                    "Explicit UIDs require a single destination album.".to_owned(),
                ));
            }
        };
        return Ok(vec![(target_album, parsed_uids)]);
    }
    if let Some(requested) = requested_albums {
        let mut unknown = Vec::new();
        for name in &requested {
            if !all_albums.iter().any(|(k, _)| k == name) {
                unknown.push(format!("'{name}'"));
            }
        }
        if !unknown.is_empty() {
            let available = all_albums
                .iter()
                .map(|(k, _)| format!("'{k}'"))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(ConfigError::Validation(format!(
                "Album {} not found in configured albums. Available albums: {available}",
                unknown.join(", ")
            )));
        }
        let selected: HashSet<&str> = requested.iter().map(String::as_str).collect();
        return Ok(all_albums
            .iter()
            .filter(|(name, _)| selected.contains(name.as_str()))
            .cloned()
            .collect());
    }
    Ok(all_albums.to_vec())
}

/// Apply CLI `--album` (include) and `--exclude-album` (exclude) overrides onto `[search_trash]`.
pub fn apply_search_trash_cli_albums(
    settings: &mut Settings,
    include_raw: &[String],
    exclude_raw: &[String],
) -> Result<(), ConfigError> {
    let all_albums = &settings.albums;
    let known: HashSet<&str> = all_albums.iter().map(|(n, _)| n.as_str()).collect();
    let validate_list = |items: &[String]| -> Result<(), ConfigError> {
        let unknown: Vec<String> = items
            .iter()
            .filter(|name| !known.contains(name.as_str()))
            .map(|name| format!("'{name}'"))
            .collect();
        if !unknown.is_empty() {
            let available = all_albums
                .iter()
                .map(|(k, _)| format!("'{k}'"))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(ConfigError::Validation(format!(
                "Album {} not found in configured albums. Available albums: {available}",
                unknown.join(", ")
            )));
        }
        Ok(())
    };

    let include = parse_csv_values(include_raw);
    validate_list(&include)?;
    let exclude = parse_csv_values(exclude_raw);
    validate_list(&exclude)?;

    if !include_raw.is_empty() {
        if include.is_empty() {
            return Err(ConfigError::Validation(
                "--album must specify at least one album name".to_owned(),
            ));
        }
        settings.search_trash.include_albums = Some(include.clone());
    }
    if !exclude.is_empty() {
        let search_trash = &mut settings.search_trash;
        let mut seen: HashSet<String> = search_trash.exclude_albums.iter().cloned().collect();
        for album in exclude.iter().cloned() {
            if seen.insert(album.clone()) {
                search_trash.exclude_albums.push(album);
            }
        }
    }
    if !include_raw.is_empty() || !exclude_raw.is_empty() {
        if !exclude_raw.is_empty() && exclude.is_empty() {
            return Err(ConfigError::Validation(
                "--exclude-album must specify at least one album name".to_owned(),
            ));
        }
        settings.search_trash_cli_albums =
            Some(((!include.is_empty()).then_some(include), exclude));
    }
    Ok(())
}

/// Resolve the single-instance run lock path next to `db_path` under `project_root`.
#[must_use]
pub fn resolve_lock_path_with_root(db_path: &Path, project_root: &Path) -> PathBuf {
    let resolved_db = resolve_path_from_root(project_root, db_path);
    resolved_db.parent().map_or_else(
        || PathBuf::from(".weibo2gphotos.lock"),
        |p| p.join(".weibo2gphotos.lock"),
    )
}

fn resolve_max_wall_pages(args: &LoadSettingsArgs) -> Result<u32, ConfigError> {
    let Some(wall_pages) = args.wall_pages else {
        return Ok(0);
    };
    if wall_pages < 0 {
        return Err(ConfigError::Validation(format!(
            "'--wall-pages' must be >= 0 (0 = unlimited), got {wall_pages}."
        )));
    }
    Ok(u32::try_from(wall_pages).unwrap_or(u32::MAX))
}

/// Build and validate [`Settings`] from `config.toml` and database-configured albums.
pub fn load_settings_with_albums(
    args: &LoadSettingsArgs,
    project_root: &Path,
    configured_albums: &[AlbumEntry],
) -> Result<Settings, ConfigError> {
    let store = default_credential_store();
    load_settings_with_albums_and_store(args, project_root, configured_albums, store.as_ref())
}

/// Build and validate [`Settings`] using an explicit [`CredentialStore`] backend.
pub fn load_settings_with_albums_and_store(
    args: &LoadSettingsArgs,
    project_root: &Path,
    configured_albums: &[AlbumEntry],
    store: &dyn CredentialStore,
) -> Result<Settings, ConfigError> {
    let doc = load_config_doc(&resolve_path_from_root(project_root, &args.config))?;
    load_settings_from_config_doc(args, project_root, configured_albums, doc, store)
}

/// Build settings from an already-read configuration, without reopening config.toml.
///
/// Used by guarded jobs that have validated a particular configuration snapshot.
pub fn load_settings_from_config_doc(
    args: &LoadSettingsArgs,
    project_root: &Path,
    configured_albums: &[AlbumEntry],
    doc: ConfigDocument,
    store: &dyn CredentialStore,
) -> Result<Settings, ConfigError> {
    let mut settings = sync_policy_settings_from_doc(args, project_root, configured_albums, doc)?;
    let gp_auth_data = resolve_credential_with(CredentialKey::GpAuthData, store)
        .map_err(|e| ConfigError::Validation(e.to_string()))?
        .value
        .unwrap_or_default();
    let weibo_cookie = resolve_credential_with(CredentialKey::WeiboCookie, store)
        .map_err(|e| ConfigError::Validation(e.to_string()))?;

    settings.gp_auth_data = gp_auth_data;
    settings.weibo_cookie = weibo_cookie;
    Ok(settings)
}

/// Resolve the same local sync policy without consulting the environment or a credential store.
/// The resulting object contains no provider credentials and is suitable for offline inspection.
pub fn load_sync_policy_settings(
    args: &LoadSettingsArgs,
    project_root: &Path,
    configured_albums: &[AlbumEntry],
) -> Result<Settings, ConfigError> {
    let doc = load_config_doc(&resolve_path_from_root(project_root, &args.config))?;
    sync_policy_settings_from_doc(args, project_root, configured_albums, doc)
}

fn sync_policy_settings_from_doc(
    args: &LoadSettingsArgs,
    project_root: &Path,
    configured_albums: &[AlbumEntry],
    doc: ConfigDocument,
) -> Result<Settings, ConfigError> {
    let validated = validate_config_doc(&doc)?;
    let db_path = resolve_path_from_root(project_root, &args.db);

    let default_ratios: &[String] = if doc.screening.uses_aspect_ratio_filter() {
        &validated.aspect_ratios
    } else {
        &[]
    };
    let mut all_albums = Vec::with_capacity(configured_albums.len());
    let mut all_album_configs = HashMap::with_capacity(configured_albums.len());
    let mut seen_names = HashSet::with_capacity(configured_albums.len());
    let mut seen_uids: HashMap<String, String> = HashMap::new();

    for raw_entry in configured_albums {
        let (entry, cfg) = validate_album_entry(raw_entry, default_ratios)?;
        if !seen_names.insert(entry.name.clone()) {
            return Err(ConfigError::Validation(format!(
                "Duplicate album name '{}' in configured albums.",
                entry.name
            )));
        }
        for uid in &entry.uids {
            if let Some(first) = seen_uids.get(uid) {
                return Err(ConfigError::Validation(format!(
                    "Duplicate Weibo UID '{uid}' in album '{}' (already configured in album '{first}').",
                    entry.name
                )));
            }
            seen_uids.insert(uid.clone(), entry.name.clone());
        }
        all_albums.push((entry.name.clone(), entry.uids));
        all_album_configs.insert(entry.name, cfg);
    }

    let albums_map = resolve_albums(&all_albums, args.album.as_deref(), args.uids.as_deref())?;
    let selected_names: HashSet<&str> = albums_map.iter().map(|(n, _)| n.as_str()).collect();
    let album_configs: HashMap<String, AlbumConfig> = all_album_configs
        .into_iter()
        .filter(|(name, cfg)| selected_names.contains(name.as_str()) && cfg.has_overrides())
        .collect();

    if albums_map.is_empty() && !is_maintenance_mode(args) {
        return Err(ConfigError::Validation(
            "No albums/UIDs configured. Add them via `weibo2gphotos album set` or pass --album and --uids."
                .to_owned(),
        ));
    }

    let max_wall_pages = resolve_max_wall_pages(args)?;
    let yunet_model_path = resolve_path_from_root(project_root, Path::new(YUNET_DEFAULT_REL_PATH));

    let runtime = doc.runtime;
    let discovery = DiscoveryConfig {
        feed_group_id: doc.discovery.feed_group_id.trim().to_owned(),
        ..doc.discovery
    };
    let screening = ScreeningConfig {
        aspect_ratios: validated.aspect_ratios,
        ..doc.screening
    };
    let phash = PhashConfig {
        same_uid_threshold: doc.phash.same_uid_threshold,
        cross_uid_threshold: doc.phash.cross_uid_threshold,
        same_uid_overrides: validated.phash_same_uid_overrides,
    };
    Ok(Settings {
        albums: albums_map,
        app_home: project_root.to_path_buf(),
        yunet_model_path,
        db_path,
        dry_run: args.dry_run,
        scoped: args.album.is_some() || args.uids.is_some(),
        source_selection: Some(if args.uids.is_some() {
            SyncSourceSelection::Uids
        } else if args.album.is_some() {
            SyncSourceSelection::Albums
        } else {
            SyncSourceSelection::AllConfigured
        }),
        gp_auth_data: String::new(),
        weibo_cookie: ResolvedCredential::default(),
        max_wall_pages,
        pipeline_depth: DEFAULT_PIPELINE_DEPTH,
        photos_per_batch: DEFAULT_PHOTOS_PER_BATCH,
        runtime,
        discovery,
        screening,
        phash,
        favorites: doc.favorites,
        search_trash: validated.search_trash,
        search_trash_cli_albums: None,
        album_configs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_debug_redacts_secrets() {
        let mut settings = Settings::default();
        assert_eq!(
            format!("{settings:?}")
                .matches("gp_auth_data: \"\"")
                .count(),
            1
        );
        settings.gp_auth_data = "oauth-token-secret".to_owned();
        settings.weibo_cookie.value = Some("SUB=secret-cookie".to_owned());
        let debug = format!("{settings:?}");
        assert!(!debug.contains("oauth-token-secret"), "{debug}");
        assert!(!debug.contains("secret-cookie"), "{debug}");
        assert!(debug.contains("<redacted>"));
        assert!(debug.contains("has_value: true"));
    }

    #[test]
    fn resolve_albums_rejects_empty_parsed_cli_lists() {
        let all = vec![("Album A".to_owned(), vec!["111".to_owned()])];
        assert!(matches!(
            resolve_albums(&all, None, Some(" , ")),
            Err(ConfigError::Validation(_))
        ));
        assert!(matches!(
            resolve_albums(&all, Some(" , "), None),
            Err(ConfigError::Validation(_))
        ));
        // `--album` is validated even when `--uids` takes the other branch.
        assert!(matches!(
            resolve_albums(&all, Some(" , "), Some("111")),
            Err(ConfigError::Validation(_))
        ));
        for (album, uids) in [(Some(""), None), (None, Some("")), (Some(""), Some("111"))] {
            assert!(resolve_albums(&all, album, uids).is_err());
        }
        assert_eq!(
            resolve_albums(&all, None, Some("111,111,222")).unwrap(),
            vec![(
                "Weibo Photos".to_owned(),
                vec!["111".to_owned(), "222".to_owned()]
            )]
        );
    }
}
