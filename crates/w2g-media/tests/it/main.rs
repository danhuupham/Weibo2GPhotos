//! Deterministic golden vector tests for perceptual hashing and offline `YuNet` ONNX inference.

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use w2g_media::phash::{compute_phash_from_bytes, compute_phash_from_gray};
    use w2g_media::phash_index::hamming_distance;
    use w2g_media::yunet::{
        OrtYunetDetector, YUNET_DEFAULT_REL_PATH, YunetDetector, has_expected_hash, has_onnx_magic,
    };

    fn deterministic_gray(width: usize, height: usize, seed: u64) -> Vec<u8> {
        let mut state = seed | 1;
        let mut buf = Vec::with_capacity(width * height);
        for _ in 0..(width * height) {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            buf.push((state >> 56) as u8);
        }
        buf
    }

    fn encode_png_gray(gray: &[u8], width: u32, height: u32) -> Vec<u8> {
        let img =
            image::GrayImage::from_raw(width, height, gray.to_vec()).expect("valid gray buffer");
        let mut out = Vec::new();
        image::DynamicImage::ImageLuma8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .expect("png encode");
        out
    }

    fn resolve_git_common_repo_root(repo_root: &Path) -> Option<PathBuf> {
        let dot_git = repo_root.join(".git");
        if !dot_git.is_file() {
            return None;
        }
        let raw = std::fs::read_to_string(dot_git).ok()?;
        let gitdir = raw.trim().strip_prefix("gitdir:")?.trim();
        let resolved = if Path::new(gitdir).is_absolute() {
            PathBuf::from(gitdir)
        } else {
            repo_root.join(gitdir)
        };
        resolved
            .ancestors()
            .find(|p| p.file_name().and_then(|n| n.to_str()) == Some(".git"))
            .and_then(Path::parent)
            .map(Path::to_path_buf)
    }

    fn find_offline_yunet_model() -> Option<PathBuf> {
        let model_rel = Path::new(YUNET_DEFAULT_REL_PATH);
        let repo_root = Path::new("../..");
        let mut candidates = Vec::new();
        if let Some(env_path) = std::env::var_os("W2G_YUNET_MODEL_PATH")
            && !env_path.is_empty()
        {
            candidates.push(PathBuf::from(env_path));
        }
        candidates.push(repo_root.join(model_rel));
        if let Some(common_root) = resolve_git_common_repo_root(repo_root) {
            candidates.push(common_root.join(model_rel));
        }
        candidates.push(std::env::temp_dir().join(model_rel.file_name()?));
        candidates.into_iter().find(|candidate| candidate.is_file())
    }

    #[test]
    fn test_phash_golden_vectors_zero_hamming_diff() {
        let cases = [
            (101usize, 73usize, 1001u64, 0xc36e_1ef3_ab4a_4c82u64),
            (17, 23, 2002, 0xc57c_21c9_dc4c_1d5b),
            (400, 400, 3003, 0xbc6b_93b0_507a_23d3),
            (640, 480, 4004, 0xa095_132a_702f_fb9b),
            (1200, 800, 5005, 0xc50a_5f41_14ca_9faf),
        ];

        for &(w, h, seed, expected_hash) in &cases {
            let gray = deterministic_gray(w, h, seed);
            let h_gray = compute_phash_from_gray(&gray, w, h, 8, 4).unwrap();
            let png = encode_png_gray(&gray, w as u32, h as u32);
            let h_png = compute_phash_from_bytes(&png).unwrap();
            assert_eq!(h_gray, h_png, "gray vs png mismatch for {w}x{h}");
            assert_eq!(
                hamming_distance(h_gray, expected_hash),
                0,
                "golden pHash mismatch for {w}x{h}: rust={h_gray:016x} expected={expected_hash:016x}"
            );
        }
    }

    fn synthetic_rgb_face() -> (Vec<u8>, usize, usize) {
        // Both dimensions require zero-padding.
        let width = 333usize;
        let height = 250usize;
        let mut rgb = vec![0u8; width * height * 3];
        for row in 0..height {
            for col in 0..width {
                let idx = (row * width + col) * 3;
                let mut blue = 180u8;
                let mut green = 190u8;
                let mut red = 210u8;

                let dx = (col as f32 - 160.0) / 50.0;
                let dy = (row as f32 - 125.0) / 65.0;
                if dx * dx + dy * dy <= 1.0 {
                    blue = 160;
                    green = 180;
                    red = 220;
                }
                if ((col as f32 - 140.0).powi(2) + (row as f32 - 110.0).powi(2)) <= 36.0
                    || ((col as f32 - 180.0).powi(2) + (row as f32 - 110.0).powi(2)) <= 36.0
                {
                    blue = 40;
                    green = 40;
                    red = 40;
                }
                let mdx = (col as f32 - 160.0) / 15.0;
                let mdy = (row as f32 - 150.0) / 6.0;
                if row >= 150 && mdx * mdx + mdy * mdy <= 1.0 {
                    blue = 80;
                    green = 80;
                    red = 160;
                }
                rgb[idx] = red;
                rgb[idx + 1] = green;
                rgb[idx + 2] = blue;
            }
        }
        (rgb, width, height)
    }

    #[test]
    fn cpu_override_and_missing_gpu_use_real_cpu_inference_on_the_same_image() {
        use w2g_core::config_profiles::InferenceDevice;
        use w2g_media::yunet::YunetBackend;
        let model = find_offline_yunet_model().expect("pinned offline YuNet model");
        let (rgb, w, h) = synthetic_rgb_face();
        let cpu = OrtYunetDetector::from_path_with_device(&model, &InferenceDevice::Cpu).unwrap();
        let missing = OrtYunetDetector::from_path_with_device(
            &model,
            &InferenceDevice::Gpu("missing-adapter".into()),
        )
        .unwrap();
        assert_eq!(cpu.backend(), YunetBackend::Cpu);
        assert_eq!(missing.backend(), YunetBackend::Cpu);
        assert!(cpu.effective_gpu_key().is_none());
        assert!(missing.effective_gpu_key().is_none());
        let expected = cpu.detect_rgb(&rgb, w, h, 0.05).unwrap();
        assert!(!expected.is_empty());
        assert_eq!(missing.detect_rgb(&rgb, w, h, 0.05).unwrap(), expected);
    }

    #[cfg(feature = "native-webgpu")]
    #[test]
    #[ignore = "requires a physical WebGPU adapter and the pinned offline model"]
    fn physical_gpu_and_cpu_agree_on_portrait_and_empty_frame() {
        use w2g_core::config_profiles::InferenceDevice;
        use w2g_media::face_filter::{ClearFaceFilter, FacePolicy};
        use w2g_media::yunet::{YunetBackend, inference_adapters};
        let model = find_offline_yunet_model().expect("pinned offline YuNet model");
        let cards = inference_adapters().unwrap();
        let policy = FacePolicy::new(0.05, 0.01, true, 0.65);
        // Match the app's real per-frame filtering, not just output tensor shapes.
        let frame = synthetic_rgb_face();
        let blank = (vec![128u8; frame.1 * frame.2 * 3], frame.1, frame.2);
        let reference =
            OrtYunetDetector::from_path_with_device(&model, &InferenceDevice::Cpu).unwrap();
        let cpu = ClearFaceFilter::with_detector(
            OrtYunetDetector::from_path_with_device(&model, &InferenceDevice::Cpu).unwrap(),
            0.05,
            0.01,
            true,
            0.65,
        );
        let mut effective = std::collections::BTreeSet::new();
        let routes = std::iter::once(InferenceDevice::Auto)
            .chain(cards.into_iter().map(|(key, _)| InferenceDevice::Gpu(key)));
        for route in routes {
            let gpu_detector = OrtYunetDetector::from_path_with_device(&model, &route).unwrap();
            assert_eq!(gpu_detector.backend(), YunetBackend::WebGpu);
            for (expected, (rgb, w, h)) in [(1, &frame), (0, &blank)] {
                let gpu_faces = gpu_detector.detect_rgb(rgb, *w, *h, 0.05).unwrap();
                let cpu_faces = reference.detect_rgb(rgb, *w, *h, 0.05).unwrap();
                assert_eq!(cpu_faces.len(), expected);
                assert_eq!(gpu_faces.len(), cpu_faces.len());
                for (gpu, cpu) in gpu_faces.iter().zip(cpu_faces) {
                    assert!((gpu.score - cpu.score).abs() < 1e-3);
                    assert!((gpu.x - cpu.x).abs() < 1.0 && (gpu.y - cpu.y).abs() < 1.0);
                }
                assert_eq!(
                    gpu_detector.backend(),
                    YunetBackend::WebGpu,
                    "CPU recovery is not a hardware pass"
                );
            }
            if let InferenceDevice::Gpu(key) = route {
                let actual = gpu_detector
                    .effective_gpu_key()
                    .expect("selected GPU lost its instance identity");
                assert_eq!(actual, key, "inference used the wrong physical adapter");
                assert!(
                    effective.insert(actual),
                    "two selections resolved to the same hardware"
                );
            }
            let gpu = ClearFaceFilter::with_detector(gpu_detector, 0.05, 0.01, true, 0.65);
            for (rgb, w, h) in [&frame, &blank] {
                let a = cpu.analyze_rgb_with_policy(rgb, *w as u32, *h as u32, policy);
                let b = gpu.analyze_rgb_with_policy(rgb, *w as u32, *h as u32, policy);
                assert_eq!(a.verdict, b.verdict);
                assert_eq!(a.face_count, b.face_count);
                assert_eq!(
                    gpu.backend(),
                    YunetBackend::WebGpu,
                    "screening parity cannot pass through CPU fallback"
                );
            }
        }
    }

    #[test]
    fn test_yunet_ort_synthetic_face_offline() {
        let model_path = find_offline_yunet_model().expect(
            "offline YuNet ONNX model not found in workspace models/, repo models/, or temp dir",
        );
        assert!(has_onnx_magic(&model_path), "expected ONNX magic header");
        assert!(
            has_expected_hash(&model_path).expect("hash YuNet model"),
            "expected pinned YuNet SHA-256"
        );
        let detector = OrtYunetDetector::from_path(&model_path).expect("load ort yunet offline");
        let (rgb, width, height) = synthetic_rgb_face();

        let faces = detector
            .detect_rgb(&rgb, width, height, 0.05)
            .expect("ort inference");
        assert!(
            !faces.is_empty(),
            "expected OrtYunetDetector ({:?}) to detect synthetic face",
            detector.backend()
        );

        let face = faces[0];
        // Compare the dynamic session with repeated inference on the same padded shape.
        for _ in 0..4 {
            let repeated = detector.detect_rgb(&rgb, width, height, 0.05).unwrap();
            assert_eq!(repeated.len(), faces.len());
            let best = repeated[0];
            assert!((best.score - face.score).abs() < 1e-4);
            assert!((best.x - face.x).abs() < 0.1 && (best.y - face.y).abs() < 0.1);
            assert!((best.w - face.w).abs() < 0.1 && (best.h - face.h).abs() < 0.1);
        }
        assert!(
            face.score > 0.05 && face.score <= 1.0,
            "score={}",
            face.score
        );

        // Face box must lie around the synthetic oval centered at (160, 125), ~100x130.
        let cx = face.x + face.w * 0.5;
        let cy = face.y + face.h * 0.5;
        assert!((cx - 160.0).abs() < 25.0, "unexpected center x: {cx}");
        assert!((cy - 125.0).abs() < 25.0, "unexpected center y: {cy}");
        assert!(
            face.w >= 40.0 && face.w <= 180.0,
            "unexpected w: {}",
            face.w
        );
        assert!(
            face.h >= 40.0 && face.h <= 200.0,
            "unexpected h: {}",
            face.h
        );

        // Landmarks must be finite, within canvas bounds, and satisfy basic eye/mouth geometry.
        let eye_dist = (face.re_x - face.le_x).hypot(face.re_y - face.le_y);
        assert!(eye_dist > 15.0 && eye_dist < 80.0, "eye_dist={eye_dist}");
        assert!(
            face.re_x < face.le_x,
            "expected right eye left of left eye in image coords: {} vs {}",
            face.re_x,
            face.le_x
        );
        assert!(
            face.nose_y > face.re_y && face.nose_y < face.rm_y,
            "expected nose between eyes and mouth: eyes={}, nose={}, mouth={}",
            face.re_y,
            face.nose_y,
            face.rm_y
        );

        let blank = vec![128u8; 320 * 320 * 3];
        let faces = detector
            .detect_rgb(&blank, 320, 320, 0.8)
            .expect("square input");
        assert!(faces.is_empty(), "unexpected face on blank input");

        // Reuse the session with the face entirely below the first 640 rows.
        let mut portrait = vec![128u8; width * 640 * 3];
        portrait.extend_from_slice(&rgb);
        let faces = detector
            .detect_rgb(&portrait, width, height + 640, 0.05)
            .expect("portrait input");
        assert!(
            faces.iter().any(|f| (f.x + f.w * 0.5 - 160.0).abs() < 25.0
                && (f.y + f.h * 0.5 - 765.0).abs() < 25.0),
            "expected a face near (160, 765), got {faces:?}"
        );
        let again = detector.detect_rgb(&rgb, width, height, 0.05).unwrap();
        assert!((again[0].score - face.score).abs() < 1e-4);
        assert_eq!(
            detector
                .detect_rgb(&[], usize::MAX, 2, 0.3)
                .expect("overflow dims return empty"),
            Vec::new()
        );
    }

    #[test]
    fn long_strip_native_cpu_screens_synthetic_faces_and_preserves_full_frame_location() {
        use w2g_core::config_profiles::InferenceDevice;
        use w2g_media::face_filter::{ClearFaceFilter, FaceVerdict};
        let model = find_offline_yunet_model().expect("pinned offline YuNet model");
        let cpu = OrtYunetDetector::from_path_with_device(&model, &InferenceDevice::Cpu).unwrap();
        // This geometric drawing needs the same low diagnostic confidence as
        // the standalone inference fixture, not a change to production policy.
        let filter = ClearFaceFilter::with_detector(cpu, 0.05, 0.08, true, 0.05);
        let (drawing, w, _) = synthetic_rgb_face();
        let h = 3600;
        let mut rgb = [210, 190, 180].repeat(w * h);
        assert_eq!(
            filter.analyze_rgb(&rgb, w as u32, h as u32).verdict,
            FaceVerdict::NoFace
        );
        let late = 3100 * w * 3;
        rgb[late..late + drawing.len()].copy_from_slice(&drawing);
        let one = filter.analyze_rgb(&rgb, w as u32, h as u32);
        assert_eq!((one.verdict, one.face_count), (FaceVerdict::Ok, 1));
        // Compare against the actual model on the isolated last view. A detector
        // box on a drawing is not the outline of its painted oval: assert pixel-
        // accurate projection instead of assuming an exact face localization.
        let view_h = 2 * w;
        let view_top = h - view_h;
        let reference = filter.analyze_rgb(&rgb[view_top * w * 3..], w as u32, view_h as u32);
        let (rx, ry, rw, rh) = reference.best_box_norm.expect("face in isolated last view");
        let (x, y, bw, bh) = one.best_box_norm.expect("normalized face bounds");
        assert!((x - rx).abs() * (w as f64) < 1.0);
        assert!((bw - rw).abs() * (w as f64) < 1.0);
        assert!((y * h as f64 - (view_top as f64 + ry * view_h as f64)).abs() < 1.0);
        assert!((bh * h as f64 - rh * view_h as f64).abs() < 1.0);
        let center_y = (y + bh * 0.5) * h as f64;
        assert!(
            (3100.0..3350.0).contains(&center_y),
            "face outside the drawing: {one:?}"
        );
        // Paste the identical diagnostic scene at the same offset within the
        // first view. This isolates separation from the model's sensitivity
        // to stride alignment at the intentionally low 0.05 confidence.
        let early = late - view_top * w * 3;
        rgb[early..early + drawing.len()].copy_from_slice(&drawing);
        let two = filter.analyze_rgb(&rgb, w as u32, h as u32);
        assert_eq!((two.verdict, two.face_count), (FaceVerdict::MultiFace, 2));
    }

    #[test]
    fn test_score_for_dimensions_and_analyze_rgb() {
        use w2g_media::decode::decode_rgb8;
        use w2g_media::face_filter::{ClearFaceFilter, FaceFilterError, FaceRow, YunetDetector};

        struct FixedBoxDetector;
        impl YunetDetector for FixedBoxDetector {
            fn detect_rgb(
                &self,
                _rgb: &[u8],
                width: usize,
                height: usize,
                _score_threshold: f32,
            ) -> Result<Vec<FaceRow>, FaceFilterError> {
                let w = width as f32 * 0.30;
                let h = height as f32 * 0.30;
                let x = width as f32 * 0.35;
                let y = height as f32 * 0.35;
                Ok(vec![FaceRow {
                    x,
                    y,
                    w,
                    h,
                    re_x: x + w * 0.25,
                    re_y: y + h * 0.25,
                    le_x: x + w * 0.75,
                    le_y: y + h * 0.25,
                    nose_x: x + w * 0.5,
                    nose_y: y + h * 0.5,
                    rm_x: x + w * 0.3,
                    rm_y: y + h * 0.8,
                    lm_x: x + w * 0.7,
                    lm_y: y + h * 0.8,
                    score: 0.96,
                }])
            }
        }

        let filter = ClearFaceFilter::with_detector(FixedBoxDetector, 0.84, 0.055, true, 0.87);
        let mut img = image::RgbImage::from_fn(800, 1000, |x, _| {
            if x % 3 == 0 {
                image::Rgb([220, 60, 40])
            } else {
                image::Rgb([40, 120, 210])
            }
        });
        let mut small_jpg = Vec::new();
        image::DynamicImage::ImageRgb8(image::imageops::resize(
            &img,
            400,
            500,
            image::imageops::FilterType::Triangle,
        ))
        .write_to(
            &mut std::io::Cursor::new(&mut small_jpg),
            image::ImageFormat::Jpeg,
        )
        .unwrap();
        let preview_analysis = filter.analyze_bytes(&small_jpg);
        // Preview max dim < 960 -> photo_score=0, but rescoring for 1600x2000 recovers positive score.
        assert_eq!(preview_analysis.photo_score, 0.0);
        assert!(preview_analysis.score_for_dimensions(1600, 2000) > 50.0);

        // Full-res RGB analysis via analyze_rgb matches analyze_bytes.
        let mut big_jpg = Vec::new();
        img = image::RgbImage::from_fn(1000, 1000, |x, _| {
            if x % 2 == 0 {
                image::Rgb([220, 60, 40])
            } else {
                image::Rgb([40, 120, 210])
            }
        });
        image::DynamicImage::ImageRgb8(img)
            .write_to(
                &mut std::io::Cursor::new(&mut big_jpg),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        let from_bytes = filter.analyze_bytes(&big_jpg);
        let (rgb, w, h) = decode_rgb8(&big_jpg).expect("decode_rgb8");
        let from_rgb = filter.analyze_rgb(&rgb, w, h);
        assert_eq!(from_bytes.verdict, from_rgb.verdict);
        assert!((from_bytes.photo_score - from_rgb.photo_score).abs() < 1e-6);
    }
}
