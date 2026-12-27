use std::sync::Arc;

use gpui::{
    Entity, FocusHandle, Modifiers, MouseButton, TestAppContext, VisualTestContext, px, size,
};

use super::{
    PhotosPane,
    gpui_tests::{make_cleanup_fixture, require, require_equal},
    offline_runtime, photo_key,
};
use crate::desktop::gpui_ui::{StudioRoot, StudioRoute, Workspace};
use crate::desktop::runtime::DesktopRuntime;
use w2g_db::queries::{PhotoItem, PhotosPage};

const WIDE_VIEWPORT: [f32; 2] = [1280., 800.];
const COMPACT_VIEWPORT: [f32; 2] = [960., 560.];

type LoupeFixture<'a> = (
    tempfile::TempDir,
    Entity<StudioRoot>,
    Entity<PhotosPane>,
    &'a mut VisualTestContext,
);

fn fixture(
    cx: &mut TestAppContext,
    [width, height]: [f32; 2],
) -> Result<LoupeFixture<'_>, Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let db_path = temp.path().join("empty.sqlite3");
    drop(w2g_db::SyncDatabase::open(&db_path)?);
    let first = make_cleanup_fixture(&temp.path().join("photo-fixture.sqlite3"))?;
    let mut second = first.clone();
    // Same PID, different UID: an index or PID alone cannot restore the opener.
    "200".clone_into(&mut second.uid);
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        db_path,
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .ok_or("Kit Root did not contain Studio")?;
    cx.simulate_resize(size(px(width), px(height)));
    cx.update(|window, app| {
        window.activate_window();
        studio.update(app, |studio, cx| {
            studio.navigate(StudioRoute::Workspace(Workspace::Photos), window, cx);
        });
    });
    cx.run_until_parked();
    let pane = studio
        .read_with(cx, |studio, _| studio.photos.clone())
        .ok_or("Photos did not mount")?;
    install_tiles(&pane, cx, first, second);
    cx.run_until_parked();
    Ok((temp, studio, pane, cx))
}

fn install_tiles(
    pane: &Entity<PhotosPane>,
    cx: &mut VisualTestContext,
    first: PhotoItem,
    second: PhotoItem,
) {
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
}

fn focused(cx: &mut VisualTestContext) -> Option<FocusHandle> {
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        window.focused(cx)
    })
}

fn open_first_tile(cx: &mut VisualTestContext) -> Result<FocusHandle, &'static str> {
    let position = cx
        .debug_bounds("photos-media-0")
        .ok_or("first Inspect tile missing")?
        .center();
    let modifiers = Modifiers::default();
    cx.simulate_mouse_move(position, None, modifiers);
    cx.simulate_mouse_down(position, MouseButton::Left, modifiers);
    let opener = focused(cx).ok_or("Inspect tile did not take focus")?;
    cx.simulate_mouse_up(position, MouseButton::Left, modifiers);
    Ok(opener)
}

fn assert_photo(pane: &Entity<PhotosPane>, cx: &mut VisualTestContext, expected_uid: &str) {
    pane.read_with(cx, |pane, _| {
        let target = pane
            .loupe
            .target
            .as_ref()
            .map(|(uid, pid)| (uid.as_str(), pid.as_str()));
        assert_eq!(
            target,
            Some((expected_uid, "current-page")),
            "Loupe is open"
        );
    });
}

fn load_fixture_detail(
    temp: &tempfile::TempDir,
    pane: &Entity<PhotosPane>,
    cx: &mut VisualTestContext,
) -> Result<(), Box<dyn std::error::Error>> {
    cx.run_until_parked();
    let detail = w2g_db::ReadOnlyDb::open(temp.path().join("photo-fixture.sqlite3"))?
        .query_photo_detail("100", "current-page")?
        .ok_or("missing persisted photo detail")?;
    pane.update(cx, |pane, cx| {
        pane.loupe.error = None;
        pane.loupe.detail = Some(detail);
        cx.notify();
    });
    cx.run_until_parked();
    Ok(())
}

#[gpui::test]
fn loupe_image_is_bounded_by_the_actual_rectangular_viewport(cx: &mut TestAppContext) {
    use super::view::{LOUPE_IMAGE_SELECTOR, LOUPE_WELL_SELECTOR};
    use gpui::RenderImage;
    use image::{Frame, Rgba, RgbaImage};

    let (temp, _studio, pane, cx) = fixture(cx, WIDE_VIEWPORT).expect("mount Loupe fixture");
    open_first_tile(cx).expect("open first Inspect tile");
    load_fixture_detail(&temp, &pane, cx).expect("load offline photo detail");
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

fn loupe_layout(cx: &mut VisualTestContext) -> Option<[gpui::Bounds<gpui::Pixels>; 3]> {
    use super::view::{LOUPE_DETAILS_SELECTOR, LOUPE_WELL_SELECTOR};

    cx.update(|window, app| window.draw(app).clear(app));
    Some([
        cx.debug_bounds("photos-loupe-close")?,
        cx.debug_bounds(LOUPE_WELL_SELECTOR)?,
        cx.debug_bounds(LOUPE_DETAILS_SELECTOR)?,
    ])
}

fn alert_has_label(
    nodes: &serde_json::Map<String, serde_json::Value>,
    node: &serde_json::Value,
    label: &str,
) -> bool {
    node["children"].as_array().is_some_and(|children| {
        children
            .iter()
            .filter_map(serde_json::Value::as_str)
            .any(|id| {
                nodes.get(id).is_some_and(|child| {
                    (child["aria"]["role"].as_str() == Some("Label")
                        && child["aria"]["value"].as_str() == Some(label))
                        || alert_has_label(nodes, child, label)
                })
            })
    })
}

fn loupe_has_status(cx: &mut VisualTestContext, role: &str, label: &str) -> bool {
    cx.update(|window, _| window.debug_a11y_tree_json())
        .and_then(|tree| serde_json::from_str::<serde_json::Value>(&tree).ok())
        .is_some_and(|tree| {
            tree["nodes"].as_object().is_some_and(|nodes| {
                nodes.values().any(|node| {
                    let aria = &node["aria"];
                    if aria["role"].as_str() != Some(role) {
                        return false;
                    }
                    if aria["label"].as_str() == Some(label) {
                        return true;
                    }
                    // GPUI Kit Alert exposes Role::Alert on the container and its title
                    // as a descendant Role::Label node carrying aria.value.
                    role == "Alert" && alert_has_label(nodes, node, label)
                })
            })
        })
}

#[gpui::test]
fn loupe_keeps_its_frame_in_place_while_loading_or_switching_photos(cx: &mut TestAppContext) {
    use super::view::LOUPE_IMAGE_SELECTOR;
    use crate::desktop::gpui_ui::preferences::{Language, Style};
    use gpui::RenderImage;
    use image::{Frame, Rgba, RgbaImage};

    cx.update(|app| {
        let mut style = Style::current(app);
        style.language = Language::En;
        style.reduce_motion = true;
        app.set_global(style);
    });
    let portrait = |width, height| {
        Arc::new(RenderImage::new([Frame::new(RgbaImage::from_pixel(
            width,
            height,
            Rgba([30, 90, 180, 255]),
        ))]))
    };
    let fallback = portrait(24, 48);
    let preview = portrait(48, 96);

    for [width, height] in [COMPACT_VIEWPORT, [1440., 900.]] {
        let (temp, _studio, pane, cx) = fixture(cx, [width, height]).expect("mount Loupe fixture");
        cx.simulate_accessibility_activation();
        open_first_tile(cx).expect("open first Inspect tile");
        load_fixture_detail(&temp, &pane, cx).expect("load offline photo detail");
        pane.update(cx, |pane, cx| {
            let key = pane.loupe.target.clone().expect("open photo target");
            pane.thumbnails.insert(key, Ok(Arc::clone(&fallback)));
            pane.loupe.preview = Some(Ok(Arc::clone(&preview)));
            cx.notify();
        });
        let ready = loupe_layout(cx).expect("ready Close, image well, and details rail");
        let image = cx
            .debug_bounds(LOUPE_IMAGE_SELECTOR)
            .expect("loaded portrait");
        assert_ne!(ready[1].size.width, ready[1].size.height);
        assert_eq!(ready[1].intersect(&image), image);

        let preview_statuses = [
            (None, "Loading preview…"),
            (
                Some(Err("synthetic offline error".to_owned())),
                "Full preview unavailable from Sina CDN",
            ),
        ]
        .map(|(preview_state, status)| {
            pane.update(cx, |pane, cx| {
                pane.loupe.preview = preview_state;
                cx.notify();
            });
            assert_eq!(loupe_layout(cx), Some(ready), "{width}×{height}: {status}");
            (status, loupe_has_status(cx, "Status", status))
        });

        // Sample the initial detail-pending render without depending on executor timing.
        pane.update(cx, |pane, cx| {
            pane.loupe.detail = None;
            pane.loupe.preview = None;
            cx.notify();
        });
        assert_eq!(
            loupe_layout(cx),
            Some(ready),
            "{width}×{height}: waiting for local detail"
        );
        let loading = "Loading photo details…";
        let has_loading_status = loupe_has_status(cx, "Status", loading);
        pane.update(cx, |pane, cx| {
            pane.loupe.error =
                Some("Synthetic detail failure with long wrapping text. ".repeat(45));
            cx.notify();
        });
        assert_eq!(
            loupe_layout(cx),
            Some(ready),
            "{width}×{height}: local detail failed"
        );
        let unavailable = "Photo details unavailable";
        let has_unavailable_alert = loupe_has_status(cx, "Alert", unavailable);

        cx.simulate_keystrokes("right");
        assert_photo(&pane, cx, "200");
        assert_eq!(
            loupe_layout(cx),
            Some(ready),
            "{width}×{height}: moved to next photo"
        );
        cx.simulate_keystrokes("left");
        assert_photo(&pane, cx, "100");
        cx.simulate_keystrokes("escape");
        assert!(!pane.read_with(cx, |pane, _| pane.loupe_is_open()));
        for (label, present) in preview_statuses.into_iter().chain([
            (loading, has_loading_status),
            (unavailable, has_unavailable_alert),
        ]) {
            assert!(
                present,
                "{width}×{height}: missing accessible status: {label}"
            );
        }
    }
}

fn visible_loupe_loader_parts(cx: &mut VisualTestContext) -> Vec<&'static str> {
    use super::view::{
        LOUPE_DETAILS_LOADING_SELECTOR, LOUPE_IMAGE_SELECTOR, LOUPE_PREVIEW_ERROR_SELECTOR,
        LOUPE_PREVIEW_LOADING_SELECTOR, LOUPE_WELL_LOADING_SELECTOR,
    };

    [
        LOUPE_WELL_LOADING_SELECTOR,
        LOUPE_IMAGE_SELECTOR,
        LOUPE_DETAILS_LOADING_SELECTOR,
        LOUPE_PREVIEW_LOADING_SELECTOR,
        LOUPE_PREVIEW_ERROR_SELECTOR,
    ]
    .into_iter()
    .filter(|selector| cx.debug_bounds(selector).is_some())
    .collect()
}

#[gpui::test]
fn loupe_loaders_keep_cached_photos_visible_and_replace_loading_copy(cx: &mut TestAppContext) {
    use super::view::{
        LOUPE_DETAILS_LOADING_SELECTOR, LOUPE_IMAGE_SELECTOR, LOUPE_PREVIEW_ERROR_SELECTOR,
        LOUPE_PREVIEW_LOADING_SELECTOR, LOUPE_WELL_LOADING_SELECTOR,
    };
    use crate::desktop::gpui_ui::preferences::{Language, Style};
    use gpui::RenderImage;
    use image::{Frame, Rgba, RgbaImage};

    cx.update(|app| {
        let mut style = Style::current(app);
        style.language = Language::En;
        style.reduce_motion = true;
        app.set_global(style);
    });
    let (temp, _studio, pane, cx) = fixture(cx, COMPACT_VIEWPORT).expect("mount Loupe fixture");
    cx.simulate_accessibility_activation();
    open_first_tile(cx).expect("open first Inspect tile");
    load_fixture_detail(&temp, &pane, cx).expect("load offline photo detail");
    let detail = pane
        .update(cx, |pane, cx| {
            let detail = pane.loupe.detail.take();
            cx.notify();
            detail
        })
        .expect("take seeded detail to control its delivery");
    let initial = loupe_layout(cx).expect("frame before detail or preview");
    let placeholder = cx
        .debug_bounds(LOUPE_WELL_LOADING_SELECTOR)
        .expect("photo skeleton while no image is available");
    assert_eq!(initial[1].intersect(&placeholder), placeholder);
    assert_eq!(
        visible_loupe_loader_parts(cx),
        [LOUPE_WELL_LOADING_SELECTOR, LOUPE_DETAILS_LOADING_SELECTOR],
        "waiting for details and an uncached photo",
    );
    assert!(loupe_has_status(cx, "Status", "Loading photo details…"));

    let image = Arc::new(RenderImage::new([Frame::new(RgbaImage::from_pixel(
        24,
        48,
        Rgba([30, 90, 180, 255]),
    ))]));
    pane.update(cx, |pane, cx| {
        pane.thumbnails
            .insert(photo_key(&detail.item), Ok(Arc::clone(&image)));
        cx.notify();
    });
    assert_eq!(loupe_layout(cx), Some(initial));
    assert_eq!(
        visible_loupe_loader_parts(cx),
        [
            LOUPE_IMAGE_SELECTOR,
            LOUPE_DETAILS_LOADING_SELECTOR,
            LOUPE_PREVIEW_LOADING_SELECTOR
        ],
        "cached photo stays visible while details load",
    );

    pane.update(cx, |pane, cx| {
        pane.loupe.detail = Some(detail);
        cx.notify();
    });
    assert_eq!(loupe_layout(cx), Some(initial));
    assert_eq!(
        visible_loupe_loader_parts(cx),
        [LOUPE_IMAGE_SELECTOR, LOUPE_PREVIEW_LOADING_SELECTOR],
        "details are ready while the full preview loads",
    );
    assert!(loupe_has_status(cx, "Status", "Loading preview…"));

    pane.update(cx, |pane, cx| {
        pane.loupe.preview = Some(Err("synthetic preview offline".to_owned()));
        cx.notify();
    });
    assert_eq!(loupe_layout(cx), Some(initial));
    assert_eq!(
        visible_loupe_loader_parts(cx),
        [LOUPE_IMAGE_SELECTOR, LOUPE_PREVIEW_ERROR_SELECTOR],
        "failed preview leaves the cached photo and an error",
    );
    assert!(loupe_has_status(
        cx,
        "Status",
        "Full preview unavailable from Sina CDN"
    ));

    pane.update(cx, |pane, cx| {
        pane.loupe.preview = Some(Ok(image));
        cx.notify();
    });
    assert_eq!(loupe_layout(cx), Some(initial));
    assert_eq!(
        visible_loupe_loader_parts(cx),
        [LOUPE_IMAGE_SELECTOR],
        "ready preview has no placeholders or error",
    );
    assert!(!loupe_has_status(cx, "Status", "Loading preview…"));
}

fn assert_detail_visible(cx: &mut VisualTestContext, selector: &'static str) -> Option<()> {
    use super::view::LOUPE_DETAILS_SELECTOR;

    let panel = cx.debug_bounds(LOUPE_DETAILS_SELECTOR)?;
    let item = cx.debug_bounds(selector)?;
    assert_eq!(
        panel.intersect(&item),
        item,
        "{selector}: {item:?} within {panel:?}"
    );
    Some(())
}

fn assert_focus_after_reveal_frame(cx: &mut VisualTestContext, expected: &FocusHandle) {
    // Deliver the requested frame through the test platform; do not force a draw
    // here. Without the focus listener scheduling it, X11 waited for another key.
    cx.run_until_parked();
    let scheduled = cx.update(gpui::Window::simulate_next_frame);
    assert_eq!(
        scheduled, 1,
        "one focus transition must request one follow-up frame"
    );
    cx.run_until_parked();
    assert_eq!(
        cx.update(gpui::Window::simulate_next_frame),
        0,
        "a settled reveal must not request another frame"
    );
    cx.update(|window, app| assert_eq!(window.focused(app).as_ref(), Some(expected)));
}

#[gpui::test]
fn loupe_keyboard_reveals_clipped_copy_buttons_without_scrolling_visible_rows(
    cx: &mut TestAppContext,
) {
    use super::view::{
        LOUPE_COPY_SELECTORS, LOUPE_DETAILS_ACTIONS_SELECTOR, LOUPE_DETAILS_SELECTOR,
    };

    use crate::desktop::gpui_ui::preferences::Style;

    // This fixture deliberately leaves the preview pending. Its skeleton pulse also
    // queues frames, which would obscure the focus listener's follow-up request.
    cx.update(|app| {
        let mut style = Style::current(app);
        style.reduce_motion = true;
        app.set_global(style);
    });
    let (temp, _studio, pane, cx) = fixture(cx, COMPACT_VIEWPORT).expect("mount Loupe fixture");
    assert!(cx.update(|_, app| app.reduce_motion()));
    open_first_tile(cx).expect("open first Inspect tile");
    load_fixture_detail(&temp, &pane, cx).expect("load offline photo detail");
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
    assert_focus_after_reveal_frame(cx, &action);
    assert_detail_visible(cx, LOUPE_DETAILS_ACTIONS_SELECTOR).expect("rendered detail control");
    assert_eq!(
        scroll.offset(),
        initial_offset,
        "already visible: do not scroll"
    );
    for (selector, expected) in LOUPE_COPY_SELECTORS.into_iter().zip(&copies) {
        cx.simulate_keystrokes("tab");
        assert_focus_after_reveal_frame(cx, expected);
        assert_detail_visible(cx, selector).expect("rendered detail control");
    }
    assert!(
        scroll.offset().y < initial_offset.y,
        "real arrow-free reveal scrolled the pane"
    );
    for (selector, expected) in LOUPE_COPY_SELECTORS.into_iter().zip(&copies).rev().skip(1) {
        cx.simulate_keystrokes("shift-tab");
        assert_focus_after_reveal_frame(cx, expected);
        assert_detail_visible(cx, selector).expect("rendered detail control");
    }
    cx.simulate_keystrokes("shift-tab");
    assert_focus_after_reveal_frame(cx, &action);
    assert_detail_visible(cx, LOUPE_DETAILS_ACTIONS_SELECTOR).expect("rendered detail control");
    let revealed = scroll.offset();
    cx.simulate_keystrokes("shift-tab tab");
    assert_focus_after_reveal_frame(cx, &action);
    assert_eq!(
        scroll.offset(),
        revealed,
        "do not jump returning to a visible action"
    );
}

#[gpui::test]
fn loupe_step_from_copy_keeps_escape_live_when_new_detail_is_missing(cx: &mut TestAppContext) {
    let (temp, _studio, pane, cx) = fixture(cx, COMPACT_VIEWPORT).expect("mount Loupe fixture");
    let opener = open_first_tile(cx).expect("open first Inspect tile");
    load_fixture_detail(&temp, &pane, cx).expect("load offline photo detail");
    let (dialog, media_key) = pane.read_with(cx, |pane, _| {
        (
            pane.loupe_focus.clone(),
            pane.loupe_details_scroll.copies[2].clone(),
        )
    });
    // Next, Close, Open on Weibo, then all three real Copy controls.
    cx.simulate_keystrokes("tab tab tab tab tab tab");
    assert_eq!(focused(cx).as_ref(), Some(&media_key));
    assert_detail_visible(cx, super::view::LOUPE_COPY_SELECTORS[2])
        .expect("rendered detail control");
    cx.simulate_keystrokes("left");
    assert_photo(&pane, cx, "100");
    assert_eq!(
        focused(cx).as_ref(),
        Some(&media_key),
        "a nonwrapping step cannot move focus"
    );
    cx.simulate_keystrokes("right");
    assert_photo(&pane, cx, "200");
    pane.read_with(cx, |pane, _| assert!(pane.loupe.detail.is_none()));
    assert_eq!(
        focused(cx).as_ref(),
        Some(&dialog),
        "unmounted copy control must not orphan focus"
    );
    cx.simulate_keystrokes("escape");
    pane.read_with(cx, |pane, _| assert!(!pane.loupe_is_open()));
    assert_eq!(focused(cx).as_ref(), Some(&opener));
}

#[gpui::test]
fn loupe_busy_cover_keeps_escape_and_tab_without_applying_a_cover(cx: &mut TestAppContext) {
    let (temp, _studio, pane, cx) = fixture(cx, COMPACT_VIEWPORT).expect("mount Loupe fixture");
    let photo_db = temp.path().join("photo-fixture.sqlite3");
    let db = w2g_db::ReadOnlyPool::with_actor(&photo_db, "studio-loupe-cover-fixture");
    let (detail, slot) = db
        .query_photo_detail_with_cover_slot("100", "current-page")
        .expect("offline photo/cover query")
        .expect("persisted fixture photo");
    let slot = slot.expect("fixture has a locally eligible cover");
    let before = w2g_db::db_version_token(&photo_db);
    for tab_while_busy in [false, true] {
        let opener = open_first_tile(cx).expect("open first Inspect tile");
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
        assert_eq!(focused(cx).as_ref(), Some(&cover));
        // Model the in-flight rendering transition, without activating the action.
        pane.update(cx, |pane, cx| {
            pane.loupe.cover_busy = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(focused(cx).as_ref(), Some(&cover));
        cx.update(|window, cx| {
            assert!(cover.is_rendered(window));
            assert!(dialog.contains_focused(window, cx));
        });
        if tab_while_busy {
            cx.simulate_keystrokes("tab");
            assert_eq!(
                focused(cx).as_ref(),
                Some(&weibo),
                "busy Cover is not a Tab stop"
            );
        }
        cx.simulate_keystrokes("escape");
        pane.read_with(cx, |pane, _| assert!(!pane.loupe_is_open()));
        assert_eq!(focused(cx).as_ref(), Some(&opener));
    }
    assert_eq!(w2g_db::db_version_token(&photo_db), before);
}

#[gpui::test]
fn cleanup_preview_keeps_cancel_and_apply_still_in_compact_vietnamese_studio(
    cx: &mut TestAppContext,
) {
    let result = check_compact_cleanup_preview(cx, super::super::preferences::Language::Vi);
    assert!(result.is_ok(), "{result:?}");
}

#[gpui::test]
fn cleanup_preview_keeps_cancel_and_apply_still_in_compact_english_studio(cx: &mut TestAppContext) {
    let result = check_compact_cleanup_preview(cx, super::super::preferences::Language::En);
    assert!(result.is_ok(), "{result:?}");
}

fn check_compact_cleanup_preview(
    cx: &mut TestAppContext,
    language: super::super::preferences::Language,
) -> Result<(), Box<dyn std::error::Error>> {
    use crate::desktop::gpui_ui::preferences::Style;
    cx.update(|app| {
        let mut style = Style::current(app);
        style.language = language;
        style.size = 18;
        style.reduce_motion = true;
        app.set_global(style);
    });
    let (temp, _studio, pane, cx) = fixture(cx, COMPACT_VIEWPORT)?;
    let db_path = temp.path().join("empty.sqlite3");
    let targets = super::gpui_tests::seed_cleanup_pages(&db_path, 15)?;
    install_cleanup_selection(cx, &pane, &targets)?;
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    let selection = pane.read_with(cx, |pane, _| pane.selection.selected.clone());
    let version = w2g_db::db_version_token(&db_path);
    for failed in [true, false] {
        check_cleanup_preview_layout(cx, &pane, targets.len(), failed)?;
        pane.read_with(cx, |pane, _| {
            require_equal(&pane.selection.selected, &selection)?;
            require(!pane.busy, "Cancel must not start an action")
        })?;
        require_equal(&w2g_db::db_version_token(&db_path), &version)?;
    }
    Ok(())
}

fn install_cleanup_selection(
    cx: &mut VisualTestContext,
    pane: &Entity<PhotosPane>,
    targets: &[super::PhotoKey],
) -> Result<(), Box<dyn std::error::Error>> {
    let total = i64::try_from(targets.len())?;
    pane.update(cx, |pane, cx| {
        let fixture = pane
            .page_items()
            .first()
            .ok_or("offline grid tile missing")?
            .clone();
        let items = targets
            .iter()
            .map(|(uid, pid)| {
                let mut photo = fixture.clone();
                photo.uid.clone_from(uid);
                photo.pid.clone_from(pid);
                let key = photo_key(&photo);
                pane.thumbnails
                    .insert(key.clone(), Err("synthetic offline tile".to_owned()));
                pane.selection.selected.insert(key, photo.status.clone());
                photo
            })
            .collect::<Vec<_>>();
        pane.page = Some(PhotosPage {
            items,
            total,
            page: 1,
            per_page: pane.filters.per_page,
            pages: 1,
        });
        cx.notify();
        Ok::<_, &'static str>(())
    })?;
    cx.run_until_parked();
    Ok(())
}

fn cleanup_preview_bounds(
    cx: &mut VisualTestContext,
) -> Result<[gpui::Bounds<gpui::Pixels>; 4], &'static str> {
    let mut show = |selector: &'static str| cx.debug_bounds(selector).ok_or(selector);
    Ok([
        show("cleanup-modal-card")?,
        show("cleanup-content-viewport")?,
        show("cleanup-cancel")?,
        show("cleanup-apply")?,
    ])
}

fn check_cleanup_preview_layout(
    cx: &mut VisualTestContext,
    pane: &Entity<PhotosPane>,
    count: usize,
    failed: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    cx.update(|window, app| window.draw(app).clear(app));
    require(
        cx.debug_bounds("studio-notice-photos").is_none(),
        "fixture starts without a Photos action result",
    )?;
    let (reply, gate) = async_channel::bounded(1);
    pane.update(cx, |pane, _| pane.cleanup_preview_gate = Some(gate));
    let opener = open_cleanup_layout_review(cx, pane)?;
    require(
        cx.debug_bounds("dialog-layer").is_some(),
        "Kit Root renders the cleanup dialog",
    )?;
    let (cancel, id) = pane.read_with(cx, |pane, _| {
        let review = pane
            .cleanup_review
            .as_ref()
            .ok_or("routed review missing")?;
        require(
            review.result.is_none(),
            "the preview is pending before the reply",
        )?;
        Ok::<_, String>((pane.cleanup_cancel.clone(), review.id))
    })?;
    let pending = cleanup_preview_bounds(cx)?;
    let [_, viewport, cancel_button, apply] = pending;
    require(
        cancel_button.bottom() <= px(COMPACT_VIEWPORT[1]),
        "Cancel fits in the compact viewport",
    )?;
    require(
        apply.bottom() <= px(COMPACT_VIEWPORT[1]),
        "Apply fits in the compact viewport",
    )?;
    cx.simulate_keystrokes("tab");
    require_equal(&focused(cx).as_ref(), &Some(&cancel))?;
    assert_cleanup_apply_blocked(cx, pane, apply, id)?;

    reply.try_send(failed.then(|| "Không thể đọc bản xem trước dọn ảnh trên máy. ".repeat(50)))?;
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        let review = pane
            .cleanup_review
            .as_ref()
            .ok_or("review closed unexpectedly")?;
        match review
            .result
            .as_ref()
            .ok_or("local preview did not settle")?
        {
            Ok(preview) => {
                require(!failed, "failed reply cannot yield a successful preview")?;
                require_equal(&preview.actionable_count(), &count)?;
                require_equal(&preview.items().len(), &count)?;
            }
            Err(_) => require(failed, "a successful reply must produce a preview")?,
        }
        Ok::<_, String>(())
    })?;
    require_equal(&cleanup_preview_bounds(cx)?, &pending)?;
    require_equal(&focused(cx).as_ref(), &Some(&cancel))?;
    cx.simulate_keystrokes("tab");
    require_equal(&(focused(cx).as_ref() == Some(&cancel)), &failed)?;
    if failed {
        assert_cleanup_apply_blocked(cx, pane, apply, id)?;
        let accessibility = cx.update(|window, app| {
            window.draw(app).clear(app);
            window.debug_a11y_tree_json()
        });
        require(
            accessibility.is_some_and(|tree| tree.contains("Không thể đọc bản xem trước")),
            "the failure message is exposed",
        )?;
    } else {
        require(
            cleanup_apply_exposes_click(cx)?,
            "Apply exposes its click action when ready",
        )?;
        cx.simulate_keystrokes("shift-tab");
        require_equal(&focused(cx).as_ref(), &Some(&cancel))?;
    }
    reveal_cleanup_preview_end(cx, pane, viewport)?;
    require_equal(&cleanup_preview_bounds(cx)?, &pending)?;
    require_equal(&focused(cx).as_ref(), &Some(&cancel))?;
    dismiss_cleanup_layout_review(cx, cancel_button, failed)?;
    cx.run_until_parked();
    require(
        pane.read_with(cx, |pane, _| pane.cleanup_review.is_none()),
        "Cancel dismisses the preview",
    )?;
    require_equal(&focused(cx).as_ref(), &Some(&opener))?;
    // Even a submitted action that fails without credentials posts a result.
    require(
        cx.debug_bounds("studio-notice-photos").is_none(),
        "Cancel must not dispatch a Photos action",
    )?;
    Ok(())
}

fn dismiss_cleanup_layout_review(
    cx: &mut VisualTestContext,
    cancel: gpui::Bounds<gpui::Pixels>,
    failed: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    if failed {
        cx.simulate_click(cancel.center(), Modifiers::none());
        return Ok(());
    }
    // Cancel keeps the default Enter action even with a valid preview.
    let keystroke = gpui::Keystroke::parse("enter")?;
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    Ok(())
}

fn open_cleanup_layout_review(
    cx: &mut VisualTestContext,
    pane: &Entity<PhotosPane>,
) -> Result<FocusHandle, &'static str> {
    let target = cx
        .debug_bounds(super::tr("Review Trash"))
        .ok_or("rendered Trash review button missing")?
        .center();
    cx.simulate_click(target, Modifiers::none());
    Ok(pane.read_with(cx, |pane, _| pane.cleanup_triggers[0].clone()))
}

fn assert_cleanup_apply_blocked(
    cx: &mut VisualTestContext,
    pane: &Entity<PhotosPane>,
    apply: gpui::Bounds<gpui::Pixels>,
    id: u64,
) -> Result<(), Box<dyn std::error::Error>> {
    let before = focused(cx).ok_or("Cancel focus missing")?;
    require(
        !cleanup_apply_exposes_click(cx)?,
        "disabled Apply cannot expose a click action",
    )?;
    cx.simulate_click(apply.center(), Modifiers::none());
    require_equal(&focused(cx).as_ref(), &Some(&before))
        .map_err(|error| format!("disabled Apply cannot take focus: {error}"))?;
    pane.read_with(cx, |pane, _| {
        require_equal(
            &pane.cleanup_review.as_ref().map(|review| review.id),
            &Some(id),
        )?;
        require(!pane.busy, "disabled Apply must not start an action")
    })?;
    Ok(())
}

fn cleanup_apply_exposes_click(
    cx: &mut VisualTestContext,
) -> Result<bool, Box<dyn std::error::Error>> {
    let tree = cx
        .update(|window, _| window.debug_a11y_tree_json())
        .ok_or("active accessibility tree missing")?;
    let tree = serde_json::from_str::<serde_json::Value>(&tree)?;
    let label = super::tr("Move to Trash");
    let button = tree["nodes"]
        .as_object()
        .ok_or("accessibility nodes missing")?
        .values()
        .map(|node| &node["aria"])
        .find(|aria| {
            aria["role"].as_str() == Some("Button") && aria["label"].as_str() == Some(label)
        })
        .ok_or("Apply is missing its localized accessible name")?;
    Ok(button["on_action"].as_array().is_some_and(|actions| {
        actions
            .iter()
            .any(|action| action.as_str() == Some("Click"))
    }))
}

fn reveal_cleanup_preview_end(
    cx: &mut VisualTestContext,
    pane: &Entity<PhotosPane>,
    viewport: gpui::Bounds<gpui::Pixels>,
) -> Result<(), String> {
    let (review, gallery, body) = pane.read_with(cx, |pane, _| {
        Ok::<_, &'static str>((
            pane.cleanup_review
                .as_ref()
                .ok_or("cleanup modal missing")?
                .scroll
                .clone(),
            pane.gallery_scroll.clone(),
            pane.body_scroll.clone(),
        ))
    })?;
    let underlying = (gallery.offset(), body.offset());
    let max_offset = review.max_offset().y;
    require(max_offset > px(0.), "fixture must overflow")?;
    let position = viewport.center();
    cx.simulate_mouse_move(position, None, Modifiers::none());
    cx.simulate_event(gpui::ScrollEvent {
        position,
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), -max_offset)),
        modifiers: Modifiers::none(),
        touch_phase: gpui::TouchPhase::Moved,
        source: gpui::ScrollSource::Pointer,
    });
    let bottom = review.offset().y;
    require(bottom < px(0.), "wheel scrolls the preview")?;
    let backdrop = gpui::point(px(24.), viewport.center().y);
    require(
        backdrop.x < viewport.left(),
        "test clicks the backdrop outside the review",
    )?;
    cx.simulate_click(backdrop, Modifiers::none());
    let titlebar = cx
        .debug_bounds("studio-theme")
        .ok_or("background titlebar theme control missing")?;
    require(
        titlebar.center().y < viewport.top(),
        "the native titlebar hit is outside the review",
    )?;
    cx.simulate_click(titlebar.center(), Modifiers::none());
    cx.simulate_keystrokes("pageup");
    let above = review.offset().y;
    require(
        above > bottom,
        "Page Up still scrolls after a blocked backdrop click",
    )?;
    cx.simulate_keystrokes("pagedown");
    require(review.offset().y < above, "Page Down scrolls the preview")?;
    let end = cx
        .debug_bounds("cleanup-preview-end")
        .ok_or("rendered details missing")?;
    require(
        end.bottom() > viewport.top() && end.bottom() <= viewport.bottom() + px(1.),
        "the end of the review content becomes visible",
    )?;
    require_equal(&(gallery.offset(), body.offset()), &underlying)?;
    Ok(())
}

#[gpui::test]
fn cleanup_starts_on_cancel_and_blocks_shell_shortcuts(cx: &mut TestAppContext) {
    let (_temp, studio, pane, cx) = fixture(cx, COMPACT_VIEWPORT).unwrap();
    pane.update(cx, |pane, cx| {
        let photo = photo_key(&pane.page_items()[0]);
        pane.selection.selected.insert(photo, "uploaded".to_owned());
        cx.notify();
    });
    cx.run_until_parked();
    for key in ["escape", "enter"] {
        if key == "enter" {
            use crate::desktop::gpui_ui::preferences::{Language, Style};
            cx.update(|window, app| {
                studio.update(app, |studio, cx| {
                    let mut style = Style::current(cx);
                    style.size = 18;
                    style.reduce_motion = true;
                    style.language = Language::Vi;
                    studio.change_style(style, window, cx);
                });
            });
            cx.run_until_parked();
        }
        let button = cx.debug_bounds(super::tr("Review Trash")).unwrap();
        cx.simulate_click(button.center(), Modifiers::default());
        cx.run_until_parked();
        let cancel = pane.read_with(cx, |pane, _| pane.cleanup_cancel.clone());
        assert_eq!(focused(cx).as_ref(), Some(&cancel));
        let bounds = cx.debug_bounds("cleanup-cancel").unwrap();
        assert!(bounds.bottom() <= px(COMPACT_VIEWPORT[1]));
        cx.simulate_keystrokes("ctrl-j alt-1 tab shift-tab");
        assert_eq!(focused(cx).as_ref(), Some(&cancel));
        studio.read_with(cx, |studio, _| {
            assert_eq!(studio.page, Workspace::Photos);
            assert!(!studio.activity_open);
        });
        cx.simulate_keystrokes(key);
        if key == "enter" {
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse("enter").unwrap(),
            });
        }
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            assert!(!pane.dialog_is_open(), "{key} must cancel");
            assert!(!pane.busy);
            assert_eq!(pane.selection.selected.len(), 1);
        });
        assert_ne!(
            focused(cx).as_ref(),
            Some(&cancel),
            "restore focus after {key}"
        );
    }
}

#[cfg(debug_assertions)]
fn assert_photo_focus_frame(cx: &mut VisualTestContext, pending_thumbnail: bool) -> Option<()> {
    use gpui_component::ActiveTheme as _;

    let media = cx.debug_bounds("photos-media-0")?;
    let outer = cx.debug_bounds("photos-focus-ring-0")?;
    let inner = cx.debug_bounds("photos-focus-contrast-0")?;
    assert_eq!(outer.origin, media.origin + gpui::point(px(1.), px(1.)));
    assert_eq!(outer.size, media.size - size(px(2.), px(2.)));
    assert_eq!(inner.origin, outer.origin + gpui::point(px(2.), px(2.)));
    assert_eq!(inner.size, outer.size - size(px(4.), px(4.)));
    assert!(cx.debug_bounds("photos-focus-ring-1").is_none());

    // GPUI paints square borders as four solid, clipped quad strips. Check
    // their actual bounds, thickness and topmost color, not only style or
    // accessibility focus. This is a simulated painted scene, not native pixels.
    cx.update(|window, app| {
        let scale = window.scale_factor();
        assert_eq!(scale, 1.);
        let quads = window.painted_quads();
        if pending_thumbnail {
            // The loaded thumbnail is a sprite, not a quad. Exercise the same
            // preview-child paint order with an actual opaque loading square.
            let skeleton = gpui_component::Theme::global(app).skeleton;
            let center = outer.center().scale(scale);
            assert!(skeleton.is_opaque());
            assert!(
                quads.iter().any(|quad| {
                    quad.background.as_solid() == Some(skeleton)
                        && quad.bounds.contains(&center)
                        && quad.content_mask.bounds.contains(&center)
                }),
                "opaque pending thumbnail must actually be painted"
            );
        }
        let colors = [app.theme().foreground, app.theme().background];
        for ((bounds, color), width) in [outer, inner].into_iter().zip(colors).zip([2., 1.]) {
            let bounds = bounds.scale(scale);
            let thickness = px(width).scale(scale);
            let close = |a: gpui::ScaledPixels, b: gpui::ScaledPixels| (a.0 - b.0).abs() <= 0.5;
            let strips = quads
                .iter()
                .filter(|quad| {
                    quad.background.as_solid() == Some(color)
                        && close(quad.bounds.left(), bounds.left())
                        && close(quad.bounds.top(), bounds.top())
                        && close(quad.bounds.right(), bounds.right())
                        && close(quad.bounds.bottom(), bounds.bottom())
                        && (quad.content_mask.bounds.size.width == thickness
                            || quad.content_mask.bounds.size.height == thickness)
                })
                .collect::<Vec<_>>();
            assert_eq!(
                strips.len(),
                4,
                "all four focus-frame edges must be painted"
            );
            assert_eq!(
                strips
                    .iter()
                    .filter(|quad| { quad.content_mask.bounds.size.height == thickness })
                    .count(),
                2
            );
            for strip in strips {
                let center = strip.content_mask.bounds.center();
                let surface = quads
                    .iter()
                    .filter(|quad| {
                        !quad.background.is_transparent()
                            && quad.bounds.contains(&center)
                            && quad.content_mask.bounds.contains(&center)
                    })
                    .max_by_key(|quad| quad.order)?;
                assert_eq!(surface.background.as_solid(), Some(color));
            }
        }
        // The adjacent marker colors must contrast with one another even
        // when unfamiliar image pixels or a low-contrast accent surround them.
        let luminance = |color: gpui::Hsla| {
            let color = gpui::Rgba::from(color);
            assert_eq!(color.a, 1.);
            [color.r, color.g, color.b]
                .into_iter()
                .zip([0.2126, 0.7152, 0.0722])
                .map(|(value, weight)| {
                    weight
                        * if value <= 0.04045 {
                            value / 12.92
                        } else {
                            ((value + 0.055) / 1.055).powf(2.4)
                        }
                })
                .sum::<f32>()
        };
        let [a, b] = colors.map(luminance);
        assert!((a.max(b) + 0.05) / (a.min(b) + 0.05) >= 3.0);
        Some(())
    })
}

#[cfg(debug_assertions)]
#[gpui::test]
fn photo_keyboard_focus_paints_distinct_frame_without_tile_reflow(cx: &mut TestAppContext) {
    use crate::desktop::gpui_ui::{
        appearance::{DarkTheme, LightTheme},
        locale,
        preferences::{Language, Style},
        theme::{self, Preference},
    };

    let _locale = locale::lock_component_locale_for_test();
    let (_temp, studio, pane, cx) =
        fixture(cx, COMPACT_VIEWPORT).expect("mount compact photo grid");
    cx.simulate_scale_factor_change(1.);
    let key = pane.update(cx, |pane, cx| {
        let key = photo_key(&pane.page_items()[0]);
        // Deliberately use pixels matching the original Ayu Light focus accent.
        let image = image::RgbaImage::from_pixel(32, 32, image::Rgba([85, 180, 211, 255]));
        pane.thumbnails.insert(
            key.clone(),
            Ok(Arc::new(gpui::RenderImage::new([image::Frame::new(image)]))),
        );
        cx.notify();
        key
    });

    let layout = |cx: &mut VisualTestContext| {
        [
            "photos-media-0",
            "photos-media-1",
            "photos-select-0",
            "photos-gallery",
        ]
        .map(|selector| cx.debug_bounds(selector).expect("compact tile layout"))
    };
    for (light_theme, dark_theme, scheme, name, selected, pending_thumbnail) in [
        (
            LightTheme::AyuLight,
            DarkTheme::Default,
            Preference::Light,
            "Ayu Light",
            false,
            false,
        ),
        (
            LightTheme::Default,
            DarkTheme::SolarizedDark,
            Preference::Dark,
            "Solarized Dark",
            true,
            false,
        ),
        (
            LightTheme::Default,
            DarkTheme::Default,
            Preference::Dark,
            "Default Dark",
            true,
            true,
        ),
    ] {
        cx.update(|window, app| {
            studio.update(app, |studio, cx| {
                let mut style = Style::current(cx);
                style.light_theme = light_theme;
                style.dark_theme = dark_theme;
                style.color_scheme = scheme;
                style.language = Language::En;
                style.size = 18;
                style.reduce_motion = true;
                studio.change_style(style, window, cx);
            });
            assert_eq!(
                theme::active_palette(app),
                name,
                "use the actual selected theme"
            );
        });
        let selection = pane.update(cx, |pane, cx| {
            if pending_thumbnail {
                if let Some(Ok(image)) = pane.thumbnails.remove(&key) {
                    cx.drop_image(image, None);
                }
                // The offline fixture never starts a CDN request. Keep the
                // synthetic pending key ineligible for enqueue on refresh.
                pane.fetching.insert(key.clone());
            }
            pane.selection.selected.clear();
            if selected {
                pane.selection
                    .selected
                    .insert(key.clone(), "uploaded".to_owned());
            }
            cx.notify();
            pane.selection.selected.clone()
        });
        cx.run_until_parked();
        let before = layout(cx);
        let opener = open_first_tile(cx).expect("pointer opens the exact Inspect tile");
        assert_photo(&pane, cx, "100");
        cx.simulate_keystrokes("escape");
        assert_eq!(focused(cx).as_ref(), Some(&opener));
        assert_photo_focus_frame(cx, pending_thumbnail).expect("keyboard focus frame");
        assert_eq!(
            layout(cx),
            before,
            "keyboard focus must not reflow media or selection controls"
        );

        cx.simulate_keystrokes("tab");
        assert_ne!(focused(cx).as_ref(), Some(&opener));
        assert!(cx.debug_bounds("photos-focus-ring-0").is_none());
        cx.simulate_keystrokes("shift-tab");
        assert_eq!(focused(cx).as_ref(), Some(&opener));
        assert_photo_focus_frame(cx, pending_thumbnail).expect("keyboard focus frame");
        cx.simulate_mouse_move(before[0].center(), None, Modifiers::none());
        assert_eq!(focused(cx).as_ref(), Some(&opener));
        assert!(
            cx.debug_bounds("photos-focus-ring-0").is_none(),
            "the marker is keyboard-only"
        );
        assert_eq!(layout(cx), before);
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.selection.selected, selection);
            if pending_thumbnail {
                assert!(!pane.thumbnails.contains_key(&key) && pane.fetching.contains(&key));
            }
        });
    }
}

#[gpui::test]
fn loupe_traps_real_tab_and_restores_the_original_tile_after_reorder(cx: &mut TestAppContext) {
    let (_temp, studio, pane, cx) = fixture(cx, WIDE_VIEWPORT).expect("mount Loupe fixture");
    let opener = open_first_tile(cx).expect("open first Inspect tile");
    let initial = focused(cx).expect("interaction has a rendered focus target");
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
            studio.color_scheme,
            crate::desktop::gpui_ui::theme::Preference::Dark
        );
        assert_eq!(studio.page, Workspace::Photos);
    });
    let host = pane.read_with(cx, |pane, _| {
        pane.loupe_surface
            .as_ref()
            .and_then(|surface| surface.host_focus.clone())
    });
    assert_eq!(
        focused(cx).as_ref(),
        Some(&dialog),
        "Loupe key context should retain focus; Kit host: {host:?}"
    );
    // The blocked background click must not strand arrow navigation.
    cx.simulate_keystrokes("right");
    assert_photo(&pane, cx, "200");
    cx.simulate_keystrokes("left");
    assert_photo(&pane, cx, "100");

    cx.simulate_keystrokes("tab");
    let first = focused(cx).expect("interaction has a rendered focus target");
    cx.simulate_keystrokes("tab");
    let last = focused(cx).expect("interaction has a rendered focus target");
    assert_ne!(first, last);
    cx.update(|window, cx| assert!(dialog.contains_focused(window, cx)));
    cx.simulate_keystrokes("tab");
    assert_eq!(
        focused(cx).as_ref(),
        Some(&first),
        "forward Tab wraps before reaching background"
    );
    cx.simulate_keystrokes("shift-tab");
    assert_eq!(
        focused(cx).as_ref(),
        Some(&last),
        "reverse Tab wraps inside Loupe"
    );

    cx.simulate_keystrokes("left");
    assert_photo(&pane, cx, "100");
    cx.simulate_keystrokes("right");
    assert_photo(&pane, cx, "200");
    assert_eq!(
        focused(cx).as_ref(),
        Some(&last),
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
        focused(cx).as_ref(),
        Some(&opener),
        "return to the original photo, not the old index"
    );
    cx.simulate_keystrokes("tab shift-tab");
    assert_eq!(
        focused(cx).as_ref(),
        Some(&opener),
        "the restored tile remains a Tab stop"
    );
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
    assert_eq!(focused(cx).as_ref(), Some(&dialog));
}

#[gpui::test]
fn loupe_does_not_activate_a_replacement_tile_on_stale_pointer_release(cx: &mut TestAppContext) {
    let (_temp, _studio, pane, cx) = fixture(cx, WIDE_VIEWPORT).expect("mount Loupe fixture");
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
fn refresh_retires_the_owned_cleanup_without_closing_a_newer_dialog(cx: &mut TestAppContext) {
    use gpui::{InteractiveElement as _, ParentElement as _};
    use gpui_component::{WindowExt as _, button::Button, dialog::DialogEntrance};

    let (temp, _studio, pane, cx) = fixture(cx, WIDE_VIEWPORT).unwrap();
    let db_path = temp.path().join("empty.sqlite3");
    let targets = super::gpui_tests::seed_cleanup_pages(&db_path, 2).unwrap();
    install_cleanup_selection(cx, &pane, &targets).unwrap();
    let (reply, gate) = async_channel::bounded(1);
    pane.update(cx, |pane, _| pane.cleanup_preview_gate = Some(gate));
    let opener = open_cleanup_layout_review(cx, &pane).unwrap();
    pane.read_with(cx, |pane, _| {
        assert!(pane.cleanup_review.as_ref().unwrap().result.is_none());
    });
    cx.update(|window, app| {
        window.open_dialog(app, |dialog, _, _| {
            dialog
                .title("Independent fixture dialog")
                .entrance(DialogEntrance::None)
                .close_button(false)
                .child(
                    Button::new("independent-test-button")
                        .label("Independent fixture action")
                        .debug_selector(|| "independent-test-button".to_owned()),
                )
        });
    });
    cx.run_until_parked();
    let top_focus = focused(cx).expect("the newer dialog owns focus");
    assert_ne!(top_focus, opener);
    assert!(cx.debug_bounds("independent-test-button").is_some());
    cx.update(|window, app| pane.update(app, |pane, cx| pane.refresh(window, cx)));
    reply.try_send(None).unwrap();
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert!(pane.cleanup_review.is_none());
        assert!(pane.cleanup_dialog_id.is_none());
        assert!(!pane.busy && !pane.loading);
    });
    assert!(cx.debug_bounds("cleanup-modal-card").is_none());
    assert!(cx.debug_bounds("independent-test-button").is_some());
    assert_eq!(focused(cx), Some(top_focus));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!cx.update(gpui_component::WindowExt::has_active_dialog));
    assert_eq!(focused(cx), Some(opener));
}

// Navigate by the actual Kit controls instead of invoking application setters.
fn focus_named_control(
    cx: &mut VisualTestContext,
    role: &str,
    label: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    for _ in 0..128 {
        let tree = cx
            .update(|window, app| {
                window.draw(app).clear(app);
                window.debug_a11y_tree_json()
            })
            .ok_or("active accessibility tree")?;
        let tree: serde_json::Value = serde_json::from_str(&tree)?;
        if let Some(id) = tree["gpui_focus"].as_str()
            && tree["nodes"][id]["aria"]["role"] == role
            && tree["nodes"][id]["aria"]["label"] == label
        {
            return Ok(());
        }
        cx.simulate_keystrokes("tab");
    }
    Err(format!("Kit {role} {label} not reachable from keyboard").into())
}

fn activate_focused_control(cx: &mut VisualTestContext) -> Result<(), Box<dyn std::error::Error>> {
    let keystroke = gpui::Keystroke::parse("enter")?;
    cx.simulate_keystrokes("enter");
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
    Ok(())
}

fn activate_pager_button(
    cx: &mut VisualTestContext,
    label: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    focus_named_control(cx, "Button", label)?;
    activate_focused_control(cx)
}

#[gpui::test]
fn kit_filters_and_pager_preserve_page_scoped_selection(cx: &mut TestAppContext) {
    use crate::desktop::gpui_ui::{
        locale,
        preferences::{Language, Style},
    };
    use w2g_db::queries::PhotoSortOrder;
    let _locale = locale::lock_component_locale_for_test();
    let (temp, studio, pane, cx) = fixture(cx, [1440., 900.]).unwrap();
    cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            let mut style = Style::current(cx);
            style.language = Language::En;
            style.reduce_motion = true;
            studio.change_style(style, window, cx);
        });
    });
    let db_path = temp.path().join("empty.sqlite3");
    super::gpui_tests::seed_cleanup_pages(&db_path, 64).unwrap();
    let before = w2g_db::db_version_token(&db_path);
    cx.update(|window, app| pane.update(app, |pane, cx| pane.refresh(window, cx)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    for (trigger, option, sort, status) in [
        (
            "photos-sort",
            "photos-sort-option-oldest",
            PhotoSortOrder::Oldest,
            "",
        ),
        (
            "photos-status",
            "photos-status-option-uploaded",
            PhotoSortOrder::Oldest,
            "uploaded",
        ),
    ] {
        let trigger_bounds = cx.debug_bounds(trigger).expect("mounted Kit select");
        cx.simulate_click(trigger_bounds.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, app| window.draw(app).clear(app));
        let option_bounds = cx.debug_bounds(option).expect("opened Kit select option");
        cx.simulate_click(option_bounds.center(), Modifiers::none());
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.filters.order, sort);
            assert_eq!(pane.filters.status, status);
            assert_eq!(pane.filters.page, 1);
        });
    }
    let sort_trigger = cx.debug_bounds("photos-sort").expect("sort select");
    cx.simulate_click(sort_trigger.center(), Modifiers::none());
    cx.run_until_parked();
    cx.simulate_keystrokes("up");
    cx.run_until_parked();
    // Moving highlight inside the popup does not reset the query until confirmed.
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.filters.order, PhotoSortOrder::Oldest);
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.filters.order, PhotoSortOrder::Newest);
    });
    let status_trigger = cx.debug_bounds("photos-status").expect("status select");
    cx.simulate_click(status_trigger.center(), Modifiers::none());
    cx.run_until_parked();
    cx.simulate_keystrokes("up");
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| assert_eq!(pane.filters.status, "uploaded"));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| assert_eq!(pane.filters.status, ""));
    let status_trigger = cx.debug_bounds("photos-status").expect("status select");
    cx.simulate_click(status_trigger.center(), Modifiers::none());
    cx.run_until_parked();
    cx.simulate_keystrokes("down");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| assert_eq!(pane.filters.status, "uploaded"));
    check_page_selection(cx, &pane).unwrap();
    assert_eq!(w2g_db::db_version_token(&db_path), before);
}

fn check_page_selection(
    cx: &mut VisualTestContext,
    pane: &Entity<PhotosPane>,
) -> Result<(), Box<dyn std::error::Error>> {
    let key = pane.update(cx, |pane, cx| {
        let key = photo_key(&pane.page_items()[0]);
        pane.selection
            .selected
            .insert(key.clone(), "uploaded".to_owned());
        cx.notify();
        key
    });
    cx.run_until_parked();
    // Pressing Escape on an open Status or Sort popup closes it without clearing selection.
    for (trigger, option) in [
        ("photos-status", "photos-status-option-uploaded"),
        ("photos-sort", "photos-sort-option-newest"),
    ] {
        let bounds = cx.debug_bounds(trigger).ok_or(trigger)?;
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, app| window.draw(app).clear(app));
        require(cx.debug_bounds(option).is_some(), option)?;
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, app| window.draw(app).clear(app));
        require(cx.debug_bounds(option).is_none(), "Escape closes the popup")?;
        require(
            pane.read_with(cx, |pane, _| pane.selection.selected.contains_key(&key)),
            "Escape keeps the selection",
        )?;
    }
    for viewport in [[1440., 900.], COMPACT_VIEWPORT] {
        cx.simulate_resize(size(px(viewport[0]), px(viewport[1])));
        cx.run_until_parked();
        let previous_page = pane
            .read_with(cx, |pane, _| {
                pane.page
                    .as_ref()
                    .filter(|page| page.pages > pane.filters.page)
                    .map(|_| pane.filters.page)
            })
            .ok_or("expected another page")?;
        activate_pager_button(cx, "Next")?;
        pane.read_with(cx, |pane, _| {
            require_equal(&pane.filters.page, &(previous_page + 1))?;
            require(
                pane.selection.selected.contains_key(&key),
                "Next keeps the selection",
            )?;
            require(
                !pane.page_items().iter().any(|item| photo_key(item) == key),
                "selection is off page",
            )?;
            require_equal(&pane.filters.status, "uploaded")
        })?;
        activate_pager_button(cx, "Previous")?;
        require_equal(
            &pane.read_with(cx, |pane, _| pane.filters.page),
            &previous_page,
        )?;
    }
    // Both buttons unmount on activation. Keyboard focus must stay on Photos.
    for (selector, status) in [("photos-clear", "uploaded"), ("photos-reset-filters", "")] {
        let button = cx.debug_bounds(selector).ok_or(selector)?;
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();
        require(cx.debug_bounds(selector).is_none(), "button unmounted")?;
        let focus = focused(cx);
        pane.read_with(cx, |pane, _| {
            require(pane.selection.selected.is_empty(), "selection cleared")?;
            require_equal(&pane.filters.status, status)?;
            require_equal(&focus.as_ref(), &Some(&pane.focus))
        })?;
    }
    Ok(())
}

#[gpui::test]
fn dashboard_unknown_status_route_never_selects_all_statuses(cx: &mut TestAppContext) {
    use crate::desktop::gpui_ui::{
        locale,
        preferences::{Language, Style},
    };

    let _locale = locale::lock_component_locale_for_test();
    let (temp, studio, pane, cx) = fixture(cx, [1440., 900.]).unwrap();
    let db_path = temp.path().join("empty.sqlite3");
    super::gpui_tests::seed_cleanup_pages(&db_path, 2).unwrap();
    // The on-disk status is a string: Dashboard deliberately routes unfamiliar
    // values returned by SQLite without discarding them.
    assert_eq!(
        rusqlite::Connection::open(&db_path)
            .unwrap()
            .execute(
                "UPDATE photos SET status = ?1 WHERE pid = ?2",
                ["future_status", "fixture-0"]
            )
            .unwrap(),
        1
    );
    let version = w2g_db::db_version_token(&db_path);
    cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            let mut style = Style::current(cx);
            style.language = Language::En;
            style.reduce_motion = true;
            studio.change_style(style, window, cx);
            studio.navigate(StudioRoute::Workspace(Workspace::Dashboard), window, cx);
        });
    });
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    focus_named_control(cx, "Button", "future_status: 1 (33.3%)").unwrap();
    activate_focused_control(cx).unwrap();
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.filters.status, "future_status");
        assert!(
            !pane.loading && pane.error.is_none(),
            "unsupported filter settles normally"
        );
        assert!(
            pane.page_items().is_empty(),
            "unsupported scope must not fall back to all photos"
        );
    });
    let tree = cx
        .update(|window, app| {
            window.draw(app).clear(app);
            window.debug_a11y_tree_json()
        })
        .expect("Photos status controls are exposed");
    assert!(
        !tree.contains("All statuses"),
        "unknown status must not be presented as All statuses"
    );
    assert!(
        tree.contains("future status"),
        "unknown status should keep its formatted label in the status selector"
    );
    assert_eq!(w2g_db::db_version_token(&db_path), version);
}

#[gpui::test]
fn leaving_photos_invalidates_a_pending_cleanup_review(cx: &mut TestAppContext) {
    let (temp, studio, pane, cx) = fixture(cx, WIDE_VIEWPORT).unwrap();
    let db_path = temp.path().join("empty.sqlite3");
    let targets = super::gpui_tests::seed_cleanup_pages(&db_path, 2).unwrap();
    install_cleanup_selection(cx, &pane, &targets).unwrap();
    let before = w2g_db::db_version_token(&db_path);
    let (reply, gate) = async_channel::bounded(1);
    pane.update(cx, |pane, _| pane.cleanup_preview_gate = Some(gate));
    open_cleanup_layout_review(cx, &pane).unwrap();
    pane.read_with(cx, |pane, _| {
        assert!(pane.cleanup_review.as_ref().unwrap().result.is_none());
    });
    cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            studio.navigate(StudioRoute::Workspace(Workspace::Dashboard), window, cx);
        });
    });
    reply.try_send(None).unwrap();
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert!(
            pane.cleanup_review.is_none(),
            "a departed pane must not retain a stale review"
        );
        assert!(!pane.busy);
    });
    assert_eq!(cx.debug_bounds("cleanup-modal-card"), None);
    assert_eq!(
        focused(cx),
        Some(studio.read_with(cx, |studio, _| studio.focus.clone()))
    );
    assert_eq!(w2g_db::db_version_token(&db_path), before);
}

// Deliver a real press, keyboard route and pointer release within one update:
// the dirty route has changed, but GPUI still dispatches pointer listeners from
// the previous rendered frame. Do not park or draw between route and release.
fn dispatch_departed_photos_click(
    cx: &mut VisualTestContext,
    studio: &Entity<StudioRoot>,
    pane: &Entity<PhotosPane>,
    position: gpui::Point<gpui::Pixels>,
    return_before_release: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    use gpui::{Keystroke, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput};
    use gpui_component::WindowExt as _;

    let route = Keystroke::parse("alt-1")?;
    let modifiers = Modifiers::none();
    cx.update(|window, app| {
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position,
                modifiers,
                click_count: 1,
                first_mouse: false,
            }),
            app,
        );
        require(
            !pane.read(app).dialog_is_open(),
            "press alone must not open a dialog",
        )?;
        window.dispatch_keystroke(route, app);
        require_equal(&studio.read(app).page, &Workspace::Dashboard)?;
        require(
            !window.has_active_dialog(app),
            "route left Photos without a modal",
        )?;
        if return_before_release {
            studio.update(app, |studio, cx| {
                studio.navigate(StudioRoute::Workspace(Workspace::Photos), window, cx);
            });
        }
        let release = gpui::point(position.x + px(1.), position.y);
        let expected_focus = window.focused(app);
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: release,
                pressed_button: Some(MouseButton::Left),
                modifiers,
            }),
            app,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: release,
                modifiers,
                click_count: 1,
            }),
            app,
        );
        require(
            !pane.read(app).dialog_is_open(),
            "departed rendered frame opened a Photos dialog",
        )?;
        require(
            !window.has_active_dialog(app),
            "stale click mounted a window-global dialog",
        )?;
        require_equal(&window.focused(app), &expected_focus)?;
        Ok(())
    })
}

fn dispatch_shell_shortcut(
    window: &mut gpui::Window,
    app: &mut gpui::App,
    studio: &Entity<StudioRoot>,
    keystroke: &gpui::Keystroke,
) -> Result<(), String> {
    // Dispatch the real Shell shortcut from the mounted Studio scope,
    // independently of whether this particular Kit action takes focus.
    // The previous frame's pointer press remains outstanding.
    let focus = studio.read(app).focus.clone();
    focus.focus(window, app);
    require(focus.is_focused(window), "Studio shortcut scope owns focus")?;
    let down = window.dispatch_event(
        gpui::PlatformInput::KeyDown(gpui::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        }),
        app,
    );
    // KeyUp can force a dirty redraw; send it only after the stale pointer
    // release so the previous workspace frame remains the dispatch source.
    require(!down.propagate, "actual Shell shortcut was dispatched")
}

// Shell overlays keep Photos mounted. Deliver the stale pointer release
// before another draw, including when the new surface is already closed.
fn dispatch_covered_photos_click(
    cx: &mut VisualTestContext,
    studio: &Entity<StudioRoot>,
    pane: &Entity<PhotosPane>,
    position: gpui::Point<gpui::Pixels>,
    shortcut: &'static str,
    sheet: bool,
    close_before_release: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    use gpui::{Keystroke, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput};
    use gpui_component::WindowExt as _;

    let keystroke = Keystroke::parse(shortcut)?;
    let modifiers = Modifiers::none();
    cx.simulate_mouse_move(position, None, modifiers);
    cx.update(|window, app| {
        let generation = pane.read(app).workspace_generation;
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position,
                modifiers,
                click_count: 1,
                first_mouse: false,
            }),
            app,
        );
        require(
            !pane.read(app).dialog_is_open(),
            "press alone must not open a dialog",
        )?;
        dispatch_shell_shortcut(window, app, studio, &keystroke)?;
        require(
            pane.read(app).focus.is_rendered(window),
            "covered workspace remains in the previous dispatch frame",
        )?;
        require_equal(&studio.read(app).page, &Workspace::Photos)?;
        require(
            pane.read(app).workspace_active,
            "Photos is still the workspace",
        )?;
        require(
            pane.read(app).workspace_generation != generation,
            "entering a Shell surface invalidated the pressed frame",
        )?;
        require_equal(&window.has_active_sheet(app), &sheet)?;
        require_equal(&window.has_active_dialog(app), &!sheet)?;
        if close_before_release {
            let covered_generation = pane.read(app).workspace_generation;
            // Explicitly close the owned native surface before its next paint,
            // so the still-outstanding press uses the same underlying frame.
            studio.update(app, |root, cx| {
                if sheet {
                    root.close_activity(window, cx);
                } else {
                    root.close_launcher(window, cx);
                }
            });
            require(
                pane.read(app).workspace_generation != covered_generation,
                "leaving a Shell surface invalidated its frame",
            )?;
        }
        let expected_sheet = sheet && !close_before_release;
        let expected_dialog = !sheet && !close_before_release;
        require_equal(&window.has_active_sheet(app), &expected_sheet)?;
        require_equal(&window.has_active_dialog(app), &expected_dialog)?;
        let release = gpui::point(position.x + px(1.), position.y);
        let expected_focus = window.focused(app);
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: release,
                pressed_button: Some(MouseButton::Left),
                modifiers,
            }),
            app,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: release,
                modifiers,
                click_count: 1,
            }),
            app,
        );
        require(
            !pane.read(app).dialog_is_open(),
            "covered stale click opened a Photos dialog",
        )?;
        require(
            !pane.read(app).busy,
            "covered stale click dispatched a photo action",
        )?;
        require_equal(&window.has_active_sheet(app), &expected_sheet)?;
        require_equal(&window.has_active_dialog(app), &expected_dialog)?;
        require_equal(&window.focused(app), &expected_focus)?;
        window.dispatch_event(PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }), app);
        Ok(())
    })
}

#[gpui::test]
fn shell_overlay_blocks_stale_rendered_photo_actions(cx: &mut TestAppContext) {
    let _locale = crate::desktop::gpui_ui::locale::lock_component_locale_for_test();
    let (temp, studio, pane, cx) = fixture(cx, WIDE_VIEWPORT).unwrap();
    let db_path = temp.path().join("empty.sqlite3");
    let targets = super::gpui_tests::seed_cleanup_pages(&db_path, 2).unwrap();
    install_cleanup_selection(cx, &pane, &targets).unwrap();
    let before = w2g_db::db_version_token(&db_path);
    let launcher = if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    };
    for (selector, shortcut, sheet, status) in [
        ("photos-clear", "ctrl-j", true, "uploaded"),
        ("photos-reset-filters", launcher, false, "uploaded"),
        ("photos-media-0", "ctrl-j", true, "uploaded"),
        (super::tr("Review Trash"), launcher, false, "uploaded"),
        (super::tr("Restore"), "ctrl-j", true, "trashed"),
    ] {
        let selection = pane.update(cx, |pane, cx| {
            status.clone_into(&mut pane.filters.status);
            for value in pane.selection.selected.values_mut() {
                status.clone_into(value);
            }
            cx.notify();
            pane.selection.selected.clone()
        });
        cx.run_until_parked();
        let position = cx
            .debug_bounds(selector)
            .expect("rendered photo action")
            .center();
        for close_before_release in [false, true] {
            dispatch_covered_photos_click(
                cx,
                &studio,
                &pane,
                position,
                shortcut,
                sheet,
                close_before_release,
            )
            .expect(selector);
            cx.run_until_parked();
            pane.read_with(cx, |pane, _| {
                assert_eq!(pane.selection.selected, selection);
                assert_eq!(pane.filters.status, status);
                assert!(!pane.busy);
            });
            if !close_before_release {
                cx.simulate_keystrokes("escape");
                cx.run_until_parked();
            }
            assert!(studio.read_with(cx, |root, _| {
                root.page == Workspace::Photos && !root.activity_open && root.launcher.is_none()
            }));
            assert_eq!(w2g_db::db_version_token(&db_path), before);
        }
    }
    // A freshly rendered tile remains actionable after both transitions.
    let key = pane.read_with(cx, |pane, _| photo_key(&pane.page_items()[0]));
    open_first_tile(cx).unwrap();
    assert!(pane.read_with(cx, |pane, _| pane.loupe.target.as_ref() == Some(&key)));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(w2g_db::db_version_token(&db_path), before);
}

#[gpui::test]
fn departed_photos_tile_release_does_not_open_a_loupe(cx: &mut TestAppContext) {
    let (temp, studio, pane, cx) = fixture(cx, WIDE_VIEWPORT).unwrap();
    let db_path = temp.path().join("empty.sqlite3");
    let targets = super::gpui_tests::seed_cleanup_pages(&db_path, 2).unwrap();
    install_cleanup_selection(cx, &pane, &targets).unwrap();
    let before = w2g_db::db_version_token(&db_path);
    let position = cx.debug_bounds("photos-media-0").unwrap().center();
    dispatch_departed_photos_click(cx, &studio, &pane, position, false).unwrap();
    cx.run_until_parked();
    assert_eq!(
        studio.read_with(cx, |studio, _| studio.page),
        Workspace::Dashboard
    );
    assert_eq!(cx.debug_bounds("photos-loupe-close"), None);

    cx.simulate_keystrokes("alt-4");
    cx.run_until_parked();
    let key = pane.read_with(cx, |pane, _| photo_key(&pane.page_items()[0]));
    open_first_tile(cx).unwrap();
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.loupe.target.as_ref(), Some(&key));
    });
    assert_eq!(w2g_db::db_version_token(&db_path), before);
}

#[gpui::test]
fn departed_photos_review_release_does_not_open_a_cleanup(cx: &mut TestAppContext) {
    let _locale = crate::desktop::gpui_ui::locale::lock_component_locale_for_test();
    let (temp, studio, pane, cx) = fixture(cx, WIDE_VIEWPORT).unwrap();
    let db_path = temp.path().join("empty.sqlite3");
    let targets = super::gpui_tests::seed_cleanup_pages(&db_path, 2).unwrap();
    install_cleanup_selection(cx, &pane, &targets).unwrap();
    let before = w2g_db::db_version_token(&db_path);
    let position = cx.debug_bounds(super::tr("Review Trash")).unwrap().center();
    dispatch_departed_photos_click(cx, &studio, &pane, position, false).unwrap();
    cx.run_until_parked();
    assert_eq!(
        studio.read_with(cx, |studio, _| studio.page),
        Workspace::Dashboard
    );
    assert_eq!(cx.debug_bounds("cleanup-modal-card"), None);
    pane.read_with(cx, |pane, _| {
        assert!(pane.cleanup_review.is_none());
        assert!(!pane.busy);
        assert_eq!(pane.selection.selected.len(), targets.len());
    });

    cx.simulate_keystrokes("alt-4");
    cx.run_until_parked();
    let opener = open_cleanup_layout_review(cx, &pane).unwrap();
    assert_eq!(
        focused(cx),
        Some(pane.read_with(cx, |pane, _| pane.cleanup_cancel.clone()))
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(focused(cx), Some(opener));
    assert_eq!(w2g_db::db_version_token(&db_path), before);
}

#[gpui::test]
fn photos_reentry_invalidates_previous_frame_clicks(cx: &mut TestAppContext) {
    let (temp, studio, pane, cx) = fixture(cx, WIDE_VIEWPORT).unwrap();
    let db_path = temp.path().join("empty.sqlite3");
    let targets = super::gpui_tests::seed_cleanup_pages(&db_path, 2).unwrap();
    install_cleanup_selection(cx, &pane, &targets).unwrap();
    let before = w2g_db::db_version_token(&db_path);
    pane.update(cx, |pane, cx| {
        pane.filters.status = "uploaded".into();
        cx.notify();
    });
    cx.run_until_parked();
    for selector in ["photos-clear", "photos-reset-filters", "photos-media-0"] {
        let position = cx.debug_bounds(selector).unwrap().center();
        dispatch_departed_photos_click(cx, &studio, &pane, position, true).unwrap();
        cx.run_until_parked();
        assert_eq!(
            studio.read_with(cx, |studio, _| studio.page),
            Workspace::Photos
        );
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.filters.status, "uploaded");
            assert_eq!(pane.selection.selected.len(), targets.len());
        });
    }
    assert_eq!(cx.debug_bounds("photos-loupe-close"), None);
    let key = pane.read_with(cx, |pane, _| photo_key(&pane.page_items()[0]));
    open_first_tile(cx).unwrap();
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.loupe.target.as_ref(), Some(&key));
    });
    assert_eq!(w2g_db::db_version_token(&db_path), before);
}

#[gpui::test]
fn loupe_close_falls_back_for_a_removed_opener_without_restoring_on_route(cx: &mut TestAppContext) {
    let (_temp, studio, pane, cx) = fixture(cx, WIDE_VIEWPORT).expect("mount Loupe fixture");
    let opener = open_first_tile(cx).expect("open first Inspect tile");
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
    let fallback = focused(cx).expect("interaction has a rendered focus target");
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
        Some(studio.read_with(cx, |studio, _| studio.focus.clone()))
    );
}
