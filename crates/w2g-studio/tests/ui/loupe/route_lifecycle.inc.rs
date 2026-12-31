#[gpui::test]
fn cleanup_completion_does_not_steal_focus_after_leaving_photos(cx: &mut TestAppContext) {
    let _locale = locale::lock_component_locale_for_test();
    let (temp, studio, pane, cx) = fixture(cx, WIDE_VIEWPORT).unwrap();
    let db_path = temp.path().join("empty.sqlite3");
    let targets = seed_cleanup_pages(&db_path, 2).unwrap();
    install_cleanup_selection(cx, &pane, &targets).unwrap();
    let before = w2g_db::db_version_token(&db_path);
    let pending = start_cleanup_action(cx, &pane, "Archive");
    cx.simulate_keystrokes("alt-1");
    cx.run_until_parked();
    assert_eq!(
        studio.read_with(cx, |studio, _| studio.page),
        Workspace::Dashboard
    );
    assert!(pane.read_with(cx, |pane, _| pane.busy));
    drop(pending);
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert!(!pane.busy && !pane.loading);
        assert_eq!(pane.selection.selected.len(), targets.len());
    });
    assert!(cx.debug_bounds("studio-notice-photos").is_none());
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
        require(!pane.read(app).busy, "press alone must not start an action")?;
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
            !pane.read(app).busy,
            "departed rendered frame dispatched a photo action",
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
    let _locale = locale::lock_component_locale_for_test();
    let (temp, studio, pane, cx) = fixture(cx, WIDE_VIEWPORT).unwrap();
    let db_path = temp.path().join("empty.sqlite3");
    let targets = seed_cleanup_pages(&db_path, 2).unwrap();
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
        (locale::tr("Trash"), launcher, false, "uploaded"),
        (locale::tr("Restore"), "ctrl-j", true, "trashed"),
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
                root.page == Workspace::Photos && !root.activity_open && !root.launcher_open()
            }));
            assert_eq!(w2g_db::db_version_token(&db_path), before);
        }
    }
    // A freshly rendered tile remains actionable after both transitions.
    let key = pane.read_with(cx, |pane, _| photo_key(&pane.page_items()[0]));
    open_first_tile(cx).unwrap();
    pane.read_with(cx, |pane, _| {
        assert!(!pane.loupe_is_open());
        assert!(!pane.selection.selected.contains_key(&key));
    });
    activate_focused_control(cx).unwrap();
    assert!(pane.read_with(cx, |pane, _| pane.loupe.target.as_ref() == Some(&key)));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(w2g_db::db_version_token(&db_path), before);
}

#[gpui::test]
fn departed_photos_tile_release_does_not_open_a_loupe(cx: &mut TestAppContext) {
    let (temp, studio, pane, cx) = fixture(cx, WIDE_VIEWPORT).unwrap();
    let db_path = temp.path().join("empty.sqlite3");
    let targets = seed_cleanup_pages(&db_path, 2).unwrap();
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

    cx.simulate_keystrokes("alt-2");
    cx.run_until_parked();
    assert_eq!(
        pane.read_with(cx, |pane, _| pane.selection.selected.len()),
        targets.len()
    );
    let key = pane.read_with(cx, |pane, _| photo_key(&pane.page_items()[0]));
    open_first_tile(cx).unwrap();
    pane.read_with(cx, |pane, _| {
        assert!(!pane.loupe_is_open());
        assert!(!pane.selection.selected.contains_key(&key));
    });
    activate_focused_control(cx).unwrap();
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.loupe.target.as_ref(), Some(&key));
    });
    assert_eq!(w2g_db::db_version_token(&db_path), before);
}

#[gpui::test]
fn departed_photos_release_does_not_dispatch_trash(cx: &mut TestAppContext) {
    let _locale = locale::lock_component_locale_for_test();
    let (temp, studio, pane, cx) = fixture(cx, WIDE_VIEWPORT).unwrap();
    let db_path = temp.path().join("empty.sqlite3");
    let targets = seed_cleanup_pages(&db_path, 2).unwrap();
    install_cleanup_selection(cx, &pane, &targets).unwrap();
    let before = w2g_db::db_version_token(&db_path);
    let position = cx.debug_bounds(locale::tr("Trash")).unwrap().center();
    dispatch_departed_photos_click(cx, &studio, &pane, position, false).unwrap();
    cx.run_until_parked();
    assert_eq!(
        studio.read_with(cx, |studio, _| studio.page),
        Workspace::Dashboard
    );
    pane.read_with(cx, |pane, _| {
        assert!(!pane.busy);
        assert_eq!(pane.selection.selected.len(), targets.len());
    });

    cx.simulate_keystrokes("alt-2");
    cx.run_until_parked();
    assert!(cx.debug_bounds("studio-notice-photos").is_none());
    let pending = start_cleanup_action(cx, &pane, "Trash");
    drop(pending);
    cx.run_until_parked();
    assert!(cx.debug_bounds("studio-notice-photos").is_some());
    assert_eq!(w2g_db::db_version_token(&db_path), before);
}

#[gpui::test]
fn photos_reentry_invalidates_previous_frame_clicks(cx: &mut TestAppContext) {
    let _locale = locale::lock_component_locale_for_test();
    let (temp, studio, pane, cx) = fixture(cx, WIDE_VIEWPORT).unwrap();
    let db_path = temp.path().join("empty.sqlite3");
    let targets = seed_cleanup_pages(&db_path, 2).unwrap();
    install_cleanup_selection(cx, &pane, &targets).unwrap();
    let before = w2g_db::db_version_token(&db_path);
    pane.update(cx, |pane, cx| {
        pane.filters.status = "uploaded".into();
        cx.notify();
    });
    cx.run_until_parked();
    for selector in [
        "photos-clear",
        "photos-reset-filters",
        "photos-media-0",
        locale::tr("Archive"),
    ] {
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
        assert!(!pane.loupe_is_open());
        assert!(!pane.selection.selected.contains_key(&key));
    });
    activate_focused_control(cx).unwrap();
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
