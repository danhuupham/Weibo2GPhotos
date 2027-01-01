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

// Read detections from solid red rectangles in the supplied RGB buffer. Unlike
// a queue of canned rows, this also exercises crop slicing and overlap mapping.
struct MarkerDetector;

impl YunetDetector for MarkerDetector {
    fn detect_rgb(
        &self,
        rgb: &[u8],
        width: usize,
        _height: usize,
        _threshold: f32,
    ) -> Result<Vec<FaceRow>, FaceFilterError> {
        let mut faces = Vec::new();
        let mut current = None;
        for (y, row) in rgb.chunks_exact(width * 3).enumerate() {
            let mut marks = row
                .as_chunks::<3>()
                .0
                .iter()
                .enumerate()
                .filter_map(|(x, pixel)| (*pixel == [255, 0, 0]).then_some(x));
            if let Some(left) = marks.next() {
                let right = marks.next_back().unwrap_or(left);
                current.get_or_insert((left, right + 1 - left, y));
            } else if let Some((x, size, top)) = current.take() {
                faces.push(face_row(
                    x as f32,
                    top as f32,
                    size as f32,
                    (y - top) as f32,
                    0.96,
                ));
            }
        }
        Ok(faces)
    }
}

fn marked_strip(top_rows: &[usize]) -> Vec<u8> {
    let mut rgb = [11, 99, 201].repeat(200 * 1200);
    for &top in top_rows {
        for y in top..top + 26 {
            for x in 70..96 {
                let i = (y * 200 + x) * 3;
                rgb[i..i + 3].copy_from_slice(&[255, 0, 0]);
            }
        }
    }
    rgb
}

#[test]
fn long_strip_overlapping_detections_map_to_one_full_frame_face() {
    let filter = ClearFaceFilter::with_detector(MarkerDetector, 0.85, 0.05, true, 0.90);
    let analysis = filter.analyze_rgb(&marked_strip(&[320]), 200, 1200);
    assert_eq!(
        (analysis.verdict, analysis.face_count),
        (FaceVerdict::Ok, 1)
    );
    assert_eq!(
        analysis.best_box_norm,
        Some((70.0 / 200.0, 320.0 / 1200.0, 26.0 / 200.0, 26.0 / 1200.0))
    );
    assert_eq!(
        analysis.photo_score,
        analysis.score_for_dimensions(200, 1200)
    );
}

#[test]
fn long_strip_solo_gate_sees_distinct_faces_at_opposite_ends() {
    let strip = marked_strip(&[35, 1140]);
    for (solo, verdict) in [(true, FaceVerdict::MultiFace), (false, FaceVerdict::Ok)] {
        let filter = ClearFaceFilter::with_detector(MarkerDetector, 0.85, 0.05, solo, 0.90);
        let analysis = filter.analyze_rgb(&strip, 200, 1200);
        assert_eq!((analysis.verdict, analysis.face_count), (verdict, 2));
    }
    let filter = ClearFaceFilter::with_detector(MarkerDetector, 0.85, 0.05, true, 0.90);
    assert_eq!(
        filter.analyze_rgb(&marked_strip(&[]), 200, 1200).verdict,
        FaceVerdict::NoFace
    );
}

#[test]
fn long_strip_budget_uses_local_size_and_maps_rounded_axes_independently() {
    // A 513×13,617 strip widens its 16 windows to 1,112 rows. After resizing
    // to 472×1,024, the local 10% cutoff is ~94.5px, not the widened 102.4px.
    // Scores below 0.90 receive no grace. Give the last window the best score.
    let detections = (0..16)
        .map(|i| {
            vec![face_row(
                172.0,
                240.0,
                96.0,
                96.0,
                if i == 15 { 0.89 } else { 0.85 },
            )]
        })
        .collect();
    let filter =
        ClearFaceFilter::with_detector(MockDetector::new(detections), 0.80, 0.10, true, 0.82);
    let (width, height) = (513, 13_617);
    let result = filter.analyze_rgb(&vec![0; width * height * 3], width as u32, height as u32);
    assert_eq!(
        (result.verdict, result.face_count),
        (FaceVerdict::MultiFace, 16)
    );
    assert_eq!(
        filter.detector.seen_sizes.lock().unwrap().as_slice(),
        &[(472, 1024); 16]
    );
    let (x, y, w, h) = result.best_box_norm.unwrap();
    let (sx, sy) = (513.0 / 472.0, 1112.0 / 1024.0);
    for (actual, expected) in [
        (x * 513.0, 172.0 * sx),
        (y * 13_617.0, 12_505.0 + 240.0 * sy),
        (w * 513.0, 96.0 * sx),
        (h * 13_617.0, 96.0 * sy),
    ] {
        assert!((actual - expected).abs() < 0.001, "{actual} != {expected}");
    }
}

#[test]
fn test_gates_second_pass_and_verdicts() {
    // Invalid bytes -> DecodeError
    let f_bad = ClearFaceFilter::with_detector(MockDetector::new(vec![]), 0.85, 0.055, true, 0.87);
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

    let filt = ClearFaceFilter::with_detector(MockDetector::new(vec![]), 0.85, 0.055, true, 0.87);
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

    let f_pass = ClearFaceFilter::with_detector(MockDetector::new(vec![]), 0.85, 0.055, true, 0.87);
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
