//! Photo scoring module: face prominence and retention in the 1:1 center square crop.

/// Maximum points for face size criterion.
pub const MAX_SIZE: f64 = 50.0;
/// Maximum points for crop retention criterion.
pub const MAX_RETENTION: f64 = 50.0;

const SIZE_STOPS: [(f64, f64); 8] = [
    (0.002, 0.0),
    (0.010, 6.0),
    (0.030, 16.0),
    (0.060, 26.0),
    (0.100, 34.0),
    (0.150, 42.0),
    (0.220, 47.0),
    (0.300, 50.0),
];

const SIZE_MACRO_FROM: f64 = 0.750;
const SIZE_MACRO_TO: f64 = 0.950;
const SIZE_MACRO_POINTS: f64 = 44.0;
const RETENTION_EXPONENT: f64 = 2.0;
const TOP_HAIR_TOLERANCE: f64 = 0.15;

/// Detailed breakdown of photo scoring components (0-100 total).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhotoScoreComponents {
    pub face_size: f64,
    pub crop_retention: f64,
    pub total: f64,
}

const ZERO_COMPONENTS: PhotoScoreComponents = PhotoScoreComponents {
    face_size: 0.0,
    crop_retention: 0.0,
    total: 0.0,
};

fn round2(val: f64) -> f64 {
    (val * 100.0).round() / 100.0
}

/// Map the share of the frame covered by the visible face to 0..=50 points.
#[must_use]
pub fn size_score(ratio: f64) -> f64 {
    if ratio <= SIZE_STOPS[0].0 {
        return 0.0;
    }
    for pair in SIZE_STOPS.windows(2) {
        let (r0, p0) = pair[0];
        let (r1, p1) = pair[1];
        if ratio <= r1 {
            let val = p0 + (ratio - r0) / (r1 - r0) * (p1 - p0);
            return val.clamp(0.0, MAX_SIZE);
        }
    }
    if ratio <= SIZE_MACRO_FROM {
        return MAX_SIZE;
    }
    let span = SIZE_MACRO_TO - SIZE_MACRO_FROM;
    let tapered = MAX_SIZE - (ratio - SIZE_MACRO_FROM) / span * (MAX_SIZE - SIZE_MACRO_POINTS);
    tapered.clamp(0.0, MAX_SIZE)
}

/// Calculate the photo score breakdown (0.0 to 100.0) for one photo.
#[must_use]
pub fn compute_photo_score_breakdown(
    box_xywh: Option<(f64, f64, f64, f64)>,
    img_w: u32,
    img_h: u32,
) -> PhotoScoreComponents {
    let Some((box_x, box_y, box_w, box_h)) = box_xywh else {
        return ZERO_COMPONENTS;
    };
    if img_w == 0 || img_h == 0 || box_w <= 0.0 || box_h <= 0.0 {
        return ZERO_COMPONENTS;
    }

    let fw = f64::from(img_w);
    let fh = f64::from(img_h);
    let side = fw.min(fh);
    let crop_left = (fw - side) / 2.0;
    let crop_top = (fh - side) / 2.0;
    let crop_right = crop_left + side;
    let crop_bottom = crop_top + side;

    let top_tol = (box_h * TOP_HAIR_TOLERANCE).max(2.0);
    let vis_left = crop_left.max(box_x);
    let vis_right = crop_right.min(box_x + box_w);
    let vis_top = (crop_top - top_tol).max(box_y);
    let vis_bottom = crop_bottom.min(box_y + box_h);
    let vis_area = (vis_right - vis_left).max(0.0) * (vis_bottom - vis_top).max(0.0);

    let s_size = size_score(vis_area / (fw * fh));
    let clip_ratio = 1.0 - vis_area / (box_w * box_h);
    let s_retention = MAX_RETENTION * (1.0 - clip_ratio).max(0.0).powf(RETENTION_EXPONENT);

    let total = round2((s_size + s_retention).clamp(0.0, 100.0));
    PhotoScoreComponents {
        face_size: round2(s_size),
        crop_retention: round2(s_retention),
        total,
    }
}

/// Calculate the face-size and crop-retention photo score from 0.0 to 100.0.
#[must_use]
pub fn compute_photo_score(box_xywh: Option<(f64, f64, f64, f64)>, img_w: u32, img_h: u32) -> f64 {
    compute_photo_score_breakdown(box_xywh, img_w, img_h).total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portrait_center_crop_reports_visible_area_and_retention_separately() {
        // The square begins at y=50, with three pixels of top hair tolerance.
        // Only 5 of 20 face rows remain: 0.5% of the frame, 25% of the face.
        let parts = compute_photo_score_breakdown(Some((10.0, 32.0, 20.0, 20.0)), 100, 200);
        assert_eq!(parts.face_size, 2.25);
        assert_eq!(parts.crop_retention, 3.13);
        assert_eq!(parts.total, 5.38);
        // A 2% face is midway between the 1% (6 points) and 3% (16 points) stops.
        assert!((size_score(0.02) - 11.0).abs() < 1e-9);
    }

    #[test]
    fn a_zero_image_dimension_cannot_produce_nonfinite_score_components() {
        let face = Some((10.0, 10.0, 20.0, 20.0));
        for (width, height) in [(100, 0), (0, 100)] {
            assert_eq!(
                compute_photo_score_breakdown(face, width, height),
                ZERO_COMPONENTS
            );
        }
    }

    #[test]
    fn test_photo_score_curves_and_edge_cases() {
        assert_eq!(compute_photo_score(None, 100, 100), 0.0);
        assert_eq!(
            compute_photo_score(Some((10.0, 10.0, 20.0, 20.0)), 0, 100),
            0.0
        );
        assert_eq!(
            compute_photo_score(Some((10.0, 10.0, 0.0, 50.0)), 100, 100),
            0.0
        );

        let ideal = compute_photo_score(Some((450.0, 500.0, 600.0, 666.0)), 1500, 2000);
        assert!(ideal > 85.0 && ideal <= 100.0);

        let offset = compute_photo_score(Some((850.0, 1000.0, 600.0, 666.0)), 1500, 2000);
        assert!((ideal - offset).abs() < 1e-2);

        let half = compute_photo_score_breakdown(Some((500.0, 250.0, 1000.0, 500.0)), 1000, 1000);
        assert!((half.crop_retention - 12.5).abs() < 1e-6);

        assert!((size_score(0.002) - 0.0).abs() < 1e-9);
        assert!((size_score(0.30) - 50.0).abs() < 1e-9);
        assert!((size_score(0.75) - 50.0).abs() < 1e-9);
        assert!((size_score(0.85) - 47.0).abs() < 1e-9);
        assert!((size_score(0.95) - 44.0).abs() < 1e-9);

        let exact = compute_photo_score(Some((200.0, 350.0, 600.0, 1000.0)), 1000, 2000);
        let beyond = compute_photo_score(Some((200.0, 349.0, 600.0, 1000.0)), 1000, 2000);
        assert!((exact - 100.0).abs() < 1e-9);
        assert!(beyond < exact);
    }
}
