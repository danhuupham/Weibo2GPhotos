use super::gallery::{
    GRID_IMAGE_FIT, PAGE_COLUMN_GAP, PAGE_ROW_ALLOWANCE, WIDE_CHROME_HEIGHT, gallery_metrics,
    gallery_width,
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
        assert!(tile * columns as f32 + PAGE_COLUMN_GAP * (columns - 1) as f32 <= gallery);
        if !compact {
            let visible_height = (height - WIDE_CHROME_HEIGHT).max(200.);
            let grid_height =
                rows as f32 * (tile + PAGE_ROW_ALLOWANCE) + (rows - 1) as f32 * PAGE_COLUMN_GAP;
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
            assert!(cols as f32 * tile + (cols - 1) as f32 * PAGE_COLUMN_GAP <= available);
        }
    }
}

#[test]
fn justified_rows_respect_aspects_and_fit_the_gallery_at_each_zoom() {
    for rem in [14., 16., 18.] {
        let gap = rem * 0.25;
        for (width, height) in [(1280., 720.), (1440., 900.), (1600., 900.), (1920., 1080.)] {
            let (cols, rows, _, _) = gallery_metrics(width, height, rem);
            let available = gallery_width(width, rem);
            let budget = height - 200.;
            for pattern in [[0.5; 3], [2.; 3], [2. / 3., 0.75, 1.5], [2., 0.5, 1.]] {
                let ratios = pattern
                    .into_iter()
                    .cycle()
                    .take((cols * rows) as usize)
                    .collect::<Vec<_>>();
                let layout = justified::rows(&ratios, cols as usize, available, Some(budget), gap);
                let mut index = 0;
                let mut used = -gap;
                for row in layout {
                    used += row.height + gap;
                    let span = row.widths.iter().sum::<f32>() + gap * (row.widths.len() - 1) as f32;
                    assert!(span <= available + 0.01 && row.height >= rem * 2.);
                    for w in row.widths {
                        assert!((w / row.height - ratios[index]).abs() < 0.001);
                        assert!(w >= rem * 2.);
                        index += 1;
                    }
                }
                assert_eq!(index, ratios.len());
                assert!(used <= budget + 0.01);
            }
        }
    }
}

#[test]
fn unavailable_dimensions_and_short_pages_have_bounded_fallbacks() {
    for (w, h, expected) in [
        (None, Some(1), 1.),
        (Some(0), None, 1.),
        (Some(1), Some(-1), 1.),
        (Some(100), Some(1), 2.),
        (Some(1), Some(100), 0.5),
    ] {
        assert_eq!(justified::aspect(w, h), expected);
    }
    assert!(justified::rows(&[], 4, 800., None, 4.).is_empty());
    let one = justified::rows(&[0.75], 4, 800., None, 4.);
    assert_eq!(one[0].height, 200.);
    assert_eq!(one[0].widths, [150.]);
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
