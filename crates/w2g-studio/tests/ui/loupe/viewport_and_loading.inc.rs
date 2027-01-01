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
        for (source_width, source_height) in [
            (48, 96),
            (96, 48),
            (48, 120),
            (17, 120),
            (120, 17),
            (1, 1280),
            (1280, 1),
        ] {
            let image = Arc::new(RenderImage::new([Frame::new(RgbaImage::from_pixel(
                source_width,
                source_height,
                Rgba([30, 90, 180, 255]),
            ))]));
            pane.update(cx, |pane, cx| {
                pane.loupe.preview = Some(Ok(image));
                cx.notify();
            });
            for scale in [1., 1.25, 1.5, 2.] {
                cx.simulate_scale_factor_change(scale);
                cx.run_until_parked();
                assert_eq!(cx.update(|window, _| window.scale_factor()), scale);
                cx.update(|window, cx| window.draw(cx).clear(cx));
                let well = cx
                    .debug_bounds(LOUPE_WELL_SELECTOR)
                    .expect("rendered portrait/landscape well");
                let image = cx
                    .debug_bounds(LOUPE_IMAGE_SELECTOR)
                    .expect("actual loaded image footprint");
                assert_ne!(well.size.width, well.size.height);
                if scale == 2. && source_height <= 2 * source_width {
                    // Retain the original exact logical bounds check at the fixture's default scale.
                    assert_eq!(well.intersect(&image), image);
                    assert!((image.center().x - well.center().x).abs() <= px(0.5));
                    assert!((image.center().y - well.center().y).abs() <= px(0.5));
                    if source_width == 48 && source_height == 96
                        || source_width == 96 && source_height == 48
                    {
                        assert!(
                            (image.size.width / image.size.height
                                - source_width as f32 / source_height as f32)
                                .abs()
                                < 0.02
                        );
                    }
                }
                // Compare integer device edges at fractional scales, avoiding
                // floating-point subtraction artefacts without tolerating any clipping.
                let edges = |bounds: gpui::Bounds<gpui::Pixels>| {
                    [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()]
                        .map(|edge| (f32::from(edge) * scale).round() as i64)
                };
                let [left, top, right, bottom] = edges(well);
                let [il, it, ir, ib] = edges(image);
                if source_height > 2 * source_width {
                    // A tall image keeps its useful physical width, centered
                    // in the well. Only a strip taller than the viewport scrolls.
                    let expected_width = (right - left)
                        .min(i64::from(source_width))
                        .min((640. * scale).round() as i64);
                    assert_eq!(it, top);
                    assert!(left <= il && ir <= right);
                    assert!((il + ir - left - right).abs() <= 1);
                    assert!((ir - il - expected_width).abs() <= 1);
                    let expected_height = (expected_width as f32 * source_height as f32
                        / source_width as f32)
                        .round() as i64;
                    assert!((ib - it - expected_height).abs() <= 1);
                    if expected_height > bottom - top + 1 {
                        assert!(ib > bottom);
                    } else if expected_height < bottom - top {
                        assert!(ib <= bottom);
                        cx.simulate_keystrokes("end");
                        cx.update(|window, cx| window.draw(cx).clear(cx));
                        assert_eq!(cx.debug_bounds(LOUPE_IMAGE_SELECTOR), Some(image));
                    }
                    continue;
                }
                assert!(
                    left <= il && top <= it && right >= ir && bottom >= ib,
                    "{width}×{height} at {scale}: {source_width}×{source_height} image {image:?}, well {well:?}"
                );
                assert!((il + ir - left - right).abs() <= 1);
                assert!((it + ib - top - bottom).abs() <= 1);
                assert!(right - left - (ir - il) <= 1 || bottom - top - (ib - it) <= 1);
                assert!(ir > il && ib > it);
                // At extreme ratios, one rounded device pixel matters more
                // than a percentage tolerance. Bound each dimension's error.
                let sw = i64::from(source_width);
                let sh = i64::from(source_height);
                assert!(((ir - il) * sh - (ib - it) * sw).abs() <= sw + sh);
            }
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

#[gpui::test]
fn loupe_keeps_the_reading_dialog_modest_in_fullscreen(cx: &mut TestAppContext) {
    let (_temp, _studio, pane, cx) = fixture(cx, [1600., 900.]).unwrap();
    cx.update(|_, app| app.set_reduce_motion(true));
    open_first_tile(cx).unwrap();
    let [_, normal, details] = loupe_layout(cx).unwrap();
    let normal_viewport = cx.update(|window, _| w2g_studio_core::input::content_viewport(window));
    assert!(normal.size.width > px(600.) && normal.size.height > px(500.));
    assert!(details.right() - normal.left() <= px(1200.));
    assert!(normal.size.height < normal_viewport.height * 0.85);
    assert!(normal.right() <= details.left());
    cx.simulate_keystrokes("escape");
    pane.update_in(cx, |pane, window, cx| pane.focus.focus(window, cx));
    cx.simulate_keystrokes("f11");
    cx.run_until_parked();
    assert!(cx.update(|window, _| window.is_fullscreen()));
    open_first_tile(cx).unwrap();
    let [close, full, rail] = loupe_layout(cx).unwrap();
    let full_viewport = cx.update(|window, _| w2g_studio_core::input::content_viewport(window));
    assert!(rail.right() - full.left() <= px(1200.));
    assert!(full.size.height < full_viewport.height * 0.85);
    assert!(full.right() <= rail.left());
    assert_eq!(rail.size.width, details.size.width);
    assert!((full.size.width - normal.size.width).abs() <= px(1.));
    let viewport_delta = (full_viewport.height - normal_viewport.height) * 0.85;
    assert!((full.size.height - normal.size.height - viewport_delta).abs() <= px(2.));
    assert!(close.bottom() < full.top() && full.bottom() <= px(900.));
    cx.simulate_keystrokes("escape");
    assert!(cx.update(|window, _| window.is_fullscreen()));
}

#[gpui::test]
fn long_loupe_photo_scrolls_independently_and_resets_on_navigation(cx: &mut TestAppContext) {
    use w2g_studio_photos::test_support::LOUPE_IMAGE_SELECTOR;
    cx.update(|app| {
        let mut style = w2g_studio_core::preferences::Style::current(app);
        style.reduce_motion = true;
        app.set_global(style);
    });
    let (temp, _studio, pane, cx) = fixture(cx, COMPACT_VIEWPORT).unwrap();
    open_first_tile(cx).unwrap();
    load_fixture_detail(&temp, &pane, cx).unwrap();
    let install_strip = |cx: &mut VisualTestContext| {
        pane.update(cx, |pane, cx| {
            pane.loupe.preview = Some(Ok(Arc::new(gpui::RenderImage::new([image::Frame::new(
                image::RgbaImage::new(240, 4800),
            )]))));
            cx.notify();
        });
        cx.run_until_parked();
    };
    install_strip(cx);
    let [_, well, _] = loupe_layout(cx).unwrap();
    let rail = pane.read_with(cx, |pane, _| pane.loupe_details_scroll.handle.clone());
    let initial = rail.offset();
    let image = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        cx.update(|window, app| window.draw(app).clear(app));
        cx.debug_bounds(LOUPE_IMAGE_SELECTOR).unwrap()
    };
    let start = image(cx);
    assert_eq!(start.top(), well.top());
    assert!((start.center().x - well.center().x).abs() <= px(1.));
    let scale = cx.update(|window, _| window.scale_factor());
    assert!((f32::from(start.size.width) * scale - 240.).abs() <= 1.);
    assert!(start.size.height > well.size.height * 2.);
    assert!((start.size.height / start.size.width - 20.).abs() <= 0.01);
    cx.simulate_event(gpui::ScrollEvent {
        position: well.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-80.))),
        modifiers: Modifiers::none(),
        touch_phase: gpui::TouchPhase::Moved,
        source: gpui::ScrollSource::Pointer,
    });
    let wheel = image(cx).top();
    assert!(wheel < start.top());
    cx.simulate_keystrokes("down");
    assert!(image(cx).top() < wheel);
    cx.simulate_keystrokes("up");
    assert_eq!(image(cx).top(), wheel);
    cx.simulate_keystrokes("pagedown");
    assert_eq!(image(cx).top(), wheel - well.size.height);
    cx.simulate_keystrokes("pageup");
    assert_eq!(image(cx).top(), wheel);
    cx.simulate_keystrokes("home up");
    assert_eq!(image(cx), start);
    cx.simulate_keystrokes("end down");
    assert_eq!(image(cx).bottom(), well.bottom());
    assert_eq!(rail.offset(), initial);
    for (key, uid) in [("right", "200"), ("left", "100")] {
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        assert_photo(&pane, cx, uid);
        install_strip(cx);
        assert_eq!(image(cx).top(), well.top());
        cx.simulate_keystrokes("end");
    }
    cx.simulate_keystrokes("escape");
    assert!(!pane.read_with(cx, |pane, _| pane.loupe_is_open()));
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
                "Full preview unavailable. Showing thumbnail.",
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
            pane.loupe.error = Some(LoupeDetailError::Read(
                "Synthetic detail failure with long wrapping text. ".repeat(45),
            ));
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
        "Full preview unavailable. Showing thumbnail."
    ));

    pane.update(cx, |pane, cx| {
        pane.thumbnails.clear();
        cx.notify();
    });
    assert_eq!(loupe_layout(cx), Some(initial));
    assert!(cx.debug_bounds(LOUPE_IMAGE_SELECTOR).is_none());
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

#[gpui::test]
fn loupe_readable_inspector_fits_compact_and_wide_and_discloses_technical_details(
    cx: &mut TestAppContext,
) {
    use gpui::RenderImage;
    use image::{Frame, Rgba, RgbaImage};
    use w2g_studio_core::preferences::Style;
    use w2g_studio_photos::test_support::{LOUPE_COPY_SELECTORS, LOUPE_IMAGE_SELECTOR};
    let _locale = locale::lock_component_locale_for_test();
    let (temp, studio, pane, cx) = fixture(cx, [960., 560.]).unwrap();
    open_first_tile(cx).unwrap();
    cx.run_until_parked();

    cx.simulate_accessibility_activation();
    // The fixture's actual library is empty: localized missing-record copy
    // must follow the chosen UI locale, even after the asynchronous read.
    let mut style = cx.update(|_, app| Style::current(app));
    style.language = Language::Vi;
    style.size = 18;
    style.reduce_motion = true;
    cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            studio.change_style(style.clone(), window, cx)
        })
    });
    cx.run_until_parked();
    assert!(loupe_has_status(
        cx,
        "Alert",
        "Không tìm thấy bản ghi của ảnh này trong cơ sở dữ liệu thư viện."
    ));
    load_fixture_detail(&temp, &pane, cx).unwrap();
    let portrait = Arc::new(RenderImage::new([Frame::new(RgbaImage::from_pixel(
        48,
        80,
        Rgba([80, 100, 130, 255]),
    ))]));
    pane.update(cx, |pane, cx| {
        let detail = pane.loupe.detail.as_mut().unwrap();
        detail.item.filename = Some("100_post_1.jpg".to_owned());
        detail.item.final_bytes = Some(1_572_864);
        detail.item.photo_score = 100.0;
        detail.item.width = Some(480);
        detail.item.height = Some(800);
        detail.phash = Some("0123456789abcdef".to_owned());
        detail.post_content =
            Some("First line\nSecond\nThird\nFourth\nFifth\nLast line".to_owned());
        pane.loupe.preview = Some(Ok(portrait));
        cx.notify();
    });
    cx.simulate_accessibility_activation();
    for (width, height, language) in [(640., 480., Language::Vi), (1600., 900., Language::En)] {
        style.language = language;
        cx.update(|window, app| {
            studio.update(app, |studio, cx| {
                studio.change_style(style.clone(), window, cx)
            })
        });
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        let [close, well, rail] = loupe_layout(cx).unwrap();
        let dialog = cx.debug_bounds("dialog-0").unwrap();
        let previous = cx.debug_bounds("kbd:←").unwrap();
        let next = cx.debug_bounds("kbd:→").unwrap();
        let album = cx.debug_bounds("photos-loupe-album").unwrap();
        assert!(
            album.right() <= previous.left()
                && previous.right() <= next.left()
                && next.right() <= close.left()
        );
        assert!(close.right() <= dialog.right() && rail.right() <= dialog.right());
        assert!(rail.left() >= well.right());
        if width > 1000. {
            assert!(rail.size.width >= px(380.));
        }
        let image = cx.debug_bounds(LOUPE_IMAGE_SELECTOR).unwrap();
        assert_eq!(well.intersect(&image), image);
        assert!((image.size.width / image.size.height - 0.6).abs() < 0.02);
        assert!(
            LOUPE_COPY_SELECTORS
                .iter()
                .all(|selector| cx.debug_bounds(selector).is_none())
        );
        let visible_text = |cx: &mut VisualTestContext, text: &str| {
            cx.update(|window, _| window.debug_a11y_tree_json())
                .and_then(|tree| serde_json::from_str::<serde_json::Value>(&tree).ok())
                .is_some_and(|tree| {
                    tree["nodes"].as_object().is_some_and(|nodes| {
                        nodes.values().any(|node| {
                            node["aria"]["value"].as_str() == Some(text)
                                || node["aria"]["label"].as_str() == Some(text)
                        })
                    })
                })
        };
        assert!(visible_text(cx, "100_post_1.jpg"));
        assert!(visible_text(cx, "1.50 MiB"));
        assert!(!visible_text(cx, "0123456789abcdef"));
        assert!(!visible_text(cx, "100.0"));
        let technical = pane.read_with(cx, |pane, _| pane.loupe_details_scroll.actions[2].clone());
        if width > 1000. {
            let toggle = cx.debug_bounds("photos-loupe-technical").unwrap();
            cx.simulate_click(toggle.center(), Modifiers::none());
            cx.run_until_parked();
        } else {
            cx.update(|window, app| technical.focus(window, app));
            activate_focused_control(cx).unwrap();
        }
        assert!(visible_text(cx, "0123456789abcdef"));
        assert!(visible_text(cx, language.translate("Photo score")));
        assert!(visible_text(cx, "100.0"));
        assert!(visible_text(cx, "1,572,864"));
        let toggle = cx.debug_bounds("photos-loupe-technical").unwrap();
        assert_eq!(rail.intersect(&toggle), toggle);
        let mut bottom = toggle.bottom();
        for selector in [
            "photos-loupe-technical-value-0",
            "photos-loupe-technical-value-1",
            "photos-loupe-technical-value-2",
            "photos-loupe-technical-value-3",
            "photos-loupe-technical-value-4",
            "photos-loupe-technical-value-5",
            "photos-loupe-technical-value-6",
            "photos-loupe-technical-value-7",
        ] {
            let row = cx.debug_bounds(selector).expect(selector);
            assert!(
                row.top() >= bottom && row.size.height > px(0.),
                "{selector}"
            );
            if width > 1000. {
                assert_eq!(rail.intersect(&row), row, "{selector}");
            }
            bottom = row.bottom();
        }
        let pid = cx.debug_bounds(LOUPE_COPY_SELECTORS[0]).unwrap();
        assert!(
            bottom <= pid.top(),
            "pHash ends at {bottom:?}, overlapping Copy PID {pid:?}"
        );
        let copy = pane.read_with(cx, |pane, _| pane.loupe_details_scroll.copies[0].clone());
        cx.update(|window, app| copy.focus(window, app));
        activate_focused_control(cx).unwrap();
        assert_eq!(
            cx.update(|_, app| app.read_from_clipboard().and_then(|item| item.text()))
                .as_deref(),
            Some("current-page")
        );
        let (command, receipt) = if language == Language::Vi {
            ("Sao chép PID · current-page", "Đã sao chép PID")
        } else {
            ("Copy PID: current-page", "Copied PID")
        };
        assert!(
            cx.update(|window, app| {
                window.draw(app).clear(app);
                let tree: serde_json::Value =
                    serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
                tree["nodes"].as_object().unwrap().values().any(|node| {
                    node["aria"]["label"] == command && node["aria"]["description"] == receipt
                })
            }),
            "same modal command, exact field, localized copy confirmation"
        );
        assert_eq!(focused(cx).as_ref(), Some(&copy));
        assert_eq!(loupe_layout(cx), Some([close, well, rail]));
        cx.update(|window, app| technical.focus(window, app));
        activate_focused_control(cx).unwrap();
        assert!(
            LOUPE_COPY_SELECTORS
                .iter()
                .all(|selector| cx.debug_bounds(selector).is_none())
        );
    }
    cx.simulate_keystrokes("escape");
    assert!(!pane.read_with(cx, |pane, _| pane.loupe_is_open()));
}
