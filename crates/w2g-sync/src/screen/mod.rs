//! Two-stage media screening (GIF, aspect ratio, `YuNet` face detection, Live Photo muxing).

pub mod candidate;
pub mod live;

use w2g_core::logging::{log_debug, log_warn};
use w2g_media::face_filter::{FaceAnalysis, FacePolicy, FaceVerdict};

use crate::models::{ScreenOutcome, SyncStats};
pub use crate::ports::{FaceAnalyzer, MediaDownloader};

/// Record one rejection on `stats`.
pub fn increment_rejection_stat(stats: &mut SyncStats, outcome: ScreenOutcome) {
    match outcome {
        ScreenOutcome::Gif => stats.gif += 1,
        ScreenOutcome::InvalidRatio => stats.invalid_ratio += 1,
        ScreenOutcome::NoFace => stats.no_face += 1,
        ScreenOutcome::MultiFace => stats.multi_face += 1,
        ScreenOutcome::Duplicate => stats.duplicates += 1,
        ScreenOutcome::Failed => stats.failed += 1,
        ScreenOutcome::Matched | ScreenOutcome::Trashed => {}
    }
}

/// Outcome of the two-stage face/quality screen on one image buffer.
#[derive(Debug, Clone)]
pub struct ScreenResult {
    pub status: ScreenOutcome,
    pub photo_score: f64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub face_count: Option<u32>,
    pub face_confidence: Option<f64>,
    pub error: Option<String>,
    pub analysis: Option<FaceAnalysis>,
}

impl ScreenResult {
    /// Re-evaluate [`Self::photo_score`] at `(orig_w, orig_h)` using captured face telemetry.
    #[must_use]
    pub fn rescore_for_dimensions(&self, orig_w: u32, orig_h: u32) -> f64 {
        self.analysis
            .as_ref()
            .map_or(self.photo_score, |a| a.score_for_dimensions(orig_w, orig_h))
    }
}

fn build_screen_result(
    analysis: FaceAnalysis,
    filename: &str,
    stage: &str,
    dims: Option<(u32, u32)>,
) -> ScreenResult {
    let (status, error) = match analysis.verdict {
        FaceVerdict::Ok => (ScreenOutcome::Matched, None),
        FaceVerdict::NoFace => {
            log_debug(
                "screen",
                None,
                &[],
                &format!("Skipping {filename} ({stage}): no clear face."),
            );
            (ScreenOutcome::NoFace, None)
        }
        FaceVerdict::MultiFace => {
            log_debug(
                "screen",
                None,
                &[],
                &format!(
                    "Skipping {filename} ({stage}): multiple faces ({}).",
                    analysis.face_count
                ),
            );
            (ScreenOutcome::MultiFace, None)
        }
        FaceVerdict::DecodeError => {
            log_warn(
                "screen",
                None,
                &[],
                &format!("Image decode failed during {stage} for {filename}"),
            );
            (
                ScreenOutcome::Failed,
                Some(format!("Image decode failed during {stage}")),
            )
        }
    };

    ScreenResult {
        status,
        photo_score: analysis.photo_score,
        width: dims.map(|d| d.0),
        height: dims.map(|d| d.1),
        face_count: u32::try_from(analysis.face_count).ok(),
        face_confidence: Some(f64::from(analysis.face_confidence)),
        error,
        analysis: Some(analysis),
    }
}

/// Screen an already-decoded RGB8 pixel buffer; skip inference when no analyzer is configured.
#[must_use]
pub fn screen_rgb(
    rgb: &[u8],
    orig_w: u32,
    orig_h: u32,
    face_filter: Option<&dyn FaceAnalyzer>,
    policy: FacePolicy,
    filename: &str,
    stage: &str,
) -> ScreenResult {
    if let Some(face_filter) = face_filter {
        let analysis = face_filter.analyze_rgb(rgb, orig_w, orig_h, policy);
        build_screen_result(analysis, filename, stage, Some((orig_w, orig_h)))
    } else {
        ScreenResult {
            status: ScreenOutcome::Matched,
            photo_score: 0.0,
            width: Some(orig_w),
            height: Some(orig_h),
            face_count: None,
            face_confidence: None,
            error: None,
            analysis: None,
        }
    }
}
