use serde::{Deserialize, Deserializer, Serialize};

use super::{FavoritesConfig, ScreeningConfig};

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
