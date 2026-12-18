use std::sync::Arc;

use gpui::{
    Entity, FocusHandle, Modifiers, MouseButton, TestAppContext, VisualTestContext, px, size,
};

use super::{PhotosPane, gpui_tests::make_cleanup_fixture, photo_key};
use crate::desktop::gpui_ui::{StudioRoot, StudioRoute, Workspace};
use crate::desktop::runtime::DesktopRuntime;
use w2g_db::queries::PhotosPage;

const WIDE_VIEWPORT: [f32; 2] = [1280., 800.];
const COMPACT_VIEWPORT: [f32; 2] = [960., 560.];

fn fixture(
    cx: &mut TestAppContext,
    [width, height]: [f32; 2],
) -> (
    tempfile::TempDir,
    Entity<StudioRoot>,
    Entity<PhotosPane>,
    &mut VisualTestContext,
) {
    let temp = tempfile::tempdir().expect("isolated Loupe home");
    let db_path = temp.path().join("empty.sqlite3");
    drop(w2g_db::SyncDatabase::open(&db_path).expect("empty read-only catalog"));
    let first = make_cleanup_fixture(&temp.path().join("photo-fixture.sqlite3"));
    let mut second = first.clone();
    // Same PID, different UID: an index or PID alone cannot restore the opener.
    second.uid = "200".to_owned();
    let runtime = DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        db_path,
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .expect("Kit Root contains Studio");
    cx.simulate_resize(size(px(width), px(height)));
    cx.update(|window, app| {
        window.activate_window();
        studio.update(app, |studio, cx| {
            studio.navigate(StudioRoute::Workspace(Workspace::Photos), window, cx);
        });
    });
    cx.run_until_parked();
    let pane = studio.read_with(cx, |studio, _| {
        studio.photos.clone().expect("Photos mounted")
    });
    pane.update(cx, |pane, cx| {
        assert!(!pane.loading);
        for photo in [&first, &second] {
            pane.thumbnails
                .insert(photo_key(photo), Err("synthetic offline tile".to_owned()));
        }
        // The empty runtime DB intentionally returns missing details without media I/O.
        pane.page = Some(PhotosPage {
            items: vec![first, second],
            total: 2,
            page: 1,
            per_page: pane.filters.per_page,
            pages: 1,
        });
        cx.notify();
    });
    cx.run_until_parked();
    (temp, studio, pane, cx)
}

fn focused(cx: &mut VisualTestContext) -> FocusHandle {
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        window
            .focused(cx)
            .expect("interaction has a rendered focus target")
    })
}

fn open_first_tile(cx: &mut VisualTestContext) -> FocusHandle {
    let position = cx
        .debug_bounds("photos-media-0")
        .expect("first real Inspect tile")
        .center();
    let modifiers = Modifiers::default();
    cx.simulate_mouse_move(position, None, modifiers);
    cx.simulate_mouse_down(position, MouseButton::Left, modifiers);
    let opener = focused(cx);
    cx.simulate_mouse_up(position, MouseButton::Left, modifiers);
    opener
}

fn assert_photo(pane: &Entity<PhotosPane>, cx: &mut VisualTestContext, expected_uid: &str) {
    pane.read_with(cx, |pane, _| {
        let (uid, pid) = pane.loupe.target.as_ref().expect("Loupe is open");
        assert_eq!((uid.as_str(), pid.as_str()), (expected_uid, "current-page"));
    });
}

fn load_fixture_detail(
    temp: &tempfile::TempDir,
    pane: &Entity<PhotosPane>,
    cx: &mut VisualTestContext,
) {
    cx.run_until_parked();
    let detail = w2g_db::ReadOnlyDb::open(&temp.path().join("photo-fixture.sqlite3"))
        .expect("real offline fixture catalog")
        .query_photo_detail("100", "current-page")
        .expect("offline photo query")
        .expect("persisted full photo detail");
    pane.update(cx, |pane, cx| {
        pane.loupe.error = None;
        pane.loupe.detail = Some(detail);
        cx.notify();
    });
    cx.run_until_parked();
}

#[gpui::test]
fn loupe_image_is_bounded_by_the_actual_rectangular_viewport(cx: &mut TestAppContext) {
    use super::view::{LOUPE_IMAGE_SELECTOR, LOUPE_WELL_SELECTOR};
    use gpui::RenderImage;
    use image::{Frame, Rgba, RgbaImage};

    let (temp, _studio, pane, cx) = fixture(cx, WIDE_VIEWPORT);
    open_first_tile(cx);
    load_fixture_detail(&temp, &pane, cx);
    for (width, height) in [(960., 560.), (1440., 900.)] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        for (source_width, source_height) in [(48, 96), (96, 48)] {
            let image = Arc::new(RenderImage::new([Frame::new(RgbaImage::from_pixel(
                source_width,
                source_height,
                Rgba([30, 90, 180, 255]),
            ))]));
            pane.update(cx, |pane, cx| {
                pane.loupe.preview = Some(Ok(image));
                cx.notify();
            });
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let well = cx
                .debug_bounds(LOUPE_WELL_SELECTOR)
                .expect("rendered portrait/landscape well");
            let image = cx
                .debug_bounds(LOUPE_IMAGE_SELECTOR)
                .expect("actual loaded image footprint");
            assert_ne!(well.size.width, well.size.height);
            assert_eq!(
                well.intersect(&image),
                image,
                "{width}×{height}: image {image:?}, well {well:?}"
            );
            assert!(well.size.width - image.size.width <= px(2.));
            assert!(well.size.height - image.size.height <= px(2.));
        }
    }
}

fn assert_detail_visible(cx: &mut VisualTestContext, selector: &'static str) {
    use super::view::LOUPE_DETAILS_SELECTOR;

    let panel = cx
        .debug_bounds(LOUPE_DETAILS_SELECTOR)
        .expect("real scroll viewport");
    let item = cx.debug_bounds(selector).expect("focused detail control");
    assert_eq!(
        panel.intersect(&item),
        item,
        "{selector}: {item:?} within {panel:?}"
    );
}

fn focus_after_reveal_frame(cx: &mut VisualTestContext) -> FocusHandle {
    // Deliver the requested frame through the test platform; do not force a draw
    // here. Without the focus listener scheduling it, X11 waited for another key.
    cx.run_until_parked();
    let scheduled = cx.update(|window, app| window.simulate_next_frame(app));
    assert_eq!(
        scheduled, 1,
        "one focus transition must request one follow-up frame"
    );
    cx.run_until_parked();
    assert_eq!(
        cx.update(|window, app| window.simulate_next_frame(app)),
        0,
        "a settled reveal must not request another frame"
    );
    cx.update(|window, app| window.focused(app).expect("focused detail control"))
}

#[gpui::test]
fn loupe_keyboard_reveals_clipped_copy_buttons_without_scrolling_visible_rows(
    cx: &mut TestAppContext,
) {
    use super::view::{
        LOUPE_COPY_SELECTORS, LOUPE_DETAILS_ACTIONS_SELECTOR, LOUPE_DETAILS_SELECTOR,
    };

    let (temp, _studio, pane, cx) = fixture(cx, COMPACT_VIEWPORT);
    open_first_tile(cx);
    load_fixture_detail(&temp, &pane, cx);
    let panel = cx
        .debug_bounds(LOUPE_DETAILS_SELECTOR)
        .expect("compact scroll viewport");
    let first = cx
        .debug_bounds(LOUPE_COPY_SELECTORS[0])
        .expect("PID copy row");
    assert!(
        first.bottom() > panel.bottom(),
        "fixture must have a clipped copy row"
    );
    let (action, copies) = pane.read_with(cx, |pane, _| {
        (
            pane.loupe_details_scroll.actions[1].clone(),
            pane.loupe_details_scroll.copies.clone(),
        )
    });
    let scroll = pane.read_with(cx, |pane, _| pane.loupe_details_scroll.handle.clone());
    let initial_offset = scroll.offset();
    // This offline fixture has no cover slot: Next, Close, then Open on Weibo.
    cx.simulate_keystrokes("tab tab tab");
    assert_eq!(focus_after_reveal_frame(cx), action);
    assert_detail_visible(cx, LOUPE_DETAILS_ACTIONS_SELECTOR);
    assert_eq!(
        scroll.offset(),
        initial_offset,
        "already visible: do not scroll"
    );
    for (selector, expected) in LOUPE_COPY_SELECTORS.into_iter().zip(&copies) {
        cx.simulate_keystrokes("tab");
        assert_eq!(&focus_after_reveal_frame(cx), expected);
        assert_detail_visible(cx, selector);
    }
    assert!(
        scroll.offset().y < initial_offset.y,
        "real arrow-free reveal scrolled the pane"
    );
    for (selector, expected) in LOUPE_COPY_SELECTORS.into_iter().zip(&copies).rev().skip(1) {
        cx.simulate_keystrokes("shift-tab");
        assert_eq!(&focus_after_reveal_frame(cx), expected);
        assert_detail_visible(cx, selector);
    }
    cx.simulate_keystrokes("shift-tab");
    assert_eq!(focus_after_reveal_frame(cx), action);
    assert_detail_visible(cx, LOUPE_DETAILS_ACTIONS_SELECTOR);
    let revealed = scroll.offset();
    cx.simulate_keystrokes("shift-tab tab");
    assert_eq!(focus_after_reveal_frame(cx), action);
    assert_eq!(
        scroll.offset(),
        revealed,
        "do not jump returning to a visible action"
    );
}

#[gpui::test]
fn loupe_step_from_copy_keeps_escape_live_when_new_detail_is_missing(cx: &mut TestAppContext) {
    let (temp, _studio, pane, cx) = fixture(cx, COMPACT_VIEWPORT);
    let opener = open_first_tile(cx);
    load_fixture_detail(&temp, &pane, cx);
    let (dialog, media_key) = pane.read_with(cx, |pane, _| {
        (
            pane.loupe_focus.clone(),
            pane.loupe_details_scroll.copies[2].clone(),
        )
    });
    // Next, Close, Open on Weibo, then all three real Copy controls.
    cx.simulate_keystrokes("tab tab tab tab tab tab");
    assert_eq!(focused(cx), media_key);
    assert_detail_visible(cx, super::view::LOUPE_COPY_SELECTORS[2]);
    cx.simulate_keystrokes("left");
    assert_photo(&pane, cx, "100");
    assert_eq!(
        focused(cx),
        media_key,
        "a nonwrapping step cannot move focus"
    );
    cx.simulate_keystrokes("right");
    assert_photo(&pane, cx, "200");
    pane.read_with(cx, |pane, _| assert!(pane.loupe.detail.is_none()));
    assert_eq!(
        focused(cx),
        dialog,
        "unmounted copy control must not orphan focus"
    );
    cx.simulate_keystrokes("escape");
    pane.read_with(cx, |pane, _| assert!(!pane.loupe_is_open()));
    assert_eq!(focused(cx), opener);
}

#[gpui::test]
fn loupe_busy_cover_keeps_escape_and_tab_without_applying_a_cover(cx: &mut TestAppContext) {
    let (temp, _studio, pane, cx) = fixture(cx, COMPACT_VIEWPORT);
    let photo_db = temp.path().join("photo-fixture.sqlite3");
    let db = w2g_db::ReadOnlyPool::with_actor(&photo_db, "studio-loupe-cover-fixture");
    let (detail, slot) = db
        .query_photo_detail_with_cover_slot("100", "current-page")
        .expect("offline photo/cover query")
        .expect("persisted fixture photo");
    let slot = slot.expect("fixture has a locally eligible cover");
    let before = w2g_db::db_version_token(&photo_db);
    for tab_while_busy in [false, true] {
        let opener = open_first_tile(cx);
        cx.run_until_parked();
        pane.update(cx, |pane, cx| {
            pane.loupe.error = None;
            pane.loupe.detail = Some(detail.clone());
            pane.loupe.cover_slot = Some(slot.clone());
            cx.notify();
        });
        cx.run_until_parked();
        let (dialog, cover, weibo) = pane.read_with(cx, |pane, _| {
            (
                pane.loupe_focus.clone(),
                pane.loupe_details_scroll.actions[0].clone(),
                pane.loupe_details_scroll.actions[1].clone(),
            )
        });
        cx.simulate_keystrokes("tab tab tab");
        assert_eq!(focused(cx), cover);
        // Model the in-flight rendering transition, without activating the action.
        pane.update(cx, |pane, cx| {
            pane.loupe.cover_busy = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(focused(cx), cover);
        cx.update(|window, cx| {
            assert!(cover.is_rendered(window));
            assert!(dialog.contains_focused(window, cx));
        });
        if tab_while_busy {
            cx.simulate_keystrokes("tab");
            assert_eq!(focused(cx), weibo, "busy Cover is not a Tab stop");
        }
        cx.simulate_keystrokes("escape");
        pane.read_with(cx, |pane, _| assert!(!pane.loupe_is_open()));
        assert_eq!(focused(cx), opener);
    }
    assert_eq!(w2g_db::db_version_token(&photo_db), before);
}

#[gpui::test]
fn loupe_traps_real_tab_and_restores_the_original_tile_after_reorder(cx: &mut TestAppContext) {
    let (_temp, studio, pane, cx) = fixture(cx, WIDE_VIEWPORT);
    let opener = open_first_tile(cx);
    let initial = focused(cx);
    let dialog = pane.read_with(cx, |pane, _| pane.loupe_focus.clone());
    assert_eq!(initial, dialog);
    assert_ne!(initial, opener);
    assert_photo(&pane, cx, "100");

    // The stock toolbar is behind the modal; a real click and a real shell
    // shortcut must not activate it or reset focus.
    let theme = cx
        .debug_bounds("studio-theme")
        .expect("background theme button");
    cx.simulate_click(theme.center(), Modifiers::default());
    cx.simulate_keystrokes("1");
    studio.read_with(cx, |studio, _| {
        assert_eq!(
            studio.theme,
            crate::desktop::gpui_ui::theme::Preference::Dark
        );
        assert_eq!(studio.page, Workspace::Photos);
    });
    assert_eq!(focused(cx), dialog);

    cx.simulate_keystrokes("tab");
    let first = focused(cx);
    cx.simulate_keystrokes("tab");
    let last = focused(cx);
    assert_ne!(first, last);
    cx.update(|window, cx| assert!(dialog.contains_focused(window, cx)));
    cx.simulate_keystrokes("tab");
    assert_eq!(
        focused(cx),
        first,
        "forward Tab wraps before reaching background"
    );
    cx.simulate_keystrokes("shift-tab");
    assert_eq!(focused(cx), last, "reverse Tab wraps inside Loupe");

    cx.simulate_keystrokes("left");
    assert_photo(&pane, cx, "100");
    cx.simulate_keystrokes("right");
    assert_photo(&pane, cx, "200");
    assert_eq!(
        focused(cx),
        last,
        "navigation must not reset the focused control"
    );
    cx.simulate_keystrokes("right");
    assert_photo(&pane, cx, "200");

    pane.update(cx, |pane, cx| {
        pane.page.as_mut().expect("fixture page").items.swap(0, 1);
        cx.notify();
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    assert_eq!(
        focused(cx),
        opener,
        "return to the original photo, not the old index"
    );
    cx.simulate_keystrokes("tab shift-tab");
    assert_eq!(focused(cx), opener, "the restored tile remains a Tab stop");
    // A focused Div activates on release; simulate_keystrokes only sends key-down.
    let keystroke = gpui::Keystroke::parse("enter").expect("valid Enter keystroke");
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
    assert_photo(&pane, cx, "100");
    assert_eq!(focused(cx), dialog);
}

#[gpui::test]
fn loupe_does_not_activate_a_replacement_tile_on_stale_pointer_release(cx: &mut TestAppContext) {
    let (_temp, _studio, pane, cx) = fixture(cx, WIDE_VIEWPORT);
    let selection = pane.update(cx, |pane, cx| {
        let keep = photo_key(&pane.page_items()[1]);
        pane.selection.selected.insert(keep, "uploaded".to_owned());
        cx.notify();
        pane.selection.selected.clone()
    });
    cx.run_until_parked();
    let position = cx
        .debug_bounds("photos-media-0")
        .expect("first real Inspect tile")
        .center();
    let modifiers = Modifiers::default();
    cx.simulate_mouse_move(position, None, modifiers);
    cx.simulate_mouse_down(position, MouseButton::Left, modifiers);
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.page_items()[0].uid, "100");
        assert!(!pane.loupe_is_open());
    });

    pane.update(cx, |pane, cx| {
        pane.page.as_mut().expect("fixture page").items.swap(0, 1);
        cx.notify();
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(
        cx.debug_bounds("photos-media-0")
            .expect("replacement Inspect tile")
            .center(),
        position,
        "reorder must replace the actual hit target at the same screen point"
    );
    pane.read_with(cx, |pane, _| {
        let replacement = &pane.page_items()[0];
        assert_eq!(
            (replacement.uid.as_str(), replacement.pid.as_str()),
            ("200", "current-page")
        );
    });
    cx.simulate_mouse_up(position, MouseButton::Left, modifiers);
    pane.read_with(cx, |pane, _| {
        assert!(
            !pane.loupe_is_open(),
            "a stale release cannot open either photo"
        );
        assert_eq!(pane.selection.selected, selection);
    });

    cx.simulate_click(position, modifiers);
    assert_photo(&pane, cx, "200");
    pane.read_with(cx, |pane, _| assert_eq!(pane.selection.selected, selection));
}

#[gpui::test]
fn loupe_close_falls_back_for_a_removed_opener_without_restoring_on_route(cx: &mut TestAppContext) {
    let (_temp, studio, pane, cx) = fixture(cx, WIDE_VIEWPORT);
    let opener = open_first_tile(cx);
    assert_photo(&pane, cx, "100");
    pane.update(cx, |pane, cx| {
        pane.page.as_mut().expect("fixture page").items.remove(0);
        cx.notify();
    });
    cx.run_until_parked();
    let close = cx
        .debug_bounds("photos-loupe-close")
        .expect("actual Close button");
    cx.simulate_click(close.center(), Modifiers::default());
    pane.read_with(cx, |pane, _| assert!(!pane.loupe_is_open()));
    let fallback = focused(cx);
    assert_eq!(fallback, pane.read_with(cx, |pane, _| pane.focus.clone()));
    assert_ne!(fallback, opener);

    cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            studio.navigate(
                StudioRoute::OpenPhoto {
                    uid: "200".to_owned(),
                    pid: "current-page".to_owned(),
                },
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert_photo(&pane, cx, "200");
    cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            studio.navigate(StudioRoute::Workspace(Workspace::Dashboard), window, cx);
        });
    });
    pane.read_with(cx, |pane, _| assert!(!pane.loupe_is_open()));
    assert_eq!(
        focused(cx),
        studio.read_with(cx, |studio, _| studio.focus.clone())
    );
}
