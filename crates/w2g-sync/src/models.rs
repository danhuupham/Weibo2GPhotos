//! Sync pipeline domain models, screening outcomes, per-album filters, and run statistics.

use std::collections::HashMap;
use std::fmt;
use std::ops::AddAssign;
use std::str::FromStr;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use w2g_core::config::Settings;
use w2g_core::config_profiles::{
    FavoritesConfig, MetadataMode, PhashConfig, RuntimeConfig, ScreeningConfig,
};
use w2g_core::constants::{
    PHOTO_DUPLICATE, PHOTO_FAILED, PHOTO_GIF, PHOTO_INVALID_RATIO, PHOTO_MULTI_FACE, PHOTO_NO_FACE,
    PHOTO_TRASHED,
};
use w2g_core::datetime::ArchiveTimestamp;
use w2g_core::models::{NormalizedFaceBox, ParseStatusError, PhotoStatus, RunStatus};
use w2g_db::runs::{FinishSyncRunParams, UpdateSyncRunProgressParams};
use w2g_media::face_filter::FacePolicy;

/// Screening verdict produced for one candidate photo prior to upload commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenOutcome {
    Matched,
    NoFace,
    MultiFace,
    Duplicate,
    Trashed,
    InvalidRatio,
    Gif,
    Failed,
}

impl ScreenOutcome {
    /// Return the canonical string spelling for this screening outcome.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Matched => "matched",
            Self::NoFace => PHOTO_NO_FACE,
            Self::MultiFace => PHOTO_MULTI_FACE,
            Self::Duplicate => PHOTO_DUPLICATE,
            Self::Trashed => PHOTO_TRASHED,
            Self::InvalidRatio => PHOTO_INVALID_RATIO,
            Self::Gif => PHOTO_GIF,
            Self::Failed => PHOTO_FAILED,
        }
    }
}

impl fmt::Display for ScreenOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ScreenOutcome {
    type Err = ParseStatusError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "matched" => Ok(Self::Matched),
            PHOTO_NO_FACE => Ok(Self::NoFace),
            PHOTO_MULTI_FACE => Ok(Self::MultiFace),
            PHOTO_DUPLICATE => Ok(Self::Duplicate),
            PHOTO_TRASHED => Ok(Self::Trashed),
            PHOTO_INVALID_RATIO => Ok(Self::InvalidRatio),
            PHOTO_GIF => Ok(Self::Gif),
            PHOTO_FAILED => Ok(Self::Failed),
            other => Err(ParseStatusError(other.to_owned())),
        }
    }
}

impl TryFrom<ScreenOutcome> for PhotoStatus {
    type Error = ParseStatusError;

    fn try_from(value: ScreenOutcome) -> Result<Self, Self::Error> {
        match value {
            ScreenOutcome::Matched => Err(ParseStatusError(value.as_str().to_owned())),
            ScreenOutcome::NoFace => Ok(Self::NoFace),
            ScreenOutcome::MultiFace => Ok(Self::MultiFace),
            ScreenOutcome::Duplicate => Ok(Self::Duplicate),
            ScreenOutcome::Trashed => Ok(Self::Trashed),
            ScreenOutcome::InvalidRatio => Ok(Self::InvalidRatio),
            ScreenOutcome::Gif => Ok(Self::Gif),
            ScreenOutcome::Failed => Ok(Self::Failed),
        }
    }
}

/// Candidate photo to screen and download.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Candidate {
    pub uid: String,
    pub uid_rank: usize,
    pub post_id: String,
    pub created_at: Option<ArchiveTimestamp>,
    pub pic_idx: i32,
    pub total_pics: i32,
    pub large_url: String,
    pub preview_url: String,
    pub pid: String,
    pub live_video_url: Option<String>,
    pub post_ts: Option<f64>,
    pub attempts: i32,
    pub caption: Option<String>,
}

impl Candidate {
    /// Construct a single-photo candidate with required identifiers and original URL.
    #[must_use]
    pub fn new(
        post_id: impl Into<String>,
        pid: impl Into<String>,
        large_url: impl Into<String>,
    ) -> Self {
        Self {
            uid: String::new(),
            uid_rank: 0,
            post_id: post_id.into(),
            created_at: None,
            pic_idx: 1,
            total_pics: 1,
            large_url: large_url.into(),
            preview_url: String::new(),
            pid: pid.into(),
            live_video_url: None,
            post_ts: None,
            attempts: 0,
            caption: None,
        }
    }

    /// Set the owning Weibo UID and its priority rank within the album.
    #[must_use]
    pub fn with_uid(mut self, uid: impl Into<String>, uid_rank: usize) -> Self {
        self.uid = uid.into();
        self.uid_rank = uid_rank;
        self
    }

    /// Set the preview (`mw1024`) URL used for Stage 1 screening.
    #[must_use]
    pub fn with_preview_url(mut self, preview_url: impl Into<String>) -> Self {
        self.preview_url = preview_url.into();
        self
    }

    /// Set the 1-based picture index and total photo count within the post.
    #[must_use]
    pub const fn with_position(mut self, pic_idx: i32, total_pics: i32) -> Self {
        self.pic_idx = pic_idx;
        self.total_pics = total_pics;
        self
    }

    /// Attach the post timestamp, deriving `post_ts` when it has not been set explicitly.
    #[must_use]
    pub fn with_created_at(mut self, created_at: Option<ArchiveTimestamp>) -> Self {
        self.created_at = created_at;
        if self.post_ts.is_none() {
            self.post_ts = created_at.map(ArchiveTimestamp::timestamp_f64);
        }
        self
    }

    /// Override `post_ts` when `post_ts` is `Some`.
    #[must_use]
    pub const fn with_post_ts(mut self, post_ts: Option<f64>) -> Self {
        if post_ts.is_some() {
            self.post_ts = post_ts;
        }
        self
    }

    /// Attach an optional Live Photo companion clip URL.
    #[must_use]
    pub fn with_live_video_url(mut self, live_video_url: Option<String>) -> Self {
        self.live_video_url = live_video_url;
        self
    }

    /// Set the persisted retry attempt count for this candidate.
    #[must_use]
    pub const fn with_attempts(mut self, attempts: i32) -> Self {
        self.attempts = attempts;
        self
    }

    /// Attach an optional formatted caption to this candidate.
    #[must_use]
    pub fn with_caption(mut self, caption: Option<String>) -> Self {
        self.caption = caption;
        self
    }
}

/// An uploaded album photo displaced by a higher-quality duplicate.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplacedPhoto {
    pub uid: String,
    pub pid: String,
    pub dedup_key: String,
    pub media_key: String,
}

/// Retryability classification for a failed [`CandidateResult`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    #[default]
    Retryable,
    Permanent,
}

impl FailureKind {
    /// Return `true` when this failure should not be retried on subsequent sync runs.
    #[must_use]
    pub const fn is_permanent(self) -> bool {
        matches!(self, Self::Permanent)
    }
}

/// Result of processing and screening a photo candidate.
#[derive(Clone)]
pub struct CandidateResult {
    pub cand: Candidate,
    pub status: ScreenOutcome,
    pub filename: Option<String>,
    pub data: Option<Arc<[u8]>>,
    pub photo_score: f64,
    pub phash: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub face_count: Option<u32>,
    pub face_confidence: Option<f64>,
    pub face_box_norm: Option<NormalizedFaceBox>,
    pub screened: bool,
    pub live_embedded: bool,
    pub live_bytes: Option<u64>,
    pub final_bytes: Option<u64>,
    pub sha1: Option<Vec<u8>>,
    pub error: Option<String>,
    pub failure_kind: FailureKind,
    pub displaced: Vec<DisplacedPhoto>,
    pub warned: bool,
}

impl fmt::Debug for CandidateResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CandidateResult")
            .field("cand", &self.cand)
            .field("status", &self.status)
            .field("filename", &self.filename)
            .field("photo_score", &self.photo_score)
            .field("phash", &self.phash)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("face_count", &self.face_count)
            .field("face_confidence", &self.face_confidence)
            .field("screened", &self.screened)
            .field("live_embedded", &self.live_embedded)
            .field("live_bytes", &self.live_bytes)
            .field("final_bytes", &self.final_bytes)
            .field("error", &self.error)
            .field("failure_kind", &self.failure_kind)
            .field("displaced", &self.displaced)
            .field("warned", &self.warned)
            .finish_non_exhaustive()
    }
}

impl CandidateResult {
    /// Construct a `CandidateResult` with sensible defaults for optional fields.
    #[must_use]
    pub fn new(cand: Candidate, status: ScreenOutcome) -> Self {
        Self {
            cand,
            status,
            filename: None,
            data: None,
            photo_score: 0.0,
            phash: None,
            width: None,
            height: None,
            face_count: None,
            face_confidence: None,
            face_box_norm: None,
            screened: false,
            live_embedded: false,
            live_bytes: None,
            final_bytes: None,
            sha1: None,
            error: None,
            failure_kind: FailureKind::Retryable,
            displaced: Vec::new(),
            warned: false,
        }
    }
}

/// One album's resolved screening and metadata policy bundle.
///
/// Share the run's pHash map and keep the full account list out of each album.
#[derive(Debug, Clone, PartialEq)]
pub struct AlbumFilters {
    pub screening: ScreeningConfig,
    pub favorites: FavoritesConfig,
    pub metadata_mode: MetadataMode,
    pub phash: Arc<PhashConfig>,
    pub photos_per_batch: usize,
    pub pipeline_depth: usize,
    pub runtime: RuntimeConfig,
    pub wall_page_delay: f64,
}

impl AlbumFilters {
    fn resolved_sections(
        settings: &Settings,
        album_name: Option<&str>,
    ) -> (ScreeningConfig, FavoritesConfig) {
        let (mut screening, mut favorites) =
            (settings.screening.clone(), settings.favorites.clone());
        if let Some(cfg) = album_name.and_then(|name| settings.album_configs.get(name)) {
            cfg.overrides.apply_to(&mut screening, &mut favorites);
        }
        if !settings
            .metadata_mode
            .allows_automatic_favorites(&screening)
        {
            favorites.best_photos = false;
        }
        (screening, favorites)
    }

    /// Resolved favorites for one album, copying only the small section (startup metadata).
    #[must_use]
    pub(crate) fn favorites_for_album(settings: &Settings, album_name: &str) -> FavoritesConfig {
        Self::resolved_sections(settings, Some(album_name)).1
    }

    fn from_sections(
        settings: &Settings,
        screening: ScreeningConfig,
        favorites: FavoritesConfig,
        phash: Arc<PhashConfig>,
    ) -> Self {
        Self {
            screening,
            favorites,
            metadata_mode: settings.metadata_mode,
            phash,
            photos_per_batch: settings.photos_per_batch,
            pipeline_depth: settings.pipeline_depth,
            runtime: settings.runtime.clone(),
            wall_page_delay: settings.discovery.wall_page_delay,
        }
    }

    /// Resolve the run defaults, including the pHash config shared by all albums.
    #[must_use]
    pub fn from_settings(settings: &Settings) -> Self {
        let (screening, favorites) = Self::resolved_sections(settings, None);
        Self::from_sections(
            settings,
            screening,
            favorites,
            Arc::new(settings.phash.clone()),
        )
    }

    /// Build one album's filters: global small sections plus its `AlbumOverrides`, sharing `phash`.
    #[must_use]
    pub fn for_album(settings: &Settings, album_name: &str, phash: Arc<PhashConfig>) -> Self {
        let (screening, favorites) = Self::resolved_sections(settings, Some(album_name));
        Self::from_sections(settings, screening, favorites, phash)
    }

    /// Resolved face thresholds for the shared detector, applied per analysis.
    #[must_use]
    pub fn face_policy(&self) -> FacePolicy {
        FacePolicy::from(&self.screening)
    }
}

/// Per-album overrides derived from `config.toml`.
#[derive(Debug, Clone, Default)]
pub struct AlbumProfileFilters {
    pub album_filters: HashMap<String, AlbumFilters>,
}

/// Statistics tracking crawl, screening, and upload metrics.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncStats {
    pub posts_checked: u64,
    pub candidates: u64,
    pub matched: u64,
    pub uploaded: u64,
    pub no_face: u64,
    pub multi_face: u64,
    pub duplicates: u64,
    pub invalid_ratio: u64,
    pub gif: u64,
    pub failed: u64,
    pub batches_synced: u64,
    pub wall_pages: u64,
    pub bytes_downloaded: u64,
}

struct DbRunCounts {
    batches_synced: i64,
    wall_pages: i64,
    photos_discovered: i64,
    photos_matched: i64,
    photos_uploaded: i64,
    photos_rejected: i64,
    photos_failed: i64,
    bytes_downloaded: i64,
}

impl SyncStats {
    /// Merge counts from another stats instance into this one.
    pub fn merge(&mut self, other: &Self) {
        *self += other;
    }

    /// Return the total number of candidates rejected across all screening filters.
    #[must_use]
    pub const fn rejected(&self) -> u64 {
        self.no_face + self.multi_face + self.duplicates + self.invalid_ratio + self.gif
    }

    const fn db_run_counts(&self) -> DbRunCounts {
        DbRunCounts {
            batches_synced: self.batches_synced as i64,
            wall_pages: self.wall_pages as i64,
            photos_discovered: self.candidates as i64,
            photos_matched: self.matched as i64,
            photos_uploaded: self.uploaded as i64,
            photos_rejected: self.rejected() as i64,
            photos_failed: self.failed as i64,
            bytes_downloaded: self.bytes_downloaded as i64,
        }
    }

    /// Project these counters into a [`UpdateSyncRunProgressParams`] row update.
    #[must_use]
    pub(crate) const fn to_progress_params(
        &self,
        run_id: i64,
        duration_sec: f64,
    ) -> UpdateSyncRunProgressParams {
        let counts = self.db_run_counts();
        UpdateSyncRunProgressParams {
            run_id,
            duration_sec,
            batches_synced: counts.batches_synced,
            wall_pages: counts.wall_pages,
            photos_discovered: counts.photos_discovered,
            photos_matched: counts.photos_matched,
            photos_uploaded: counts.photos_uploaded,
            photos_rejected: counts.photos_rejected,
            photos_failed: counts.photos_failed,
            bytes_downloaded: counts.bytes_downloaded,
        }
    }

    /// Project these counters into a [`FinishSyncRunParams`] final run record.
    #[must_use]
    pub(crate) fn to_finish_params(
        &self,
        run_id: i64,
        status: RunStatus,
        duration_sec: Option<f64>,
        error_message: Option<String>,
    ) -> FinishSyncRunParams {
        let counts = self.db_run_counts();
        FinishSyncRunParams {
            run_id,
            status,
            duration_sec,
            batches_synced: counts.batches_synced,
            photos_matched: counts.photos_matched,
            photos_uploaded: counts.photos_uploaded,
            photos_rejected: counts.photos_rejected,
            photos_failed: counts.photos_failed,
            wall_pages: counts.wall_pages,
            photos_discovered: counts.photos_discovered,
            bytes_downloaded: counts.bytes_downloaded,
            error_message,
        }
    }
}

impl AddAssign<&Self> for SyncStats {
    fn add_assign(&mut self, rhs: &Self) {
        self.posts_checked += rhs.posts_checked;
        self.candidates += rhs.candidates;
        self.matched += rhs.matched;
        self.uploaded += rhs.uploaded;
        self.no_face += rhs.no_face;
        self.multi_face += rhs.multi_face;
        self.duplicates += rhs.duplicates;
        self.invalid_ratio += rhs.invalid_ratio;
        self.gif += rhs.gif;
        self.failed += rhs.failed;
        self.batches_synced += rhs.batches_synced;
        self.wall_pages += rhs.wall_pages;
        self.bytes_downloaded += rhs.bytes_downloaded;
    }
}

impl AddAssign for SyncStats {
    fn add_assign(&mut self, rhs: Self) {
        *self += &rhs;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use w2g_core::config_profiles::{AlbumConfig, AlbumOverrides, ScreeningMode};

    use super::*;
    use crate::sync_run::build_run_filters;

    #[test]
    fn automatic_favorites_require_faces_and_weibo_after_album_overrides() {
        for mode in [ScreeningMode::Faces, ScreeningMode::AllPhotos] {
            for metadata in [MetadataMode::Weibo, MetadataMode::Original] {
                let eligible = mode == ScreeningMode::Faces && metadata == MetadataMode::Weibo;
                for default in [true, false] {
                    let mut settings = Settings::default();
                    settings.screening.mode = mode;
                    settings.metadata_mode = metadata;
                    settings.favorites.best_photos = default;
                    settings.favorites.min_score = 72.0;
                    for (name, favorite) in [("opt in", true), ("opt out", false)] {
                        settings.album_configs.insert(
                            name.to_owned(),
                            AlbumConfig {
                                overrides: AlbumOverrides {
                                    favorite_best_photos: Some(favorite),
                                    ..Default::default()
                                },
                            },
                        );
                    }

                    let resolved = AlbumFilters::from_settings(&settings);
                    assert_eq!(resolved.favorites.best_photos, eligible && default);
                    assert_eq!(resolved.favorites.min_score, 72.0);
                    let phash = Arc::clone(&resolved.phash);
                    for (name, preference) in [
                        ("no override", default),
                        ("opt in", true),
                        ("opt out", false),
                    ] {
                        // The actual per-album runtime resolver and startup
                        // metadata resolver both gate after applying overrides.
                        let favorites =
                            AlbumFilters::for_album(&settings, name, Arc::clone(&phash)).favorites;
                        assert_eq!(favorites.best_photos, eligible && preference);
                        assert_eq!(favorites.min_score, 72.0);
                        assert_eq!(
                            AlbumFilters::favorites_for_album(&settings, name),
                            favorites
                        );
                    }
                    assert_eq!(settings.favorites.best_photos, default);
                    assert_eq!(settings.favorites.min_score, 72.0);
                }
            }
        }
    }

    #[test]
    fn per_album_storage_is_small_sections_sharing_one_phash() {
        // Structural bound: a bundle is far smaller than a whole `Settings`
        // (which carries the album list, secrets, and search/trash maps), so
        // N albums cost N small bundles plus one shared pHash config.
        assert!(size_of::<AlbumFilters>() < size_of::<Settings>());

        let albums: Vec<(String, Vec<String>)> = (0..8)
            .map(|i| (format!("Album {i}"), vec![format!("uid-{i}")]))
            .collect();
        let mut settings = Settings::with_defaults(albums, PathBuf::from("state.sqlite3"));
        settings.phash.same_uid_overrides = BTreeMap::from([("uid-1".to_owned(), 6)]);
        let group_overrides = AlbumOverrides {
            solo_only: Some(false),
            favorite_min_score: Some(42.0),
            ..AlbumOverrides::default()
        };
        settings.album_configs.insert(
            "Album 1".to_owned(),
            AlbumConfig {
                overrides: group_overrides,
            },
        );

        let (default, profile) = build_run_filters(&settings);
        assert_eq!(profile.album_filters.len(), 8);
        for filters in profile.album_filters.values() {
            assert!(Arc::ptr_eq(&filters.phash, &default.phash));
        }
        // Overrides land only in the owning album's small sections.
        let group = &profile.album_filters["Album 1"];
        assert!(!group.face_policy().solo_only);
        assert_eq!(group.favorites.min_score, 42.0);
        let plain = &profile.album_filters["Album 0"];
        assert!(plain.face_policy().solo_only);
        assert_eq!(plain.favorites, default.favorites);
        // Startup-metadata resolver resolves the same small section without cloning `Settings`.
        assert_eq!(
            AlbumFilters::favorites_for_album(&settings, "Album 1").min_score,
            42.0
        );
        assert_eq!(
            AlbumFilters::favorites_for_album(&settings, "Album 0"),
            settings.favorites
        );
    }
}
