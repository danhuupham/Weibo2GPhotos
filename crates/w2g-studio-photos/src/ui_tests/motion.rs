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
    seed_note_cleanup(&home.path().join("state.sqlite3")).unwrap();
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
    assert!(bounds(cx, "photos-thumb-0-visible").top() < settled.top());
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
fn first_row_hover_paints_the_full_top_border_without_reflow(cx: &mut TestAppContext) {
    use gpui_component::ActiveTheme as _;

    let home = tempfile::tempdir().unwrap();
    let (_pane, _, cx) = mount(cx, &home);
    tick(cx, 500);
    let card = bounds(cx, "photos-tile-last");
    let neighbor = bounds(cx, "photos-media-0");
    let pager = bounds(cx, "photos-pagination");
    cx.simulate_mouse_move(card.center(), None, gpui::Modifiers::none());
    tick(cx, 150);
    let lifted = bounds(cx, "photos-tile-last");
    assert!(lifted.top() < card.top());
    assert_eq!(lifted.size, card.size);
    assert_eq!(bounds(cx, "photos-media-0"), neighbor);
    assert_eq!(bounds(cx, "photos-pagination"), pager);
    cx.update(|window, app| {
        let center = lifted.center().scale(window.scale_factor());
        assert!(
            window.painted_quads().iter().any(|quad| {
                quad.bounds.contains(&center)
                    && quad.border_color == app.theme().primary
                    && quad.border_widths.top > gpui::ScaledPixels(0.)
                    && quad.content_mask.bounds.origin == quad.bounds.origin
                    && quad.content_mask.bounds.right() == quad.bounds.right()
            }),
            "the gallery must not clip the lifted card's top border"
        );
    });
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
            bounds(cx, "photos-pagination"),
        ]
    };
    let original = geometry(cx);
    assert!(cx.debug_bounds("photos-selection-bar").is_none());
    click_cleanup_control(cx, "photos-select-page").unwrap();
    let start = bounds(cx, "photos-selection-bar");
    tick(cx, 160);
    let present = bounds(cx, "photos-selection-bar");
    assert!(start.left() > present.left());
    assert_eq!(geometry(cx), original);
    click_cleanup_control(cx, "photos-clear").unwrap();
    tick(cx, 70);
    let leaving = bounds(cx, "photos-selection-bar");
    assert!(leaving.left() > present.left() && leaving.left() < start.left());
    click_cleanup_control(cx, "photos-select-page").unwrap();
    assert_eq!(bounds(cx, "photos-selection-bar"), leaving);
    tick(cx, 180);
    assert_eq!(bounds(cx, "photos-selection-bar"), present);
    click_cleanup_control(cx, "photos-clear").unwrap();
    tick(cx, 500);
    assert!(cx.debug_bounds("photos-selection-bar").is_none());
    assert_eq!(geometry(cx), original);
    cx.update(|_, app| app.set_reduce_motion(true));
    click_cleanup_control(cx, "photos-select-page").unwrap();
    assert_eq!(bounds(cx, "photos-selection-bar"), present);
    click_cleanup_control(cx, "photos-clear").unwrap();
    assert!(cx.debug_bounds("photos-selection-bar").is_none());
    assert_eq!(geometry(cx), original);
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
    cx.simulate_keystrokes("right");
    assert!(
        cx.debug_bounds("photos-loupe-underlay").is_none(),
        "a preloaded image skips the thumbnail fade"
    );
    let next = bounds(cx, LOUPE_IMAGE_SELECTOR);
    let delta = bounds(cx, LOUPE_DETAILS_SELECTOR).left() - details.left();
    assert!(px(0.) < delta && delta < next.left() - image.left());
    assert_eq!(bounds(cx, "dialog-0"), dialog);
    assert_eq!(bounds(cx, LOUPE_WELL_SELECTOR), well);
    tick(cx, 30);
    assert!(bounds(cx, LOUPE_IMAGE_SELECTOR).left() < next.left());
    cx.simulate_keystrokes("left");
    assert!(bounds(cx, LOUPE_IMAGE_SELECTOR).left() < image.left());
    assert!(bounds(cx, LOUPE_DETAILS_SELECTOR).left() < details.left());
    tick(cx, 220);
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
