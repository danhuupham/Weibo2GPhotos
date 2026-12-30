//! Offline, end-to-end diagnostic using a geometric test drawing (not a personal photo).

use crate::yunet::{FaceFilterError, OrtYunetDetector, YunetBackend, YunetDetector};
use std::path::Path;
use w2g_core::config_profiles::InferenceDevice;

/// Effective routing observed after a real inference, not just the requested preference.
pub struct InferenceReport {
    /// Provider which finished the inference.
    pub backend: YunetBackend,
    /// CPU, legacy DirectML, or the allocated device's persistable identity.
    /// Auto can use a real GPU whose driver offers no stable identifier.
    pub device: Option<String>,
    /// Number of faces recognized in the fixed geometric drawing.
    pub face_count: usize,
}

/// Run the normal verified detector on a fixed synthetic portrait. The deliberately
/// low diagnostic threshold is not the user's screening policy. Read the backend
/// *after* inference so a device-loss retry is reported accurately.
///
/// # Errors
/// Returns an error for missing/bad models, failed inference or a missing expected face.
pub fn check(path: &Path, device: &InferenceDevice) -> Result<InferenceReport, FaceFilterError> {
    let detector = OrtYunetDetector::from_path_with_device(path, device)?;
    let (pixels, width, height) =
        crate::decode::decode_rgb8(include_bytes!("inference_check/synthetic-portrait.png"))
            .ok_or_else(|| FaceFilterError::Onnx("invalid bundled diagnostic image".into()))?;
    let count = detector
        .detect_rgb(&pixels, width as usize, height as usize, 0.05)?
        .len();
    if count == 0 {
        return Err(FaceFilterError::Onnx(
            "no face in the synthetic portrait diagnostic".into(),
        ));
    }
    let backend = detector.backend();
    let device = match backend {
        YunetBackend::WebGpu => detector
            .effective_gpu_key()
            .map(|key| String::from(InferenceDevice::Gpu(key))),
        YunetBackend::Cpu | YunetBackend::DirectMl => Some(backend.as_str().to_owned()),
    };
    Ok(InferenceReport {
        backend,
        device,
        face_count: count,
    })
}
