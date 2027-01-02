#[cfg(debug_assertions)]
fn assert_discard_surface(
    cx: &mut gpui::VisualTestContext,
    id: &'static str,
    expected: fn(&Theme) -> gpui::Hsla,
) -> Option<()> {
    let center = cx.debug_bounds(id)?.center();
    cx.update(|window, app| {
        let center = center.scale(window.scale_factor());
        let surface = window
            .painted_quads()
            .into_iter()
            .filter(|quad| {
                !quad.background.is_transparent()
                    && quad.bounds.contains(&center)
                    && quad.content_mask.bounds.contains(&center)
            })
            .max_by_key(|quad| quad.order)?;
        assert_eq!(
            surface.background.as_solid(),
            Some(expected(app.theme())),
            "{id} surface at {center:?}",
        );
        Some(())
    })
}

#[cfg(debug_assertions)]
#[gpui::test]
fn discard_hover_keeps_focused_surface(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(temp.path());
    let (_root, cx) =
        cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Schedule);
    click(cx, "timer-0");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("47");
    assert!(!cx.simulate_close());
    cx.run_until_parked();

    crate::settle_dialog_motion(cx);
    let keep = cx.debug_bounds("keep-editing").unwrap().center();
    let discard = cx.debug_bounds("discard").unwrap().center();
    cx.simulate_mouse_move(keep, None, gpui::Modifiers::none());
    assert_discard_surface(cx, "keep-editing", |t| t.button_active)
        .expect("discard action painted");
    assert_discard_surface(cx, "discard", |t| t.button_danger).expect("discard action painted");
    cx.simulate_keystrokes("tab");
    // GPUI may clear hover during keyboard traversal. A real mouse
    // move inside the now-unfocused action still shows its hover surface.
    cx.simulate_mouse_move(
        keep + gpui::point(px(1.), px(0.)),
        None,
        gpui::Modifiers::none(),
    );
    assert_discard_surface(cx, "keep-editing", |t| t.button_hover).expect("discard action painted");
    assert_discard_surface(cx, "discard", |t| t.button_danger_active)
        .expect("discard action painted");
    cx.simulate_mouse_move(discard, None, gpui::Modifiers::none());
    assert_discard_surface(cx, "discard", |t| t.button_danger_active)
        .expect("discard action painted");
    assert_discard_surface(cx, "keep-editing", |t| t.button).expect("discard action painted");
    cx.simulate_keystrokes("shift-tab");
    cx.simulate_mouse_move(
        discard + gpui::point(px(1.), px(0.)),
        None,
        gpui::Modifiers::none(),
    );
    assert_discard_surface(cx, "discard", |t| t.button_danger_hover)
        .expect("discard action painted");
    assert_discard_surface(cx, "keep-editing", |t| t.button_active)
        .expect("discard action painted");
    cx.simulate_keystrokes("escape");
    assert!(!temp.path().join("config.toml").exists());
}

#[cfg(debug_assertions)]
#[gpui::test]
fn discard_dialog_is_centered_and_modal_for_close_and_navigation(cx: &mut TestAppContext) {
    use preferences::{Language, Style};
    let _locale = locale::lock_component_locale_for_test();
    for language in [Language::En, Language::Vi] {
        for (width, height) in [(960., 560.), (1440., 900.)] {
            cx.update(|app| {
                let mut style = Style::current(app);
                style.language = language;
                app.set_global(style);
            });
            let temp = tempfile::tempdir().unwrap();
            let runtime = fixture_runtime(temp.path());
            let (root, cx) =
                cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
            let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
            cx.simulate_resize(size(px(1440.), px(900.)));
            cx.simulate_accessibility_activation();
            cx.run_until_parked();
            cx.simulate_keystrokes("6");
            super::settings::select_page(cx, Section::Schedule);
            click(cx, "timer-0");
            cx.simulate_keystrokes("ctrl-a");
            cx.simulate_input("47");
            assert!(studio.read_with(cx, StudioRoot::has_unsaved_form));
            let timer = cx.update(|window, cx| window.focused(cx).unwrap());
            cx.simulate_resize(size(px(width), px(height)));

            // Navigate from the real dirty field. A canceled review keeps its draft.
            cx.simulate_keystrokes("alt-1");
            assert!(studio.read_with(cx, |root, _| root.pending_route.is_some()));
            assert_discard_modal(cx, &studio, language, false)
                .expect("verify dirty-navigation modal");
            cx.simulate_keystrokes("escape");
            cx.update(|window, _| assert!(timer.is_focused(window)));
            assert!(screen(cx).is_some_and(|tree| contains_watch_timer_value(&tree, "47")));

            crate::settle_dialog_motion(cx);
            // Use the real window-close guard too; only an explicit action may close.
            assert!(!cx.simulate_close());
            assert_discard_modal(cx, &studio, language, true).expect("verify dirty-close modal");
            assert!(!cx.simulate_close(), "repeated Close cannot discard");
            cx.simulate_keystrokes("tab");
            click(cx, "studio-rail");
            cx.update(|window, _| assert!(timer.is_focused(window)));
            assert!(studio.read_with(cx, |root, app| {
                !root.close_review_open()
                    && root.discard_dialog.is_none()
                    && root.page == Workspace::Settings
                    && root.has_unsaved_form(app)
            }));
            assert!(screen(cx).is_some_and(|tree| contains_watch_timer_value(&tree, "47")));

            crate::settle_dialog_motion(cx);
            // A second actual navigation can discard, not save. Verify the destination.
            cx.simulate_keystrokes("alt-1");
            assert_discard_modal(cx, &studio, language, false)
                .expect("verify dirty-navigation modal");
            cx.simulate_keystrokes("tab");
            assert!(press_key(cx, "space").is_some());
            cx.run_until_parked();
            assert!(studio.read_with(cx, |root, app| {
                root.page == Workspace::Dashboard
                    && root.pending_route.is_none()
                    && !root.settings.as_ref().unwrap().read(app).is_dirty()
            }));
            assert!(!temp.path().join("config.toml").exists());

            crate::settle_dialog_motion(cx);
            // Return to dirty Settings and explicitly confirm Close.
            cx.simulate_resize(size(px(1440.), px(900.)));
            cx.simulate_keystrokes("6");
            super::settings::select_page(cx, Section::Schedule);
            click(cx, "timer-0");
            cx.simulate_keystrokes("ctrl-a");
            cx.simulate_input("47");
            cx.simulate_resize(size(px(width), px(height)));
            assert!(!cx.simulate_close());
            assert_discard_modal(cx, &studio, language, true).expect("verify dirty-close modal");
            let window = cx.update(|window, _| window.window_handle());
            if language == Language::En {
                cx.simulate_keystrokes("tab");
                assert!(press_key(cx, "enter").is_some());
            } else {
                click(cx, "discard");
            }
            assert!(!cx.windows().contains(&window));
            assert!(!temp.path().join("config.toml").exists());
        }
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
fn stale_discard_callbacks_cannot_resolve_a_new_review(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(temp.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Schedule);
    click(cx, "timer-0");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("47");
    assert!(studio.read_with(cx, StudioRoot::has_unsaved_form));

    cx.simulate_keystrokes("alt-1");
    let old = studio.read_with(cx, |root, _| root.discard_dialog.unwrap());
    let overlay = open_other_dialog(cx);
    studio.update_in(cx, |root, window, cx| {
        for discard in [true, false] {
            root.resolve_discard(old, discard, window, cx);
            assert_eq!(window.active_dialog(cx), Some(overlay));
            assert_eq!(root.discard_dialog, Some(old));
            assert!(root.pending_route.is_some() && root.has_unsaved_form(cx));
        }
        window.close_dialog_by_id(overlay, cx);
    });
    cx.run_until_parked();
    // Rotate from a navigation review to native Close before rendering
    // another frame. These are the exact IDs a queued callback retains.
    cx.update(|window, app| {
        studio.update(app, |root, cx| {
            assert!(root.pending_route.is_some());
            root.resolve_discard(old, false, window, cx);
            assert!(!root.request_window_close(window, cx));
            let current = root.discard_dialog.unwrap();
            assert_ne!(current, old);
            for discard in [true, false] {
                root.resolve_discard(old, discard, window, cx);
                assert_eq!(root.discard_dialog, Some(current));
                assert!(root.close_review_open());
                assert!(root.pending_route.is_none());
                assert!(root.has_unsaved_form(cx));
            }
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    assert!(studio.read_with(cx, |root, app| {
        root.discard_dialog.is_none()
            && !root.close_review_open()
            && root.page == Workspace::Settings
            && root.has_unsaved_form(app)
    }));
    assert!(!temp.path().join("config.toml").exists());
}

#[cfg(debug_assertions)]
fn assert_retired_toast_stack_focus(
    cx: &mut gpui::VisualTestContext,
    studio: &Entity<StudioRoot>,
    notices: &Entity<Notices>,
    receipt: &str,
) -> Option<()> {
    // Kit exposes a focusable outer anchor stack as well as the two
    // receipt controls. Its focus handle is retired when the stack exits.
    let (message, dismiss) = notices.read_with(cx, |notices, _| {
        Some((
            notices.test_message_focus(NoticeSource::Schedule)?,
            notices.test_dismiss_focus(NoticeSource::Schedule)?,
        ))
    })?;
    let workspace = studio.read_with(cx, |root, _| root.focus.clone());
    let stack = (0..100).find_map(|_| {
        let focused = cx.update(|window, app| {
            window.focused(app).filter(|focus| {
                Notices::has_focus(window)
                    && focus != &message
                    && focus != &dismiss
                    && focus.contains(&message, window)
                    && focus.contains(&dismiss, window)
            })
        });
        if focused.is_none() {
            cx.simulate_keystrokes("tab");
            cx.run_until_parked();
        }
        focused
    });
    assert!(stack.is_some(), "Tab reaches the native receipt stack");
    let stack = stack?;
    assert!(cx.update(|window, _| {
        stack.is_focused(window)
            && stack.is_rendered(window)
            && Notices::has_focus(window)
            && stack != workspace
    }));
    assert!(!cx.simulate_close(), "dirty Close requires review");
    assert!(screen(cx).is_some_and(|tree| !tree.contains(receipt)));
    for _ in 0..3 {
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(400));
        cx.update(Window::simulate_next_frame);
        screen(cx)?;
    }
    assert!(cx.update(|window, _| !stack.is_rendered(window)));
    assert!(press_key(cx, "escape").is_some());
    assert!(screen(cx).is_some_and(|tree| tree.contains(receipt)));
    assert!(
        cx.update(|window, _| { workspace.is_rendered(window) && workspace.is_focused(window) }),
        "a retired outer stack must restore live Studio focus"
    );
    assert!(studio.read_with(cx, StudioRoot::has_unsaved_form));
    Some(())
}

#[cfg(debug_assertions)]
#[gpui::test]
fn dirty_close_restores_the_reprojected_notice_control_or_workspace(cx: &mut TestAppContext) {
    const RECEIPT: &str = "Synthetic schedule receipt";

    let temp = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(temp.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.update(|window, app| {
        let mut style = preferences::Style::current(app);
        style.reduce_motion = true;
        theme::update(app, style, window.appearance());
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Schedule);
    click(cx, "timer-0");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("47");
    assert!(studio.read_with(cx, StudioRoot::has_unsaved_form));
    let (settings, notices) = studio.read_with(cx, |root, _| {
        (root.settings.clone().unwrap(), root.notices.clone())
    });
    settings.update(cx, |_, cx| {
        cx.emit(NoticeEvent::Show(
            NoticeSource::Schedule,
            NoticeLevel::Success,
            RECEIPT.into(),
        ));
    });
    cx.run_until_parked();

    assert_retired_toast_stack_focus(cx, &studio, &notices, RECEIPT)
        .expect("verify focus after the exact native toast stack retires");

    for (dismiss, key, clear) in [
        (false, "escape", false),
        (true, "enter", false),
        (true, "escape", true),
    ] {
        let mounted_focus = |cx: &mut gpui::VisualTestContext| {
            notices.read_with(cx, |notices, _| {
                if dismiss {
                    notices.test_dismiss_focus(NoticeSource::Schedule)
                } else {
                    notices.test_message_focus(NoticeSource::Schedule)
                }
            })
        };
        let previous = mounted_focus(cx).expect("receipt control is mounted");
        for _ in 0..100 {
            if cx.update(|window, _| previous.is_focused(window)) {
                break;
            }
            cx.simulate_keystrokes("tab");
            cx.run_until_parked();
        }
        assert!(cx.update(|window, _| previous.is_focused(window)));
        assert!(!cx.simulate_close(), "dirty Close requires review");
        assert!(screen(cx).is_some_and(|tree| !tree.contains(RECEIPT)));
        if clear {
            settings.update(cx, |_, cx| {
                cx.emit(NoticeEvent::Clear(NoticeSource::Schedule));
            });
        }
        assert!(press_key(cx, key).is_some());
        cx.run_until_parked();
        assert!(studio.read_with(cx, |root, app| {
            !root.close_review_open()
                && root.page == Workspace::Settings
                && root.has_unsaved_form(app)
        }));
        let restored = if clear {
            assert!(mounted_focus(cx).is_none());
            studio.read_with(cx, |root, _| root.focus.clone())
        } else {
            mounted_focus(cx).expect("receipt is reprojected")
        };
        assert_ne!(
            previous, restored,
            "a new projection owns a new focus handle"
        );
        assert!(
            cx.update(|window, _| { restored.is_rendered(window) && restored.is_focused(window) }),
            "Keep editing must restore a live control, not the retired receipt handle"
        );
        assert!(!temp.path().join("config.toml").exists());
    }
}

fn press_key(cx: &mut gpui::VisualTestContext, key: &'static str) -> Option<()> {
    let keystroke = gpui::Keystroke::parse(key).ok()?;
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    Some(())
}

#[cfg(debug_assertions)]
fn assert_discard_modal(
    cx: &mut gpui::VisualTestContext,
    studio: &Entity<StudioRoot>,
    language: preferences::Language,
    closing: bool,
) -> Option<()> {
    let keep = language.translate("Keep editing");
    let discard = language.translate(if closing {
        "Discard changes and close"
    } else {
        "Discard changes"
    });
    crate::settle_dialog_motion(cx);
    let card = assert_discard_layout(cx, language, keep, discard)?;

    let assert_pending = |cx: &mut gpui::VisualTestContext| {
        studio.update(cx, |studio, app| {
            assert_eq!(studio.page, Workspace::Settings);
            assert_eq!(studio.close_review_open(), closing);
            assert_eq!(
                studio.pending_route,
                (!closing).then_some(StudioRoute::Workspace(Workspace::Dashboard))
            );
            assert!(studio.has_unsaved_form(app));
            assert!(!studio.launcher_open() && !studio.activity_open);
        });
    };
    let assert_focus = |cx: &mut gpui::VisualTestContext, expected: &str| -> Option<()> {
        let tree = screen(cx)?;
        let tree = serde_json::from_str::<serde_json::Value>(&tree).ok()?;
        let id = tree["gpui_focus"].as_str()?;
        assert_eq!(tree["nodes"][id]["aria"]["role"].as_str(), Some("Button"));
        assert_eq!(tree["nodes"][id]["aria"]["label"].as_str(), Some(expected));
        Some(())
    };
    assert_focus(cx, keep)?;
    for (keys, label) in [
        ("tab", discard),
        ("tab", keep),
        ("shift-tab", discard),
        ("shift-tab", keep),
    ] {
        cx.simulate_keystrokes(keys);
        assert_focus(cx, label)?;
    }

    // A held-only key press must not become a synthetic click on key release.
    cx.simulate_keystrokes("tab");
    for (key, is_held) in [("enter", true), ("space", true), ("ctrl-enter", false)] {
        let keystroke = gpui::Keystroke::parse(key).ok()?;
        cx.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
        assert_pending(cx);
        assert_focus(cx, discard)?;
    }
    cx.simulate_keystrokes("shift-tab");
    assert_focus(cx, keep)?;

    // A press inside the card is not a backdrop dismissal.
    cx.simulate_click(
        card.origin + gpui::point(px(24.), px(24.)),
        gpui::Modifiers::none(),
    );
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "alt-4 cmd-k ctrl-j cmd-r cmd-s"
    } else {
        "alt-4 ctrl-k ctrl-j ctrl-r ctrl-s"
    });
    assert!(screen(cx).is_some_and(|tree| tree.contains(keep) && tree.contains(discard)));
    assert_pending(cx);
    assert_focus(cx, keep)?;
    Some(())
}

#[cfg(debug_assertions)]
fn assert_discard_layout(
    cx: &mut gpui::VisualTestContext,
    language: preferences::Language,
    keep: &str,
    discard: &str,
) -> Option<gpui::Bounds<Pixels>> {
    let tree = screen(cx)?;
    let frame = cx.debug_bounds("studio-frame")?;
    let card = cx.debug_bounds("dialog-0")?;
    let content = cx.debug_bounds("discard-confirmation-content")?;
    let delta = card.center() - frame.center();
    assert!(
        f32::from(delta.x).abs() <= 1. && f32::from(delta.y).abs() <= 1.,
        "native dialog surface is not centered: {card:?} in {frame:?}"
    );
    assert!(cx.debug_bounds("dialog-layer").is_some());
    assert!(cx.debug_bounds("studio-rail").is_some());
    assert!(cx.debug_bounds("studio-toolbar").is_some());
    assert!(cx.debug_bounds("studio-active-pane").is_some());
    assert!(frame.contains(&card.origin) && frame.contains(&card.bottom_right()));
    assert!(card.contains(&content.origin) && card.contains(&content.bottom_right()));
    let expected_title_offset = cx.update(|window, _| window.rem_size() * 0.875);
    assert!((content.size.width - px(506.)).abs() <= px(1.));
    assert!((content.center().x - card.center().x).abs() <= px(2.));
    assert!((content.center().y - card.center().y - expected_title_offset).abs() <= px(2.));
    for id in ["keep-editing", "discard"] {
        let button = cx.debug_bounds(id)?;
        // GPUI's measured footprint includes the focus ring, which can
        // extend outside the inner group but must stay in the actual card.
        assert!(card.contains(&button.origin) && card.contains(&button.bottom_right()));
    }
    assert!(tree.contains(language.translate("Discard unsaved changes?")));
    assert!(tree.contains(language.translate("Settings")));
    let tree = serde_json::from_str::<serde_json::Value>(&tree).ok()?;
    let nodes = tree["nodes"].as_object()?;
    assert!(nodes.values().any(|node| {
        node["aria"]["role"] == "Dialog"
            && node["aria"]["label"] == language.translate("Discard unsaved changes?")
    }));
    assert!(nodes.values().any(|node| {
        node["aria"]["role"] == "Group"
            && node["aria"]["label"]
                == language.translate("Your edits in this work area have not been saved.")
    }));
    for expected in [keep, discard] {
        assert!(nodes.values().any(|node| {
            node["aria"]["role"] == "Button" && node["aria"]["label"].as_str() == Some(expected)
        }));
    }

    Some(card)
}

#[cfg(all(windows, debug_assertions))]
#[gpui::test]
fn window_caption_buttons_advertise_invoke(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(temp.path());
    let (_, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_accessibility_activation();
    for button in ["Minimize", "Close"] {
        assert_eq!(
            supports_a11y_action(cx, tr(button), "Click"),
            Some(true),
            "{button}"
        );
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
fn window_close_defaults_to_keep_editing_and_discards_only_after_confirmation(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(temp.path());
    cx.update(|cx| {
        let mut style = preferences::Style::current(cx);
        style.language = preferences::Language::En;
        cx.set_global(style);
    });
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    assert!(cx.simulate_close(), "a clean window permits closing");

    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Schedule);
    click(cx, "timer-0");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("47");
    assert!(studio.read_with(cx, StudioRoot::has_unsaved_form));
    let timer = cx.update(|window, cx| window.focused(cx).unwrap());

    // Simulate the successful hide-to-tray branch without a native tray.
    cx.update(|window, cx| StudioRoot::install_close_guard(&studio, window, cx, |_| true));
    assert!(!cx.simulate_close());
    assert!(studio.read_with(cx, |root, cx| {
        root.has_unsaved_form(cx) && !root.close_review_open()
    }));
    cx.update(|window, cx| StudioRoot::install_close_guard(&studio, window, cx, |_| false));

    assert!(!cx.simulate_close());
    assert!(
        !cx.simulate_close(),
        "a repeated Close cannot confirm discard"
    );
    assert!(screen(cx).is_some_and(|tree| tree.contains("Discard changes and close")));
    cx.update(|window, cx| {
        let root = studio.read(cx);
        assert!(root.close_review_open());
        assert!(root.discard_keep_focus.is_focused(window));
    });
    assert!(press_key(cx, "enter").is_some());
    cx.update(|window, cx| {
        let root = studio.read(cx);
        assert!(!root.close_review_open() && root.has_unsaved_form(cx));
        assert!(timer.is_focused(window));
    });
    assert!(screen(cx).is_some_and(|tree| contains_watch_timer_value(&tree, "47")));

    let window = cx.update(|window, _| window.window_handle());
    assert!(!cx.simulate_close());
    cx.run_until_parked();
    cx.simulate_keystrokes("tab");
    let held = gpui::Keystroke::parse("space").unwrap();
    cx.simulate_event(KeyDownEvent {
        keystroke: held.clone(),
        is_held: true,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke: held });
    assert!(
        cx.windows().contains(&window),
        "releasing a held-only key must not confirm discard"
    );
    assert!(studio.read_with(cx, |root, cx| {
        root.close_review_open() && root.has_unsaved_form(cx)
    }));
    assert!(press_key(cx, "enter").is_some());
    assert!(!cx.windows().contains(&window), "explicit discard closes");
    assert!(!temp.path().join("config.toml").exists());
}
