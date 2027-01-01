//! Bounded, overlapping YuNet views of tall images; no full-frame clone or skipped rows.

use super::{
    ClearFaceFilter, FaceFilterError, FacePolicy, FaceRow, INFERENCE_MAX_DIM, YunetDetector,
    resize_to_max_dim_rgb,
};
use std::ops::Range;

const MAX_WINDOWS: u64 = 16;

/// Whether this oriented image uses the long vertical photo screening path.
#[must_use]
pub const fn is_long_vertical(width: u32, height: u32) -> bool {
    width != 0 && height / width >= 3
}

/// Aim for two-width views with 25% overlap. For exceptionally tall strips,
/// enlarge all views rather than skipping the middle/tail to fit the budget.
fn windows(width: u32, height: u32) -> impl Iterator<Item = Range<usize>> {
    let h = u64::from(height);
    let window = (u64::from(width) * 2)
        .max((4 * h).div_ceil(3 * MAX_WINDOWS + 1))
        .min(h);
    let travel = h - window;
    let intervals = travel
        .div_ceil((window * 3 / 4).max(1))
        .min(MAX_WINDOWS - 1);
    (0..=intervals).map(move |i| {
        let top = i * travel / intervals.max(1);
        top as usize..(top + window) as usize
    })
}

impl<D: YunetDetector> ClearFaceFilter<D> {
    pub(super) fn detect_strip(
        &self,
        policy: FacePolicy,
        rgb: &[u8],
        width: u32,
        height: u32,
    ) -> Result<(Vec<FaceRow>, f32), FaceFilterError> {
        let stride = width as usize * 3;
        let mut faces = Vec::new();
        let mut best_raw = 0.0_f32;
        for range in windows(width, height) {
            let pixels = &rgb[range.start * stride..range.end * stride];
            let (view, w, h) =
                resize_to_max_dim_rgb(pixels, width as usize, range.len(), INFERENCE_MAX_DIM);
            let scale_x = width as f32 / w as f32;
            let scale_y = range.len() as f32 / h as f32;
            // Widening the window to meet the call budget must not make the same
            // physical face too small just because the image extends further down.
            let local_edge = (u64::from(width) * 2).min(range.len() as u64) as f64;
            let min_size = (policy.min_face_ratio * local_edge / f64::from(scale_y)) as f32;
            let (rows, raw) = self.detect_with_second_pass(policy, &view, w, h, min_size)?;
            best_raw = best_raw.max(raw);
            faces.extend(
                rows.into_iter()
                    .map(|row| row.in_source_frame(scale_x, scale_y, range.start as f32)),
            );
        }
        // An overlap can see a more confident instance later. Feed global IoU
        // deduplication strongest-first, just like single-inference NMS.
        faces.sort_by(|a, b| b.score.total_cmp(&a.score));
        Ok((faces, best_raw))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::face_filter::FaceVerdict;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn long_strip_budget_covers_every_row_and_is_vertical_only() {
        assert!(!is_long_vertical(0, 100));
        assert!(!is_long_vertical(100, 299));
        assert!(is_long_vertical(100, 300));
        assert!(!is_long_vertical(300, 100));
        for (w, h) in [(1, 3), (211, 633), (200, 1200), (200, 25_000), (1, 65_535)] {
            let views: Vec<_> = windows(w, h).collect();
            assert!(views.len() as u64 <= MAX_WINDOWS);
            assert_eq!(views.first().unwrap().start, 0);
            assert_eq!(views.last().unwrap().end, h as usize);
            for pair in views.windows(2) {
                assert!(pair[0].start < pair[1].start && pair[1].start < pair[0].end);
            }
        }
    }

    #[test]
    fn long_strip_cannot_accept_incomplete_solo_scan() {
        struct Interrupted(AtomicUsize);
        impl YunetDetector for Interrupted {
            fn detect_rgb(
                &self,
                _: &[u8],
                _: usize,
                _: usize,
                _: f32,
            ) -> Result<Vec<FaceRow>, FaceFilterError> {
                if self.0.fetch_add(1, Ordering::Relaxed) == 0 {
                    Ok(vec![FaceRow {
                        x: 50.0,
                        y: 50.0,
                        w: 50.0,
                        h: 50.0,
                        re_x: 60.0,
                        re_y: 60.0,
                        le_x: 75.0,
                        le_y: 60.0,
                        nose_x: 67.0,
                        nose_y: 70.0,
                        rm_x: 60.0,
                        rm_y: 80.0,
                        lm_x: 75.0,
                        lm_y: 80.0,
                        score: 0.99,
                    }])
                } else {
                    Err(FaceFilterError::Onnx("injected tile error".into()))
                }
            }
        }
        let filter =
            ClearFaceFilter::with_detector(Interrupted(AtomicUsize::new(0)), 0.8, 0.05, true, 0.85);
        let result = filter.analyze_rgb(&vec![0; 128 * 768 * 3], 128, 768);
        assert_eq!(result.verdict, FaceVerdict::DecodeError);
        assert_eq!(result.face_count, 0);
    }
}
