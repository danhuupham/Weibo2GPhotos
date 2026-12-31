#[gpui::test]
fn photos_fullscreen_preserves_the_gallery_and_restores_studio_chrome(cx: &mut TestAppContext) {
    let _locale = locale::lock_component_locale_for_test();
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("state.sqlite3");
    seed_cleanup_pages(&path, 239).unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE photos SET last_error = 'synthetic fixture', note_fold = 'synthetic fixture'",
            [],
        )
        .unwrap();
    let version = w2g_db::db_version_token(&path);
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        home.path().to_path_buf(),
        home.path().join("config.toml"),
        path.clone(),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    cx.update(|app| {
        let mut style = Style::default();
        style.reduce_motion = true;
        style.language = Language::En;
        app.set_global(style);
    });
    let (kit, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = kit
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .unwrap();
    let normal = size(px(960.), px(560.));
    cx.simulate_scale_factor_change(1.5);
    cx.simulate_resize(normal);
    studio.update_in(cx, |studio, window, cx| {
        studio.navigate(StudioRoute::PhotosStatus("uploaded".into()), window, cx);
    });
    settle_gallery_layout(cx);
    let pane = studio.read_with(cx, |studio, _| studio.photos.clone().unwrap());
    pane.update_in(cx, |pane, window, cx| {
        pane.note
            .update(cx, |input, cx| input.set_value("fixture", window, cx));
        pane.focus_search_for_test(window, cx);
    });
    cx.simulate_keystrokes("enter");
    settle_gallery_layout(cx);
    let selection = pane.update(cx, |pane, cx| {
        assert_eq!(pane.filters.status, "uploaded");
        assert_eq!(pane.filters.note, "fixture");
        let key = photo_key(&pane.page_items()[0]);
        pane.selection.selected.insert(key, "uploaded".into());
        cx.notify();
        pane.selection.selected.clone()
    });
    pane.update_in(cx, |pane, window, cx| pane.focus.focus(window, cx));
    for _ in 0..32 {
        cx.simulate_keystrokes("pagedown");
        settle_gallery_layout(cx);
        if pane.read_with(cx, |pane, _| pane.page.as_ref().unwrap().page >= 4) {
            break;
        }
    }
    // A real wheel input ensures the first visible item is partially clipped.
    let gallery = cx.debug_bounds("photos-gallery").unwrap();
    cx.simulate_event(gpui::ScrollEvent {
        position: gallery.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-37.))),
        ..Default::default()
    });
    settle_gallery_layout(cx);
    let before = pane.read_with(cx, |pane, _| {
        assert!(pane.page.as_ref().unwrap().page >= 4);
        viewport_sample(pane, None).unwrap()
    });
    assert!(before.1 < 0.);
    let normal_gallery = cx.debug_bounds("photos-gallery").unwrap();
    let check_anchor = |cx: &mut VisualTestContext| {
        pane.read_with(cx, |pane, app| {
            let after = viewport_sample(pane, Some(&before.0)).unwrap();
            assert_eq!(after.0, before.0);
            assert!(
                (after.1 - before.1).abs() < 0.025,
                "{before:?} -> {after:?}"
            );
            assert_eq!(pane.filters.status, "uploaded");
            assert_eq!(pane.filters.note, "fixture");
            assert_eq!(pane.note.read(app).value().as_ref(), "fixture");
            assert_eq!(pane.selection.selected, selection);
            assert!(!pane.loading);
        });
    };
    cx.simulate_accessibility_activation();
    let assert_action_label = |cx: &mut VisualTestContext, label: &str| {
        cx.update(|window, app| {
            window.draw(app).clear(app);
            let tree: serde_json::Value =
                serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
            assert!(
                tree["nodes"]
                    .as_object()
                    .unwrap()
                    .values()
                    .any(|node| node["aria"]["role"] == "Button" && node["aria"]["label"] == label)
            );
        });
    };
    let fullscreen = |cx: &mut VisualTestContext| cx.update(|window, _| window.is_fullscreen());
    let check_chrome = |cx: &mut VisualTestContext, hidden: bool| {
        assert_eq!(fullscreen(cx), hidden);
        for selector in ["studio-rail", "studio-toolbar", "studio-status-bar"] {
            assert_eq!(cx.debug_bounds(selector).is_none(), hidden, "{selector}");
        }
    };
    // F11 goes through the real Photos key handler and the platform fullscreen API.
    cx.simulate_keystrokes("f11");
    settle_gallery_layout(cx);
    check_chrome(cx, true);
    assert_action_label(cx, "Exit fullscreen");
    // The TestWindow toggles fullscreen but does not resize like a native display.
    cx.simulate_resize(size(px(1600.), px(900.)));
    settle_gallery_layout(cx);
    let wide_gallery = cx.debug_bounds("photos-gallery").unwrap();
    assert!(wide_gallery.size.width > normal_gallery.size.width);
    assert!(wide_gallery.size.height > normal_gallery.size.height);
    check_anchor(cx);
    assert!(cx.debug_bounds("photos-note-search").is_some());
    assert!(cx.debug_bounds("photos-back-to-top").is_some());
    assert!(cx.debug_bounds("photos-selection-bar").is_some());

    // The pointer exit control leaves the selection and query intact.
    click_cleanup_control(cx, "photos-fullscreen").unwrap();
    settle_gallery_layout(cx);
    cx.simulate_resize(normal);
    settle_gallery_layout(cx);
    check_chrome(cx, false);
    assert_eq!(cx.debug_bounds("photos-gallery"), Some(normal_gallery));
    check_anchor(cx);

    click_cleanup_control(cx, "photos-fullscreen").unwrap();
    settle_gallery_layout(cx);
    check_chrome(cx, true);
    // A modal retains Escape and must not let the fullscreen shortcut fire underneath it.
    pane.update_in(cx, |pane, window, cx| {
        pane.open_photo(before.0.0.clone(), before.0.1.clone(), window, cx);
    });
    settle_gallery_layout(cx);
    assert!(pane.read_with(cx, |pane, _| pane.loupe_is_open()));
    cx.simulate_keystrokes("f11");
    settle_gallery_layout(cx);
    assert!(fullscreen(cx));
    cx.simulate_keystrokes("escape");
    settle_gallery_layout(cx);
    assert!(!pane.read_with(cx, |pane, _| pane.loupe_is_open()));
    assert!(fullscreen(cx));
    // Escape retains its existing Clear selection action first; another Escape exits.
    cx.simulate_keystrokes("escape");
    settle_gallery_layout(cx);
    assert!(pane.read_with(cx, |pane, _| pane.selection.selected.is_empty()));
    assert!(fullscreen(cx));
    cx.simulate_keystrokes("escape");
    settle_gallery_layout(cx);
    check_chrome(cx, false);

    // A route shortcut automatically returns the native window and normal chrome.
    cx.simulate_keystrokes("f11");
    settle_gallery_layout(cx);
    check_chrome(cx, true);
    cx.simulate_keystrokes("alt-1");
    settle_gallery_layout(cx);
    check_chrome(cx, false);
    assert!(cx.debug_bounds("photos-gallery").is_none());
    cx.simulate_keystrokes("alt-2");
    settle_gallery_layout(cx);
    check_chrome(cx, false);
    assert_eq!(
        pane.read_with(cx, |pane, _| pane.filters.note.clone()),
        "fixture"
    );
    // A held click belongs to the rendered workspace/target, not a replacement route.
    let opener = cx.debug_bounds("photos-fullscreen").unwrap().center();
    cx.simulate_mouse_down(opener, gpui::MouseButton::Left, gpui::Modifiers::none());
    studio.update_in(cx, |studio, window, cx| {
        studio.navigate(StudioRoute::Workspace(Workspace::Dashboard), window, cx);
        studio.navigate(StudioRoute::Workspace(Workspace::Photos), window, cx);
    });
    cx.simulate_mouse_up(opener, gpui::MouseButton::Left, gpui::Modifiers::none());
    settle_gallery_layout(cx);
    assert!(!fullscreen(cx));

    // A new click in the replacement route still works normally. Pending
    // presses also belong to the old target if F11 changes it before release.
    click_cleanup_control(cx, "photos-fullscreen").unwrap();
    settle_gallery_layout(cx);
    check_chrome(cx, true);
    let exit = cx.debug_bounds("photos-fullscreen").unwrap().center();
    cx.simulate_mouse_down(exit, gpui::MouseButton::Left, gpui::Modifiers::none());
    cx.simulate_keystrokes("f11");
    settle_gallery_layout(cx);
    check_chrome(cx, false);
    let enter = cx.debug_bounds("photos-fullscreen").unwrap().center();
    cx.simulate_mouse_move(enter, gpui::MouseButton::Left, gpui::Modifiers::none());
    cx.simulate_mouse_up(enter, gpui::MouseButton::Left, gpui::Modifiers::none());
    settle_gallery_layout(cx);
    check_chrome(cx, false);

    // A changing element identity must not drop focus needed by the real Kit
    // button's Enter activation. Its dedicated focus handle stays rendered.
    let action_focus = pane.update_in(cx, focus_fullscreen_control);
    for expected in [true, false] {
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        settle_gallery_layout(cx);
        check_chrome(cx, expected);
        assert!(cx.update(|window, _| action_focus.is_focused(window)));
    }

    // Discoverable localized labels and focus retention from the search input.
    studio.update_in(cx, |studio, window, cx| {
        let mut style = Style::current(cx);
        style.language = Language::Vi;
        studio.change_style(style, window, cx);
    });
    settle_gallery_layout(cx);
    assert_action_label(cx, "Toàn màn hình");
    pane.update_in(cx, |pane, window, cx| {
        pane.focus_search_for_test(window, cx)
    });
    let search_focus = cx.update(|window, app| window.focused(app).unwrap());
    cx.simulate_keystrokes("f11");
    settle_gallery_layout(cx);
    check_chrome(cx, true);
    assert_action_label(cx, "Thoát toàn màn hình");
    assert!(cx.update(|window, _| search_focus.is_focused(window)));
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("f11").unwrap(),
        is_held: true,
        prefer_character_input: false,
    });
    settle_gallery_layout(cx);
    assert!(fullscreen(cx));
    cx.simulate_keystrokes("f11");
    settle_gallery_layout(cx);
    check_chrome(cx, false);
    // Simulate a platform that has not acknowledged exiting. Normal controls
    // remain available; the user can explicitly quit via the real runtime.
    cx.simulate_keystrokes("f11");
    settle_gallery_layout(cx);
    check_chrome(cx, true);
    pane.update_in(cx, hold_fullscreen_exit);
    settle_gallery_layout(cx);
    assert!(fullscreen(cx));
    assert!(cx.debug_bounds("studio-rail").is_some());
    assert!(cx.debug_bounds("studio-quit-fullscreen-recovery").is_none());
    cx.background_executor
        .advance_clock(std::time::Duration::from_secs(3));
    settle_gallery_layout(cx);
    cx.simulate_keystrokes("alt-1");
    settle_gallery_layout(cx);
    assert!(fullscreen(cx), "no late ack, no second toggle");
    assert!(cx.debug_bounds("studio-toolbar").is_some());
    assert!(cx.debug_bounds("studio-rail").is_some());
    assert_action_label(cx, "Thoát Studio");
    assert!(!studio.read_with(cx, |studio, _| studio.runtime.quit_requested()));
    click_cleanup_control(cx, "studio-quit-fullscreen-recovery").unwrap();
    settle_gallery_layout(cx);
    assert!(studio.read_with(cx, |studio, _| studio.runtime.quit_requested()));
    assert_eq!(w2g_db::db_version_token(&path), version);
}
