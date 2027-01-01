//! Clear-face, solo-subject, and monochrome screening gate backed by `YuNet` ONNX inference.
//!
//! Key items: `ClearFaceFilter`, `FaceVerdict`, `FaceAnalysis`.

use std::borrow::Cow;
use std::io::Write;
use std::path::Path;

use w2g_core::config_profiles::{InferenceDevice, ScreeningConfig};
use w2g_core::logging::{LogFieldValue, log_warn};
use w2g_core::models::NormalizedFaceBox;

use crate::image_ops::resize_inter_area_u8;
use crate::photo_scorer::compute_photo_score;

mod strips;
pub use strips::is_long_vertical;

pub use crate::yunet::{
    FaceFilterError, FaceRow, OrtYunetDetector, YUNET_DEFAULT_REL_PATH, YUNET_MIN_BYTES,
    YUNET_NMS_THRESHOLD, YUNET_ONNX_MAGIC, YUNET_SHA256, YUNET_TOP_K, YUNET_URL, YunetBackend,
    YunetDetector, box_iou, decode_yunet_outputs, ensure_yunet_model_with, has_expected_hash,
    has_onnx_magic, verify_yunet_model,
};

pub const INFERENCE_MAX_DIM: usize = 1024;
pub const SECOND_PASS_DIM: usize = 512;
pub const FALLBACK_SQUARE_DIM: usize = 320;
pub const FALLBACK_ANGLES_DEG: [f32; 3] = [0.0, -90.0, 90.0];
pub const FACE_SIZE_GRACE_SCORE: f32 = 0.90;
pub const SIZE_GRACE: f32 = 0.8;
pub const IOU_DEDUP_THRESHOLD: f32 = 0.3;
pub const MIN_MULTI_FACE_COUNT: usize = 2;
pub const RAW_DIAGNOSTIC_SCORE_THRESHOLD: f32 = 0.30;
pub const MONOCHROME_STD_THRESHOLD: f64 = 10.0;
pub const MONOCHROME_SATURATION_THRESHOLD: f64 = 20.0;
pub const MIN_PHOTO_SCORE_DIM: u32 = 960;

/// Verdict of face detection and solo-subject filtering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaceVerdict {
    Ok,
    NoFace,
    MultiFace,
    DecodeError,
}

/// Detailed face detection and aesthetic photo evaluation result.
#[derive(Debug, Clone, PartialEq)]
pub struct FaceAnalysis {
    pub verdict: FaceVerdict,
    pub photo_score: f64,
    pub face_count: usize,
    pub face_confidence: f32,
    pub best_box_norm: Option<NormalizedFaceBox>,
    pub is_monochrome: bool,
}

impl Default for FaceAnalysis {
    fn default() -> Self {
        Self {
            verdict: FaceVerdict::NoFace,
            photo_score: 0.0,
            face_count: 0,
            face_confidence: 0.0,
            best_box_norm: None,
            is_monochrome: false,
        }
    }
}

impl FaceAnalysis {
    /// Re-evaluate [`Self::photo_score`] at full-resolution `(orig_w, orig_h)` using the normalized
    /// primary face bounding box and monochrome flag captured during preview screening.
    #[must_use]
    pub fn score_for_dimensions(&self, orig_w: u32, orig_h: u32) -> f64 {
        if self.verdict != FaceVerdict::Ok {
            return 0.0;
        }
        if let Some((nx, ny, nw, nh)) = self.best_box_norm {
            if orig_w.max(orig_h) < MIN_PHOTO_SCORE_DIM || self.is_monochrome {
                return 0.0;
            }
            let fw = f64::from(orig_w);
            let fh = f64::from(orig_h);
            return compute_photo_score(Some((nx * fw, ny * fh, nw * fw, nh * fh)), orig_w, orig_h);
        }
        self.photo_score
    }
}

/// Resize a 3-channel `u8` buffer so its long edge is at most `max_dim`, using `INTER_AREA`.
///
/// # Panics
/// Panics if `w.max(h) > max_dim` and `rgb.len()` does not match `w * h * 3` (or `w * h * 3`
/// overflows `usize`).
#[must_use]
pub fn resize_to_max_dim_rgb(
    rgb: &[u8],
    w: usize,
    h: usize,
    max_dim: usize,
) -> (Cow<'_, [u8]>, usize, usize) {
    let long_edge = w.max(h);
    if long_edge <= max_dim {
        return (Cow::Borrowed(rgb), w, h);
    }
    let ratio = max_dim as f64 / long_edge as f64;
    let new_w = ((w as f64 * ratio) as usize).max(1);
    let new_h = ((h as f64 * ratio) as usize).max(1);
    let resized = resize_inter_area_u8(rgb, w, h, new_w, new_h, 3);
    (Cow::Owned(resized), new_w, new_h)
}

/// Render a 3-channel RGB buffer rotated clockwise by `angle_deg` into a `canvas_dim` square
/// padded with neutral gray (`128`), writing into `canvas` and returning `scale`.
fn render_rotated_square_into(
    rgb: &[u8],
    w: usize,
    h: usize,
    canvas_dim: usize,
    angle_deg: f32,
    canvas: &mut [u8],
) -> f32 {
    canvas.fill(128);
    let Some(src_len) = w.checked_mul(h).and_then(|px| px.checked_mul(3)) else {
        return 1.0;
    };
    let Some(dst_len) = canvas_dim
        .checked_mul(canvas_dim)
        .and_then(|px| px.checked_mul(3))
    else {
        return 1.0;
    };
    if w == 0 || h == 0 || canvas_dim == 0 || rgb.len() < src_len || canvas.len() < dst_len {
        return 1.0;
    }
    let scale = (canvas_dim as f32 / (w as f32).hypot(h as f32)).min(1.0);
    let inv_scale = 1.0 / scale;
    let (sin_a, cos_a) = angle_deg.to_radians().sin_cos();
    let scaled_cos = cos_a * inv_scale;
    let scaled_sin = sin_a * inv_scale;
    let half_c = canvas_dim as f32 * 0.5;
    let half_w = w as f32 * 0.5 - 0.5;
    let half_h = h as f32 * 0.5 - 0.5;
    let max_x = (w - 1) as f32;
    let max_y = (h - 1) as f32;

    for dy in 0..canvas_dim {
        let oy = (dy as f32 + 0.5) - half_c;
        let row_origin_x = oy * scaled_sin + half_w;
        let row_origin_y = oy * scaled_cos + half_h;
        let row_out = dy * canvas_dim * 3;
        for dx in 0..canvas_dim {
            let ox = (dx as f32 + 0.5) - half_c;
            let sx = ox * scaled_cos + row_origin_x;
            let sy = -ox * scaled_sin + row_origin_y;
            if sx < 0.0 || sy < 0.0 || sx > max_x || sy > max_y {
                continue;
            }
            let x0 = sx.floor() as usize;
            let y0 = sy.floor() as usize;
            let x1 = (x0 + 1).min(w - 1);
            let y1 = (y0 + 1).min(h - 1);
            let fx = sx - x0 as f32;
            let fy = sy - y0 as f32;

            let i00 = (y0 * w + x0) * 3;
            let i10 = (y0 * w + x1) * 3;
            let i01 = (y1 * w + x0) * 3;
            let i11 = (y1 * w + x1) * 3;
            let w00 = (1.0 - fx) * (1.0 - fy);
            let w10 = fx * (1.0 - fy);
            let w01 = (1.0 - fx) * fy;
            let w11 = fx * fy;

            let dst = row_out + dx * 3;
            for ch in 0..3 {
                let val = f32::from(rgb[i00 + ch]) * w00
                    + f32::from(rgb[i10 + ch]) * w10
                    + f32::from(rgb[i01 + ch]) * w01
                    + f32::from(rgb[i11 + ch]) * w11;
                canvas[dst + ch] = val.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    scale
}

/// Render a 3-channel RGB buffer rotated clockwise by `angle_deg` into a `canvas_dim` square
/// padded with neutral gray (`128`), returning `(canvas_rgb, scale)`.
#[must_use]
pub fn render_rotated_square_rgb(
    rgb: &[u8],
    w: usize,
    h: usize,
    canvas_dim: usize,
    angle_deg: f32,
) -> (Vec<u8>, f32) {
    let Some(dst_len) = canvas_dim
        .checked_mul(canvas_dim)
        .and_then(|px| px.checked_mul(3))
    else {
        return (Vec::new(), 1.0);
    };
    let mut canvas = vec![128_u8; dst_len];
    let scale = render_rotated_square_into(rgb, w, h, canvas_dim, angle_deg, &mut canvas);
    (canvas, scale)
}

/// Map a `FaceRow` detected on a `canvas_dim` rotated square back into the source `(w, h)` frame.
#[must_use]
pub fn unrotate_face_row(
    face: FaceRow,
    w: usize,
    h: usize,
    canvas_dim: usize,
    scale: f32,
    angle_deg: f32,
) -> FaceRow {
    if !scale.is_finite() || scale <= 0.0 {
        return face;
    }
    let inv_scale = 1.0 / scale;
    let (sin_a, cos_a) = angle_deg.to_radians().sin_cos();
    let scaled_cos = cos_a * inv_scale;
    let scaled_sin = sin_a * inv_scale;
    let half_c = canvas_dim as f32 * 0.5;
    let half_w = w as f32 * 0.5;
    let half_h = h as f32 * 0.5;
    let unrotate_pt = |px: f32, py: f32| -> (f32, f32) {
        let ox = px - half_c;
        let oy = py - half_c;
        (
            ox * scaled_cos + oy * scaled_sin + half_w,
            -ox * scaled_sin + oy * scaled_cos + half_h,
        )
    };
    let (cx, cy) = unrotate_pt(face.x + face.w * 0.5, face.y + face.h * 0.5);
    let (bw, bh) = if cos_a.abs() < 0.5 {
        (face.h * inv_scale, face.w * inv_scale)
    } else {
        (face.w * inv_scale, face.h * inv_scale)
    };
    let right_eye = unrotate_pt(face.re_x, face.re_y);
    let left_eye = unrotate_pt(face.le_x, face.le_y);
    let nose = unrotate_pt(face.nose_x, face.nose_y);
    let right_mouth = unrotate_pt(face.rm_x, face.rm_y);
    let left_mouth = unrotate_pt(face.lm_x, face.lm_y);
    FaceRow {
        x: cx - bw * 0.5,
        y: cy - bh * 0.5,
        w: bw,
        h: bh,
        re_x: right_eye.0,
        re_y: right_eye.1,
        le_x: left_eye.0,
        le_y: left_eye.1,
        nose_x: nose.0,
        nose_y: nose.1,
        rm_x: right_mouth.0,
        rm_y: right_mouth.1,
        lm_x: left_mouth.0,
        lm_y: left_mouth.1,
        score: face.score,
    }
}

/// Small per-analysis face policy: the shared detector's thresholds for one album.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FacePolicy {
    pub face_confidence_threshold: f32,
    pub min_face_ratio: f64,
    pub solo_only: bool,
    pub multi_face_confidence_threshold: f32,
}

impl FacePolicy {
    /// Build a policy from the four resolved screening thresholds.
    #[must_use]
    pub const fn new(
        face_confidence_threshold: f32,
        min_face_ratio: f64,
        solo_only: bool,
        multi_face_confidence_threshold: f32,
    ) -> Self {
        Self {
            face_confidence_threshold,
            min_face_ratio,
            solo_only,
            multi_face_confidence_threshold,
        }
    }
}

impl From<&ScreeningConfig> for FacePolicy {
    fn from(screening: &ScreeningConfig) -> Self {
        Self::new(
            screening.face_confidence_threshold as f32,
            screening.min_face_ratio,
            screening.solo_only,
            screening.multi_face_confidence_threshold as f32,
        )
    }
}

impl Default for FacePolicy {
    fn default() -> Self {
        Self::from(&ScreeningConfig::default())
    }
}

/// Clear-face and solo-subject filter with multi-pass `YuNet` detection and aesthetic scoring.
pub struct ClearFaceFilter<D: YunetDetector = OrtYunetDetector> {
    pub face_confidence_threshold: f32,
    pub min_face_ratio: f64,
    pub solo_only: bool,
    pub multi_face_confidence_threshold: f32,
    detector: D,
}

impl<D: YunetDetector> std::fmt::Debug for ClearFaceFilter<D> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClearFaceFilter")
            .field("face_confidence_threshold", &self.face_confidence_threshold)
            .field("min_face_ratio", &self.min_face_ratio)
            .field("solo_only", &self.solo_only)
            .field(
                "multi_face_confidence_threshold",
                &self.multi_face_confidence_threshold,
            )
            .finish_non_exhaustive()
    }
}

impl ClearFaceFilter<OrtYunetDetector> {
    /// Report the configured session backend, including a switch to CPU after a device failure.
    #[must_use]
    pub fn backend(&self) -> YunetBackend {
        self.detector.backend()
    }

    /// Build a `ClearFaceFilter` backed by ONNX Runtime with a processor preference and CPU fallback,
    /// invoking `download` if `model_path` is missing.
    ///
    /// # Errors
    /// Returns [`FaceFilterError`] if downloading, verifying, or loading the model fails.
    pub fn with_model_path_and_downloader<F>(
        model_path: &Path,
        preference: &InferenceDevice,
        face_confidence_threshold: f32,
        min_face_ratio: f64,
        solo_only: bool,
        multi_face_confidence_threshold: f32,
        download: F,
    ) -> Result<Self, FaceFilterError>
    where
        F: FnOnce(&str, &mut dyn Write) -> Result<(), FaceFilterError>,
    {
        let detector =
            OrtYunetDetector::from_path_with_downloader(model_path, preference, download)?;
        Ok(Self::with_detector(
            detector,
            face_confidence_threshold,
            min_face_ratio,
            solo_only,
            multi_face_confidence_threshold,
        ))
    }
}

type BoxXywh = (f32, f32, f32, f32);

struct DedupFacesResult {
    clear_faces: Vec<BoxXywh>,
    high_confidence_faces: Vec<BoxXywh>,
    best_face_confidence: f32,
    best_box: Option<BoxXywh>,
}

impl<D: YunetDetector> ClearFaceFilter<D> {
    /// Snapshot of the real detector session, not its configured preference.
    #[must_use]
    pub fn session_device(&self) -> Option<String> {
        self.detector.session_device()
    }

    /// Build a `ClearFaceFilter` with a custom `YunetDetector` backend.
    #[must_use]
    pub const fn with_detector(
        detector: D,
        face_confidence_threshold: f32,
        min_face_ratio: f64,
        solo_only: bool,
        multi_face_confidence_threshold: f32,
    ) -> Self {
        Self {
            face_confidence_threshold,
            min_face_ratio,
            solo_only,
            multi_face_confidence_threshold,
            detector,
        }
    }

    /// The default policy stored with this filter.
    #[must_use]
    pub const fn policy(&self) -> FacePolicy {
        FacePolicy::new(
            self.face_confidence_threshold,
            self.min_face_ratio,
            self.solo_only,
            self.multi_face_confidence_threshold,
        )
    }

    /// Keep raw face rows that clear confidence and relative size (with 0.90 grace) gates.
    #[must_use]
    pub fn passing_rows(&self, faces: &[FaceRow], effective_min_size: f32) -> Vec<FaceRow> {
        self.passing_rows_with_policy(faces, effective_min_size, self.policy())
    }

    /// [`Self::passing_rows`] under an explicit per-analysis `policy`.
    #[must_use]
    pub fn passing_rows_with_policy(
        &self,
        faces: &[FaceRow],
        effective_min_size: f32,
        policy: FacePolicy,
    ) -> Vec<FaceRow> {
        let mut rows = Vec::new();
        for &face in faces {
            if face.score < policy.face_confidence_threshold {
                continue;
            }
            let face_size = face.w.max(face.h);
            let req_size = if face.score >= FACE_SIZE_GRACE_SCORE {
                effective_min_size * SIZE_GRACE
            } else {
                effective_min_size
            };
            if face_size < req_size {
                continue;
            }
            rows.push(face);
        }
        rows
    }

    const fn decode_threshold(policy: FacePolicy) -> f32 {
        policy
            .face_confidence_threshold
            .min(RAW_DIAGNOSTIC_SCORE_THRESHOLD)
    }

    fn detect_fallback_passes(
        &self,
        policy: FacePolicy,
        src_rgb: &[u8],
        src_dims: (usize, usize),
        preview_scale: f32,
        effective_min_size: f32,
        best_raw_score: &mut f32,
    ) -> Result<Vec<FaceRow>, FaceFilterError> {
        let (src_w, src_h) = src_dims;
        let decode_threshold = Self::decode_threshold(policy);
        let mut canvas = vec![128_u8; FALLBACK_SQUARE_DIM * FALLBACK_SQUARE_DIM * 3];
        for angle in FALLBACK_ANGLES_DEG {
            let canvas_scale = render_rotated_square_into(
                src_rgb,
                src_w,
                src_h,
                FALLBACK_SQUARE_DIM,
                angle,
                &mut canvas,
            );
            let raw = self.detector.detect_rgb(
                &canvas,
                FALLBACK_SQUARE_DIM,
                FALLBACK_SQUARE_DIM,
                decode_threshold,
            )?;
            if raw.is_empty() {
                continue;
            }
            let mapped: Vec<FaceRow> = raw
                .into_iter()
                .map(|f| {
                    let unrotated = unrotate_face_row(
                        f,
                        src_w,
                        src_h,
                        FALLBACK_SQUARE_DIM,
                        canvas_scale,
                        angle,
                    );
                    if (preview_scale - 1.0).abs() > f32::EPSILON {
                        unrotated.scaled(preview_scale)
                    } else {
                        unrotated
                    }
                })
                .collect();
            *best_raw_score = mapped
                .iter()
                .fold(*best_raw_score, |acc, f| acc.max(f.score));
            let passing = self.passing_rows_with_policy(&mapped, effective_min_size, policy);
            if !passing.is_empty() {
                return Ok(passing);
            }
        }
        Ok(Vec::new())
    }

    fn detect_with_second_pass(
        &self,
        policy: FacePolicy,
        rgb: &[u8],
        w: usize,
        h: usize,
        effective_min_size: f32,
    ) -> Result<(Vec<FaceRow>, f32), FaceFilterError> {
        let decode_threshold = Self::decode_threshold(policy);
        let first = self.detector.detect_rgb(rgb, w, h, decode_threshold)?;
        let mut best_raw_score = first.iter().fold(0.0_f32, |acc, f| acc.max(f.score));
        let rows = self.passing_rows_with_policy(&first, effective_min_size, policy);
        if !rows.is_empty() {
            return Ok((rows, best_raw_score));
        }
        let fallback_rows = if w.max(h) > SECOND_PASS_DIM {
            let (small, sw, sh) = resize_to_max_dim_rgb(rgb, w, h, SECOND_PASS_DIM);
            let second = self.detector.detect_rgb(&small, sw, sh, decode_threshold)?;
            let preview_scale = w.max(h) as f32 / sw.max(sh) as f32;
            let scaled: Vec<FaceRow> = second
                .into_iter()
                .map(|f| f.scaled(preview_scale))
                .collect();
            best_raw_score = scaled
                .iter()
                .fold(best_raw_score, |acc, f| acc.max(f.score));
            let second_rows = self.passing_rows_with_policy(&scaled, effective_min_size, policy);
            if !second_rows.is_empty() {
                return Ok((second_rows, best_raw_score));
            }
            self.detect_fallback_passes(
                policy,
                &small,
                (sw, sh),
                preview_scale,
                effective_min_size,
                &mut best_raw_score,
            )?
        } else {
            self.detect_fallback_passes(
                policy,
                rgb,
                (w, h),
                1.0,
                effective_min_size,
                &mut best_raw_score,
            )?
        };
        Ok((fallback_rows, best_raw_score))
    }

    fn dedup_faces(policy: FacePolicy, rows: &[FaceRow]) -> DedupFacesResult {
        let mut clear_faces: Vec<BoxXywh> = Vec::new();
        let mut high_confidence_faces: Vec<BoxXywh> = Vec::new();
        let mut best_face_confidence = 0.0_f32;
        let mut best_box = None;

        for &face in rows {
            let b = face.box_xywh();
            if !clear_faces
                .iter()
                .any(|&existing| box_iou(b, existing) > IOU_DEDUP_THRESHOLD)
            {
                clear_faces.push(b);
                if face.score > best_face_confidence {
                    best_face_confidence = face.score;
                    best_box = Some(b);
                }
            }
            if face.score >= policy.multi_face_confidence_threshold
                && !high_confidence_faces
                    .iter()
                    .any(|&existing| box_iou(b, existing) > IOU_DEDUP_THRESHOLD)
            {
                high_confidence_faces.push(b);
            }
        }
        DedupFacesResult {
            clear_faces,
            high_confidence_faces,
            best_face_confidence,
            best_box,
        }
    }

    fn score_primary_face(
        w: usize,
        h: usize,
        orig_w: u32,
        orig_h: u32,
        best_box: Option<BoxXywh>,
    ) -> f64 {
        if orig_w.max(orig_h) < MIN_PHOTO_SCORE_DIM {
            return 0.0;
        }
        let orig_box = best_box.map(|b| {
            if orig_w.max(orig_h) > INFERENCE_MAX_DIM as u32 {
                let scale_up = f64::from(orig_w.max(orig_h)) / w.max(h) as f64;
                (
                    f64::from(b.0) * scale_up,
                    f64::from(b.1) * scale_up,
                    f64::from(b.2) * scale_up,
                    f64::from(b.3) * scale_up,
                )
            } else {
                (
                    f64::from(b.0),
                    f64::from(b.1),
                    f64::from(b.2),
                    f64::from(b.3),
                )
            }
        });
        compute_photo_score(orig_box, orig_w, orig_h)
    }

    fn finish_analysis(
        policy: FacePolicy,
        frame: &[u8],
        (w, h): (usize, usize),
        (orig_w, orig_h): (u32, u32),
        detections: Result<(Vec<FaceRow>, f32), FaceFilterError>,
    ) -> FaceAnalysis {
        let (rows, best_raw_score) = match detections {
            Ok(result) => result,
            Err(err) => {
                log_warn(
                    "media.face_filter",
                    Some("second_pass_detect_failed"),
                    &[("error", LogFieldValue::from(err.to_string()))],
                    &format!("Face detection did not finish: {err}"),
                );
                return FaceAnalysis {
                    verdict: FaceVerdict::DecodeError,
                    ..Default::default()
                };
            }
        };
        if rows.is_empty() {
            return FaceAnalysis {
                verdict: FaceVerdict::NoFace,
                face_confidence: best_raw_score,
                ..Default::default()
            };
        }
        let dedup = Self::dedup_faces(policy, &rows);
        let best_box_norm = dedup.best_box.map(|b| {
            let fw = w as f64;
            let fh = h as f64;
            (
                f64::from(b.0) / fw,
                f64::from(b.1) / fh,
                f64::from(b.2) / fw,
                f64::from(b.3) / fh,
            )
        });
        if policy.solo_only && dedup.high_confidence_faces.len() >= MIN_MULTI_FACE_COUNT {
            return FaceAnalysis {
                verdict: FaceVerdict::MultiFace,
                face_count: dedup.clear_faces.len(),
                face_confidence: dedup.best_face_confidence,
                best_box_norm,
                ..Default::default()
            };
        }
        // Color and composition describe the whole photo, not an individual
        // face tile. Use the same bounded color sample as ordinary screening.
        let (sample, sw, sh) = resize_to_max_dim_rgb(frame, w, h, INFERENCE_MAX_DIM);
        let is_monochrome = is_monochrome_quarter_stride_rgb(&sample, sw, sh);
        let photo_score = if is_monochrome {
            0.0
        } else {
            Self::score_primary_face(w, h, orig_w, orig_h, dedup.best_box)
        };
        FaceAnalysis {
            verdict: FaceVerdict::Ok,
            photo_score,
            face_count: dedup.clear_faces.len(),
            face_confidence: dedup.best_face_confidence,
            best_box_norm,
            is_monochrome,
        }
    }

    /// Analyze encoded image bytes, returning `FaceVerdict` and `photo_score`.
    ///
    /// Each inference view is bounded by [`INFERENCE_MAX_DIM`].
    #[must_use]
    pub fn analyze_bytes(&self, data: &[u8]) -> FaceAnalysis {
        self.analyze_bytes_with_policy(data, self.policy())
    }

    /// [`Self::analyze_bytes`] under an explicit per-analysis `policy`.
    #[must_use]
    pub fn analyze_bytes_with_policy(&self, data: &[u8], policy: FacePolicy) -> FaceAnalysis {
        let Some((rgb, orig_w, orig_h)) = crate::decode::decode_rgb8(data) else {
            return FaceAnalysis {
                verdict: FaceVerdict::DecodeError,
                ..Default::default()
            };
        };
        self.analyze_rgb_with_policy(&rgb, orig_w, orig_h, policy)
    }

    /// Analyze an already-decoded RGB8 pixel buffer (`orig_w * orig_h * 3`), downscaling
    /// oversized frames and borrowing smaller inputs directly.
    #[must_use]
    pub fn analyze_rgb(&self, rgb: &[u8], orig_w: u32, orig_h: u32) -> FaceAnalysis {
        self.analyze_rgb_with_policy(rgb, orig_w, orig_h, self.policy())
    }

    /// [`Self::analyze_rgb`] under an explicit per-analysis `policy`.
    #[must_use]
    pub fn analyze_rgb_with_policy(
        &self,
        rgb: &[u8],
        orig_w: u32,
        orig_h: u32,
        policy: FacePolicy,
    ) -> FaceAnalysis {
        let Some(expected) = (orig_w as usize)
            .checked_mul(orig_h as usize)
            .and_then(|px| px.checked_mul(3))
        else {
            return FaceAnalysis {
                verdict: FaceVerdict::DecodeError,
                ..Default::default()
            };
        };
        if orig_w == 0 || orig_h == 0 || rgb.len() != expected {
            return FaceAnalysis {
                verdict: FaceVerdict::DecodeError,
                ..Default::default()
            };
        }
        if is_long_vertical(orig_w, orig_h) {
            return Self::finish_analysis(
                policy,
                rgb,
                (orig_w as usize, orig_h as usize),
                (orig_w, orig_h),
                self.detect_strip(policy, rgb, orig_w, orig_h),
            );
        }
        let (resized, w, h) =
            resize_to_max_dim_rgb(rgb, orig_w as usize, orig_h as usize, INFERENCE_MAX_DIM);
        let min_size = (policy.min_face_ratio * w.max(h) as f64) as f32;
        Self::finish_analysis(
            policy,
            &resized,
            (w, h),
            (orig_w, orig_h),
            self.detect_with_second_pass(policy, &resized, w, h, min_size),
        )
    }
}

/// Quarter-stride monochrome gate checking pixel std-dev (> 10.0) and mean HSV saturation (< 20.0).
#[must_use]
pub fn is_monochrome_quarter_stride_rgb(rgb: &[u8], width: usize, height: usize) -> bool {
    let Some(expected) = width.checked_mul(height).and_then(|px| px.checked_mul(3)) else {
        return false;
    };
    if width == 0 || height == 0 || rgb.len() < expected {
        return false;
    }
    let mut sum_val = 0.0_f64;
    let mut sum_sq = 0.0_f64;
    let mut n_channels = 0usize;
    let mut sat_sum = 0.0_f64;
    let mut n_pixels = 0usize;

    for row in (0..height).step_by(4) {
        let row_off = row * width * 3;
        for col in (0..width).step_by(4) {
            let idx = row_off + col * 3;
            let red = rgb[idx];
            let green = rgb[idx + 1];
            let blue = rgb[idx + 2];
            for channel in [blue, green, red] {
                let val = f64::from(channel);
                sum_val += val;
                sum_sq += val * val;
                n_channels += 1;
            }
            let max_c = blue.max(green).max(red);
            let min_c = blue.min(green).min(red);
            let sat = if max_c == 0 {
                0.0_f64
            } else {
                (255.0_f64 * f64::from(max_c - min_c) / f64::from(max_c)).round()
            };
            sat_sum += sat;
            n_pixels += 1;
        }
    }
    if n_channels == 0 || n_pixels == 0 {
        return false;
    }
    let mean = sum_val / n_channels as f64;
    let var = (sum_sq / n_channels as f64 - mean * mean).max(0.0);
    let std_dev = var.sqrt();
    let mean_sat = sat_sum / n_pixels as f64;
    std_dev > MONOCHROME_STD_THRESHOLD && mean_sat < MONOCHROME_SATURATION_THRESHOLD
}

#[cfg(test)]
mod tests;
