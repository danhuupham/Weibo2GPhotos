//! `YuNet` ONNX face detector via ONNX Runtime (`ort`) with native WebGPU acceleration
//! and CPU fallback, plus SHA-256 model verification.
//!
//! Key items: `FaceRow`, `FaceFilterError`, `verify_yunet_model`.

#[cfg(any(all(windows, feature = "legacy-directml"), test))]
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
use w2g_core::config_profiles::InferenceDevice;
use w2g_core::lock_mutex;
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
#[cfg(any(all(windows, feature = "legacy-directml"), test))]
const MAX_FIXED_SESSIONS: usize = 4;
#[cfg(any(all(windows, feature = "legacy-directml"), test))]
const SHAPE_HISTORY: usize = 32;
#[cfg(any(all(windows, feature = "legacy-directml"), test))]
const MIN_SHAPE_USES: usize = 4;
#[cfg(any(all(windows, feature = "legacy-directml"), test))]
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
        self.in_source_frame(factor, factor, 0.0)
    }

    /// Map a full-width view to its source, including integer resize rounding
    /// on each axis and its vertical position within the original photo.
    pub(crate) fn in_source_frame(&self, sx: f32, sy: f32, top: f32) -> Self {
        Self {
            x: self.x * sx,
            y: self.y * sy + top,
            w: self.w * sx,
            h: self.h * sy,
            re_x: self.re_x * sx,
            re_y: self.re_y * sy + top,
            le_x: self.le_x * sx,
            le_y: self.le_y * sy + top,
            nose_x: self.nose_x * sx,
            nose_y: self.nose_y * sy + top,
            rm_x: self.rm_x * sx,
            rm_y: self.rm_y * sy + top,
            lm_x: self.lm_x * sx,
            lm_y: self.lm_y * sy + top,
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
    /// Observed provider of an existing session. Never start a session or block inference for diagnostics.
    fn session_device(&self) -> Option<String> {
        None
    }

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
    WebGpu,
    DirectMl,
    Cpu,
}

impl YunetBackend {
    /// Short lowercase backend label for structured logs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WebGpu => "webgpu",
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
    #[cfg(any(
        windows,
        all(target_os = "linux", target_arch = "x86_64", target_env = "gnu")
    ))]
    let builder = ort::init();
    #[cfg(not(any(
        windows,
        all(target_os = "linux", target_arch = "x86_64", target_env = "gnu")
    )))]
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

#[cfg(all(windows, feature = "legacy-directml"))]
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

#[cfg(feature = "native-webgpu")]
mod webgpu_bundle;

/// Enumerate selectable physical GPU keys and names from the actual inference runtime.
/// Discovery never downloads a model or reads library data. A build without native
/// WebGPU has no manually selectable adapters, including the legacy DirectML build.
///
/// # Errors
/// Returns a diagnostic if the packaged accelerator cannot be loaded or probed.
pub fn inference_adapters() -> Result<Vec<(String, String)>, FaceFilterError> {
    #[cfg(feature = "native-webgpu")]
    {
        webgpu_bundle::prepare_runtime().map_err(FaceFilterError::Onnx)?;
        w2g_native_webgpu::adapters().map_err(|e| FaceFilterError::Onnx(e.into()))
    }
    #[cfg(not(feature = "native-webgpu"))]
    {
        Ok(Vec::new())
    }
}

#[cfg(feature = "native-webgpu")]
fn build_webgpu(
    env: &Environment,
    model: &[u8],
    key: Option<&str>,
    profile: Option<&Path>,
) -> Result<OrtSessionState, FaceFilterError> {
    use ort::ep::ArbitrarilyConfigurableExecutionProvider as _;
    webgpu_bundle::prepare_runtime().map_err(FaceFilterError::Onnx)?;
    let device = w2g_native_webgpu::open(key).map_err(|e| FaceFilterError::Onnx(e.into()))?;
    let (context, instance, gpu) = device.ort_context();
    // deviceId identifies the ORT *context*, not hardware. Pass retained handles
    // from the actual selected adapter; never assume ordering from OS enumeration.
    let provider = ep::WebGPU::default()
        .with_device_id(i32::from(context))
        .with_arbitrary_config("webgpuInstance", instance)
        .with_arbitrary_config("webgpuDevice", gpu)
        .build()
        .error_on_failure();
    let make_session = || -> ort::Result<Session> {
        let mut builder = Session::builder(env)?
            .with_optimization_level(GraphOptimizationLevel::Level3)?
            .with_parallel_execution(false)?
            .with_memory_pattern(false)?
            .with_inter_threads(1)?
            .with_intra_threads(1)?
            .with_execution_providers([provider])?;
        if let Some(path) = profile {
            builder = builder.with_profiling(path)?;
        }
        builder.commit_from_memory(model)
    };
    let session =
        make_session().map_err(|e| FaceFilterError::Onnx(format!("create WebGPU session: {e}")))?;
    log_info(
        "media.yunet",
        Some("yunet_session_ready"),
        &[
            ("backend", LogFieldValue::from("webgpu")),
            ("adapter", LogFieldValue::from(device.name())),
        ],
        "YuNet initialized on the selected physical WebGPU adapter; unsupported operators may run on CPU.",
    );
    let mut state = OrtSessionState::new(session, YunetBackend::WebGpu);
    state.device = Some(device);
    Ok(state)
}

fn build_yunet_session_from_bytes(
    model_bytes: &[u8],
    preference: &InferenceDevice,
) -> Result<OrtSessionState, FaceFilterError> {
    let env = ort_environment()?;
    if !matches!(preference, InferenceDevice::Cpu) {
        #[cfg(feature = "native-webgpu")]
        {
            let key = match preference {
                InferenceDevice::Gpu(key) => Some(key.as_str()),
                _ => None,
            };
            match build_webgpu(&env, model_bytes, key, None) {
                Ok(state) => return Ok(state),
                Err(e) => log_warn(
                    "media.yunet",
                    Some("yunet_webgpu_fallback"),
                    &[("reason", LogFieldValue::from(e.to_string()))],
                    "Requested WebGPU accelerator unavailable. YuNet is using CPU.",
                ),
            }
        }
        #[cfg(all(windows, feature = "legacy-directml", not(feature = "native-webgpu")))]
        if matches!(preference, InferenceDevice::Auto) {
            match build_directml_session(&env, model_bytes, None) {
                Ok(session) => {
                    log_info(
                        "media.yunet",
                        Some("yunet_session_ready"),
                        &[("backend", LogFieldValue::from("directml"))],
                        "YuNet initialized on legacy DirectML.",
                    );
                    return Ok(OrtSessionState::new(session, YunetBackend::DirectMl));
                }
                Err(e) => log_warn(
                    "media.yunet",
                    Some("yunet_directml_fallback"),
                    &[("reason", LogFieldValue::from(e.to_string()))],
                    "DirectML unavailable. YuNet is using CPU.",
                ),
            }
        }
        #[cfg(not(feature = "native-webgpu"))]
        if matches!(preference, InferenceDevice::Gpu(_)) {
            log_warn(
                "media.yunet",
                Some("yunet_webgpu_fallback"),
                &[],
                "The saved GPU is unavailable in this build. YuNet is using CPU.",
            );
        }
    }
    let session = build_cpu_session(&env, model_bytes)
        .map_err(|e| FaceFilterError::Onnx(format!("create CPU ONNX session: {e}")))?;
    log_info(
        "media.yunet",
        Some("yunet_session_ready"),
        &[("backend", LogFieldValue::from("cpu"))],
        "YuNet ONNX Runtime session initialized on CPU.",
    );
    Ok(OrtSessionState::new(session, YunetBackend::Cpu))
}

// DirectML can optimize a fixed shape at session creation. Avoid compiling for rare sizes.
#[cfg(any(all(windows, feature = "legacy-directml"), test))]
struct ShapeCache<T> {
    recent: VecDeque<InputShape>,
    entries: Vec<(InputShape, T)>,
}

#[cfg(any(all(windows, feature = "legacy-directml"), test))]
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

#[cfg(all(windows, feature = "legacy-directml"))]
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
    #[cfg(all(windows, feature = "legacy-directml"))]
    fixed: Option<ShapeCache<Session>>,
    // Rust drops fields in declaration order: release the session before the
    // native handle owner and its reusable ORT context ID.
    #[cfg(feature = "native-webgpu")]
    device: Option<w2g_native_webgpu::NativeDevice>,
}

impl OrtSessionState {
    fn device_label(&self) -> String {
        match self.backend {
            YunetBackend::Cpu => "CPU".into(),
            YunetBackend::DirectMl => "DirectML".into(),
            YunetBackend::WebGpu => {
                #[cfg(feature = "native-webgpu")]
                if let Some(device) = self.device.as_ref() {
                    return format!("WebGPU · {}", device.name());
                }
                "WebGPU".into()
            }
        }
    }

    fn new(session: Session, backend: YunetBackend) -> Self {
        Self {
            session,
            backend,
            scratch: Vec::new(),
            #[cfg(all(windows, feature = "legacy-directml"))]
            fixed: (backend == YunetBackend::DirectMl).then(ShapeCache::new),
            #[cfg(feature = "native-webgpu")]
            device: None,
        }
    }
}

/// An offline YuNet model with explicit, physical GPU selection and a CPU fallback.
pub struct OrtYunetDetector {
    model_path: PathBuf,
    // Only retain model bytes for hardware sessions which may need to retry on CPU.
    recovery_model: Option<Box<[u8]>>,
    // Short-lived snapshot lock, independent of tensor preparation and ONNX execution.
    device_label: Mutex<String>,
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
    fn from_verified_path(
        verified: PathBuf,
        preference: &InferenceDevice,
    ) -> Result<Self, FaceFilterError> {
        let bytes = fs::read(&verified)?;
        let state = build_yunet_session_from_bytes(&bytes, preference)?;
        Ok(Self {
            model_path: verified,
            recovery_model: (state.backend != YunetBackend::Cpu).then(|| bytes.into_boxed_slice()),
            device_label: Mutex::new(state.device_label()),
            state: Mutex::new(state),
        })
    }

    /// Load and verify an already-cached `YuNet` ONNX model from `model_path` without network I/O.
    ///
    /// # Errors
    /// Returns [`FaceFilterError`] when `model_path` is missing, fails verification, or cannot load.
    pub fn from_path(model_path: &Path) -> Result<Self, FaceFilterError> {
        Self::from_path_with_device(model_path, &InferenceDevice::Auto)
    }

    /// Verify and load a cached model with a specific processor preference; never downloads it.
    ///
    /// # Errors
    /// Returns an error for a missing, invalid or unloadable model.
    pub fn from_path_with_device(
        model_path: &Path,
        preference: &InferenceDevice,
    ) -> Result<Self, FaceFilterError> {
        Self::from_verified_path(verify_yunet_model(model_path)?, preference)
    }

    /// Load the model using the cache and download rules of [`ensure_yunet_model_with`].
    ///
    /// # Errors
    /// Returns [`FaceFilterError`] if downloading, verifying, or loading the model fails.
    pub fn from_path_with_downloader<F>(
        model_path: &Path,
        preference: &InferenceDevice,
        download: F,
    ) -> Result<Self, FaceFilterError>
    where
        F: FnOnce(&str, &mut dyn Write) -> Result<(), FaceFilterError>,
    {
        let verified = ensure_yunet_model_with(model_path, download)?;
        Self::from_verified_path(verified, preference)
    }

    /// Identity verified from the allocated native GPU; CPU and legacy sessions
    /// have no verifiable WebGPU device, including after runtime fallback.
    #[must_use]
    pub fn effective_gpu_key(&self) -> Option<String> {
        #[cfg(feature = "native-webgpu")]
        {
            lock_mutex(&self.state)
                .device
                .as_ref()
                .and_then(|device| device.effective_key().map(str::to_owned))
        }
        #[cfg(not(feature = "native-webgpu"))]
        {
            None
        }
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
    fn session_device(&self) -> Option<String> {
        Some(lock_mutex(&self.device_label).clone())
    }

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
        let OrtSessionState {
            session,
            backend,
            scratch,
            #[cfg(all(windows, feature = "legacy-directml"))]
            fixed,
            #[cfg(feature = "native-webgpu")]
            device,
        } = &mut *guard;
        fill_bgr_nchw_padded(rgb, width, height, w_pad, h_pad, scratch);
        let tensor_data = &scratch[..needed];

        #[cfg(all(windows, feature = "legacy-directml"))]
        if let (Some(cache), Some(model)) = (fixed.as_mut(), self.recovery_model.as_deref()) {
            match cache.run((w_pad, h_pad), model, tensor_data, score_threshold) {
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
        let output = run_and_decode_yunet(session, tensor_data, h_pad, w_pad, score_threshold);
        if output.is_ok() || *backend == YunetBackend::Cpu {
            return output;
        }
        let Some(model) = self.recovery_model.as_deref() else {
            return output;
        };
        #[cfg(all(windows, feature = "legacy-directml"))]
        if *backend == YunetBackend::DirectMl {
            // Preserve legacy GPU sleep/driver-reset recovery: try one fresh
            // DirectML session before permanently switching this detector to CPU.
            *fixed = None;
            if let Ok(rebuilt) = build_directml_session(&ort_environment()?, model, None) {
                *session = rebuilt;
                if let Ok(rows) =
                    run_and_decode_yunet(session, tensor_data, h_pad, w_pad, score_threshold)
                {
                    *fixed = Some(ShapeCache::new());
                    return Ok(rows);
                }
            }
        }
        log_warn(
            "media.yunet",
            Some("yunet_session_recover"),
            &[("backend", LogFieldValue::from(backend.as_str()))],
            "Hardware inference failed. Switching to CPU and retrying the same image.",
        );
        *session = build_cpu_session(&ort_environment()?, model)
            .map_err(|e| FaceFilterError::Onnx(format!("rebuild YuNet CPU session: {e}")))?;
        *backend = YunetBackend::Cpu;
        *lock_mutex(&self.device_label) = "CPU".into();
        #[cfg(all(windows, feature = "legacy-directml"))]
        {
            *fixed = None;
        }
        #[cfg(feature = "native-webgpu")]
        {
            *device = None;
        }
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
mod tests;
