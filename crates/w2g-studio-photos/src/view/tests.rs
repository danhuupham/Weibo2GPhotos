use super::gallery::{GRID_IMAGE_FIT, gallery_metrics, gallery_width};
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
            let available = gallery_width(width, rem);
            assert_eq!(available, width - rail - rem * 2.5);
            let (columns, rows, tile, _) = gallery_metrics(width, height, rem);
            assert!((2..=10).contains(&columns));
            assert!((2..=6).contains(&rows));
            let span = columns as f32 * tile + (columns - 1) as f32 * rem * 0.25;
            assert!((0. ..columns as f32).contains(&(available - span)));
        }
    }
}

#[test]
fn fallback_crop_covers_its_slot_while_loupe_keeps_all_of_the_source_in_view() {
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
