//! `YuNet` ONNX face detector via ONNX Runtime (`ort`) with Windows `DirectML` GPU acceleration
//! and CPU fallback, plus SHA-256 model verification.
//!
//! Key items: `FaceRow`, `FaceFilterError`, `verify_yunet_model`.

#[cfg(any(windows, test))]
use std::collections::VecDeque;
use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use ort::environment::Environment;
use ort::ep;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::TensorRef;
use sha2::{Digest, Sha256};
use thiserror::Error;
use w2g_core::lock_mutex;
#[cfg(windows)]
use w2g_core::logging::log_warn;
use w2g_core::logging::{LogFieldValue, log_info};
pub use w2g_core::paths::YUNET_DEFAULT_REL_PATH;

/// Pinned `YuNet` ONNX model URL (commit-pinned so URL and SHA-256 cannot drift).
pub const YUNET_URL: &str = "https://github.com/opencv/opencv_zoo/raw/47534e27c9851bb1128ccc0102f1145e27f23f98/models/face_detection_yunet/face_detection_yunet_2026may.onnx";
pub const YUNET_MIN_BYTES: u64 = 200_000;
pub const YUNET_ONNX_MAGIC: u8 = 0x08;
pub const YUNET_SHA256: &str = "ebafce4e3c118d6554634be5c27ab333b4c047a9a8c3faf1d7cf93101c22f0f0";
pub const YUNET_NMS_THRESHOLD: f32 = 0.3;
/// Score-sorted candidates kept for the O(k²) pairwise NMS (pre-cap by score).
pub const YUNET_TOP_K: usize = 512;

const STRIDES: [usize; 3] = [8, 16, 32];
const EXPECTED_OUTPUT_TENSORS: usize = 12;
#[cfg(any(windows, test))]
const MAX_FIXED_SESSIONS: usize = 4;
#[cfg(any(windows, test))]
const SHAPE_HISTORY: usize = 32;
#[cfg(any(windows, test))]
const MIN_SHAPE_USES: usize = 4;
#[cfg(any(windows, test))]
type InputShape = (usize, usize);

/// Raw 15-element `YuNet` detection row (`x, y, w, h`, 5 facial landmarks, and confidence score).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FaceRow {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub re_x: f32,
    pub re_y: f32,
    pub le_x: f32,
    pub le_y: f32,
    pub nose_x: f32,
    pub nose_y: f32,
    pub rm_x: f32,
    pub rm_y: f32,
    pub lm_x: f32,
    pub lm_y: f32,
    pub score: f32,
}

impl FaceRow {
    /// Return the bounding box as `(x, y, w, h)`.
    #[must_use]
    pub const fn box_xywh(&self) -> (f32, f32, f32, f32) {
        (self.x, self.y, self.w, self.h)
    }

    /// Return a copy of this detection with coordinates and box size multiplied by `factor`.
    #[must_use]
    pub fn scaled(&self, factor: f32) -> Self {
        Self {
            x: self.x * factor,
            y: self.y * factor,
            w: self.w * factor,
            h: self.h * factor,
            re_x: self.re_x * factor,
            re_y: self.re_y * factor,
            le_x: self.le_x * factor,
            le_y: self.le_y * factor,
            nose_x: self.nose_x * factor,
            nose_y: self.nose_y * factor,
            rm_x: self.rm_x * factor,
            rm_y: self.rm_y * factor,
            lm_x: self.lm_x * factor,
            lm_y: self.lm_y * factor,
            score: self.score,
        }
    }
}

/// Errors raised while loading or verifying the `YuNet` ONNX model.
#[derive(Debug, Error)]
pub enum FaceFilterError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("YuNet model not found at {path}")]
    ModelMissing { path: PathBuf },

    #[error(
        "YuNet model verification failed at {path}: expected ONNX header 0x08 and SHA-256 {YUNET_SHA256}"
    )]
    VerificationFailed { path: PathBuf },

    #[error("YuNet model download truncated: {size} bytes, expected at least {YUNET_MIN_BYTES}")]
    DownloadTruncated { size: u64 },

    #[error("YuNet model download failed: {0}")]
    DownloadFailed(String),

    #[error("ONNX runtime error: {0}")]
    Onnx(String),
}

/// Return `true` when `path` opens with the ONNX protobuf `ModelProto` header (`0x08`).
#[must_use]
pub fn has_onnx_magic(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut byte = [0u8; 1];
    matches!(file.read(&mut byte), Ok(1) if byte[0] == YUNET_ONNX_MAGIC)
}

/// Return `true` when `path` matches the pinned `YuNet` SHA-256 digest.
///
/// # Errors
/// Returns an [`std::io::Error`] if `path` cannot be opened or read.
pub fn has_expected_hash(path: &Path) -> std::io::Result<bool> {
    Ok(file_sha256_hex(path)? == YUNET_SHA256)
}

/// Verify an already-cached `YuNet` ONNX model on disk without performing any network I/O.
///
/// # Errors
/// Returns [`FaceFilterError::ModelMissing`] if `model_path` does not exist,
/// [`FaceFilterError::VerificationFailed`] if the file is truncated, lacks ONNX magic `0x08`,
/// or fails SHA-256 verification, or [`FaceFilterError::Io`] on filesystem failure.
pub fn verify_yunet_model(model_path: &Path) -> Result<PathBuf, FaceFilterError> {
    verify_yunet_model_with_expected(model_path, YUNET_SHA256)
}

fn verify_yunet_model_with_expected(
    model_path: &Path,
    expected_sha256: &str,
) -> Result<PathBuf, FaceFilterError> {
    if !model_path.exists() {
        return Err(FaceFilterError::ModelMissing {
            path: model_path.to_path_buf(),
        });
    }
    let meta = fs::metadata(model_path)?;
    if meta.len() >= YUNET_MIN_BYTES
        && has_onnx_magic(model_path)
        && file_sha256_hex(model_path)? == expected_sha256
    {
        return Ok(model_path.to_path_buf());
    }
    Err(FaceFilterError::VerificationFailed {
        path: model_path.to_path_buf(),
    })
}

/// Verify the cached `YuNet` model or download it if missing or smaller than [`YUNET_MIN_BYTES`].
///
/// The `download` callback receives `(YUNET_URL, &mut writer)` and writes the raw ONNX bytes
/// into `writer`.
///
/// # Errors
/// Returns [`FaceFilterError::VerificationFailed`] when an existing or downloaded file fails
/// ONNX magic or SHA-256 verification, [`FaceFilterError::DownloadTruncated`] when the
/// downloaded file is smaller than [`YUNET_MIN_BYTES`], [`FaceFilterError::DownloadFailed`]
/// when `download` fails, or [`FaceFilterError::Io`] on filesystem failure.
pub fn ensure_yunet_model_with<F>(
    model_path: &Path,
    download: F,
) -> Result<PathBuf, FaceFilterError>
where
    F: FnOnce(&str, &mut dyn Write) -> Result<(), FaceFilterError>,
{
    ensure_yunet_model_with_expected(model_path, YUNET_URL, YUNET_SHA256, download)
}

fn ensure_yunet_model_with_expected<F>(
    model_path: &Path,
    url: &str,
    expected_sha256: &str,
    download: F,
) -> Result<PathBuf, FaceFilterError>
where
    F: FnOnce(&str, &mut dyn Write) -> Result<(), FaceFilterError>,
{
    if model_path.exists() {
        let meta = fs::metadata(model_path)?;
        if meta.len() >= YUNET_MIN_BYTES {
            if has_onnx_magic(model_path) && file_sha256_hex(model_path)? == expected_sha256 {
                return Ok(model_path.to_path_buf());
            }
            return Err(FaceFilterError::VerificationFailed {
                path: model_path.to_path_buf(),
            });
        }
    }

    if let Some(parent) = model_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let part_path = model_path.with_file_name(format!(
        ".{}.{}.part",
        model_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("yunet.onnx"),
        std::process::id()
    ));
    let download_and_commit = (|| -> Result<(), FaceFilterError> {
        let mut out = File::create(&part_path)?;
        download(url, &mut out)?;
        out.flush()?;
        drop(out);

        let size = fs::metadata(&part_path)?.len();
        if size < YUNET_MIN_BYTES {
            return Err(FaceFilterError::DownloadTruncated { size });
        }
        if !has_onnx_magic(&part_path) || file_sha256_hex(&part_path)? != expected_sha256 {
            return Err(FaceFilterError::VerificationFailed {
                path: part_path.clone(),
            });
        }
        fs::rename(&part_path, model_path)?;
        Ok(())
    })();
    if let Err(err) = download_and_commit {
        let _ = fs::remove_file(&part_path);
        return Err(err);
    }
    Ok(model_path.to_path_buf())
}

// `digest 0.11` removed `std::io::Write` (moved to `digest-io`) and `hybrid_array::Array`
// does not implement `fmt::LowerHex`, so keep a minimal zero-dep writer adapter and hex loop.
struct Sha256Writer(Sha256);

impl Write for Sha256Writer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn bytes_to_lower_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn file_sha256_hex(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut writer = Sha256Writer(Sha256::new());
    std::io::copy(&mut file, &mut writer)?;
    Ok(bytes_to_lower_hex(&writer.0.finalize()))
}

/// Intersection over Union of two `(x, y, w, h)` boxes.
#[must_use]
pub fn box_iou(b1: (f32, f32, f32, f32), b2: (f32, f32, f32, f32)) -> f32 {
    let x1 = b1.0.max(b2.0);
    let y1 = b1.1.max(b2.1);
    let x2 = (b1.0 + b1.2).min(b2.0 + b2.2);
    let y2 = (b1.1 + b1.3).min(b2.1 + b2.3);
    let inter_w = (x2 - x1).max(0.0);
    let inter_h = (y2 - y1).max(0.0);
    let inter_area = inter_w * inter_h;
    let union_area = b1.2 * b1.3 + b2.2 * b2.3 - inter_area;
    if union_area > 0.0 {
        inter_area / union_area
    } else {
        0.0
    }
}

/// Backend trait for running `YuNet` inference (allows ONNX Runtime or mock backends in tests).
pub trait YunetDetector: Send + Sync {
    /// Detect faces in a tightly packed RGB8 image.
    fn detect_rgb(
        &self,
        rgb: &[u8],
        width: usize,
        height: usize,
        score_threshold: f32,
    ) -> Result<Vec<FaceRow>, FaceFilterError>;
}

/// Active ONNX Runtime execution provider used by [`OrtYunetDetector`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YunetBackend {
    DirectMl,
    Cpu,
}

impl YunetBackend {
    /// Short lowercase backend label for structured logs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DirectMl => "directml",
            Self::Cpu => "cpu",
        }
    }
}

static ORT_ENV: Mutex<Option<Environment>> = Mutex::new(None);

fn ort_environment() -> Result<Environment, FaceFilterError> {
    let mut guard = lock_mutex(&ORT_ENV);
    if let Some(env) = guard.as_ref() {
        return Ok(env.clone());
    }
    #[cfg(windows)]
    let builder = ort::init();
    #[cfg(not(windows))]
    let builder = {
        let library = std::env::var_os("ORT_DYLIB_PATH")
            .filter(|path| !path.is_empty())
            .map_or_else(|| PathBuf::from("libonnxruntime.so"), PathBuf::from);
        ort::init_from(library).map_err(|e| {
            FaceFilterError::Onnx(format!(
                "load ONNX Runtime (set ORT_DYLIB_PATH to the installed library): {e}"
            ))
        })?
    };
    let env = builder
        .with_name("weibo2gphotos")
        .with_telemetry(false)
        .build()
        .map_err(|e| FaceFilterError::Onnx(format!("initialize ONNX Runtime environment: {e}")))?;
    *guard = Some(env.clone());
    Ok(env)
}

#[cfg(windows)]
fn build_directml_session(
    env: &Environment,
    model_bytes: &[u8],
    shape: Option<InputShape>,
) -> Result<Session, ort::Error> {
    let dml = ep::DirectML::default()
        .with_device_filter(ep::directml::DeviceFilter::Gpu)
        .with_performance_preference(ep::directml::PerformancePreference::HighPerformance)
        .build()
        .error_on_failure();
    let mut builder = Session::builder(env)?;
    if let Some((width, height)) = shape {
        builder = builder
            .with_dimension_override("width", width as i64)?
            .with_dimension_override("height", height as i64)?;
    }
    builder
        .with_optimization_level(GraphOptimizationLevel::Level3)?
        .with_parallel_execution(false)?
        .with_memory_pattern(false)?
        .with_intra_threads(1)?
        .with_inter_threads(1)?
        .with_execution_providers([dml])?
        .commit_from_memory(model_bytes)
}

fn build_cpu_session(env: &Environment, model_bytes: &[u8]) -> Result<Session, ort::Error> {
    Session::builder(env)?
        .with_optimization_level(GraphOptimizationLevel::Level3)?
        .with_parallel_execution(false)?
        .with_memory_pattern(false)?
        .with_intra_threads(2)?
        .with_inter_threads(1)?
        .with_execution_providers([ep::CPU::default().build()])?
        .commit_from_memory(model_bytes)
}

fn build_yunet_session_from_bytes(
    model_bytes: &[u8],
) -> Result<(Session, YunetBackend), FaceFilterError> {
    let env = ort_environment()?;
    #[cfg(windows)]
    return match build_directml_session(&env, model_bytes, None) {
        Ok(session) => {
            log_info(
                "media.yunet",
                Some("yunet_session_ready"),
                &[(
                    "backend",
                    LogFieldValue::from(YunetBackend::DirectMl.as_str()),
                )],
                "YuNet ONNX Runtime session initialized on DirectML GPU (high-performance adapter).",
            );
            Ok((session, YunetBackend::DirectMl))
        }
        Err(dml_err) => {
            log_warn(
                "media.yunet",
                Some("yunet_directml_fallback"),
                &[("error", LogFieldValue::from(dml_err.to_string()))],
                &format!(
                    "DirectML GPU unavailable for YuNet ({dml_err}); falling back to ONNX Runtime CPU."
                ),
            );
            start_cpu_session(&env, model_bytes)
        }
    };
    #[cfg(not(windows))]
    start_cpu_session(&env, model_bytes)
}

fn start_cpu_session(
    env: &Environment,
    model_bytes: &[u8],
) -> Result<(Session, YunetBackend), FaceFilterError> {
    let session = build_cpu_session(env, model_bytes)
        .map_err(|e| FaceFilterError::Onnx(format!("create CPU ONNX session: {e}")))?;
    log_info(
        "media.yunet",
        Some("yunet_session_ready"),
        &[("backend", LogFieldValue::from(YunetBackend::Cpu.as_str()))],
        "YuNet ONNX Runtime session initialized on CPU.",
    );
    Ok((session, YunetBackend::Cpu))
}

// DirectML can optimize a fixed shape at session creation. Avoid compiling for rare sizes.
#[cfg(any(windows, test))]
struct ShapeCache<T> {
    recent: VecDeque<InputShape>,
    entries: Vec<(InputShape, T)>,
}

#[cfg(any(windows, test))]
impl<T> ShapeCache<T> {
    fn new() -> Self {
        Self {
            recent: VecDeque::with_capacity(SHAPE_HISTORY),
            entries: Vec::new(),
        }
    }

    fn get_or_build(
        &mut self,
        shape: InputShape,
        build: impl FnOnce() -> Result<T, FaceFilterError>,
    ) -> Result<Option<&mut T>, FaceFilterError> {
        if self.recent.len() == SHAPE_HISTORY {
            self.recent.pop_front();
        }
        self.recent.push_back(shape);
        if let Some(i) = self.entries.iter().position(|(dims, _)| *dims == shape) {
            return Ok(Some(&mut self.entries[i].1));
        }
        if self.recent.iter().filter(|&&s| s == shape).count() < MIN_SHAPE_USES {
            return Ok(None);
        }
        if self.entries.len() == MAX_FIXED_SESSIONS {
            // Keep active sizes even when a batch cycles through more shapes than fit.
            let Some(stale) = self
                .entries
                .iter()
                .position(|(s, _)| !self.recent.contains(s))
            else {
                return Ok(None);
            };
            self.entries.swap_remove(stale);
        }
        self.entries.push((shape, build()?));
        Ok(self.entries.last_mut().map(|(_, session)| session))
    }
}

#[cfg(windows)]
impl ShapeCache<Session> {
    fn run(
        &mut self,
        shape: InputShape,
        model: &[u8],
        input: &[f32],
        threshold: f32,
    ) -> Result<Option<Vec<FaceRow>>, FaceFilterError> {
        let Some(session) = self.get_or_build(shape, || {
            build_directml_session(&ort_environment()?, model, Some(shape))
                .map_err(|e| FaceFilterError::Onnx(e.to_string()))
        })?
        else {
            return Ok(None);
        };
        let (width, height) = shape;
        run_and_decode_yunet(session, input, height, width, threshold).map(Some)
    }
}

struct OrtSessionState {
    session: Session,
    backend: YunetBackend,
    scratch: Vec<f32>,
    #[cfg(windows)]
    fixed: Option<ShapeCache<Session>>,
}

/// `YuNet` ONNX detector backed by ONNX Runtime (`ort`), preferring Windows `DirectML` GPU
/// (high-performance adapter) and falling back cleanly to CPU when `DirectML` is unavailable.
pub struct OrtYunetDetector {
    model_path: PathBuf,
    #[cfg(windows)]
    model_bytes: Vec<u8>,
    state: Mutex<OrtSessionState>,
}

impl fmt::Debug for OrtYunetDetector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OrtYunetDetector")
            .field("model_path", &self.model_path)
            .field("backend", &self.backend())
            .finish_non_exhaustive()
    }
}

impl OrtYunetDetector {
    fn from_verified_path(verified: PathBuf) -> Result<Self, FaceFilterError> {
        let model_bytes = fs::read(&verified)?;
        let (session, backend) = build_yunet_session_from_bytes(&model_bytes)?;
        Ok(Self {
            model_path: verified,
            #[cfg(windows)]
            model_bytes,
            state: Mutex::new(OrtSessionState {
                session,
                backend,
                scratch: Vec::new(),
                #[cfg(windows)]
                fixed: (backend == YunetBackend::DirectMl).then(ShapeCache::new),
            }),
        })
    }

    /// Load and verify an already-cached `YuNet` ONNX model from `model_path` without network I/O.
    ///
    /// # Errors
    /// Returns [`FaceFilterError`] when `model_path` is missing, fails verification, or cannot load.
    pub fn from_path(model_path: &Path) -> Result<Self, FaceFilterError> {
        let verified = verify_yunet_model(model_path)?;
        Self::from_verified_path(verified)
    }

    /// Load the model using the cache and download rules of [`ensure_yunet_model_with`].
    ///
    /// # Errors
    /// Returns [`FaceFilterError`] if downloading, verifying, or loading the model fails.
    pub fn from_path_with_downloader<F>(
        model_path: &Path,
        download: F,
    ) -> Result<Self, FaceFilterError>
    where
        F: FnOnce(&str, &mut dyn Write) -> Result<(), FaceFilterError>,
    {
        let verified = ensure_yunet_model_with(model_path, download)?;
        Self::from_verified_path(verified)
    }

    /// Return the active ONNX Runtime execution provider backing this detector.
    #[must_use]
    pub fn backend(&self) -> YunetBackend {
        lock_mutex(&self.state).backend
    }
}

/// Fill a `(1, 3, h_pad, w_pad)` NCHW BGR `f32` tensor in `0..=255`, zeroing only padded borders.
fn fill_bgr_nchw_padded(
    rgb: &[u8],
    width: usize,
    height: usize,
    w_pad: usize,
    h_pad: usize,
    buf: &mut Vec<f32>,
) {
    let plane_len = h_pad * w_pad;
    let needed = 3 * plane_len;
    if buf.len() < needed {
        buf.resize(needed, 0.0);
    }
    let slice = &mut buf[..needed];
    let (plane_b, rest) = slice.split_at_mut(plane_len);
    let (plane_g, plane_r) = rest.split_at_mut(plane_len);

    for (y, src) in rgb.chunks_exact(width * 3).enumerate() {
        let dst_row = y * w_pad;
        let range = dst_row..dst_row + w_pad;
        let b = &mut plane_b[range.clone()];
        let g = &mut plane_g[range.clone()];
        let r = &mut plane_r[range];
        for (x, &[red, green, blue]) in src.as_chunks::<3>().0.iter().enumerate() {
            b[x] = f32::from(blue);
            g[x] = f32::from(green);
            r[x] = f32::from(red);
        }
        b[width..].fill(0.0);
        g[width..].fill(0.0);
        r[width..].fill(0.0);
    }
    if height < h_pad {
        let tail_start = height * w_pad;
        plane_b[tail_start..plane_len].fill(0.0);
        plane_g[tail_start..plane_len].fill(0.0);
        plane_r[tail_start..plane_len].fill(0.0);
    }
}

fn run_and_decode_yunet(
    session: &mut Session,
    tensor_data: &[f32],
    h_pad: usize,
    w_pad: usize,
    score_threshold: f32,
) -> Result<Vec<FaceRow>, FaceFilterError> {
    let input = TensorRef::from_array_view(([1_usize, 3, h_pad, w_pad], tensor_data))
        .map_err(|e| FaceFilterError::Onnx(format!("{e}")))?;

    let outputs = session
        .run(ort::inputs![input])
        .map_err(|e| FaceFilterError::Onnx(format!("{e}")))?;

    // YuNet outputs 12 dense tensors in fixed order:
    // [0..3]: cls_{8,16,32}, [3..6]: obj_{8,16,32}, [6..9]: bbox_{8,16,32}, [9..12]: kps_{8,16,32}.
    if outputs.len() != EXPECTED_OUTPUT_TENSORS {
        return Err(FaceFilterError::Onnx(format!(
            "expected {EXPECTED_OUTPUT_TENSORS} YuNet output tensors, got {}",
            outputs.len()
        )));
    }
    let mut slices: [&[f32]; EXPECTED_OUTPUT_TENSORS] = [&[]; EXPECTED_OUTPUT_TENSORS];
    for (idx, slice) in slices.iter_mut().enumerate() {
        let (_, data) = outputs[idx]
            .try_extract_tensor::<f32>()
            .map_err(|e| FaceFilterError::Onnx(format!("{e}")))?;
        *slice = data;
    }

    decode_yunet_outputs(&slices, w_pad, h_pad, score_threshold)
}

impl YunetDetector for OrtYunetDetector {
    fn detect_rgb(
        &self,
        rgb: &[u8],
        width: usize,
        height: usize,
        score_threshold: f32,
    ) -> Result<Vec<FaceRow>, FaceFilterError> {
        let Some(expected_len) = width.checked_mul(height).and_then(|px| px.checked_mul(3)) else {
            return Ok(Vec::new());
        };
        if width == 0 || height == 0 || rgb.len() != expected_len {
            return Ok(Vec::new());
        }
        let Some(w_pad) = width.div_ceil(32).checked_mul(32) else {
            return Err(FaceFilterError::Onnx(
                "YuNet padded width overflow".to_owned(),
            ));
        };
        let Some(h_pad) = height.div_ceil(32).checked_mul(32) else {
            return Err(FaceFilterError::Onnx(
                "YuNet padded height overflow".to_owned(),
            ));
        };
        let Some(needed) = h_pad.checked_mul(w_pad).and_then(|p| p.checked_mul(3)) else {
            return Err(FaceFilterError::Onnx(
                "YuNet tensor buffer size overflow".to_owned(),
            ));
        };

        let mut guard = lock_mutex(&self.state);
        #[cfg(windows)]
        let OrtSessionState {
            session,
            backend,
            scratch,
            fixed,
        } = &mut *guard;
        #[cfg(not(windows))]
        let OrtSessionState {
            session, scratch, ..
        } = &mut *guard;
        fill_bgr_nchw_padded(rgb, width, height, w_pad, h_pad, scratch);
        let tensor_data = &scratch[..needed];

        #[cfg(windows)]
        if let Some(cache) = fixed {
            match cache.run(
                (w_pad, h_pad),
                &self.model_bytes,
                tensor_data,
                score_threshold,
            ) {
                Ok(Some(faces)) => return Ok(faces),
                Ok(None) => {}
                Err(err) => {
                    *fixed = None;
                    log_warn(
                        "media.yunet",
                        Some("yunet_fixed_session_failed"),
                        &[("error", LogFieldValue::from(err.to_string()))],
                        "Fixed-size DirectML session failed. Retrying on the dynamic session.",
                    );
                }
            }
        }
        #[cfg(windows)]
        match run_and_decode_yunet(session, tensor_data, h_pad, w_pad, score_threshold) {
            Ok(faces) => Ok(faces),
            Err(first_err) if *backend == YunetBackend::DirectMl => {
                // Recover from Windows sleep/resume or GPU driver reset (DXGI device removed)
                // by rebuilding the session (DirectML first, falling back to CPU on persistent failure).
                log_warn(
                    "media.yunet",
                    Some("yunet_session_recover"),
                    &[("error", LogFieldValue::from(first_err.to_string()))],
                    &format!(
                        "DirectML YuNet inference failed ({first_err}); rebuilding session to recover."
                    ),
                );
                *fixed = None;
                let (rebuilt, new_backend) = build_yunet_session_from_bytes(&self.model_bytes)?;
                *session = rebuilt;
                *backend = new_backend;
                match run_and_decode_yunet(session, tensor_data, h_pad, w_pad, score_threshold) {
                    Ok(faces) => {
                        *fixed = (new_backend == YunetBackend::DirectMl).then(ShapeCache::new);
                        Ok(faces)
                    }
                    Err(retry_err) if *backend == YunetBackend::DirectMl => {
                        log_warn(
                            "media.yunet",
                            Some("yunet_directml_fallback"),
                            &[("error", LogFieldValue::from(retry_err.to_string()))],
                            &format!(
                                "Rebuilt DirectML YuNet session failed again ({retry_err}); switching to CPU fallback."
                            ),
                        );
                        let env = ort_environment()?;
                        *session = build_cpu_session(&env, &self.model_bytes).map_err(|e| {
                            FaceFilterError::Onnx(format!("create CPU ONNX session: {e}"))
                        })?;
                        *backend = YunetBackend::Cpu;
                        run_and_decode_yunet(session, tensor_data, h_pad, w_pad, score_threshold)
                    }
                    Err(retry_err) => Err(retry_err),
                }
            }
            Err(err) => Err(err),
        }
        #[cfg(not(windows))]
        run_and_decode_yunet(session, tensor_data, h_pad, w_pad, score_threshold)
    }
}

/// Decode `YuNet` stride `[8, 16, 32]` outputs, filter by `score_threshold`, keep top-[`YUNET_TOP_K`], and run NMS (`IoU` 0.3).
pub fn decode_yunet_outputs(
    outputs: &[&[f32]; EXPECTED_OUTPUT_TENSORS],
    w_pad: usize,
    h_pad: usize,
    score_threshold: f32,
) -> Result<Vec<FaceRow>, FaceFilterError> {
    let mut candidates: Vec<FaceRow> = Vec::new();
    for (s_idx, &stride) in STRIDES.iter().enumerate() {
        let cols = w_pad / stride;
        let rows = h_pad / stride;
        let n = cols * rows;
        let s = stride as f32;

        let class_scores = outputs[s_idx];
        let obj = outputs[3 + s_idx];
        let bbox = outputs[6 + s_idx];
        let kps = outputs[9 + s_idx];

        if class_scores.len() < n || obj.len() < n || bbox.len() < n * 4 || kps.len() < n * 10 {
            return Err(FaceFilterError::Onnx(format!(
                "unexpected tensor length for stride {stride}"
            )));
        }

        for r in 0..rows {
            for c in 0..cols {
                let idx = r * cols + c;
                let class_val = class_scores[idx].clamp(0.0, 1.0);
                let obj_v = obj[idx].clamp(0.0, 1.0);
                let score = (class_val * obj_v).sqrt();
                if score < score_threshold {
                    continue;
                }
                let b_off = idx * 4;
                let cx = (c as f32 + bbox[b_off]) * s;
                let cy = (r as f32 + bbox[b_off + 1]) * s;
                let bw = bbox[b_off + 2].exp() * s;
                let bh = bbox[b_off + 3].exp() * s;
                let x = cx - bw * 0.5;
                let y = cy - bh * 0.5;

                let k_off = idx * 10;
                let col_f = c as f32;
                let row_f = r as f32;
                candidates.push(FaceRow {
                    x,
                    y,
                    w: bw,
                    h: bh,
                    re_x: (col_f + kps[k_off]) * s,
                    re_y: (row_f + kps[k_off + 1]) * s,
                    le_x: (col_f + kps[k_off + 2]) * s,
                    le_y: (row_f + kps[k_off + 3]) * s,
                    nose_x: (col_f + kps[k_off + 4]) * s,
                    nose_y: (row_f + kps[k_off + 5]) * s,
                    rm_x: (col_f + kps[k_off + 6]) * s,
                    rm_y: (row_f + kps[k_off + 7]) * s,
                    lm_x: (col_f + kps[k_off + 8]) * s,
                    lm_y: (row_f + kps[k_off + 9]) * s,
                    score,
                });
            }
        }
    }

    candidates.sort_by(|a, b| b.score.total_cmp(&a.score));
    if candidates.len() > YUNET_TOP_K {
        candidates.truncate(YUNET_TOP_K);
    }

    let mut kept: Vec<FaceRow> = Vec::new();
    for cand in candidates {
        let box_c = cand.box_xywh();
        if !kept
            .iter()
            .any(|existing| box_iou(box_c, existing.box_xywh()) > YUNET_NMS_THRESHOLD)
        {
            kept.push(cand);
        }
    }
    Ok(kept)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tempfile::TempDir;

    /// Return `true` when any directory entry ends in `.part` (the real temp name is
    /// `.{filename}.{pid}.part`, so `with_extension("part")` never matches it).
    fn has_part_file(dir: &Path) -> bool {
        fs::read_dir(dir)
            .expect("read temp dir")
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().ends_with(".part"))
    }

    #[test]
    fn yunet_backend_labels_are_stable() {
        assert_eq!(YunetBackend::DirectMl.as_str(), "directml");
        assert_eq!(YunetBackend::Cpu.as_str(), "cpu");
    }

    #[test]
    fn fixed_sessions_reuse_frequent_shapes_and_only_replace_stale_ones() {
        let mut cache = ShapeCache::new();
        for i in 0..MAX_FIXED_SESSIONS {
            let shape = (320 + 32 * i, 512);
            for _ in 1..MIN_SHAPE_USES {
                assert!(cache.get_or_build(shape, || Ok(i)).unwrap().is_none());
            }
            assert_eq!(
                cache.get_or_build(shape, || Ok(i)).unwrap().copied(),
                Some(i)
            );
        }
        let other = (1024, 768);
        for _ in 0..MIN_SHAPE_USES {
            assert!(cache.get_or_build(other, || Ok(99)).unwrap().is_none());
        }
        for _ in 0..SHAPE_HISTORY {
            let hit = cache.get_or_build((320, 512), || Ok(88)).unwrap();
            assert_eq!(hit.copied(), Some(0));
        }
        for _ in 0..MIN_SHAPE_USES {
            cache.get_or_build(other, || Ok(99)).unwrap();
        }
        assert_eq!(cache.entries.len(), MAX_FIXED_SESSIONS);
        assert_eq!(
            cache.get_or_build(other, || Ok(88)).unwrap().copied(),
            Some(99)
        );
        assert_eq!(
            cache.get_or_build((320, 512), || Ok(88)).unwrap().copied(),
            Some(0)
        );
    }

    fn synthetic_outputs() -> Vec<Vec<f32>> {
        // Model layout: class[3], obj[3], bbox[12], kps[12] on a 32x32 canvas
        // (stride-8 grid is 4x4; other strides stay zeroed).
        let mut grouped: Vec<Vec<f32>> = vec![Vec::new(); EXPECTED_OUTPUT_TENSORS];
        for s_idx in 0..3 {
            let n = (32 / STRIDES[s_idx]).pow(2);
            grouped[s_idx] = vec![0.0; n];
            grouped[3 + s_idx] = vec![0.0; n];
            grouped[6 + s_idx] = vec![0.0; n * 4];
            grouped[9 + s_idx] = vec![0.0; n * 10];
        }
        // Stride-8 cells: idx0 score 1.0, idx1 score 0.9, idx4 overlapping
        // duplicate score 0.95, idx2 below threshold. Scores are sqrt(class*obj).
        grouped[0][0] = 1.0;
        grouped[3][0] = 1.0;
        grouped[6][0..4].copy_from_slice(&[0.5, 0.5, 0.0, 0.0]);
        grouped[0][1] = 0.81;
        grouped[3][1] = 1.0;
        grouped[6][4..8].copy_from_slice(&[0.5, 0.5, 0.0, 0.0]);
        grouped[0][4] = 0.9025;
        grouped[3][4] = 1.0;
        grouped[6][16..20].copy_from_slice(&[0.5, 0.0, 0.0, 0.0]);
        grouped[0][2] = 0.01;
        grouped[3][2] = 1.0;
        grouped
    }

    #[test]
    fn decode_yunet_outputs_keeps_top_scored_non_overlapping() {
        let tensors = synthetic_outputs();
        let refs: [&[f32]; EXPECTED_OUTPUT_TENSORS] =
            std::array::from_fn(|i| tensors[i].as_slice());
        let kept = decode_yunet_outputs(&refs, 32, 32, 0.8).unwrap();
        assert_eq!(kept.len(), 2);
        assert!((kept[0].score - 1.0).abs() < 1e-6);
        assert_eq!(
            (kept[0].x, kept[0].y, kept[0].w, kept[0].h),
            (0.0, 0.0, 8.0, 8.0)
        );
        assert!((kept[1].score - 0.9).abs() < 1e-5);
        assert_eq!((kept[1].x, kept[1].y), (8.0, 0.0));
    }

    #[test]
    fn decode_yunet_outputs_rejects_short_tensors() {
        let mut tensors = synthetic_outputs();
        tensors[2].clear();
        let refs: [&[f32]; EXPECTED_OUTPUT_TENSORS] =
            std::array::from_fn(|i| tensors[i].as_slice());
        let err = decode_yunet_outputs(&refs, 32, 32, 0.8).unwrap_err();
        assert!(
            matches!(err, FaceFilterError::Onnx(msg) if msg.contains("unexpected tensor length"))
        );
    }

    #[test]
    fn fill_bgr_nchw_padded_overwrites_stale_margins_with_zero() {
        let mut buf = vec![999.0_f32; 3 * 4 * 4];
        let rgb = [30u8, 20, 10, 60, 50, 40]; // 2x1 RGB
        fill_bgr_nchw_padded(&rgb, 2, 1, 4, 4, &mut buf);
        let plane = 16;
        // Row 0 pixels written; cols 2..4 zeroed; rows 1..4 zeroed.
        assert!((buf[0] - 10.0).abs() < f32::EPSILON);
        assert!((buf[1] - 40.0).abs() < f32::EPSILON);
        assert!(buf[2..16].iter().all(|&v| v == 0.0));
        assert!((buf[plane] - 20.0).abs() < f32::EPSILON);
        assert!((buf[plane + 1] - 50.0).abs() < f32::EPSILON);
        assert!(buf[plane + 2..2 * plane].iter().all(|&v| v == 0.0));
        assert!((buf[2 * plane] - 30.0).abs() < f32::EPSILON);
        assert!((buf[2 * plane + 1] - 60.0).abs() < f32::EPSILON);
        assert!(buf[2 * plane + 2..3 * plane].iter().all(|&v| v == 0.0));
    }

    #[test]
    fn test_ensure_yunet_model_validation_and_callback_download() {
        let dir = TempDir::new().unwrap();

        let missing = dir.path().join("missing.onnx");
        assert!(matches!(
            verify_yunet_model(&missing),
            Err(FaceFilterError::ModelMissing { .. })
        ));

        let bad_magic = dir.path().join("bad_magic.onnx");
        fs::write(&bad_magic, vec![0u8; 250_000]).unwrap();
        assert!(matches!(
            verify_yunet_model(&bad_magic),
            Err(FaceFilterError::VerificationFailed { .. })
        ));
        assert!(matches!(
            ensure_yunet_model_with(&bad_magic, |_, _| Ok(())),
            Err(FaceFilterError::VerificationFailed { .. })
        ));

        let bad_hash = dir.path().join("bad_hash.onnx");
        let mut payload = vec![0x08u8];
        payload.resize(usize::try_from(YUNET_MIN_BYTES).unwrap(), 0xAA);
        fs::write(&bad_hash, &payload).unwrap();
        assert!(matches!(
            verify_yunet_model(&bad_hash),
            Err(FaceFilterError::VerificationFailed { .. })
        ));
        assert!(matches!(
            ensure_yunet_model_with(&bad_hash, |_, _| Ok(())),
            Err(FaceFilterError::VerificationFailed { .. })
        ));

        let hex = bytes_to_lower_hex(&Sha256::digest(&payload));

        // Cached valid model succeeds without invoking the download callback.
        let valid = dir.path().join("ok.onnx");
        fs::write(&valid, &payload).unwrap();
        let called = AtomicBool::new(false);
        assert_eq!(
            ensure_yunet_model_with_expected(&valid, "https://unused", &hex, |_, _| {
                called.store(true, Ordering::SeqCst);
                Ok(())
            })
            .unwrap(),
            valid
        );
        assert!(!called.load(Ordering::SeqCst));

        // Truncated download cleans up .part and reports DownloadTruncated.
        let trunc_target = dir.path().join("trunc.onnx");
        assert!(matches!(
            ensure_yunet_model_with_expected(
                &trunc_target,
                "https://example/m.onnx",
                &hex,
                |_, w| {
                    w.write_all(&[0x08; 32])?;
                    Ok(())
                }
            ),
            Err(FaceFilterError::DownloadTruncated { size: 32 })
        ));
        assert!(!trunc_target.exists());
        assert!(!has_part_file(dir.path()));

        // One byte below the minimum triggers a download. Failure preserves the cache.
        let err_target = dir.path().join("err.onnx");
        let short = &payload[..payload.len() - 1];
        fs::write(&err_target, short).unwrap();
        assert!(matches!(
            ensure_yunet_model_with(&err_target, |url, _| {
                assert_eq!(
                    url.rsplit('/').next(),
                    YUNET_DEFAULT_REL_PATH.rsplit('/').next()
                );
                Err(FaceFilterError::DownloadFailed("boom".to_owned()))
            }),
            Err(FaceFilterError::DownloadFailed(_))
        ));
        assert_eq!(fs::read(&err_target).unwrap(), short);
        assert!(!has_part_file(dir.path()));

        // Successful callback download verifies hash and atomically installs model.
        let dl_target = dir.path().join("nested").join("downloaded.onnx");
        let got_url = std::cell::RefCell::new(String::new());
        let installed = ensure_yunet_model_with_expected(
            &dl_target,
            "https://example/yunet.onnx",
            &hex,
            |url, w| {
                *got_url.borrow_mut() = url.to_owned();
                w.write_all(&payload)?;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(installed, dl_target);
        assert_eq!(got_url.borrow().as_str(), "https://example/yunet.onnx");
        assert_eq!(fs::read(&dl_target).unwrap(), payload);
        assert!(!has_part_file(dl_target.parent().expect("target parent")));
    }
}
