use super::gallery::{GALLERY_IMAGE_FIT, gallery_metrics, gallery_metrics_for, gallery_width};
use super::loupe::LOUPE_IMAGE_FIT;
use super::*;

#[test]
fn gallery_fits_fixed_width_tracks_at_every_supported_zoom() {
    use w2g_studio_core::input::{COMPACT_RAIL_BREAKPOINT, STUDIO_RAIL_WIDTH};

    for (width, height) in [
        (640., 480.),
        (960., 560.),
        (1280., 720.),
        (1600., 900.),
        (1920., 1080.),
    ] {
        for rem in [14., 16., 18.] {
            let rail = if width < COMPACT_RAIL_BREAKPOINT {
                f32::from(gpui_component::sidebar::COLLAPSED_WIDTH)
            } else {
                STUDIO_RAIL_WIDTH
            };
            let available = gallery_width(width, rem, false);
            assert_eq!(available, width - rail - rem * 2.5);
            let (columns, rows, tile, _) = gallery_metrics(width, height, rem);
            assert!((2..=5).contains(&columns));
            if width >= 1280. {
                assert_eq!(columns, 5);
            }
            if width == 640. {
                assert!(columns < 5);
            }
            assert!((2..=6).contains(&rows));
            let span = columns as f32 * tile + (columns - 1) as f32 * rem * 0.25;
            assert!((0. ..columns as f32).contains(&(available - span)));
        }
    }
}

#[test]
fn fullscreen_gallery_uses_the_entire_window_at_all_supported_text_sizes() {
    for rem in [14., 16., 18.] {
        for width in [960., 1600., 1920.] {
            let normal = gallery_metrics(width, 900., rem);
            let fullscreen = gallery_metrics_for(width, 900., rem, true);
            assert_eq!(gallery_width(width, rem, true), width - rem * 2.5);
            assert_eq!(fullscreen.0, normal.0);
            assert!(fullscreen.2 > normal.2);
            assert!((2..=6).contains(&fullscreen.1));
        }
    }
}

// ObjectFit scales with f32 arithmetic; tiny target-dependent rounding does
// not change the rendered pixel. Require agreement within 1/100 logical px.
#[track_caller]
fn assert_px_near(actual: gpui::Pixels, expected: gpui::Pixels) {
    assert!(
        f32::from(actual - expected).abs() < 0.01,
        "expected {expected:?}, got {actual:?}"
    );
}

#[track_caller]
fn assert_bounds_near(actual: gpui::Bounds<gpui::Pixels>, expected: gpui::Bounds<gpui::Pixels>) {
    assert_px_near(actual.center().x, expected.center().x);
    assert_px_near(actual.center().y, expected.center().y);
    assert_px_near(actual.size.width, expected.size.width);
    assert_px_near(actual.size.height, expected.size.height);
}

#[test]
fn gallery_cover_and_loupe_contain_keep_their_fit_contract() {
    use gpui::{Bounds, DevicePixels, point, size};

    let square = Bounds::new(point(px(0.), px(0.)), size(px(240.), px(240.)));
    for ((width, height), (fit_width, fit_height)) in [
        ((120, 180), (160., 240.)),
        ((150, 200), (180., 240.)),
        ((180, 120), (240., 160.)),
        ((240, 120), (240., 120.)),
        ((120, 240), (120., 240.)),
        ((100, 1600), (15., 240.)),
        ((1600, 100), (240., 15.)),
    ] {
        let source = size(DevicePixels(width), DevicePixels(height));
        let grid = GALLERY_IMAGE_FIT.get_bounds(square, source);
        let loupe = LOUPE_IMAGE_FIT.get_bounds(square, source);
        assert_bounds_near(grid.intersect(&square), square);
        assert_px_near(grid.center().x, square.center().x);
        assert_px_near(grid.center().y, square.center().y);
        assert_px_near(loupe.size.width, px(fit_width));
        assert_px_near(loupe.size.height, px(fit_height));
        assert_px_near(loupe.center().x, square.center().x);
        assert_px_near(loupe.center().y, square.center().y);
    }
}

#[test]
fn proportional_portrait_tile_displays_the_complete_decoded_thumbnail() {
    use gpui::{Bounds, DevicePixels, point, size};

    let tile = Bounds::new(point(px(0.), px(0.)), size(px(240.), px(360.)));
    let source = size(DevicePixels(120), DevicePixels(180));
    assert_bounds_near(GALLERY_IMAGE_FIT.get_bounds(tile, source), tile);
}

#[test]
fn known_panorama_fills_a_two_to_one_tile_from_its_center() {
    use gpui::{Bounds, DevicePixels, point, size};

    let tile = Bounds::new(point(px(0.), px(0.)), size(px(240.), px(120.)));
    let source = size(DevicePixels(1600), DevicePixels(100));
    let fitted = GALLERY_IMAGE_FIT.get_bounds(tile, source);
    let wide = Bounds::new(point(px(-840.), px(0.)), size(px(1920.), px(120.)));
    assert_bounds_near(fitted, wide);
    assert_bounds_near(fitted.intersect(&tile), tile);
}
