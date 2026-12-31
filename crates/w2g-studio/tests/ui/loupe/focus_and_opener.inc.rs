#[cfg(debug_assertions)]
fn assert_photo_focus_frame(cx: &mut VisualTestContext, pending_thumbnail: bool) -> Option<()> {
    use gpui_component::ActiveTheme as _;

    let media = cx.debug_bounds("photos-media-0")?;
    let caption = cx.debug_bounds("photos-caption-0")?;
    assert_eq!(media.intersect(&caption), caption);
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
    use w2g_studio_core::{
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
        ["photos-media-0", "photos-media-1", "photos-gallery"]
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
        let selection_target = photo_control_bounds(cx, "photos-select-0").unwrap();
        let opener = open_first_tile(cx).expect("pointer focuses the exact Inspect tile");
        if selected {
            assert!(!pane.read_with(cx, |pane, _| pane.loupe_is_open()));
            // The pointer toggles selection, then the focused tile can still
            // be inspected with Enter. Restore the selected fixture state so
            // the remaining focus-frame checks cover its contrasting outline.
            pane.update(cx, |pane, cx| {
                pane.selection.selected.clone_from(&selection);
                cx.notify();
            });
            cx.run_until_parked();
            activate_focused_control(cx).unwrap();
        }
        assert_photo(&pane, cx, "100");
        cx.simulate_keystrokes("escape");
        assert_eq!(focused(cx).as_ref(), Some(&opener));
        assert_photo_focus_frame(cx, pending_thumbnail).expect("keyboard focus frame");
        assert_eq!(cx.debug_bounds("photos-select-0"), Some(selection_target));
        assert_eq!(
            layout(cx),
            before,
            "keyboard focus must not reflow media or selection controls"
        );

        cx.simulate_keystrokes("tab");
        assert_ne!(focused(cx).as_ref(), Some(&opener));
        assert!(cx.debug_bounds("photos-focus-ring-0").is_none());
        assert_eq!(cx.debug_bounds("photos-select-0"), Some(selection_target));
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

    // Click the dimmed workspace, below the reserved native title bar.
    let rail = cx.debug_bounds("studio-rail").expect("background rail");
    let backdrop = gpui::point(rail.left() + px(16.), rail.center().y);
    assert!(!cx.debug_bounds("dialog-0").unwrap().contains(&backdrop));
    cx.simulate_click(backdrop, Modifiers::default());
    cx.run_until_parked();
    assert!(!pane.read_with(cx, |pane, _| pane.dialog_is_open()));
    assert_eq!(focused(cx).as_ref(), Some(&opener));
    crate::settle_dialog_motion(cx);
    open_first_tile(cx).expect("reopen from the same tile");
    // The reserved title-bar strip must not pass through to the theme button.
    let theme = cx
        .debug_bounds("studio-theme")
        .expect("background theme button");
    cx.simulate_click(theme.center(), Modifiers::default());
    cx.simulate_keystrokes("1");
    studio.read_with(cx, |studio, app| {
        assert_eq!(
            w2g_studio_core::preferences::Style::current(app).color_scheme,
            w2g_studio_core::theme::Preference::Dark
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
    pane.read_with(cx, |pane, _| {
        assert!(!pane.loupe_is_open());
        assert!(
            pane.selection.selected.is_empty(),
            "fresh click toggles the replacement"
        );
    });
    activate_focused_control(cx).unwrap();
    assert_photo(&pane, cx, "200");
    pane.read_with(cx, |pane, _| assert!(pane.selection.selected.is_empty()));
}

#[gpui::test]
fn a_covered_loupe_ignores_navigation_even_after_a_late_focus_transfer(cx: &mut TestAppContext) {
    use gpui_component::WindowExt as _;

    let (_temp, _studio, pane, cx) = fixture(cx, COMPACT_VIEWPORT).unwrap();
    open_first_tile(cx).unwrap();
    let loupe = focused(cx).unwrap();
    let overlay = crate::open_other_dialog(cx);
    cx.update(|window, app| loupe.focus(window, app));
    cx.simulate_keystrokes("right");
    assert_photo(&pane, cx, "100");
    cx.update(|window, app| {
        assert_eq!(window.active_dialog(app), Some(overlay));
        window.close_dialog_by_id(overlay, app);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("right");
    assert_photo(&pane, cx, "200");
}

#[gpui::test]
fn cleanup_completion_and_refresh_preserve_a_newer_dialog(cx: &mut TestAppContext) {
    use gpui::{InteractiveElement as _, ParentElement as _};
    use gpui_component::{WindowExt as _, button::Button, dialog::DialogEntrance};

    let _locale = locale::lock_component_locale_for_test();
    let (temp, _studio, pane, cx) = fixture(cx, WIDE_VIEWPORT).unwrap();
    let db_path = temp.path().join("empty.sqlite3");
    let targets = seed_cleanup_pages(&db_path, 2).unwrap();
    install_cleanup_selection(cx, &pane, &targets).unwrap();
    let pending = start_cleanup_action(cx, &pane, "Trash");
    let opener = pane.read_with(cx, |pane, _| pane.focus.clone());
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
    drop(pending);
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert!(!pane.busy && !pane.loading);
        assert_eq!(pane.selection.selected.len(), targets.len());
    });
    assert!(cx.debug_bounds("independent-test-button").is_some());
    assert_eq!(focused(cx), Some(top_focus));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!cx.update(gpui_component::WindowExt::has_active_dialog));
    assert_eq!(focused(cx), Some(opener));
}
