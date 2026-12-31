use super::gallery::{gallery_image_fit, gallery_metrics, gallery_width};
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
fn only_ultra_wide_gallery_images_crop_and_the_loupe_always_fits_the_full_image() {
    use gpui::{Bounds, DevicePixels, point, size};

    let square = Bounds::new(point(px(0.), px(0.)), size(px(240.), px(240.)));
    for ((width, height), (fit_width, fit_height)) in [
        ((120, 180), (160., 240.)),
        ((150, 200), (180., 240.)),
        ((180, 120), (240., 160.)),
        ((240, 120), (240., 120.)),
        ((100, 1600), (15., 240.)),
        ((1600, 100), (240., 15.)),
    ] {
        let source = size(DevicePixels(width), DevicePixels(height));
        let grid = gallery_image_fit(source).get_bounds(square, source);
        let loupe = LOUPE_IMAGE_FIT.get_bounds(square, source);
        if width > 2 * height {
            // A missing metadata ratio may give a square tile. The panorama still fills it.
            assert_eq!(grid.size, size(px(3840.), px(240.)));
            assert_eq!(grid.intersect(&square), square);
            assert_eq!(grid.center(), square.center());
        } else {
            assert_eq!(grid, loupe);
        }
        assert!((f32::from(loupe.size.width) - fit_width).abs() < 0.01);
        assert!((f32::from(loupe.size.height) - fit_height).abs() < 0.01);
        assert_eq!(loupe.center(), square.center());
    }
}

#[test]
fn known_panorama_fills_a_two_to_one_tile_from_its_center() {
    use gpui::{Bounds, DevicePixels, point, size};

    let tile = Bounds::new(point(px(0.), px(0.)), size(px(240.), px(120.)));
    let source = size(DevicePixels(1600), DevicePixels(100));
    let fitted = gallery_image_fit(source).get_bounds(tile, source);
    assert_eq!(fitted.size.height, tile.size.height);
    assert_eq!(fitted.size.width, px(1920.));
    assert_eq!(fitted.center(), tile.center());
    assert_eq!(fitted.intersect(&tile), tile);
}
