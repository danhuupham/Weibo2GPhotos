use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::DEFAULT_WATCH_INTERVAL_MINUTES;
use crate::constants::{
    DEFAULT_ASPECT_RATIOS, DEFAULT_AUTO_DOWNLOAD_CEILING, DEFAULT_AUTO_UPLOAD_CEILING,
    DEFAULT_FAVORITE_MIN_SCORE, DEFAULT_READY_POOL_MB,
};

/// Preferred processor for face inference. Persist adapter identity, never its position in a list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum InferenceDevice {
    /// Choose an available hardware accelerator, otherwise CPU.
    #[default]
    Auto,
    /// Do not request a GPU session.
    Cpu,
    /// A stable adapter key obtained from the runtime, not a driver display name.
    Gpu(String),
}

impl TryFrom<String> for InferenceDevice {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "auto" => Ok(Self::Auto),
            "cpu" => Ok(Self::Cpu),
            _ => value
                .strip_prefix("gpu:")
                .filter(|key| {
                    !key.is_empty() && key.len() <= 256 && key.bytes().all(|b| b.is_ascii_graphic())
                })
                .map(|key| Self::Gpu(key.to_owned()))
                .ok_or("inference_device must be auto, cpu, or gpu:<adapter-key> from Studio"),
        }
    }
}

impl From<InferenceDevice> for String {
    fn from(value: InferenceDevice) -> Self {
        match value {
            InferenceDevice::Auto => "auto".to_owned(),
            InferenceDevice::Cpu => "cpu".to_owned(),
            InferenceDevice::Gpu(key) => format!("gpu:{key}"),
        }
    }
}

/// `[runtime]` worker pool, inference device and in-memory `ReadyPool` settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RuntimeConfig {
    /// Download concurrency ceiling for the auto-balancer (`0` = automatic ceiling).
    pub download_ceiling: usize,
    /// Upload concurrency ceiling for the auto-balancer (`0` = automatic ceiling).
    pub upload_ceiling: usize,
    /// CPU screening worker limit (`0` = automatic based on core count).
    pub cpu_threads: usize,
    /// Shared by CLI sync and Studio face screening; omitted legacy values use Auto.
    pub inference_device: InferenceDevice,
    /// Byte budget (MiB) for screened, upload-ready items held in RAM (`0` = default 1024 MiB).
    pub ready_pool_mb: usize,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            download_ceiling: 0,
            upload_ceiling: 0,
            cpu_threads: 0,
            inference_device: InferenceDevice::Auto,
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
    /// Require a qualifying face and apply the optional aspect-ratio filter.
    #[default]
    #[serde(rename = "portrait")]
    Faces,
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
        matches!(self.mode, ScreeningMode::Faces)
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
///
/// Keep the established wire values for saved config, CLI, and machine-readable reports.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MetadataMode {
    /// Use Weibo post time and apply captions and qualifying favorites.
    #[default]
    #[serde(rename = "curate")]
    Weibo,
    /// Leave source camera time intact and skip automatic captions and favorites.
    #[serde(rename = "preserve")]
    Original,
}

impl MetadataMode {
    /// Whether to apply Weibo-derived photo metadata and repair older tracked items.
    #[must_use]
    pub const fn uses_weibo(self) -> bool {
        matches!(self, Self::Weibo)
    }

    /// Whether automatic favorites are permitted, independent of the global
    /// favorite preference or album-level opt-in.
    #[must_use]
    pub const fn allows_automatic_favorites(self, screening: &ScreeningConfig) -> bool {
        self.uses_weibo() && screening.uses_face_screening()
    }
}

/// `[metadata]` defaults preserve legacy behavior when omitted.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MetadataConfig {
    pub mode: MetadataMode,
}

/// `[safety]` consent to move displaced duplicates to Trash.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(from = "SafetyInput")]
pub struct SafetyConfig {
    pub trash_displaced_duplicates: bool,
}

// Earlier releases wrote this retired boolean even in default configurations.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SafetyInput {
    #[serde(rename = "check_remote_duplicates")]
    _legacy: bool,
    trash_displaced_duplicates: bool,
}

impl From<SafetyInput> for SafetyConfig {
    fn from(input: SafetyInput) -> Self {
        Self {
            trash_displaced_duplicates: input.trash_displaced_duplicates,
        }
    }
}

/// `[desktop]` persistent desktop app preferences stored in `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DesktopSettings {
    pub close_to_tray: bool,
    pub auto_sync_enabled: bool,
    pub auto_sync_times: Vec<String>,
    pub auto_sync_interval_hours: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_sync_interval_start: Option<String>,
    pub auto_trash_enabled: bool,
    pub auto_trash_times: Vec<String>,
    pub auto_trash_interval_hours: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_trash_interval_start: Option<String>,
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
            auto_sync_interval_start: None,
            auto_trash_enabled: false,
            auto_trash_times: Vec::new(),
            auto_trash_interval_hours: 0,
            auto_trash_interval_start: None,
            live_watch_enabled: false,
            live_watch_interval_minutes: DEFAULT_WATCH_INTERVAL_MINUTES,
        }
    }
}
