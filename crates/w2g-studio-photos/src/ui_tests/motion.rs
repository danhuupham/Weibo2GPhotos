use super::*;
use gpui::{Bounds, Pixels, VisualTestContext, px, size};
use gpui_component::WindowExt as _;

fn mount<'a>(
    cx: &'a mut TestAppContext,
    home: &tempfile::TempDir,
) -> (
    Entity<PhotosPane>,
    Arc<SyntheticThumbs>,
    &'a mut VisualTestContext,
) {
    seed_account_cleanup(&home.path().join("state.sqlite3")).unwrap();
    let (runtime, cdn) = synthetic_thumbnails(home);
    cx.update(|app| {
        gpui_component::init(app);
        app.set_reduce_motion(false);
    });
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.run_until_parked();
    // Resolve the gallery's measured chrome without advancing the animation clock.
    tick(cx, 0);
    (pane, cdn, cx)
}

fn tick(cx: &mut VisualTestContext, millis: u64) -> usize {
    cx.background_executor
        .advance_clock(Duration::from_millis(millis));
    let callbacks = cx.update(|window, app| window.simulate_next_frame(app));
    cx.run_until_parked();
    callbacks
}

fn bounds(cx: &mut VisualTestContext, id: &'static str) -> Bounds<Pixels> {
    cx.debug_bounds(id)
        .unwrap_or_else(|| panic!("missing {id}"))
}

#[gpui::test]
fn decoded_thumbnails_fade_once_without_new_queries_or_idle_frames(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let (pane, cdn, cx) = mount(cx, &home);
    let reads = pane.read_with(cx, |pane, _| (pane.query_id, pane.page_epoch));
    assert!(reads.1 > 0);
    assert_eq!(cdn.requests.load(Ordering::SeqCst), 2);
    let initial = bounds(cx, "photos-thumb-0-start");
    let next = bounds(cx, "photos-media-1");
    assert!(tick(cx, 10) > 0);
    assert!(bounds(cx, "photos-thumb-0-fading").top() < initial.top());
    assert_eq!(
        bounds(cx, "photos-media-1"),
        next,
        "second slot is still delayed"
    );
    tick(cx, 180);
    let settled = bounds(cx, "photos-thumb-0-visible");
    assert_eq!(initial.size, settled.size);
    assert!(settled.top() < initial.top());
    assert_eq!(tick(cx, 500), 0);
    cx.simulate_mouse_move(settled.center(), None, gpui::Modifiers::none());
    tick(cx, 150);
    assert_eq!(bounds(cx, "photos-thumb-0-visible"), settled);
    assert!(cx.debug_bounds("photos-caption-0").is_some());
    assert_eq!(
        pane.read_with(cx, |pane, _| (pane.query_id, pane.page_epoch)),
        reads
    );
    assert_eq!(cdn.requests.load(Ordering::SeqCst), 2);
    pane.update_in(cx, PhotosPane::refresh);
    cx.run_until_parked();
    assert_eq!(pane.read_with(cx, |pane, _| pane.page_epoch), reads.1);
    assert_eq!(cdn.requests.load(Ordering::SeqCst), 2);
    pane.update_in(cx, |pane, window, cx| {
        pane.show_album("Album A".into(), window, cx)
    });
    cx.run_until_parked();
    assert_eq!(pane.read_with(cx, |pane, _| pane.page_epoch), reads.1 + 1);
    assert_eq!(cdn.requests.load(Ordering::SeqCst), 2);
}

#[gpui::test]
fn hovering_a_tile_reveals_its_caption_without_reflow(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let (pane, _, cx) = mount(cx, &home);
    tick(cx, 500);
    let card = bounds(cx, "photos-media-1");
    let neighbor = bounds(cx, "photos-media-0");
    let footer = bounds(cx, "photos-query-tools");
    cx.simulate_mouse_move(footer.center(), None, gpui::Modifiers::none());
    tick(cx, 150);
    assert!(cx.debug_bounds("photos-caption-1").is_none());
    assert!(cx.debug_bounds("photos-select-1").is_none());
    cx.simulate_mouse_move(card.center(), None, gpui::Modifiers::none());
    tick(cx, 150);
    let caption = bounds(cx, "photos-caption-1");
    let select = bounds(cx, "photos-select-1");
    let title = bounds(cx, "photos-caption-title-1");
    let status = bounds(cx, "photos-caption-status-1");
    assert_eq!(card.intersect(&caption), caption);
    assert_eq!(card.intersect(&select), select);
    assert_eq!(select.bottom(), card.bottom());
    assert_eq!(select.right(), card.right());
    assert_eq!(caption.size.height, select.size.height);
    assert!((title.center().y - status.center().y).abs() <= px(1.));
    assert!(title.right() <= status.left() && status.right() <= select.left());
    cx.update(|window, app| {
        let ink = gpui_component::Theme::global(app).background.opacity(0.82);
        assert!(ink.a > 0.7 && ink.a < 0.9);
        let center = caption.center().scale(window.scale_factor());
        assert!(window.painted_quads().iter().any(|quad| {
            quad.bounds.contains(&center) && quad.background.as_solid() == Some(ink)
        }));
    });
    let key = pane.read_with(cx, |pane, _| photo_key(&pane.page_items()[1]));
    cx.simulate_mouse_move(select.center(), None, gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(cx.debug_bounds("photos-select-1"), Some(select));
    cx.simulate_click(select.center(), gpui::Modifiers::none());
    tick(cx, 150);
    pane.read_with(cx, |pane, _| {
        assert!(pane.selection.selected.contains_key(&key));
        assert!(!pane.loupe_is_open());
    });
    cx.simulate_mouse_move(neighbor.center(), None, gpui::Modifiers::none());
    tick(cx, 150);
    assert!(cx.debug_bounds("photos-caption-1").is_none());
    assert!(cx.debug_bounds("photos-caption-0").is_some());
    assert_eq!(cx.debug_bounds("photos-select-1"), Some(select));
    assert_eq!(bounds(cx, "photos-media-1"), card);
    assert_eq!(bounds(cx, "photos-media-0"), neighbor);
    assert_eq!(bounds(cx, "photos-query-tools"), footer);
}

#[gpui::test]
fn selection_reverses_without_reflow_and_reduced_motion_unmounts_immediately(
    cx: &mut TestAppContext,
) {
    let home = tempfile::tempdir().unwrap();
    let (_pane, _, cx) = mount(cx, &home);
    tick(cx, 500);
    let geometry = |cx: &mut VisualTestContext| {
        [
            bounds(cx, "photos-media-0"),
            bounds(cx, "photos-query-tools"),
        ]
    };
    let original = geometry(cx);
    assert!(cx.debug_bounds("photos-selection-bar").is_none());
    click_cleanup_control(cx, "photos-select-0").unwrap();
    let start = bounds(cx, "photos-selection-bar");
    tick(cx, 160);
    let present = bounds(cx, "photos-selection-bar");
    assert!(start.left() > present.left());
    assert_eq!(geometry(cx), original);
    click_cleanup_control(cx, "photos-clear").unwrap();
    tick(cx, 70);
    let leaving = bounds(cx, "photos-selection-bar");
    assert!(leaving.left() > present.left() && leaving.left() < start.left());
    click_cleanup_control(cx, "photos-select-0").unwrap();
    assert_eq!(bounds(cx, "photos-selection-bar"), leaving);
    tick(cx, 180);
    assert_eq!(bounds(cx, "photos-selection-bar"), present);
    click_cleanup_control(cx, "photos-clear").unwrap();
    tick(cx, 500);
    assert!(cx.debug_bounds("photos-selection-bar").is_none());
    assert_eq!(geometry(cx), original);
    cx.update(|_, app| app.set_reduce_motion(true));
    click_cleanup_control(cx, "photos-select-0").unwrap();
    assert_eq!(bounds(cx, "photos-selection-bar"), present);
    click_cleanup_control(cx, "photos-clear").unwrap();
    assert!(cx.debug_bounds("photos-selection-bar").is_none());
    assert_eq!(geometry(cx), original);
}

#[gpui::test]
fn loupe_crossfades_a_long_strip_at_the_same_width_and_scroll_offset(cx: &mut TestAppContext) {
    #[derive(Default)]
    struct Poster(AtomicUsize);
    impl w2g_desktop::dashboard_cache::CdnFetcher for Poster {
        fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, w2g_core::net::sina_cdn::CdnError> {
            let width = match url.split('/').nth(3) {
                Some("mw690") => 120,
                Some("mw1024") => {
                    self.0.fetch_add(1, Ordering::SeqCst);
                    240
                }
                _ => panic!("unexpected poster rendition: {url}"),
            };
            let mut bytes = std::io::Cursor::new(Vec::new());
            image::RgbaImage::new(width, width * 20)
                .write_to(&mut bytes, image::ImageFormat::Png)
                .unwrap();
            Ok(bytes.into_inner())
        }
    }
    let home = tempfile::tempdir().unwrap();
    let mut poster = w2g_db::records::PhotoRecord::new(
        "poster",
        "post",
        w2g_core::models::PhotoStatus::Uploaded,
    );
    poster.width = Some(240);
    poster.height = Some(4800);
    w2g_db::SyncDatabase::open(home.path().join("state.sqlite3"))
        .unwrap()
        .photos
        .record_batch_sync(
            "100",
            1,
            &["post"],
            &[poster],
            None,
            &[w2g_db::records::PostRecord::new("post")],
        )
        .unwrap();
    let (mut runtime, _) = synthetic_thumbnails(&home);
    let cdn = Arc::new(Poster::default());
    runtime.fixture_cdn = Some(cdn.clone());
    cx.update(|app| {
        gpui_component::init(app);
        app.set_reduce_motion(false);
    });
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.simulate_scale_factor_change(1.);
    cx.simulate_resize(size(px(1600.), px(900.)));
    cx.run_until_parked();
    tick(cx, 500);
    let (release, gate) = async_channel::bounded(1);
    pane.update(cx, |pane, _| pane.previews.fetch_gate = Some(gate));
    click_cleanup_control(cx, "photos-media-0").unwrap();
    tick(cx, 220);
    let well = bounds(cx, LOUPE_WELL_SELECTOR);
    let tile = bounds(cx, LOUPE_IMAGE_SELECTOR);
    assert_eq!(tile.top(), well.top());
    // Even the cropped thumbnail uses the known original's useful width.
    assert_eq!(tile.size.width, px(240.));
    assert!((tile.center().x - well.center().x).abs() <= px(1.));
    assert!((tile.size.height / tile.size.width - 10. / 3.).abs() < 0.01);
    cx.simulate_keystrokes("down");
    let scrolled = bounds(cx, LOUPE_IMAGE_SELECTOR);
    assert!(scrolled.top() < tile.top());
    release.try_send(()).unwrap();
    cx.run_until_parked();
    tick(cx, 32);
    assert_eq!(bounds(cx, "photos-loupe-underlay"), scrolled);
    let full = bounds(cx, LOUPE_IMAGE_SELECTOR);
    assert_eq!(full.origin, scrolled.origin);
    assert_eq!(full.size.width, scrolled.size.width);
    assert_eq!(full.size.height, tile.size.width * 20.);
    tick(cx, 220);
    assert!(cx.debug_bounds("photos-loupe-underlay").is_none());
    assert_eq!(bounds(cx, LOUPE_IMAGE_SELECTOR), full);
    cx.simulate_keystrokes("end");
    assert_eq!(bounds(cx, LOUPE_IMAGE_SELECTOR).bottom(), well.bottom());
    cx.simulate_keystrokes("home");
    assert_eq!(bounds(cx, LOUPE_IMAGE_SELECTOR).origin, tile.origin);

    // The source stays in the preview cache. Higher device scale shrinks
    // the logical frame instead of enlarging this already narrow raster.
    for scale in [1.25, 1.5, 2.] {
        cx.simulate_keystrokes("down");
        let old = bounds(cx, LOUPE_IMAGE_SELECTOR);
        let anchor = (bounds(cx, LOUPE_WELL_SELECTOR).top() - old.top()) / old.size.width;
        cx.simulate_scale_factor_change(scale);
        cx.simulate_resize(size(px(1200.), px(720.)));
        cx.run_until_parked();
        tick(cx, 220);
        let well = bounds(cx, LOUPE_WELL_SELECTOR);
        let full = bounds(cx, LOUPE_IMAGE_SELECTOR);
        assert!((f32::from(full.size.width) * scale - 240.).abs() <= 1.);
        assert!((full.center().x - well.center().x).abs() <= px(1.));
        assert!((full.size.height / full.size.width - 20.).abs() < 0.01);
        assert!(((well.top() - full.top()) / full.size.width - anchor).abs() < 0.01);
        cx.simulate_keystrokes("end");
        assert_eq!(bounds(cx, LOUPE_IMAGE_SELECTOR).bottom(), well.bottom());
        cx.simulate_keystrokes("home");
        assert_eq!(bounds(cx, LOUPE_IMAGE_SELECTOR).top(), well.top());
    }
    assert_eq!(cdn.0.load(Ordering::SeqCst), 1);
}

#[gpui::test]
fn loupe_dialog_remains_modest_in_wide_and_compact_windows(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let (_, _, cx) = mount(cx, &home);
    tick(cx, 500);
    click_cleanup_control(cx, "photos-media-0").unwrap();
    tick(cx, 500);
    for fullscreen in [false, true] {
        if fullscreen {
            cx.update(|window, _| window.toggle_fullscreen());
            cx.run_until_parked();
            assert!(cx.update(|window, _| window.is_fullscreen()));
        }
        for scale in [1., 1.25, 1.5, 2.] {
            cx.simulate_scale_factor_change(scale);
            for (width, height) in [(1920., 1080.), (1600., 900.), (720., 560.)] {
                cx.simulate_resize(size(px(width), px(height)));
                cx.run_until_parked();
                tick(cx, 300);
                let well = bounds(cx, LOUPE_WELL_SELECTOR);
                let details = bounds(cx, LOUPE_DETAILS_SELECTOR);
                assert!(details.right() - well.left() <= px(1200.));
                assert!(well.size.height <= px(height * 0.85));
                assert!(well.size.width > px(0.));
                assert!(well.right() <= details.left());
                let close = bounds(cx, "photos-loupe-close");
                assert!(close.right() <= px(width) && close.top() >= px(0.));
            }
        }
    }
}

#[gpui::test]
fn loupe_exit_keeps_its_own_texture_until_unmount_during_reopen(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let (pane, _, cx) = mount(cx, &home);
    tick(cx, 500);
    click_cleanup_control(cx, "photos-media-0").unwrap();
    let opening = bounds(cx, "dialog-0");
    assert!(cx.debug_bounds("photos-loupe-underlay").is_some());
    tick(cx, 220);
    let dialog = bounds(cx, "dialog-0");
    assert!(opening.top() < dialog.top());
    assert!(cx.debug_bounds("photos-loupe-underlay").is_none());
    let preview = pane.read_with(cx, |pane, _| {
        pane.loupe
            .preview
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap()
            .clone()
    });
    assert!(cx.update(|window, _| window.has_image_atlas_entry(&preview)));
    cx.simulate_keystrokes("escape");
    assert!(!cx.update(|window, app| window.has_active_dialog(app)));
    assert!(!pane.read_with(cx, |pane, _| pane.loupe_is_open()));
    tick(cx, 60);
    assert!(bounds(cx, "dialog-0").top() < dialog.top());
    assert!(cx.debug_bounds(LOUPE_IMAGE_SELECTOR).is_some());
    assert!(cx.update(|window, _| window.has_image_atlas_entry(&preview)));
    let target = pane.read_with(cx, |pane, _| photo_key(&pane.page_items()[1]));
    pane.update_in(cx, |pane, window, cx| {
        pane.open_photo(target.0.clone(), target.1.clone(), window, cx)
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("dialog-1").is_some());
    assert!(cx.update(|window, _| window.has_image_atlas_entry(&preview)));
    tick(cx, 220);
    assert!(cx.debug_bounds("dialog-1").is_none());
    assert_eq!(bounds(cx, "dialog-0"), dialog);
    assert!(!cx.update(|window, _| window.has_image_atlas_entry(&preview)));
    assert_eq!(Arc::strong_count(&preview), 2, "test and CPU cache only");
    let replacement = cx.update(|window, app| {
        let pane = pane.read(app);
        assert_eq!(pane.loupe.target.as_ref(), Some(&target));
        assert!(pane.loupe_focus.is_focused(window));
        let replacement = pane.loupe.preview.as_ref().unwrap().as_ref().unwrap();
        assert!(window.has_image_atlas_entry(replacement));
        Arc::clone(replacement)
    });
    cx.update(|window, app| {
        app.set_reduce_motion(true);
        window.refresh();
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("dialog-0").is_none());
    assert!(!cx.update(|window, _| window.has_image_atlas_entry(&replacement)));
    assert_eq!(
        Arc::strong_count(&replacement),
        2,
        "test and CPU cache only"
    );
}

#[gpui::test]
fn loupe_arrows_redirect_motion_without_moving_the_dialog_or_losing_focus(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let (pane, cdn, cx) = mount(cx, &home);
    tick(cx, 500);
    click_cleanup_control(cx, "photos-media-0").unwrap();
    tick(cx, 220);
    let dialog = bounds(cx, "dialog-0");
    let well = bounds(cx, LOUPE_WELL_SELECTOR);
    let image = bounds(cx, LOUPE_IMAGE_SELECTOR);
    let first = pane.read_with(cx, |pane, _| pane.loupe.preview.clone().unwrap().unwrap());
    assert_eq!(
        cdn.requests.load(Ordering::SeqCst),
        4,
        "the next preview is ready before Right"
    );
    let details = bounds(cx, LOUPE_DETAILS_SELECTOR);
    let metadata_key = |cx: &mut VisualTestContext| {
        pane.read_with(cx, |pane, _| {
            let key = photo_key(
                &pane
                    .loupe
                    .detail
                    .as_ref()
                    .expect("metadata for selected photo")
                    .item,
            );
            assert_eq!(pane.loupe.target.as_ref(), Some(&key));
            key
        })
    };
    let initial_key = metadata_key(cx);
    cx.simulate_keystrokes("right");
    assert!(
        cx.debug_bounds("photos-loupe-underlay").is_none(),
        "a preloaded image skips the thumbnail fade"
    );
    assert_ne!(metadata_key(cx), initial_key);
    let next = bounds(cx, LOUPE_IMAGE_SELECTOR);
    assert_eq!(bounds(cx, LOUPE_DETAILS_SELECTOR), details);
    assert!(next.left() > image.left());
    assert_eq!(bounds(cx, "dialog-0"), dialog);
    assert_eq!(bounds(cx, LOUPE_WELL_SELECTOR), well);
    tick(cx, 30);
    assert!(bounds(cx, LOUPE_IMAGE_SELECTOR).left() < next.left());
    assert_eq!(bounds(cx, LOUPE_DETAILS_SELECTOR), details);
    cx.simulate_keystrokes("left");
    assert!(bounds(cx, LOUPE_IMAGE_SELECTOR).left() < image.left());
    assert_eq!(bounds(cx, LOUPE_DETAILS_SELECTOR), details);
    tick(cx, 220);
    assert_eq!(metadata_key(cx), initial_key);
    assert_eq!(bounds(cx, "dialog-0"), dialog);
    assert_eq!(bounds(cx, LOUPE_WELL_SELECTOR), well);
    assert_eq!(bounds(cx, LOUPE_IMAGE_SELECTOR), image);
    assert_eq!(bounds(cx, LOUPE_DETAILS_SELECTOR), details);
    assert!(cx.update(|window, app| pane.read(app).loupe_focus.is_focused(window)));
    pane.read_with(cx, |pane, _| {
        let returned = pane.loupe.preview.as_ref().unwrap().as_ref().unwrap();
        assert!(Arc::ptr_eq(&first, returned), "reuse the decoded preview");
    });
    assert_eq!(
        cdn.requests.load(Ordering::SeqCst),
        4,
        "two tiles and two previews"
    );
    cx.simulate_keystrokes("right escape");
    assert!(!pane.read_with(cx, |pane, _| pane.loupe_is_open()));
    tick(cx, 220);
    click_cleanup_control(cx, "photos-media-0").unwrap();
    assert_eq!(cdn.requests.load(Ordering::SeqCst), 4, "reopening uses RAM");
}
