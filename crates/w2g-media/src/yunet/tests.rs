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
    assert_eq!(YunetBackend::WebGpu.as_str(), "webgpu");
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
    let refs: [&[f32]; EXPECTED_OUTPUT_TENSORS] = std::array::from_fn(|i| tensors[i].as_slice());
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
    let refs: [&[f32]; EXPECTED_OUTPUT_TENSORS] = std::array::from_fn(|i| tensors[i].as_slice());
    let err = decode_yunet_outputs(&refs, 32, 32, 0.8).unwrap_err();
    assert!(matches!(err, FaceFilterError::Onnx(msg) if msg.contains("unexpected tensor length")));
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
        ensure_yunet_model_with_expected(&trunc_target, "https://example/m.onnx", &hex, |_, w| {
            w.write_all(&[0x08; 32])?;
            Ok(())
        }),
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

fn test_model_path() -> PathBuf {
    std::env::var_os("W2G_YUNET_MODEL_PATH").map_or_else(
        || {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join(YUNET_DEFAULT_REL_PATH)
        },
        PathBuf::from,
    )
}

#[test]
fn injected_session_error_retries_current_frame_and_stays_on_cpu() {
    // No physical GPU is required. The injected ORT session has the wrong input
    // shape, so the recovery path must re-run the original 96x96 tensor using
    // the valid dynamic model rather than losing or misclassifying this frame.
    let path = verify_yunet_model(&test_model_path()).unwrap();
    let bytes = fs::read(&path).unwrap();
    let env = ort_environment().unwrap();
    let fixed = Session::builder(&env)
        .unwrap()
        .with_dimension_override("width", 64)
        .unwrap()
        .with_dimension_override("height", 64)
        .unwrap()
        .with_execution_providers([ep::CPU::default().build()])
        .unwrap()
        .commit_from_memory(&bytes)
        .unwrap();
    let mut state = OrtSessionState::new(fixed, YunetBackend::WebGpu);
    let data = vec![128.0; 3 * 96 * 96];
    assert!(
        run_and_decode_yunet(&mut state.session, &data, 96, 96, 0.6).is_err(),
        "injection must really fail before testing fallback"
    );
    let detector = OrtYunetDetector {
        model_path: path,
        recovery_model: Some(bytes.into_boxed_slice()),
        device_label: Mutex::new(state.device_label()),
        state: Mutex::new(state),
    };
    {
        let _inference_in_progress = lock_mutex(&detector.state);
        assert_eq!(detector.session_device().as_deref(), Some("WebGPU"));
    }
    let frame = vec![128u8; 3 * 96 * 96];
    assert!(detector.detect_rgb(&frame, 96, 96, 0.6).unwrap().is_empty());
    assert_eq!(detector.backend(), YunetBackend::Cpu);
    assert_eq!(detector.session_device().as_deref(), Some("CPU"));
    assert!(detector.detect_rgb(&frame, 96, 96, 0.6).unwrap().is_empty());
}

#[cfg(feature = "native-webgpu")]
#[test]
#[ignore = "requires a physical WebGPU adapter and the pinned offline YuNet model"]
fn physical_webgpu_executes_yunet_nodes_not_just_session_registration() {
    // An explicit hardware acceptance test must fail when hardware is absent --
    // it must never count an unexecuted, mock or CPU-only graph as a pass.
    let cards = inference_adapters().unwrap();
    let model = fs::read(verify_yunet_model(&test_model_path()).unwrap()).unwrap();
    let environment = ort_environment().unwrap();
    let input = vec![0.0; 3 * 320 * 320];
    let temp = TempDir::new().unwrap();
    let mut effective = std::collections::BTreeSet::new();
    // Always check Auto, even if the OS cannot identify a stable slot.
    let routes = std::iter::once(None).chain(cards.iter().map(|(key, _)| Some(key.as_str())));
    for (index, key) in routes.enumerate() {
        let prefix = temp.path().join(format!("execution-{index}"));
        let mut state =
            build_webgpu(&environment, &model, key, Some(&prefix)).unwrap_or_else(|error| {
                panic!("could not create a real GPU session for {key:?}: {error}")
            });
        run_and_decode_yunet(&mut state.session, &input, 320, 320, 0.6).unwrap();
        let device = state.device.as_ref().expect("missing native WebGPU device");
        if let Some(key) = key {
            let actual = device
                .effective_key()
                .expect("selected GPU lost instance identity");
            assert_eq!(actual, key, "wrong physical device ran YuNet");
            assert!(
                effective.insert(actual.to_owned()),
                "different selections resolved to the same physical GPU"
            );
        }
        let profile = state.session.end_profiling().unwrap();
        let events: Vec<serde_json::Value> =
            serde_json::from_slice(&fs::read(profile).unwrap()).unwrap();
        assert!(
            events
                .iter()
                .any(|e| e["cat"] == "Node" && e["args"]["provider"] == "WebGpuExecutionProvider"),
            "no YuNet node ran on hardware route {key:?}"
        );
    }
}
