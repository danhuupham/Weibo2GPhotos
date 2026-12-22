//! Typed TOML configuration schema, per-album profiles, search-trash, and pHash validation.
//!
//! Key items: `RuntimeConfig`, `DiscoveryConfig`, `ScreeningConfig`, `ConfigError`.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::LazyLock;

use chrono::NaiveTime;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use regex::Regex;
use serde::{Deserialize, Deserializer, Serialize};

use crate::constants::{
    DEFAULT_ASPECT_RATIOS, DEFAULT_AUTO_DOWNLOAD_CEILING, DEFAULT_AUTO_UPLOAD_CEILING,
    DEFAULT_FAVORITE_MIN_SCORE, DEFAULT_READY_POOL_MB, MAX_CPU_THREADS, MAX_DOWNLOAD_CEILING,
    MAX_READY_POOL_MB, MAX_UPLOAD_CEILING, PIGEONHOLE_MAX_DISTANCE,
};
pub use crate::sina_cdn::is_safe_path_segment;

/// Upper bound on repeating schedule intervals in hours (30 days). `0` disables interval runs.
pub const MAX_INTERVAL_HOURS: u32 = 720;

/// Lower bound on live feed watch polling interval in minutes.
pub const MIN_WATCH_INTERVAL_MINUTES: u32 = 2;

/// Upper bound on live feed watch polling interval in minutes (24 hours).
pub const MAX_WATCH_INTERVAL_MINUTES: u32 = 1440;

/// Default live feed watch polling interval in minutes.
pub const DEFAULT_WATCH_INTERVAL_MINUTES: u32 = 60;

const DOCUMENTS_PREFIX: &str = "https://photos.google.com/documents/";
const COLLECTION_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

static COLLECTION_KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| crate::compile_regex("^[A-Za-z0-9_-]+={0,2}$"));
static U_PREFIX_RE: LazyLock<Regex> = LazyLock::new(|| crate::compile_regex(r"^u/\d+/"));

/// Configuration error returned when loading, validating, or saving `config.toml` or CLI arguments.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("I/O error for {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("Cannot parse {context}: {source}")]
    TomlParse {
        context: String,
        #[source]
        source: toml::de::Error,
    },
    #[error("Cannot serialize config.toml: {0}")]
    TomlSerialize(#[from] toml::ser::Error),
    #[error("{0}")]
    Validation(String),
}

/// `[runtime]` worker pool and in-memory `ReadyPool` settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RuntimeConfig {
    /// Download concurrency ceiling for the auto-balancer (`0` = automatic ceiling).
    pub download_ceiling: usize,
    /// Upload concurrency ceiling for the auto-balancer (`0` = automatic ceiling).
    pub upload_ceiling: usize,
    /// CPU screening worker limit (`0` = automatic based on core count).
    pub cpu_threads: usize,
    /// Byte budget (MiB) for screened, upload-ready items held in RAM (`0` = default 1024 MiB).
    pub ready_pool_mb: usize,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            download_ceiling: 0,
            upload_ceiling: 0,
            cpu_threads: 0,
            ready_pool_mb: DEFAULT_READY_POOL_MB,
        }
    }
}

impl RuntimeConfig {
    /// Resolve the effective download concurrency ceiling (`0` = [`DEFAULT_AUTO_DOWNLOAD_CEILING`]).
    #[must_use]
    pub const fn resolved_download_ceiling(&self) -> usize {
        if self.download_ceiling == 0 {
            DEFAULT_AUTO_DOWNLOAD_CEILING
        } else {
            self.download_ceiling
        }
    }

    /// Resolve the effective upload concurrency ceiling (`0` = [`DEFAULT_AUTO_UPLOAD_CEILING`]).
    #[must_use]
    pub const fn resolved_upload_ceiling(&self) -> usize {
        if self.upload_ceiling == 0 {
            DEFAULT_AUTO_UPLOAD_CEILING
        } else {
            self.upload_ceiling
        }
    }

    /// Resolve the effective `ReadyPool` capacity in bytes (`0` = [`DEFAULT_READY_POOL_MB`] MiB).
    #[must_use]
    pub const fn resolved_ready_pool_bytes(&self) -> usize {
        let mb = if self.ready_pool_mb == 0 {
            DEFAULT_READY_POOL_MB
        } else {
            self.ready_pool_mb
        };
        mb.saturating_mul(1024 * 1024)
    }
}

/// `[discovery]` pacing and fast-feed trigger discovery settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DiscoveryConfig {
    pub wall_page_delay: f64,
    pub feed_discovery: bool,
    pub feed_group_id: String,
}

impl Default for DiscoveryConfig {
    fn default() -> Self {
        Self {
            wall_page_delay: 3.0,
            feed_discovery: true,
            feed_group_id: String::new(),
        }
    }
}

/// Select which supported still photos are eligible for sync.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreeningMode {
    /// Preserve the legacy face and aspect-ratio screening policy.
    #[default]
    Portrait,
    /// Skip both curation gates, retaining format validation and deduplication.
    AllPhotos,
}

/// `[screening]` selection policy, `YuNet` thresholds, and aspect-ratio filter settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScreeningConfig {
    pub mode: ScreeningMode,
    pub face_confidence_threshold: f64,
    pub min_face_ratio: f64,
    pub solo_only: bool,
    pub multi_face_confidence_threshold: f64,
    pub enable_aspect_ratio_filter: bool,
    pub aspect_ratios: Vec<String>,
}

impl ScreeningConfig {
    /// Whether sync should run `YuNet` face detection and scoring.
    #[must_use]
    pub const fn uses_face_screening(&self) -> bool {
        matches!(self.mode, ScreeningMode::Portrait)
    }

    /// Whether to enforce the configured aspect-ratio list.
    #[must_use]
    pub const fn uses_aspect_ratio_filter(&self) -> bool {
        self.uses_face_screening() && self.enable_aspect_ratio_filter
    }
}

impl Default for ScreeningConfig {
    fn default() -> Self {
        Self {
            mode: ScreeningMode::default(),
            face_confidence_threshold: 0.80,
            min_face_ratio: 0.05,
            solo_only: true,
            multi_face_confidence_threshold: 0.85,
            enable_aspect_ratio_filter: true,
            aspect_ratios: DEFAULT_ASPECT_RATIOS
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
        }
    }
}

/// `[phash]` perceptual deduplication thresholds and per-UID overrides.
/// Runtime (validated) shape; the TOML shape is [`PhashTomlConfig`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhashConfig {
    pub same_uid_threshold: u32,
    pub cross_uid_threshold: u32,
    pub same_uid_overrides: BTreeMap<String, u32>,
}

impl Default for PhashConfig {
    fn default() -> Self {
        Self {
            same_uid_threshold: 2,
            cross_uid_threshold: 6,
            same_uid_overrides: BTreeMap::new(),
        }
    }
}

/// TOML shape of `[phash]`: `same_uid_overrides` groups UIDs by the same-UID
/// threshold they use (for example `6 = ["1234567890"]`), flattened into
/// [`PhashConfig::same_uid_overrides`] during validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PhashTomlConfig {
    pub same_uid_threshold: u32,
    pub cross_uid_threshold: u32,
    pub same_uid_overrides: BTreeMap<String, Vec<String>>,
}

impl Default for PhashTomlConfig {
    fn default() -> Self {
        let phash = PhashConfig::default();
        Self {
            same_uid_threshold: phash.same_uid_threshold,
            cross_uid_threshold: phash.cross_uid_threshold,
            same_uid_overrides: BTreeMap::new(),
        }
    }
}

/// `[favorites]` aesthetic scoring preferences.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FavoritesConfig {
    pub best_photos: bool,
    pub min_score: f64,
}

impl Default for FavoritesConfig {
    fn default() -> Self {
        Self {
            best_photos: true,
            min_score: DEFAULT_FAVORITE_MIN_SCORE,
        }
    }
}

/// How sync handles source photo dates and optional Google Photos metadata.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetadataMode {
    /// Use Weibo post time and apply captions and qualifying favorites.
    #[default]
    Curate,
    /// Leave source camera time intact and skip automatic captions and favorites.
    Preserve,
}

impl MetadataMode {
    /// Whether to apply automatic photo metadata and repair older tracked items.
    #[must_use]
    pub const fn curates(self) -> bool {
        matches!(self, Self::Curate)
    }
}

/// `[metadata]` defaults preserve legacy behavior when omitted.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MetadataConfig {
    pub mode: MetadataMode,
}

/// `[safety]` remote duplicate guard settings.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SafetyConfig {
    pub check_remote_duplicates: bool,
    pub trash_displaced_duplicates: bool,
}

/// `[desktop]` persistent desktop app preferences stored in `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DesktopSettings {
    pub close_to_tray: bool,
    pub auto_sync_enabled: bool,
    pub auto_sync_times: Vec<String>,
    pub auto_sync_interval_hours: u32,
    pub auto_trash_enabled: bool,
    pub auto_trash_times: Vec<String>,
    pub auto_trash_interval_hours: u32,
    pub live_watch_enabled: bool,
    pub live_watch_interval_minutes: u32,
}

impl Default for DesktopSettings {
    fn default() -> Self {
        Self {
            close_to_tray: true,
            auto_sync_enabled: false,
            auto_sync_times: Vec::new(),
            auto_sync_interval_hours: 0,
            auto_trash_enabled: false,
            auto_trash_times: Vec::new(),
            auto_trash_interval_hours: 0,
            live_watch_enabled: false,
            live_watch_interval_minutes: DEFAULT_WATCH_INTERVAL_MINUTES,
        }
    }
}

/// Which explicitly authorized jobs the existing cleanup clock runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduledCleanup {
    #[default]
    SearchAndTrash,
    ArchiveToTrash,
    Both,
}

impl ScheduledCleanup {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SearchAndTrash => "search_and_trash",
            Self::ArchiveToTrash => "archive_to_trash",
            Self::Both => "both",
        }
    }

    #[must_use]
    pub const fn includes_search(self) -> bool {
        matches!(self, Self::SearchAndTrash | Self::Both)
    }

    #[must_use]
    pub const fn includes_archive(self) -> bool {
        matches!(self, Self::ArchiveToTrash | Self::Both)
    }
}

/// Summary of configured Search & Trash sources and their resolved album scopes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchScopeSummary {
    pub configured_sources: usize,
    pub active_sources: usize,
    pub skipped_sources: usize,
    /// Active scheduled sources that run without any album filter.
    pub unrestricted_search_sources: usize,
    pub restricted_albums: bool,
}

/// `[search_trash]` Google Photos cleanup sources, album filters, and scheduled cleanup mode.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SearchTrashConfig {
    pub collections: Vec<String>,
    pub keywords: Vec<String>,
    /// Let scheduled Search run sources that have no include list. Manual Search is unaffected.
    pub allow_all_albums: bool,
    pub scheduled_cleanup: ScheduledCleanup,
    /// Confirm that the scheduled Archive pass spans all tracked albums.
    pub scheduled_archive_allow_all_albums: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_albums: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_albums: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub keyword_includes: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub keyword_excludes: BTreeMap<String, Vec<String>>,
}

impl SearchTrashConfig {
    /// Resolve `(included_albums, excluded_albums)` for `keyword` by combining pass-wide and per-keyword rules.
    #[must_use]
    pub fn effective_keyword_albums(&self, keyword: &str) -> (Option<Vec<String>>, Vec<String>) {
        let kw_inc = keyword_scope(&self.keyword_includes, keyword);
        let included = match (&self.include_albums, kw_inc) {
            (global, None) => global.clone(),
            (None, Some(list)) => Some(list.clone()),
            (Some(global), Some(list)) => {
                let allow: HashSet<&str> = list.iter().map(|album| album.trim()).collect();
                Some(
                    global
                        .iter()
                        .filter(|a| allow.contains(a.trim()))
                        .cloned()
                        .collect(),
                )
            }
        };
        let mut excluded = Vec::new();
        let mut seen = HashSet::new();
        for album in self.exclude_albums.iter().chain(
            keyword_scope(&self.keyword_excludes, keyword)
                .into_iter()
                .flatten(),
        ) {
            if seen.insert(album.as_str()) {
                excluded.push(album.clone());
            }
        }
        (included, excluded)
    }

    /// Resolve `(included_albums, excluded_albums)` for utility collections from pass-wide rules.
    #[must_use]
    pub fn effective_collection_albums(&self) -> (Option<Vec<String>>, Vec<String>) {
        (self.include_albums.clone(), self.exclude_albums.clone())
    }

    /// Return `true` when `(included, excluded)` can match at least one album.
    ///
    /// Omitting `included` (`None`) targets all tracked albums minus `excluded`.
    /// An explicit empty list (`Some(&[])`) matches nothing and never widens.
    #[must_use]
    pub fn scope_has_eligible_albums(included: Option<&[String]>, excluded: &[String]) -> bool {
        included.is_none_or(|albums| {
            albums.iter().map(|album| album.trim()).any(|album| {
                !album.is_empty() && !excluded.iter().any(|excluded| excluded.trim() == album)
            })
        })
    }

    /// Scheduled Search may use an unbounded include scope only after explicit opt-in.
    ///
    /// An explicit include list still controls eligibility, even after opting in.
    #[must_use]
    pub fn permits_scheduled_scope(
        &self,
        included: Option<&[String]>,
        excluded: &[String],
    ) -> bool {
        (included.is_some() || self.allow_all_albums)
            && Self::scope_has_eligible_albums(included, excluded)
    }

    /// Summarize configured Search sources using the same gate as the scheduled pass.
    #[must_use]
    pub fn search_scope_summary(&self) -> SearchScopeSummary {
        let mut summary = SearchScopeSummary::default();
        let mut count_source = |included: Option<&[String]>, excluded: &[String]| {
            summary.configured_sources += 1;
            if self.permits_scheduled_scope(included, excluded) {
                summary.active_sources += 1;
                if included.is_none() && excluded.iter().all(|album| album.trim().is_empty()) {
                    summary.unrestricted_search_sources += 1;
                }
            }
        };

        let (col_inc, col_exc) = self.effective_collection_albums();
        let mut seen_cols = HashSet::new();
        for raw_col in &self.collections {
            let trimmed = raw_col.trim();
            if trimmed.is_empty() {
                continue;
            }
            let normalized =
                normalize_collection_entry(trimmed).unwrap_or_else(|_| trimmed.to_owned());
            let dedup_key = if normalized.starts_with(DOCUMENTS_PREFIX) {
                normalized
            } else {
                normalized.to_lowercase()
            };
            if seen_cols.insert(dedup_key) {
                count_source(col_inc.as_deref(), &col_exc);
            }
        }

        let mut seen_keywords = HashSet::new();
        for raw_kw in &self.keywords {
            let trimmed = raw_kw.trim();
            if trimmed.is_empty() || !seen_keywords.insert(trimmed) {
                continue;
            }
            let (inc, exc) = self.effective_keyword_albums(trimmed);
            count_source(inc.as_deref(), &exc);
        }

        summary.skipped_sources = summary.configured_sources - summary.active_sources;
        summary.restricted_albums = summary.active_sources > summary.unrestricted_search_sources;
        summary
    }

    #[must_use]
    pub fn has_scheduled_search_targets(&self) -> bool {
        self.search_scope_summary().active_sources > 0
    }

    #[must_use]
    pub fn has_scheduled_targets(&self) -> bool {
        self.effective_scheduled_cleanup().is_some()
    }

    /// Which cleanup passes have eligible targets in a validated configuration.
    #[must_use]
    pub fn effective_scheduled_cleanup(&self) -> Option<ScheduledCleanup> {
        let search =
            self.scheduled_cleanup.includes_search() && self.has_scheduled_search_targets();
        let archive =
            self.scheduled_cleanup.includes_archive() && self.scheduled_archive_allow_all_albums;
        match (search, archive) {
            (true, true) => Some(ScheduledCleanup::Both),
            (true, false) => Some(ScheduledCleanup::SearchAndTrash),
            (false, true) => Some(ScheduledCleanup::ArchiveToTrash),
            (false, false) => None,
        }
    }
}

fn keyword_scope<'a>(
    rules: &'a BTreeMap<String, Vec<String>>,
    keyword: &str,
) -> Option<&'a Vec<String>> {
    rules
        .iter()
        .rev()
        .find_map(|(key, scope)| (key.trim() == keyword.trim()).then_some(scope))
}

/// Validate a 24-hour `HH:MM` clock string (`00:00`..=`23:59`).
pub fn validate_hhmm(value: &str) -> Result<String, ConfigError> {
    let trimmed = value.trim();
    let parsed = NaiveTime::parse_from_str(trimmed, "%H:%M").ok();
    if parsed.is_some_and(|t| t.format("%H:%M").to_string() == trimmed) {
        return Ok(trimmed.to_owned());
    }
    Err(ConfigError::Validation(format!(
        "a run time must look like HH:MM, got {value:?}"
    )))
}

/// Validate a repeating schedule interval in hours (`0` = disabled, `1..=MAX_INTERVAL_HOURS`).
pub fn validate_interval_hours(hours: u32) -> Result<u32, ConfigError> {
    if hours <= MAX_INTERVAL_HOURS {
        return Ok(hours);
    }
    Err(ConfigError::Validation(format!(
        "interval hours must be between 0 and {MAX_INTERVAL_HOURS}, got {hours}"
    )))
}

/// Validate a live feed watch interval in minutes (`MIN_WATCH_INTERVAL_MINUTES..=MAX_WATCH_INTERVAL_MINUTES`).
pub fn validate_watch_interval_minutes(minutes: u32) -> Result<u32, ConfigError> {
    if (MIN_WATCH_INTERVAL_MINUTES..=MAX_WATCH_INTERVAL_MINUTES).contains(&minutes) {
        return Ok(minutes);
    }
    Err(ConfigError::Validation(format!(
        "live watch interval minutes must be between {MIN_WATCH_INTERVAL_MINUTES} and {MAX_WATCH_INTERVAL_MINUTES}, got {minutes}"
    )))
}

/// Optional per-album screening and favorite overrides shared by [`AlbumEntry`] and [`AlbumConfig`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlbumOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub solo_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub face_confidence_threshold: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_face_ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multi_face_confidence_threshold: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aspect_ratios: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub favorite_min_score: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub favorite_best_photos: Option<bool>,
}

impl AlbumOverrides {
    /// Return `true` when at least one per-album override is configured.
    #[must_use]
    pub const fn has_overrides(&self) -> bool {
        self.solo_only.is_some()
            || self.face_confidence_threshold.is_some()
            || self.min_face_ratio.is_some()
            || self.multi_face_confidence_threshold.is_some()
            || self.aspect_ratios.is_some()
            || self.favorite_min_score.is_some()
            || self.favorite_best_photos.is_some()
    }

    /// Apply configured per-album overrides onto screening and favorite config sections.
    pub fn apply_to(&self, screening: &mut ScreeningConfig, favorites: &mut FavoritesConfig) {
        if let Some(v) = self.solo_only {
            screening.solo_only = v;
        }
        if let Some(v) = self.face_confidence_threshold {
            screening.face_confidence_threshold = v;
        }
        if let Some(v) = self.min_face_ratio {
            screening.min_face_ratio = v;
        }
        if let Some(v) = self.multi_face_confidence_threshold {
            screening.multi_face_confidence_threshold = v;
        }
        if let Some(ref v) = self.aspect_ratios {
            screening.aspect_ratios.clone_from(v);
        }
        if let Some(v) = self.favorite_min_score {
            favorites.min_score = v;
        }
        if let Some(v) = self.favorite_best_photos {
            favorites.best_photos = v;
        }
    }
}

/// Configured album entry stored in `state.sqlite3`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AlbumEntry {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub han: Option<String>,
    #[serde(default)]
    pub uids: Vec<String>,
    #[serde(flatten)]
    pub overrides: AlbumOverrides,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAlbumEntry {
    name: String,
    #[serde(default)]
    han: Option<String>,
    #[serde(default)]
    uids: Vec<String>,
    #[serde(default)]
    solo_only: Option<bool>,
    #[serde(default)]
    face_confidence_threshold: Option<f64>,
    #[serde(default)]
    min_face_ratio: Option<f64>,
    #[serde(default)]
    multi_face_confidence_threshold: Option<f64>,
    #[serde(default)]
    aspect_ratios: Option<Vec<String>>,
    #[serde(default)]
    favorite_min_score: Option<f64>,
    #[serde(default)]
    favorite_best_photos: Option<bool>,
}

impl<'de> Deserialize<'de> for AlbumEntry {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = RawAlbumEntry::deserialize(deserializer)?;
        let name = raw.name.trim().to_owned();
        let han = raw
            .han
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        Ok(Self {
            name,
            han,
            uids: raw.uids,
            overrides: AlbumOverrides {
                solo_only: raw.solo_only,
                face_confidence_threshold: raw.face_confidence_threshold,
                min_face_ratio: raw.min_face_ratio,
                multi_face_confidence_threshold: raw.multi_face_confidence_threshold,
                aspect_ratios: raw.aspect_ratios,
                favorite_min_score: raw.favorite_min_score,
                favorite_best_photos: raw.favorite_best_photos,
            },
        })
    }
}

impl AlbumEntry {
    /// Construct an `AlbumEntry` with no overrides or Han name.
    #[must_use]
    pub fn new(name: impl Into<String>, uids: Vec<String>) -> Self {
        Self {
            name: name.into(),
            han: None,
            uids,
            overrides: AlbumOverrides::default(),
        }
    }

    /// Convert this configured album entry into a runtime [`AlbumConfig`].
    #[must_use]
    pub fn to_album_config(&self, ratios: Option<Vec<String>>) -> AlbumConfig {
        let mut overrides = self.overrides.clone();
        overrides.aspect_ratios = ratios;
        AlbumConfig { overrides }
    }
}

/// Complete typed representation of `config.toml`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ConfigDocument {
    pub runtime: RuntimeConfig,
    pub discovery: DiscoveryConfig,
    pub screening: ScreeningConfig,
    pub phash: PhashTomlConfig,
    pub favorites: FavoritesConfig,
    pub metadata: MetadataConfig,
    pub safety: SafetyConfig,
    pub desktop: DesktopSettings,
    pub search_trash: SearchTrashConfig,
}

/// One album's upload profile: optional per-album overrides.
#[derive(Debug, Clone, PartialEq)]
pub struct AlbumConfig {
    pub overrides: AlbumOverrides,
}

impl AlbumConfig {
    /// Return true when at least one per-album override is configured.
    #[must_use]
    pub const fn has_overrides(&self) -> bool {
        self.overrides.has_overrides()
    }
}

/// Validated, normalized data extracted from a [`ConfigDocument`].
#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedConfig {
    pub aspect_ratios: Vec<String>,
    pub phash_same_uid_overrides: BTreeMap<String, u32>,
    pub search_keywords: Vec<String>,
    pub search_include_albums: Option<Vec<String>>,
    pub search_exclude_albums: Vec<String>,
    pub search_keyword_includes: BTreeMap<String, Vec<String>>,
    pub search_keyword_excludes: BTreeMap<String, Vec<String>>,
    pub search_collections: Vec<String>,
}

/// Render names as a comma-separated list of single-quoted strings.
#[must_use]
pub fn quoted_names<'a>(names: impl IntoIterator<Item = &'a str>) -> String {
    names
        .into_iter()
        .map(|n| format!("'{n}'"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Normalize comma-separated CLI flag values, trimming whitespace and deduplicating in order.
#[must_use]
pub fn parse_csv_values(raw_values: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in raw_values {
        for part in raw.split(',') {
            let trimmed = part.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
                out.push(trimmed.to_owned());
            }
        }
    }
    out
}

/// Split a comma-separated string into trimmed, non-empty owned tokens.
#[must_use]
pub fn split_comma_tokens(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// Normalize comma-separated UID string into validated plain tokens, deduplicated in order.
pub fn parse_uid_list_str(raw: &str) -> Result<Vec<String>, ConfigError> {
    let mut seen = HashSet::new();
    let candidates: Vec<String> = split_comma_tokens(raw)
        .into_iter()
        .filter(|token| seen.insert(token.clone()))
        .collect();
    validate_uids(&candidates)?;
    Ok(candidates)
}

/// Normalize a list of UID entries (supporting comma-separated tokens) and validate each UID.
pub fn normalize_uids(raw: &[String]) -> Result<Vec<String>, ConfigError> {
    let candidates: Vec<String> = raw
        .iter()
        .flat_map(|item| split_comma_tokens(item))
        .collect();
    validate_uids(&candidates)?;
    Ok(candidates)
}

fn validate_uids(candidates: &[String]) -> Result<(), ConfigError> {
    for uid in candidates {
        if !is_safe_path_segment(uid) {
            return Err(ConfigError::Validation(format!(
                "Invalid Weibo UID '{uid}': a UID must be plain letters, digits, '-' or '_'."
            )));
        }
    }
    Ok(())
}

/// Parse one aspect-ratio entry into a positive finite `(width, height)` pair.
///
/// Accepts `"W:H"`, `"W/H"`, `"WxH"` and bare decimal ratios (`"1.5"` becomes `(1.5, 1.0)`),
/// matching the syntax the screening filter understands.
pub fn parse_aspect_ratio_item(raw: &str) -> Result<(f64, f64), String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("empty aspect ratio".to_owned());
    }
    let (w, h) = if let Some((left, right)) = s
        .split_once(':')
        .or_else(|| s.split_once('/'))
        .or_else(|| s.split_once('x'))
    {
        let left = left.trim();
        let right = right.trim();
        let w: f64 = left
            .parse()
            .map_err(|err| format!("invalid aspect ratio number '{left}': {err}"))?;
        let h: f64 = right
            .parse()
            .map_err(|err| format!("invalid aspect ratio number '{right}': {err}"))?;
        (w, h)
    } else {
        let ratio: f64 = s
            .parse()
            .map_err(|err| format!("invalid aspect ratio '{s}': {err}"))?;
        (ratio, 1.0)
    };
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return Err(format!(
            "aspect ratio '{s}' must have a positive finite width and height"
        ));
    }
    Ok((w, h))
}

fn validate_aspect_ratio_entries(entries: &[String], where_ctx: &str) -> Result<(), ConfigError> {
    for entry in entries {
        parse_aspect_ratio_item(entry).map_err(|reason| {
            ConfigError::Validation(format!(
                "Invalid aspect ratio '{entry}' {where_ctx}: {reason}. \
                 Use 'W:H', 'W/H', 'WxH' or a decimal ratio like '1.5'."
            ))
        })?;
    }
    Ok(())
}

/// Normalize a slice of aspect-ratio strings (splitting any comma-separated entries).
#[must_use]
pub fn normalize_aspect_ratio_list(items: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        for part in item.split(',') {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_owned());
            }
        }
    }
    out
}

fn float_bounds(key: &str) -> Option<(f64, Option<f64>)> {
    match key {
        "face_confidence_threshold" | "multi_face_confidence_threshold" | "min_face_ratio" => {
            Some((0.0, Some(1.0)))
        }
        "favorite_min_score" | "min_score" => Some((0.0, Some(100.0))),
        "wall_page_delay" => Some((0.0, Some(3600.0))),
        _ => None,
    }
}

/// Validate a finite floating-point configuration value against its domain bounds.
pub fn validate_float(key: &str, value: f64, where_ctx: &str) -> Result<f64, ConfigError> {
    if !value.is_finite() {
        return Err(ConfigError::Validation(format!(
            "'{key}' {where_ctx} must be a finite number, got {value}."
        )));
    }
    if let Some((low, high)) = float_bounds(key) {
        if let Some(high) = high {
            if !(low..=high).contains(&value) {
                return Err(ConfigError::Validation(format!(
                    "'{key}' {where_ctx} must be between {low} and {high}, got {value}."
                )));
            }
        } else if value < low {
            return Err(ConfigError::Validation(format!(
                "'{key}' {where_ctx} must be >= {low}, got {value}."
            )));
        }
    }
    Ok(value)
}

/// Normalize one `search_trash.collections` entry: a Google Photos `/documents/...` URL/token or a plain collection name.
pub fn normalize_collection_entry(entry: &str) -> Result<String, ConfigError> {
    let trimmed = entry.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(ConfigError::Validation(format!(
            "'search_trash.collections' entry '{entry}' must be a non-empty collection name or photos.google.com documents URL."
        )));
    }
    let looks_like_url_or_path = trimmed.contains("://")
        || trimmed.starts_with('/')
        || trimmed.starts_with("documents/")
        || trimmed.starts_with("photos.google.com/")
        || trimmed.contains("/documents/")
        || U_PREFIX_RE.is_match(trimmed);
    // Raw tokens need `=` padding or a base64url-only `-`/`_` signal; a long
    // plain single-word name (letters/digits only) stays a collection name.
    let looks_like_raw_b64_token = COLLECTION_KEY_RE.is_match(trimmed)
        && (trimmed.ends_with('=') || (trimmed.len() >= 24 && trimmed.contains(['-', '_'])));
    if looks_like_url_or_path || looks_like_raw_b64_token {
        return normalize_documents_url(trimmed);
    }
    if trimmed.chars().count() > 80 {
        return Err(ConfigError::Validation(format!(
            "'search_trash.collections' name '{trimmed}' exceeds 80 characters."
        )));
    }
    Ok(trimmed.to_owned())
}

/// Normalize one `search_trash.collections` entry to its canonical Google Photos documents URL.
pub fn normalize_documents_url(entry: &str) -> Result<String, ConfigError> {
    let before_query = entry.trim().split('?').next().unwrap_or("");
    let before_hash = before_query.split('#').next().unwrap_or("");
    let is_url_or_path = before_hash.contains("://")
        || before_hash.starts_with('/')
        || before_hash.starts_with("photos.google.com/")
        || before_hash.starts_with("documents/")
        || U_PREFIX_RE.is_match(before_hash);
    let mut key = before_hash;
    if let Some(rest) = key.strip_prefix("https://photos.google.com/") {
        key = rest;
    } else if let Some(rest) = key.strip_prefix("http://photos.google.com/") {
        key = rest;
    } else if let Some(rest) = key.strip_prefix("photos.google.com/") {
        key = rest;
    } else if key.contains("://") {
        return Err(ConfigError::Validation(format!(
            "'search_trash.collections' entry '{entry}' is not a photos.google.com documents URL or token."
        )));
    }
    key = key.trim_start_matches('/');
    let without_u = U_PREFIX_RE.replace(key, "");
    let stripped = if is_url_or_path {
        without_u
            .strip_prefix("documents/")
            .ok_or_else(|| {
                ConfigError::Validation(format!(
                    "'search_trash.collections' entry '{entry}' is not a photos.google.com documents URL or token."
                ))
            })?
            .trim_matches('/')
    } else {
        without_u.trim_matches('/')
    };

    let decoded = percent_decode_str(stripped).decode_utf8_lossy();
    if !COLLECTION_KEY_RE.is_match(&decoded) {
        return Err(ConfigError::Validation(format!(
            "'search_trash.collections' entry '{entry}' is not a photos.google.com documents URL or token."
        )));
    }
    let encoded = utf8_percent_encode(&decoded, COLLECTION_ENCODE_SET);
    Ok(format!("{DOCUMENTS_PREFIX}{encoded}"))
}

fn validate_phash_threshold(key: &str, value: u32) -> Result<u32, ConfigError> {
    if value > PIGEONHOLE_MAX_DISTANCE {
        return Err(ConfigError::Validation(format!(
            "'{key}' in config.toml must be between 0 and {PIGEONHOLE_MAX_DISTANCE}, got {value}."
        )));
    }
    Ok(value)
}

fn validate_scalar_and_desktop_settings(doc: &ConfigDocument) -> Result<Vec<String>, ConfigError> {
    if doc.runtime.ready_pool_mb > MAX_READY_POOL_MB {
        return Err(ConfigError::Validation(format!(
            "'ready_pool_mb' in [runtime] must be between 0 and {MAX_READY_POOL_MB}, got {}.",
            doc.runtime.ready_pool_mb
        )));
    }
    for (key, value, max) in [
        (
            "download_ceiling",
            doc.runtime.download_ceiling,
            MAX_DOWNLOAD_CEILING,
        ),
        (
            "upload_ceiling",
            doc.runtime.upload_ceiling,
            MAX_UPLOAD_CEILING,
        ),
        ("cpu_threads", doc.runtime.cpu_threads, MAX_CPU_THREADS),
    ] {
        if value > max {
            return Err(ConfigError::Validation(format!(
                "'{key}' in [runtime] must be between 0 and {max}, got {value}."
            )));
        }
    }
    validate_float(
        "wall_page_delay",
        doc.discovery.wall_page_delay,
        "in [discovery]",
    )?;
    let trimmed_gid = doc.discovery.feed_group_id.trim();
    if !trimmed_gid.is_empty() && !trimmed_gid.parse::<i64>().is_ok_and(|n| n > 0) {
        return Err(ConfigError::Validation(format!(
            "'feed_group_id' in [discovery] must be empty or a positive 64-bit integer ID, got '{trimmed_gid}'."
        )));
    }
    validate_float(
        "face_confidence_threshold",
        doc.screening.face_confidence_threshold,
        "in [screening]",
    )?;
    validate_float(
        "min_face_ratio",
        doc.screening.min_face_ratio,
        "in [screening]",
    )?;
    validate_float(
        "multi_face_confidence_threshold",
        doc.screening.multi_face_confidence_threshold,
        "in [screening]",
    )?;
    validate_float("min_score", doc.favorites.min_score, "in [favorites]")?;

    for raw_time in &doc.desktop.auto_sync_times {
        validate_hhmm(raw_time).map_err(|err| {
            ConfigError::Validation(format!("Invalid [desktop] auto_sync_times entry: {err}"))
        })?;
    }
    validate_interval_hours(doc.desktop.auto_sync_interval_hours).map_err(|err| {
        ConfigError::Validation(format!("Invalid [desktop] auto_sync_interval_hours: {err}"))
    })?;
    for raw_time in &doc.desktop.auto_trash_times {
        validate_hhmm(raw_time).map_err(|err| {
            ConfigError::Validation(format!("Invalid [desktop] auto_trash_times entry: {err}"))
        })?;
    }
    validate_interval_hours(doc.desktop.auto_trash_interval_hours).map_err(|err| {
        ConfigError::Validation(format!(
            "Invalid [desktop] auto_trash_interval_hours: {err}"
        ))
    })?;
    validate_watch_interval_minutes(doc.desktop.live_watch_interval_minutes).map_err(|err| {
        ConfigError::Validation(format!(
            "Invalid [desktop] live_watch_interval_minutes: {err}"
        ))
    })?;

    let aspect_ratios = normalize_aspect_ratio_list(&doc.screening.aspect_ratios);
    validate_aspect_ratio_entries(&aspect_ratios, "in [screening] 'aspect_ratios'")?;
    if doc.screening.uses_aspect_ratio_filter() && aspect_ratios.is_empty() {
        return Err(ConfigError::Validation(
            "The aspect-ratio filter is enabled but [screening] 'aspect_ratios' yields no allowed ratio: \
             every photo would be rejected. List ratios like '3:2', '4:3' or disable the filter."
                .to_owned(),
        ));
    }
    Ok(aspect_ratios)
}

/// Validate and normalize one [`AlbumEntry`] into `(normalized_entry, runtime_album_config)`.
///
/// Pass the active screening aspect ratios in `default_ratios` when the aspect-ratio filter
/// is enabled (or `&[]` when disabled) so an empty `aspect_ratios` override is rejected cleanly.
pub fn validate_album_entry(
    entry: &AlbumEntry,
    default_ratios: &[String],
) -> Result<(AlbumEntry, AlbumConfig), ConfigError> {
    let album_name = entry.name.trim();
    if album_name.is_empty() {
        return Err(ConfigError::Validation(
            "Album name must be a non-empty string.".to_owned(),
        ));
    }
    validate_aspect_ratio_entries(default_ratios, "in default screening ratios")?;

    let han = entry
        .han
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let uids = normalize_uids(&entry.uids)?;
    if uids.is_empty() {
        return Err(ConfigError::Validation(format!(
            "Album '{album_name}' lists no UID in its 'uids' list."
        )));
    }
    let mut seen_uids = HashSet::with_capacity(uids.len());
    for uid in &uids {
        if !seen_uids.insert(uid.as_str()) {
            return Err(ConfigError::Validation(format!(
                "Duplicate Weibo UID '{uid}' in album '{album_name}'."
            )));
        }
    }

    let where_ctx = format!("for album '{album_name}'");
    if let Some(v) = entry.overrides.face_confidence_threshold {
        validate_float("face_confidence_threshold", v, &where_ctx)?;
    }
    if let Some(v) = entry.overrides.min_face_ratio {
        validate_float("min_face_ratio", v, &where_ctx)?;
    }
    if let Some(v) = entry.overrides.multi_face_confidence_threshold {
        validate_float("multi_face_confidence_threshold", v, &where_ctx)?;
    }
    if let Some(v) = entry.overrides.favorite_min_score {
        validate_float("favorite_min_score", v, &where_ctx)?;
    }

    let album_ratios = entry
        .overrides
        .aspect_ratios
        .as_ref()
        .map(|items| normalize_aspect_ratio_list(items));
    if let Some(ratios) = &album_ratios {
        validate_aspect_ratio_entries(ratios, &format!("for album '{album_name}'"))?;
    }
    if !default_ratios.is_empty() && album_ratios.as_ref().is_some_and(Vec::is_empty) {
        return Err(ConfigError::Validation(format!(
            "Album '{album_name}' parses its 'aspect_ratios' override to an empty list; \
             the enabled aspect-ratio filter would reject every photo in it. \
             List ratios like '3:2', '4:3' or remove the override."
        )));
    }

    let normalized = AlbumEntry {
        name: album_name.to_owned(),
        han,
        uids: uids.clone(),
        overrides: AlbumOverrides {
            aspect_ratios: album_ratios.clone(),
            ..entry.overrides
        },
    };
    let config = normalized.to_album_config(album_ratios);
    Ok((normalized, config))
}

fn validate_phash_section(doc: &ConfigDocument) -> Result<BTreeMap<String, u32>, ConfigError> {
    let same_uid = validate_phash_threshold("same_uid_threshold", doc.phash.same_uid_threshold)?;
    let cross_uid = validate_phash_threshold("cross_uid_threshold", doc.phash.cross_uid_threshold)?;
    if same_uid > cross_uid {
        return Err(ConfigError::Validation(format!(
            "'phash.same_uid_threshold' ({same_uid}) must not exceed 'phash.cross_uid_threshold' ({cross_uid}) in config.toml."
        )));
    }

    let mut phash_same_uid_overrides = BTreeMap::new();
    for (raw_threshold, raw_uids) in &doc.phash.same_uid_overrides {
        let threshold_key = raw_threshold.trim();
        let parsed: u32 = threshold_key.parse().map_err(|err| {
            ConfigError::Validation(format!(
                "'phash.same_uid_overrides' key '{raw_threshold}' in config.toml is not a valid threshold: {err}."
            ))
        })?;
        let threshold = validate_phash_threshold(
            &format!("phash.same_uid_overrides['{threshold_key}']"),
            parsed,
        )?;
        if threshold > cross_uid {
            return Err(ConfigError::Validation(format!(
                "'phash.same_uid_overrides' threshold '{threshold_key}' ({threshold}) must not exceed \
                 'phash.cross_uid_threshold' ({cross_uid}) in config.toml."
            )));
        }
        for raw_uid in raw_uids {
            let uid = raw_uid.trim();
            if uid.is_empty() || !is_safe_path_segment(uid) {
                return Err(ConfigError::Validation(format!(
                    "'phash.same_uid_overrides' entries in config.toml list '{raw_uid}', which is not a valid Weibo UID."
                )));
            }
            if phash_same_uid_overrides
                .insert(uid.to_owned(), threshold)
                .is_some()
            {
                return Err(ConfigError::Validation(format!(
                    "'phash.same_uid_overrides' lists duplicate UID '{uid}' in config.toml."
                )));
            }
        }
    }

    Ok(phash_same_uid_overrides)
}

/// Return `true` when `query` contains an unquoted leading `-term` negation token (which triggers `HTTP 500` on `PhotosSearchItems`).
#[must_use]
pub fn has_unquoted_minus_token(query: &str) -> bool {
    let mut chars = query.chars().peekable();
    let mut in_quotes = false;
    let mut at_boundary = true;
    while let Some(ch) = chars.next() {
        if ch == '\\' && in_quotes {
            let _ = chars.next();
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            at_boundary = false;
            continue;
        }
        if !in_quotes
            && at_boundary
            && ch == '-'
            && chars.peek().is_some_and(|next| !next.is_whitespace())
        {
            return true;
        }
        at_boundary = !in_quotes && ch.is_whitespace();
    }
    false
}

fn dedup_trimmed_strings(raw_items: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in raw_items {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

fn validate_keyword_album_map(
    field_label: &str,
    raw_map: &BTreeMap<String, Vec<String>>,
    kw_seen: &HashSet<String>,
    keep_empty: bool,
) -> Result<BTreeMap<String, Vec<String>>, ConfigError> {
    let mut normalized = BTreeMap::new();
    for (raw_kw, albums) in raw_map {
        let kw_name = raw_kw.trim();
        let kept = dedup_trimmed_strings(albums);
        if !kw_name.is_empty() && (keep_empty || !kept.is_empty()) {
            normalized.insert(kw_name.to_owned(), kept);
        }
    }

    let mut unknown_keywords: Vec<&str> = normalized
        .keys()
        .map(String::as_str)
        .filter(|kw| !kw_seen.contains(*kw))
        .collect();
    unknown_keywords.sort_unstable();
    if !unknown_keywords.is_empty() {
        let names = quoted_names(unknown_keywords);
        return Err(ConfigError::Validation(format!(
            "{field_label} names keyword(s) {names} not in 'search_trash.keywords'."
        )));
    }

    Ok(normalized)
}

struct ValidatedSearchTrash {
    keywords: Vec<String>,
    include_albums: Option<Vec<String>>,
    exclude_albums: Vec<String>,
    keyword_includes: BTreeMap<String, Vec<String>>,
    keyword_excludes: BTreeMap<String, Vec<String>>,
    collections: Vec<String>,
}

fn validate_search_trash_section(
    doc: &ConfigDocument,
) -> Result<ValidatedSearchTrash, ConfigError> {
    let search_keywords = dedup_trimmed_strings(&doc.search_trash.keywords);
    for kw in &search_keywords {
        if has_unquoted_minus_token(kw) {
            return Err(ConfigError::Validation(format!(
                "search_trash.keywords entry '{kw}' contains an unquoted '-term' negation, which triggers HTTP 500 on Google Photos; use exclude_albums or keyword_excludes instead."
            )));
        }
    }
    let kw_seen: HashSet<String> = search_keywords.iter().cloned().collect();

    let include_albums = doc
        .search_trash
        .include_albums
        .as_deref()
        .map(dedup_trimmed_strings);
    let exclude_albums = dedup_trimmed_strings(&doc.search_trash.exclude_albums);

    let keyword_includes = validate_keyword_album_map(
        "search_trash.keyword_includes",
        &doc.search_trash.keyword_includes,
        &kw_seen,
        true,
    )?;
    let keyword_excludes = validate_keyword_album_map(
        "search_trash.keyword_excludes",
        &doc.search_trash.keyword_excludes,
        &kw_seen,
        false,
    )?;

    let mut search_collections = Vec::new();
    let mut col_seen = HashSet::new();
    for raw_col in &doc.search_trash.collections {
        if !raw_col.trim().is_empty() {
            let normalized = normalize_collection_entry(raw_col)?;
            let dedup_key = if normalized.starts_with(DOCUMENTS_PREFIX) {
                normalized.clone()
            } else {
                normalized.to_lowercase()
            };
            if col_seen.insert(dedup_key) {
                search_collections.push(normalized);
            }
        }
    }

    Ok(ValidatedSearchTrash {
        keywords: search_keywords,
        include_albums,
        exclude_albums,
        keyword_includes,
        keyword_excludes,
        collections: search_collections,
    })
}

/// Validate a [`ConfigDocument`] and produce its normalized runtime sections.
pub fn validate_config_doc(doc: &ConfigDocument) -> Result<ValidatedConfig, ConfigError> {
    let aspect_ratios = validate_scalar_and_desktop_settings(doc)?;
    let phash_same_uid_overrides = validate_phash_section(doc)?;
    let search_trash = validate_search_trash_section(doc)?;

    Ok(ValidatedConfig {
        aspect_ratios,
        phash_same_uid_overrides,
        search_keywords: search_trash.keywords,
        search_include_albums: search_trash.include_albums,
        search_exclude_albums: search_trash.exclude_albums,
        search_keyword_includes: search_trash.keyword_includes,
        search_keyword_excludes: search_trash.keyword_excludes,
        search_collections: search_trash.collections,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screening_mode_is_explicit_and_preserves_legacy_defaults() {
        let legacy: ConfigDocument = toml::from_str("[screening]\nsolo_only = false").unwrap();
        assert_eq!(legacy.screening.mode, ScreeningMode::Portrait);
        assert!(legacy.screening.uses_face_screening());
        assert!(!legacy.screening.solo_only);
        let mut general: ConfigDocument =
            toml::from_str("[screening]\nmode = \"all_photos\"\naspect_ratios = []").unwrap();
        assert_eq!(general.screening.mode, ScreeningMode::AllPhotos);
        assert!(!general.screening.uses_face_screening());
        assert!(validate_config_doc(&general).is_ok());
        general.screening.mode = ScreeningMode::Portrait;
        assert!(validate_config_doc(&general).is_err());
    }

    #[test]
    fn splits_comma_tokens_and_parses_uid_list() {
        assert_eq!(
            split_comma_tokens(" 100 , , 200,\t300 "),
            vec!["100", "200", "300"]
        );
        assert_eq!(split_comma_tokens(" , , "), Vec::<String>::new());
        assert_eq!(
            parse_uid_list_str(" 100, ,200 ").unwrap(),
            vec!["100", "200"]
        );
        assert_eq!(
            parse_uid_list_str("100,200,100, 200").unwrap(),
            vec!["100", "200"]
        );
        assert!(parse_uid_list_str("100, ../bad").is_err());
    }

    #[test]
    fn parses_aspect_ratio_entries() {
        assert_eq!(parse_aspect_ratio_item("16:9"), Ok((16.0, 9.0)));
        assert_eq!(parse_aspect_ratio_item(" 4 / 3 "), Ok((4.0, 3.0)));
        assert_eq!(parse_aspect_ratio_item("3x2"), Ok((3.0, 2.0)));
        assert_eq!(parse_aspect_ratio_item("1.5"), Ok((1.5, 1.0)));
        for bad in ["", "3;4", "0:0", "0:2", "-1:2", "1:0", "a:b", "NaN", "inf"] {
            assert!(
                parse_aspect_ratio_item(bad).is_err(),
                "expected {bad:?} to be rejected"
            );
        }
    }

    #[test]
    fn rejects_invalid_aspect_ratios_and_unbounded_wall_delay() {
        let mut doc = ConfigDocument::default();
        doc.screening.aspect_ratios = vec!["3:2,3;4".to_owned()];
        assert!(validate_config_doc(&doc).is_err());

        let mut doc = ConfigDocument::default();
        doc.discovery.wall_page_delay = 3601.0;
        assert!(validate_config_doc(&doc).is_err());
        doc.discovery.wall_page_delay = 3600.0;
        assert!(validate_config_doc(&doc).is_ok());
    }

    #[test]
    fn rejects_invalid_aspect_ratio_overrides() {
        let entry_with = |ratios: Vec<String>| AlbumEntry {
            overrides: AlbumOverrides {
                aspect_ratios: Some(ratios),
                ..Default::default()
            },
            ..AlbumEntry::new("A", vec!["12".to_owned()])
        };

        assert!(validate_album_entry(&entry_with(vec!["3;4".to_owned()]), &[]).is_err());
        assert!(
            validate_album_entry(&entry_with(vec!["3:4".to_owned()]), &["4:5".to_owned()]).is_ok()
        );

        // Invalid defaults passed in by an API caller are rejected too.
        assert!(
            validate_album_entry(
                &AlbumEntry::new("A", vec!["12".to_owned()]),
                &["3;4".to_owned()]
            )
            .is_err()
        );
    }
}
