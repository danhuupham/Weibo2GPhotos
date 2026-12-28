use super::gallery::{
    GRID_GAP, GRID_IMAGE_FIT, TILE_FOOTER_HEIGHT, WIDE_CHROME_HEIGHT, fit_wide_tile,
    gallery_metrics, gallery_width,
};
use super::loupe::LOUPE_IMAGE_FIT;
use super::*;

#[test]
fn gallery_tracks_fit_the_remainder_beside_the_workspace_rail() {
    for (width, height, expected_columns, expected_rows) in [
        (960., 560., 4, 2),
        (1024., 768., 5, 3),
        (1280., 720., 5, 2),
        (1440., 900., 6, 3),
        (1600., 900., 7, 3),
        (1920., 1080., 9, 4),
    ] {
        let (columns, rows, tile, compact) = gallery_metrics(width, height, 16.);
        assert_eq!(
            (columns, rows),
            (expected_columns, expected_rows),
            "{width}x{height}"
        );
        let gallery = gallery_width(width, 16.);
        assert!(tile * columns as f32 + GRID_GAP * (columns - 1) as f32 <= gallery);
        if !compact {
            let visible_height = (height - WIDE_CHROME_HEIGHT).max(200.);
            let grid_height =
                rows as f32 * (tile + TILE_FOOTER_HEIGHT) + (rows - 1) as f32 * GRID_GAP;
            assert!(
                grid_height <= visible_height + 0.01,
                "{width}x{height}: grid {grid_height} overflows {visible_height}"
            );
        }
    }
}

#[test]
fn gallery_spacing_uses_the_base_text_size() {
    use w2g_studio_core::input::{COMPACT_RAIL_BREAKPOINT, STUDIO_RAIL_WIDTH};

    for width in [960., 1440.] {
        let rail = if width < COMPACT_RAIL_BREAKPOINT {
            f32::from(gpui_component::sidebar::COLLAPSED_WIDTH)
        } else {
            STUDIO_RAIL_WIDTH
        };
        for rem in [14., 16., 18.] {
            let available = gallery_width(width, rem);
            assert_eq!(available, width - rail - rem * 2.5);
            let (cols, _, tile, _) = gallery_metrics(width, 900., rem);
            assert!(cols as f32 * tile + (cols - 1) as f32 * GRID_GAP <= available);
        }
    }
}

#[test]
fn wide_tiles_fit_the_measured_height_without_repaginating() {
    let (cols, rows, estimate, compact) = gallery_metrics(1280., 720., 16.);
    assert_eq!((cols, rows, compact), (5, 2, false));
    assert_eq!(px(estimate), px(200.));
    let width = gallery_width(1280., 16.);
    let measured = 480.0;
    let fitted = fit_wide_tile(width, measured, cols, rows, estimate);
    assert_eq!(px(fitted), px(189.));
    assert!(rows as f32 * (fitted + TILE_FOOTER_HEIGHT) + GRID_GAP <= measured);
    assert!(fit_wide_tile(width, measured - 28., cols, rows, estimate) < fitted);
    assert_eq!(
        px(fit_wide_tile(width, 0., cols, rows, estimate)),
        px(estimate)
    );
}

#[test]
fn grid_covers_a_square_while_loupe_keeps_all_of_the_source_in_view() {
    use gpui::{Bounds, DevicePixels, point, size};

    let square = Bounds::new(point(px(0.), px(0.)), size(px(240.), px(240.)));
    for ((width, height), (fit_width, fit_height)) in [
        ((120, 180), (160., 240.)),
        ((150, 200), (180., 240.)),
        ((180, 120), (240., 160.)),
    ] {
        let source = size(DevicePixels(width), DevicePixels(height));
        let grid = GRID_IMAGE_FIT.get_bounds(square, source);
        assert!(grid.size.width >= square.size.width && grid.size.height >= square.size.height);
        assert!(grid.size.width > square.size.width || grid.size.height > square.size.height);
        let loupe = LOUPE_IMAGE_FIT.get_bounds(square, source);
        assert!((f32::from(loupe.size.width) - fit_width).abs() < 0.01);
        assert!((f32::from(loupe.size.height) - fit_height).abs() < 0.01);
        assert_eq!(loupe.center(), square.center());
    }
}
