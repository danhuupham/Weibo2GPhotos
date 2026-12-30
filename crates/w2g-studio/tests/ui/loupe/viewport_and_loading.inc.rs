#[gpui::test]
fn loupe_image_is_bounded_by_the_actual_rectangular_viewport(cx: &mut TestAppContext) {
    use gpui::RenderImage;
    use image::{Frame, Rgba, RgbaImage};
    use w2g_studio_photos::test_support::{LOUPE_IMAGE_SELECTOR, LOUPE_WELL_SELECTOR};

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
            assert!(
                well.size.width - image.size.width <= px(2.)
                    || well.size.height - image.size.height <= px(2.)
            );
            assert!((image.center().x - well.center().x).abs() <= px(0.5));
            assert!((image.center().y - well.center().y).abs() <= px(0.5));
            assert!(
                (image.size.width / image.size.height - source_width as f32 / source_height as f32)
                    .abs()
                    < 0.02
            );
        }
    }
}

fn loupe_layout(cx: &mut VisualTestContext) -> Option<[gpui::Bounds<gpui::Pixels>; 3]> {
    use w2g_studio_photos::test_support::{LOUPE_DETAILS_SELECTOR, LOUPE_WELL_SELECTOR};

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
fn loupe_keeps_its_accessible_name_and_album_on_one_header(cx: &mut TestAppContext) {
    let _locale = locale::lock_component_locale_for_test();
    cx.update(|app| {
        app.set_global(w2g_studio_core::preferences::Style::default().with_language(Language::En));
    });
    let (temp, _studio, pane, cx) = fixture(cx, COMPACT_VIEWPORT).unwrap();
    cx.simulate_accessibility_activation();
    let opener = open_first_tile(cx).unwrap();
    load_fixture_detail(&temp, &pane, cx).unwrap();
    let album = "Long fixture album ".repeat(12);
    pane.update(cx, |pane, cx| {
        let photo = &mut pane.loupe.detail.as_mut().unwrap().item;
        photo.filename = Some("synthetic-preview.jpg".into());
        photo.album_name = Some(album.clone());
        cx.notify();
    });
    let [close, well, _] = loupe_layout(cx).unwrap();
    let dialog = cx.debug_bounds("dialog-0").unwrap();
    let title = cx.debug_bounds("photos-loupe-title").unwrap();
    let previous = cx.debug_bounds("kbd:←").unwrap();
    let rem = cx.update(|window, _| window.rem_size());
    assert!(title.top() >= dialog.top() && title.top() - dialog.top() < rem * 2.);
    let view_album = cx.debug_bounds("photos-loupe-album").unwrap();
    assert!(title.size.width > px(0.) && title.right() < view_album.left());
    assert!(view_album.right() < previous.left());
    assert!(title.top() <= close.center().y && close.center().y <= title.bottom());
    assert!(close.bottom() < well.top());
    assert!(loupe_has_status(cx, "Dialog", "Photo preview"));
    assert!(loupe_has_status(cx, "Heading", &album));
    assert!(loupe_has_status(cx, "Button", "View album"));
    assert!(!loupe_has_status(cx, "Heading", "synthetic-preview.jpg"));
    assert!(loupe_has_status(cx, "Button", "Previous (←)"));
    assert!(loupe_has_status(cx, "Button", "Next (→)"));
    cx.simulate_mouse_move(title.center(), None, Modifiers::none());
    crate::advance_motion(cx, 1_000);
    let tree = cx.update(|window, app| {
        window.draw(app).clear(app);
        window.debug_a11y_tree_json().unwrap()
    });
    let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
    assert!(
        !tree["nodes"]
            .as_object()
            .unwrap()
            .values()
            .any(|node| node["aria"]["role"] == "Tooltip")
    );
    pane.update(cx, |pane, cx| {
        pane.loupe.detail.as_mut().unwrap().item.album_name = Some("  ".into());
        cx.notify();
    });
    loupe_layout(cx).unwrap();
    assert!(loupe_has_status(cx, "Heading", "Photo preview"));
    let disabled = cx.debug_bounds("photos-loupe-album").unwrap();
    cx.simulate_click(disabled.center(), Modifiers::none());
    assert_photo(&pane, cx, "100");
    cx.simulate_keystrokes("right");
    assert_photo(&pane, cx, "200");
    cx.simulate_keystrokes("escape");
    assert_eq!(focused(cx).as_ref(), Some(&opener));
}

#[gpui::test]
fn loupe_keeps_its_frame_in_place_while_loading_or_switching_photos(cx: &mut TestAppContext) {
    use gpui::RenderImage;
    use image::{Frame, Rgba, RgbaImage};
    use w2g_studio_core::preferences::{Language, Style};
    use w2g_studio_photos::test_support::LOUPE_IMAGE_SELECTOR;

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
    // The CDN and client resize independently, so the two ratios differ slightly.
    let fallback = portrait(239, 360);
    let preview = portrait(852, 1280);

    for [width, height] in [COMPACT_VIEWPORT, [1440., 900.]] {
        let (temp, _studio, pane, cx) = fixture(cx, [width, height]).expect("mount Loupe fixture");
        cx.simulate_accessibility_activation();
        open_first_tile(cx).expect("open first Inspect tile");
        load_fixture_detail(&temp, &pane, cx).expect("load offline photo detail");
        let thumbnail_first = width == COMPACT_VIEWPORT[0];
        pane.update(cx, |pane, cx| {
            if thumbnail_first {
                let key = pane.loupe.target.clone().unwrap();
                pane.thumbnails.insert(key, Ok(Arc::clone(&fallback)));
            } else {
                pane.loupe.preview = Some(Ok(Arc::clone(&preview)));
            }
            cx.notify();
        });
        let before = loupe_layout(cx).unwrap();
        let first_frame = cx.debug_bounds(LOUPE_IMAGE_SELECTOR).unwrap();
        pane.update(cx, |pane, cx| {
            let key = pane.loupe.target.clone().expect("open photo target");
            pane.thumbnails.insert(key, Ok(Arc::clone(&fallback)));
            pane.loupe.preview = Some(Ok(Arc::clone(&preview)));
            cx.notify();
        });
        let ready = loupe_layout(cx).expect("ready Close, image well, and details rail");
        assert_eq!(ready, before);
        assert_eq!(cx.debug_bounds(LOUPE_IMAGE_SELECTOR), Some(first_frame));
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
            assert_eq!(
                cx.debug_bounds(LOUPE_IMAGE_SELECTOR),
                Some(image),
                "the visible image edges must not move"
            );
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
    use w2g_studio_photos::test_support::{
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
    use gpui::RenderImage;
    use image::{Frame, Rgba, RgbaImage};
    use w2g_studio_core::preferences::{Language, Style};
    use w2g_studio_photos::test_support::{
        LOUPE_DETAILS_LOADING_SELECTOR, LOUPE_IMAGE_SELECTOR, LOUPE_PREVIEW_ERROR_SELECTOR,
        LOUPE_PREVIEW_LOADING_SELECTOR, LOUPE_WELL_LOADING_SELECTOR,
    };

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
    use w2g_studio_photos::test_support::LOUPE_DETAILS_SELECTOR;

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
