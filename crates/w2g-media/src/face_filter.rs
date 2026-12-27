//! Clear-face, solo-subject, and monochrome screening gate backed by `YuNet` ONNX inference.
//!
//! Key items: `ClearFaceFilter`, `FaceVerdict`, `FaceAnalysis`.

use std::borrow::Cow;
use std::io::Write;
use std::path::Path;

use w2g_core::config_profiles::ScreeningConfig;
use w2g_core::logging::{LogFieldValue, log_warn};
use w2g_core::models::NormalizedFaceBox;

use crate::image_ops::resize_inter_area_u8;
use crate::photo_scorer::compute_photo_score;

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
    /// Build a `ClearFaceFilter` backed by ONNX Runtime (`ort` + `DirectML` GPU with CPU fallback),
    /// invoking `download` if `model_path` is missing.
    ///
    /// # Errors
    /// Returns [`FaceFilterError`] if downloading, verifying, or loading the model fails.
    pub fn with_model_path_and_downloader<F>(
        model_path: &Path,
        face_confidence_threshold: f32,
        min_face_ratio: f64,
        solo_only: bool,
        multi_face_confidence_threshold: f32,
        download: F,
    ) -> Result<Self, FaceFilterError>
    where
        F: FnOnce(&str, &mut dyn Write) -> Result<(), FaceFilterError>,
    {
        let detector = OrtYunetDetector::from_path_with_downloader(model_path, download)?;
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

    fn analyze_resized_rgb(
        &self,
        policy: FacePolicy,
        resized: &[u8],
        w: usize,
        h: usize,
        orig_w: u32,
        orig_h: u32,
    ) -> FaceAnalysis {
        let effective_min_size = (policy.min_face_ratio * w.max(h) as f64) as f32;
        let (rows, best_raw_score) =
            match self.detect_with_second_pass(policy, resized, w, h, effective_min_size) {
                Ok(result) => result,
                Err(err) => {
                    log_warn(
                        "media.face_filter",
                        Some("second_pass_detect_failed"),
                        &[("error", LogFieldValue::from(err.to_string()))],
                        &format!("Face detection failed on a resized frame: {err}"),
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
        let is_monochrome = is_monochrome_quarter_stride_rgb(resized, w, h);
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
    /// Resize only when the long edge exceeds [`INFERENCE_MAX_DIM`].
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
        let (resized, w, h) =
            resize_to_max_dim_rgb(rgb, orig_w as usize, orig_h as usize, INFERENCE_MAX_DIM);
        self.analyze_resized_rgb(policy, &resized, w, h, orig_w, orig_h)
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
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    struct MockDetector {
        responses: Mutex<VecDeque<Vec<FaceRow>>>,
        seen_sizes: Mutex<Vec<(usize, usize)>>,
    }

    impl MockDetector {
        fn new(responses: Vec<Vec<FaceRow>>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
                seen_sizes: Mutex::new(Vec::new()),
            }
        }
    }

    impl YunetDetector for MockDetector {
        fn detect_rgb(
            &self,
            _rgb: &[u8],
            width: usize,
            height: usize,
            score_threshold: f32,
        ) -> Result<Vec<FaceRow>, FaceFilterError> {
            self.seen_sizes.lock().unwrap().push((width, height));
            Ok(self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_default()
                .into_iter()
                .filter(|row| row.score >= score_threshold)
                .collect())
        }
    }

    fn face_row(x: f32, y: f32, w: f32, h: f32, score: f32) -> FaceRow {
        let gap = 12.0_f32.max(w * 0.25);
        FaceRow {
            x,
            y,
            w,
            h,
            re_x: x + w * 0.25,
            re_y: y + h * 0.25,
            le_x: x + w * 0.25 + gap,
            le_y: y + h * 0.25,
            nose_x: x + w * 0.5,
            nose_y: y + h * 0.5,
            rm_x: x + w * 0.3,
            rm_y: y + h * 0.8,
            lm_x: x + w * 0.7,
            lm_y: y + h * 0.8,
            score,
        }
    }

    fn encode_rgb_jpeg(w: u32, h: u32, fill_fn: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
        let img = image::RgbImage::from_fn(w, h, |x, y| image::Rgb(fill_fn(x, y)));
        let mut buf = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(
                &mut std::io::Cursor::new(&mut buf),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        buf
    }

    #[test]
    fn test_gates_second_pass_and_verdicts() {
        // Invalid bytes -> DecodeError
        let f_bad =
            ClearFaceFilter::with_detector(MockDetector::new(vec![]), 0.85, 0.055, true, 0.87);
        assert_eq!(
            f_bad.analyze_bytes(b"not an image").verdict,
            FaceVerdict::DecodeError
        );

        // Close-up rescued by second pass
        let weak = face_row(154.0, 248.0, 364.0, 449.0, 0.80);
        let small = weak.scaled(0.5);
        let small = FaceRow {
            score: 0.93,
            ..small
        };
        let f_rescue = ClearFaceFilter::with_detector(
            MockDetector::new(vec![vec![weak], vec![small]]),
            0.85,
            0.055,
            true,
            0.87,
        );
        let jpg_768 = encode_rgb_jpeg(768, 1024, |_, _| [10, 120, 220]);
        let res = f_rescue.analyze_bytes(&jpg_768);
        assert_eq!(res.verdict, FaceVerdict::Ok);
        assert!((res.face_confidence - 0.93).abs() < 1e-5);
        assert_eq!(f_rescue.detector.seen_sizes.lock().unwrap().len(), 2);

        // Second pass skipped at exact 512; fallback square passes still run.
        let f_512 = ClearFaceFilter::with_detector(
            MockDetector::new(vec![vec![face_row(100.0, 100.0, 100.0, 100.0, 0.20)]]),
            0.85,
            0.055,
            true,
            0.87,
        );
        let jpg_512 = encode_rgb_jpeg(512, 512, |_, _| [0, 0, 0]);
        let no_face = f_512.analyze_bytes(&jpg_512);
        assert_eq!(no_face.verdict, FaceVerdict::NoFace);
        // A detection below the diagnostic floor must not be shown as a face confidence.
        assert_eq!(no_face.face_confidence, 0.0);
        let seen_512 = f_512.detector.seen_sizes.lock().unwrap().clone();
        assert_eq!(seen_512.len(), 1 + FALLBACK_ANGLES_DEG.len());
        assert_eq!(seen_512[0], (512, 512));
        assert!(
            seen_512[1..]
                .iter()
                .all(|&sz| sz == (FALLBACK_SQUARE_DIM, FALLBACK_SQUARE_DIM))
        );

        // Grace boundary at 0.90
        assert_eq!(
            f_bad
                .passing_rows(&[face_row(100.0, 100.0, 25.0, 25.0, 0.90)], 30.0)
                .len(),
            1
        );
        assert_eq!(
            f_bad
                .passing_rows(&[face_row(100.0, 100.0, 25.0, 25.0, 0.899)], 30.0)
                .len(),
            0
        );

        // Multi-face rejected when solo_only
        let f_multi = ClearFaceFilter::with_detector(
            MockDetector::new(vec![vec![
                face_row(100.0, 100.0, 100.0, 100.0, 0.91),
                face_row(400.0, 100.0, 100.0, 100.0, 0.96),
            ]]),
            0.85,
            0.055,
            true,
            0.87,
        );
        let jpg_800 = encode_rgb_jpeg(800, 600, |_, _| [10, 20, 30]);
        let multi = f_multi.analyze_bytes(&jpg_800);
        assert_eq!(multi.verdict, FaceVerdict::MultiFace);
        assert_eq!(multi.face_count, 2);
        assert_eq!(multi.face_confidence, 0.96);
        assert_eq!(
            multi.best_box_norm,
            Some((0.5, 1.0 / 6.0, 0.125, 1.0 / 6.0))
        );
    }

    #[test]
    fn screen_clipped_face_at_original_and_cached_dimensions() {
        // The detector sees the 1024x512 preview, half the original dimensions.
        let filter = ClearFaceFilter::with_detector(
            MockDetector::new(vec![vec![face_row(224.0, 480.0, 128.0, 128.0, 0.95)]]),
            0.85,
            0.055,
            true,
            0.87,
        );
        let rgb = [11, 99, 201].repeat(2048 * 1024);
        let analysis = filter.analyze_rgb(&rgb, 2048, 1024);
        // A 192x64 part of the 256x256 face survives the square crop:
        // 0.5859375% of the frame (2.895 points), 3/16 of the face (1.758).
        assert_eq!(analysis.verdict, FaceVerdict::Ok);
        assert_eq!(analysis.photo_score, 4.65);
        assert_eq!(analysis.score_for_dimensions(2048, 1024), 4.65);
    }

    #[test]
    fn solo_filter_counts_distinct_faces_at_the_minimum_size() {
        let rgb = [11, 99, 201].repeat(256 * 128);
        // Two 100x100 detections: intersection-over-union is 3/7 or 1/4,
        // respectively above or below the 0.3 same-face cutoff.
        for (offset, verdict, count) in [
            (40.0, FaceVerdict::Ok, 1),
            (60.0, FaceVerdict::MultiFace, 2),
        ] {
            let filter = ClearFaceFilter::with_detector(
                MockDetector::new(vec![vec![
                    face_row(0.0, 10.0, 100.0, 100.0, 0.875),
                    face_row(offset, 10.0, 100.0, 100.0, 0.875),
                ]]),
                0.85,
                100.0 / 256.0,
                true,
                0.87,
            );
            let analysis = filter.analyze_rgb(&rgb, 256, 128);
            assert_eq!((analysis.verdict, analysis.face_count), (verdict, count));
        }
    }

    #[test]
    fn test_monochrome_and_min_dim_scoring_gates() {
        // Below 960px scores 0.0
        let f_small = ClearFaceFilter::with_detector(
            MockDetector::new(vec![vec![face_row(300.0, 200.0, 100.0, 100.0, 0.95)]]),
            0.85,
            0.055,
            true,
            0.87,
        );
        let res_small = f_small.analyze_bytes(&encode_rgb_jpeg(800, 600, |_, _| [0, 0, 255]));
        assert_eq!(res_small.verdict, FaceVerdict::Ok);
        assert_eq!(res_small.photo_score, 0.0);

        // Monochrome >= 960px scores 0.0
        let f_mono = ClearFaceFilter::with_detector(
            MockDetector::new(vec![vec![face_row(300.0, 300.0, 300.0, 300.0, 0.95)]]),
            0.85,
            0.055,
            true,
            0.87,
        );
        let mono_jpg = encode_rgb_jpeg(1000, 1000, |x, _| {
            let v = ((x * 255) / 999) as u8;
            [v, v, v]
        });
        let res_mono = f_mono.analyze_bytes(&mono_jpg);
        assert_eq!(res_mono.verdict, FaceVerdict::Ok);
        assert_eq!(res_mono.photo_score, 0.0);

        // Colorful >= 960px keeps positive score
        let f_color = ClearFaceFilter::with_detector(
            MockDetector::new(vec![vec![face_row(350.0, 350.0, 300.0, 300.0, 0.95)]]),
            0.85,
            0.055,
            true,
            0.87,
        );
        let color_jpg = encode_rgb_jpeg(1000, 1000, |x, _| {
            if x < 333 {
                [255, 0, 0]
            } else if x < 666 {
                [0, 255, 0]
            } else {
                [0, 0, 255]
            }
        });
        let res_color = f_color.analyze_bytes(&color_jpg);
        assert_eq!(res_color.verdict, FaceVerdict::Ok);
        assert!(res_color.photo_score > 0.0);
    }

    #[test]
    fn test_analyze_bytes_preserves_rgb_when_downsizing() {
        struct CapturingDetector(Mutex<Vec<(usize, usize, [u8; 3])>>);
        impl YunetDetector for CapturingDetector {
            fn detect_rgb(
                &self,
                rgb: &[u8],
                width: usize,
                height: usize,
                _score_threshold: f32,
            ) -> Result<Vec<FaceRow>, FaceFilterError> {
                self.0
                    .lock()
                    .unwrap()
                    .push((width, height, [rgb[0], rgb[1], rgb[2]]));
                Ok(Vec::new())
            }
        }
        let img = image::RgbImage::from_fn(1536, 1024, |_, _| image::Rgb([50, 100, 200]));
        let mut png_bytes = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(
                &mut std::io::Cursor::new(&mut png_bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        let filt = ClearFaceFilter::with_detector(
            CapturingDetector(Mutex::new(Vec::new())),
            0.85,
            0.055,
            true,
            0.87,
        );
        assert_eq!(filt.analyze_bytes(&png_bytes).verdict, FaceVerdict::NoFace);
        let mut expected_calls = vec![(1024, 682, [50, 100, 200]), (512, 341, [50, 100, 200])];
        expected_calls.extend(std::iter::repeat_n(
            (FALLBACK_SQUARE_DIM, FALLBACK_SQUARE_DIM, [128, 128, 128]),
            FALLBACK_ANGLES_DEG.len(),
        ));
        assert_eq!(*filt.detector.0.lock().unwrap(), expected_calls);
    }

    #[test]
    fn test_monochrome_and_analyze_rgb_guard_truncated_and_overflow_inputs() {
        assert!(!is_monochrome_quarter_stride_rgb(&[128u8; 6], 4, 4));
        assert!(!is_monochrome_quarter_stride_rgb(&[], usize::MAX, 2));
        assert!(!is_monochrome_quarter_stride_rgb(&[], 0, 4));

        let filt =
            ClearFaceFilter::with_detector(MockDetector::new(vec![]), 0.85, 0.055, true, 0.87);
        assert_eq!(
            filt.analyze_rgb(&[0u8; 6], 4, 4).verdict,
            FaceVerdict::DecodeError
        );
        assert_eq!(
            filt.analyze_rgb(&[], u32::MAX, u32::MAX).verdict,
            FaceVerdict::DecodeError
        );
    }

    #[test]
    fn test_side_profile_without_eye_distance_passes_and_no_face_retains_raw_confidence() {
        let mut side_profile = face_row(100.0, 100.0, 100.0, 120.0, 0.88);
        side_profile.re_x = side_profile.le_x;
        side_profile.re_y = side_profile.le_y;

        let f_pass =
            ClearFaceFilter::with_detector(MockDetector::new(vec![]), 0.85, 0.055, true, 0.87);
        assert_eq!(f_pass.passing_rows(&[side_profile], 40.0).len(), 1);

        let weak_raw = face_row(120.0, 80.0, 100.0, 100.0, 0.78);
        let f_no_face = ClearFaceFilter::with_detector(
            MockDetector::new(vec![vec![weak_raw], vec![]]),
            0.85,
            0.055,
            true,
            0.87,
        );
        let jpg = encode_rgb_jpeg(800, 600, |x, y| {
            [(x % 250) as u8, (y % 250) as u8, ((x + y) % 250) as u8]
        });
        let analysis = f_no_face.analyze_bytes(&jpg);
        assert_eq!(analysis.verdict, FaceVerdict::NoFace);
        assert_eq!(analysis.face_count, 0);
        assert!((analysis.face_confidence - 0.78).abs() < 1e-5);
        assert!(analysis.best_box_norm.is_none());

        // Fallback early exit rescues sideways/macro face on the 2nd fallback angle (-90 deg).
        let rescued_on_fallback = face_row(110.0, 110.0, 100.0, 100.0, 0.91);
        let f_fallback_rescue = ClearFaceFilter::with_detector(
            MockDetector::new(vec![vec![], vec![], vec![], vec![rescued_on_fallback]]),
            0.85,
            0.055,
            true,
            0.87,
        );
        let rescued = f_fallback_rescue.analyze_bytes(&jpg);
        assert_eq!(rescued.verdict, FaceVerdict::Ok);
        assert!((rescued.face_confidence - 0.91).abs() < 1e-5);
        assert_eq!(
            f_fallback_rescue.detector.seen_sizes.lock().unwrap().len(),
            4
        );
    }

    #[test]
    fn test_render_rotated_square_and_unrotate_round_trip() {
        let w = 1024_usize;
        let h = 768_usize;
        let mut rgb = vec![10_u8; w * h * 3];
        let src_pt = (312.0_f32, 245.0_f32);
        let px_center_x = src_pt.0 as usize;
        let px_center_y = src_pt.1 as usize;
        for py in (px_center_y - 4)..=(px_center_y + 4) {
            for px in (px_center_x - 4)..=(px_center_x + 4) {
                let idx = (py * w + px) * 3;
                rgb[idx] = 255;
                rgb[idx + 1] = 255;
                rgb[idx + 2] = 255;
            }
        }
        let box_w = 160.0_f32;
        let box_h = 240.0_f32;
        for angle in [0.0_f32, -45.0, 45.0, -90.0, 90.0] {
            let (canvas, scale) = render_rotated_square_rgb(&rgb, w, h, FALLBACK_SQUARE_DIM, angle);
            assert_eq!(canvas.len(), FALLBACK_SQUARE_DIM * FALLBACK_SQUARE_DIM * 3);

            // Locate the brightest rendered pixel on the canvas and confirm unrotate maps it back to src_pt.
            let (mut bright_x, mut bright_y, mut bright_val) = (0_usize, 0_usize, 0_u8);
            for dy in 0..FALLBACK_SQUARE_DIM {
                for dx in 0..FALLBACK_SQUARE_DIM {
                    let v = canvas[(dy * FALLBACK_SQUARE_DIM + dx) * 3];
                    if v > bright_val {
                        bright_val = v;
                        bright_x = dx;
                        bright_y = dy;
                    }
                }
            }
            assert!(bright_val > 200, "angle={angle} bright_val={bright_val}");

            let (bw, bh) = if angle.to_radians().cos().abs() < 0.5 {
                (box_h * scale, box_w * scale)
            } else {
                (box_w * scale, box_h * scale)
            };
            let det = face_row(
                (bright_x as f32 + 0.5) - bw * 0.5,
                (bright_y as f32 + 0.5) - bh * 0.5,
                bw,
                bh,
                0.92,
            );
            let mapped = unrotate_face_row(det, w, h, FALLBACK_SQUARE_DIM, scale, angle);
            let mapped_center = (mapped.x + mapped.w * 0.5, mapped.y + mapped.h * 0.5);
            let tol = 1.0 / scale + 2.0;
            assert!(
                (mapped_center.0 - src_pt.0).abs() < tol,
                "angle={angle} got={} expected={}",
                mapped_center.0,
                src_pt.0
            );
            assert!(
                (mapped_center.1 - src_pt.1).abs() < tol,
                "angle={angle} got={} expected={}",
                mapped_center.1,
                src_pt.1
            );
            assert!((mapped.w - box_w).abs() < 1e-3, "angle={angle}");
            assert!((mapped.h - box_h).abs() < 1e-3, "angle={angle}");
        }

        // Overflow and non-positive scale guards
        let (overflow_src, s1) = render_rotated_square_rgb(&[], usize::MAX, 2, 16, 0.0);
        assert_eq!(overflow_src, vec![128_u8; 16 * 16 * 3]);
        assert!((s1 - 1.0).abs() < f32::EPSILON);

        let (overflow_dst, s2) = render_rotated_square_rgb(&[], 4, 4, usize::MAX, 0.0);
        assert_eq!(overflow_dst, Vec::<u8>::new());
        assert!((s2 - 1.0).abs() < f32::EPSILON);

        let raw = face_row(10.0, 20.0, 30.0, 40.0, 0.9);
        assert_eq!(unrotate_face_row(raw, 100, 100, 320, 0.0, 45.0), raw);
        assert_eq!(unrotate_face_row(raw, 100, 100, 320, -1.0, 45.0), raw);
        assert_eq!(unrotate_face_row(raw, 100, 100, 320, f32::NAN, 45.0), raw);
    }

    struct FailingDetector;

    impl YunetDetector for FailingDetector {
        fn detect_rgb(
            &self,
            _rgb: &[u8],
            _width: usize,
            _height: usize,
            _score_threshold: f32,
        ) -> Result<Vec<FaceRow>, FaceFilterError> {
            Err(FaceFilterError::Onnx("mock onnx failure".to_owned()))
        }
    }

    #[test]
    fn test_shared_detector_honors_per_analysis_policy() {
        // One detector, adjacent calls: solo gate, size gate, and confidence gate all follow `policy`.
        let faces = || {
            vec![
                face_row(100.0, 100.0, 100.0, 100.0, 0.96),
                face_row(400.0, 100.0, 100.0, 100.0, 0.96),
            ]
        };
        let filt = ClearFaceFilter::with_detector(
            MockDetector::new(vec![faces(), faces(), faces(), faces()]),
            0.85,
            0.055,
            true,
            0.87,
        );
        let jpg = encode_rgb_jpeg(800, 600, |_, _| [10, 20, 30]);
        let solo = FacePolicy::new(0.85, 0.055, true, 0.87);
        let group = FacePolicy::new(0.85, 0.055, false, 0.87);
        assert_eq!(
            filt.analyze_bytes_with_policy(&jpg, solo).verdict,
            FaceVerdict::MultiFace
        );
        assert_eq!(
            filt.analyze_bytes_with_policy(&jpg, group).verdict,
            FaceVerdict::Ok
        );
        let strict_count = FacePolicy::new(0.85, 0.055, true, 1.0);
        assert_eq!(
            filt.analyze_bytes_with_policy(&jpg, strict_count).verdict,
            FaceVerdict::Ok
        );
        let huge_faces = FacePolicy::new(0.85, 0.6, true, 0.87);
        assert_eq!(
            filt.analyze_bytes_with_policy(&jpg, huge_faces).verdict,
            FaceVerdict::NoFace
        );
    }

    #[test]
    fn test_detector_error_maps_to_decode_error_verdict() {
        let filt = ClearFaceFilter::with_detector(FailingDetector, 0.85, 0.055, true, 0.87);
        let jpg = encode_rgb_jpeg(64, 48, |_, _| [10, 20, 30]);
        let analysis = filt.analyze_bytes(&jpg);
        assert_eq!(analysis.verdict, FaceVerdict::DecodeError);
        assert_eq!(analysis.face_count, 0);
        assert_eq!(analysis.photo_score, 0.0);
    }
}
