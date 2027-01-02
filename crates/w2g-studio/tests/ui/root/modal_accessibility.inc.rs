#[cfg(debug_assertions)]
fn supports_a11y_action(
    cx: &mut gpui::VisualTestContext,
    label: &str,
    action: &str,
) -> Option<bool> {
    let raw = screen(cx)?;
    let tree: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let found = tree["nodes"].as_object()?.values().any(|node| {
        node["aria"]["label"].as_str() == Some(label)
            && node["aria"]["on_action"]
                .as_array()
                .is_some_and(|actions| actions.iter().any(|item| item.as_str() == Some(action)))
    });
    Some(found)
}

#[cfg(debug_assertions)]
fn window_set_value_labels(cx: &mut gpui::VisualTestContext) -> Option<Vec<String>> {
    let raw = screen(cx)?;
    let tree: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let labels = tree["nodes"]
        .as_object()?
        .values()
        .filter(|node| {
            node["aria"]["on_action"]
                .as_array()
                .is_some_and(|actions| actions.iter().any(|item| item.as_str() == Some("SetValue")))
        })
        .map(|node| {
            node["aria"]["label"]
                .as_str()
                .unwrap_or("<unlabeled>")
                .to_owned()
        })
        .collect();
    Some(labels)
}

#[cfg(debug_assertions)]
fn active_settings_sidebar_item_bounds(
    cx: &mut gpui::VisualTestContext,
) -> Option<gpui::Bounds<gpui::ScaledPixels>> {
    let viewport = cx.debug_bounds("settings-form-viewport")?;
    cx.update(|window, app| {
        let scale = window.scale_factor();
        let accent = app.theme().sidebar_accent;
        let min_x = viewport.left().scale(scale);
        let max_x = (viewport.left() + px(360.)).scale(scale);
        let min_y = viewport.top().scale(scale);
        let max_y = viewport.bottom().scale(scale);
        window
            .painted_quads()
            .into_iter()
            .find(|quad| {
                quad.background.as_solid() == Some(accent)
                    && quad.bounds.origin.x >= min_x
                    && quad.bounds.origin.x <= max_x
                    && quad.bounds.origin.y >= min_y
                    && quad.bounds.origin.y <= max_y
                    && quad.bounds.size.height > gpui::ScaledPixels(10.)
            })
            .map(|quad| quad.bounds)
    })
}

#[cfg(all(debug_assertions, target_os = "macos"))]
const UNDO_KEY: &str = "cmd-z";
#[cfg(all(debug_assertions, not(target_os = "macos")))]
const UNDO_KEY: &str = "ctrl-z";
#[cfg(all(debug_assertions, target_os = "macos"))]
const REDO_KEY: &str = "cmd-shift-z";
#[cfg(all(debug_assertions, not(target_os = "macos")))]
const REDO_KEY: &str = "ctrl-y";
#[cfg(all(debug_assertions, target_os = "macos"))]
const SELECT_ALL_KEY: &str = "cmd-a";
#[cfg(all(debug_assertions, not(target_os = "macos")))]
const SELECT_ALL_KEY: &str = "ctrl-a";
#[cfg(all(debug_assertions, target_os = "macos"))]
const LAUNCHER_KEY: &str = "cmd-k";
#[cfg(all(debug_assertions, not(target_os = "macos")))]
const LAUNCHER_KEY: &str = "ctrl-k";

#[cfg(debug_assertions)]
#[gpui::test]
fn background_draft_inputs_preserve_undo_and_suppress_a11y_behind_modals(cx: &mut TestAppContext) {
    let _locale = locale::lock_component_locale_for_test();
    let temp = tempfile::tempdir().expect("isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    runtime
        .upsert_album_sync(w2g_desktop::types::AlbumUpsertReq {
            original_name: None,
            name: "Stable Album".to_owned(),
            han: None,
            uids: vec!["123456".to_owned()],
            overrides: w2g_core::config_profiles::AlbumOverrides::default(),
        })
        .expect("seed album");
    cx.update(|app| {
        let mut style = preferences::Style::default();
        style.language = preferences::Language::En;
        app.set_global(style);
    });
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).expect("StudioRoot"));
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();

    // 1. Type an edit into Albums -> Profile and select its trailing characters.
    cx.simulate_keystrokes("3");
    cx.run_until_parked();
    click(cx, "album-stage-1");
    let album_name = studio
        .read_with(cx, |root, _| root.albums.clone())
        .expect("AlbumsPane")
        .read_with(cx, |pane, _| pane.test_name_input());
    cx.update(|window, app| {
        album_name.update(app, |input, cx| input.focus(window, cx));
    });
    cx.simulate_keystrokes("end");
    cx.simulate_input(" Edited");
    cx.simulate_keystrokes("shift-left shift-left shift-left");
    cx.run_until_parked();
    assert_eq!(
        album_name.read_with(cx, |input, _| input.value().to_string()),
        "Stable Album Edited"
    );
    assert!(studio.read_with(cx, StudioRoot::has_unsaved_form));
    assert_eq!(
        supports_a11y_action(cx, "Album name", "SetValue"),
        Some(true),
        "Album name exposes SetValue before modal opens"
    );

    // Windows and macOS render the edit menu outside the GPUI accessibility tree.
    let input_focus = cx.update(|window, app| window.focused(app).unwrap());
    let edit_menu = gpui::Keystroke::parse("shift-f10").unwrap();
    assert!(cx.update(|window, app| window.dispatch_keystroke(edit_menu, app)));
    cx.run_until_parked();
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    cx.simulate_keystrokes("escape");
    assert!(cx.update(|window, _| input_focus.is_focused(window)));

    // 2. Discard suppresses background a11y nodes/actions without shifting shell or clearing history.
    let baseline = (
        cx.debug_bounds("studio-rail"),
        cx.debug_bounds("studio-toolbar"),
        cx.debug_bounds("studio-workspace"),
    );
    assert!(!cx.simulate_close());
    cx.run_until_parked();
    assert!(studio.read_with(cx, |root, _| root.discard_dialog.is_some()));
    assert_eq!(
        (
            cx.debug_bounds("studio-rail"),
            cx.debug_bounds("studio-toolbar"),
            cx.debug_bounds("studio-workspace"),
        ),
        baseline
    );
    assert_eq!(window_set_value_labels(cx), Some(Vec::<String>::new()));
    assert_eq!(supports_a11y_action(cx, "Album name", "Focus"), Some(false));
    cx.simulate_input(" IGNORED");
    cx.run_until_parked();
    let val = |cx: &mut gpui::VisualTestContext| {
        album_name.read_with(cx, |input, _| input.value().to_string())
    };
    assert_eq!(val(cx), "Stable Album Edited");

    // 3. Keep editing restores focus, selection, Undo, and Redo intact.
    click(cx, "keep-editing");
    assert!(studio.read_with(cx, |root, _| root.discard_dialog.is_none()));
    assert_eq!(
        supports_a11y_action(cx, "Album name", "SetValue"),
        Some(true)
    );
    cx.simulate_keystrokes("backspace");
    cx.run_until_parked();
    assert_eq!(val(cx), "Stable Album Edi");
    cx.simulate_keystrokes(UNDO_KEY);
    cx.run_until_parked();
    assert_eq!(val(cx), "Stable Album Edited");
    cx.simulate_keystrokes(UNDO_KEY);
    cx.run_until_parked();
    assert_eq!(val(cx), "Stable Album");
    cx.simulate_keystrokes(REDO_KEY);
    cx.run_until_parked();
    assert_eq!(val(cx), "Stable Album Edited");

    // 4. Activity and Quick Launcher also suppress background SetValue and preserve Undo.
    cx.simulate_keystrokes("ctrl-j");
    cx.run_until_parked();
    assert!(studio.read_with(cx, |root, _| root.activity_open));
    assert_eq!(window_set_value_labels(cx), Some(Vec::<String>::new()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.simulate_keystrokes(LAUNCHER_KEY);
    cx.run_until_parked();
    assert!(studio.read_with(cx, |root, _| root.launcher_open()));
    assert_eq!(
        supports_a11y_action(cx, "Album name", "SetValue"),
        Some(false)
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.simulate_keystrokes(UNDO_KEY);
    cx.run_until_parked();
    assert_eq!(val(cx), "Stable Album");
}

#[cfg(debug_assertions)]
#[gpui::test]
fn settings_schedule_draft_preserves_undo_and_suppresses_a11y_behind_discard(
    cx: &mut TestAppContext,
) {
    let _locale = locale::lock_component_locale_for_test();
    let temp = tempfile::tempdir().expect("isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    cx.update(|app| {
        let mut style = preferences::Style::default();
        style.language = preferences::Language::En;
        app.set_global(style);
    });
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).expect("StudioRoot"));
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();

    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Schedule);
    let watch_minutes = studio
        .read_with(cx, |root, _| root.settings.clone())
        .expect("SettingsPane")
        .read_with(cx, |pane, _| {
            pane.timers[w2g_studio_settings::TimerField::WatchMinutes as usize].clone()
        });
    let original = watch_minutes.read_with(cx, |input, _| input.value().to_string());
    let sidebar_item =
        active_settings_sidebar_item_bounds(cx).expect("active Settings sidebar item quad");
    let timer_bounds = cx.debug_bounds("timer-0").expect("timer-0 bounds");
    click(cx, "timer-0");
    cx.simulate_keystrokes(SELECT_ALL_KEY);
    let paste = if cfg!(target_os = "macos") { "cmd-v" } else { "ctrl-v" };
    cx.update(|_, app| {
        app.write_to_clipboard(gpui::ClipboardItem::new_string("61".into()));
    });
    cx.simulate_keystrokes(paste);
    cx.run_until_parked();
    assert_eq!(
        watch_minutes.read_with(cx, |input, _| input.value().to_string()),
        original,
        "the practical Watch maximum rejects an out-of-range paste atomically"
    );
    cx.simulate_keystrokes(SELECT_ALL_KEY);
    // Replacing a selection and then typing the remaining digits creates two
    // GPUI undo transactions. A real paste is one logical edit.
    cx.update(|_, app| {
        app.write_to_clipboard(gpui::ClipboardItem::new_string("47".into()));
    });
    cx.simulate_keystrokes(paste);
    cx.run_until_parked();
    assert_ne!(original, "47");
    assert_eq!(
        watch_minutes.read_with(cx, |input, _| input.value()),
        "47"
    );
    assert_eq!(
        supports_a11y_action(cx, "Live Feed Watch interval in minutes", "SetValue"),
        Some(true)
    );

    assert!(!cx.simulate_close());
    cx.run_until_parked();
    assert!(studio.read_with(cx, |root, _| root.discard_dialog.is_some()));
    assert_eq!(
        window_set_value_labels(cx),
        Some(Vec::<String>::new()),
        "neither Settings timers nor Settings search may expose SetValue behind Discard"
    );
    let modal_sidebar_item = active_settings_sidebar_item_bounds(cx)
        .expect("active Settings sidebar item quad behind Discard");
    assert_eq!(
        modal_sidebar_item, sidebar_item,
        "Settings sidebar item shifted behind Discard"
    );
    assert_eq!(
        cx.debug_bounds("timer-0"),
        Some(timer_bounds),
        "timer-0 mirror shifted behind Discard"
    );
    let viewport = cx
        .debug_bounds("settings-form-viewport")
        .expect("settings-form-viewport");
    let sidebar_overflow = cx.update(|window, app| {
        let scale = window.scale_factor();
        let sidebar_bg = app.theme().sidebar;
        let min_x = viewport.left().scale(scale);
        let max_x = (viewport.left() + px(360.)).scale(scale);
        let max_y = (viewport.bottom() + px(1.)).scale(scale);
        window.painted_quads().into_iter().any(|quad| {
            quad.background.as_solid() == Some(sidebar_bg)
                && quad.bounds.origin.x >= min_x
                && quad.bounds.origin.x < max_x
                && quad.bounds.bottom() > max_y
        })
    });
    assert!(
        !sidebar_overflow,
        "Settings sidebar must not overflow below settings-form-viewport while Discard is open"
    );

    click(cx, "keep-editing");
    assert!(studio.read_with(cx, |root, _| root.discard_dialog.is_none()));
    assert_eq!(
        supports_a11y_action(cx, "Live Feed Watch interval in minutes", "SetValue"),
        Some(true),
        "Keep editing restores SetValue on Live Feed Watch interval in minutes"
    );
    assert_eq!(
        watch_minutes.read_with(cx, |input, _| input.value()),
        "47"
    );
    cx.simulate_keystrokes(UNDO_KEY);
    cx.run_until_parked();
    assert_eq!(
        watch_minutes.read_with(cx, |input, _| input.value().to_string()),
        original,
        "Undo on Live Feed Watch interval in minutes must survive Discard -> Keep editing"
    );
}

#[cfg(debug_assertions)]
#[gpui::test]
fn settings_search_and_pickers_suppress_a11y_and_preserve_state_behind_modals(
    cx: &mut TestAppContext,
) {
    let _locale = locale::lock_component_locale_for_test();
    let temp = tempfile::tempdir().expect("isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    cx.update(|app| {
        let mut style = preferences::Style::default();
        style.language = preferences::Language::En;
        app.set_global(style);
    });
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).expect("StudioRoot"));
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();

    // 1. Populate Settings search with two undo steps and an active selection.
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Appearance);
    let settings_state = studio
        .read_with(cx, |root, _| root.settings.clone())
        .expect("SettingsPane")
        .read_with(cx, |pane, _| pane.test_settings_state());
    let search_focus = settings_state.read_with(cx, gpui::Focusable::focus_handle);
    cx.update(|window, app| search_focus.focus(window, app));
    cx.simulate_input("th");
    cx.simulate_input("x");
    cx.simulate_keystrokes("backspace");
    cx.simulate_input("eme");
    cx.simulate_keystrokes("shift-left shift-left shift-left");
    cx.run_until_parked();
    assert_eq!(
        settings_state.read_with(cx, |state, app| state.query(app).to_string()),
        "theme"
    );
    assert!(
        window_set_value_labels(cx).is_some_and(|labels| !labels.is_empty()),
        "Settings search exposes SetValue before modal opens"
    );
    assert_eq!(
        supports_a11y_action(cx, "Color scheme", "Expand"),
        Some(true)
    );

    // 2. Opening Activity suppresses Settings search SetValue/Focus and Appearance pickers.
    cx.simulate_keystrokes("ctrl-j");
    cx.run_until_parked();
    assert!(studio.read_with(cx, |root, _| root.activity_open));
    assert_eq!(
        window_set_value_labels(cx),
        Some(Vec::<String>::new()),
        "Settings search must expose no SetValue while Activity is open"
    );
    for picker in ["Color scheme", "Light theme", "Dark theme"] {
        for action in ["Expand", "Collapse", "Click"] {
            assert_eq!(
                supports_a11y_action(cx, picker, action),
                Some(false),
                "{picker} must not expose {action} while Activity is open"
            );
        }
    }

    // 3. Escape closes Activity and restores Settings search text, selection, and Undo intact.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(studio.read_with(cx, |root, _| !root.activity_open));
    assert_eq!(
        settings_state.read_with(cx, |state, app| state.query(app).to_string()),
        "theme"
    );
    cx.simulate_keystrokes("backspace");
    cx.run_until_parked();
    assert_eq!(
        settings_state.read_with(cx, |state, app| state.query(app).to_string()),
        "th",
        "Settings search selection must survive Activity overlay"
    );
    cx.simulate_keystrokes(UNDO_KEY);
    cx.run_until_parked();
    assert_eq!(
        settings_state.read_with(cx, |state, app| state.query(app).to_string()),
        "theme"
    );
    cx.simulate_keystrokes(UNDO_KEY);
    cx.run_until_parked();
    assert_eq!(
        settings_state.read_with(cx, |state, app| state.query(app).to_string()),
        "th",
        "Settings search pre-modal Undo history must survive Activity overlay"
    );

    // 4. Sync plan dialog suppresses background controls on open and restores them on Escape.
    let owner = studio.downgrade();
    cx.update(|window, app| {
        assert!(sync_plan::open(
            studio.read(app).runtime.clone(),
            None,
            move |cx| {
                let _ = owner.update(cx, |root, cx| root.invalidate_workspace_actions(cx));
            },
            window,
            app,
        ));
        studio.update(app, |root, cx| root.invalidate_workspace_actions(cx));
    });
    cx.run_until_parked();
    assert_eq!(window_set_value_labels(cx), Some(Vec::<String>::new()));
    assert_eq!(
        supports_a11y_action(cx, "Color scheme", "Expand"),
        Some(false)
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(
        supports_a11y_action(cx, "Color scheme", "Expand"),
        Some(true)
    );
}

#[cfg(debug_assertions)]
fn drag_settings_no_results_divider(
    cx: &mut gpui::VisualTestContext,
    target_width: Pixels,
) -> Option<(Pixels, Pixels)> {
    let viewport = cx.debug_bounds("settings-form-viewport")?;
    let boundary = cx.debug_bounds("settings-no-results")?.left();
    let drag_y = viewport.top() + px(120.);
    let target_x = viewport.left() + target_width;
    cx.simulate_mouse_down(
        gpui::point(boundary - px(1.), drag_y),
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    cx.simulate_mouse_move(
        gpui::point(boundary + px(8.), drag_y),
        Some(gpui::MouseButton::Left),
        gpui::Modifiers::none(),
    );
    cx.simulate_mouse_move(
        gpui::point(target_x, drag_y),
        Some(gpui::MouseButton::Left),
        gpui::Modifiers::none(),
    );
    cx.simulate_mouse_up(
        gpui::point(target_x, drag_y),
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    cx.run_until_parked();
    let after = cx.debug_bounds("settings-no-results")?.left();
    Some((after, after - viewport.left()))
}

#[cfg(debug_assertions)]
#[gpui::test]
fn settings_no_results_sidebar_resize_keeps_search_mirror_aligned_behind_modals(
    cx: &mut TestAppContext,
) {
    let _locale = locale::lock_component_locale_for_test();
    let temp = tempfile::tempdir().expect("isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    cx.update(|app| {
        let mut style = preferences::Style::default();
        style.language = preferences::Language::En;
        app.set_global(style);
    });
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).expect("StudioRoot"));
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();

    // Enter Settings and search nonsense so zero pages match.
    cx.simulate_keystrokes("6");
    cx.run_until_parked();
    let settings_state = studio
        .read_with(cx, |root, _| root.settings.clone())
        .expect("SettingsPane")
        .read_with(cx, |pane, _| pane.test_settings_state());
    let search_focus = settings_state.read_with(cx, gpui::Focusable::focus_handle);
    cx.update(|window, app| search_focus.focus(window, app));
    cx.simulate_input("zzzz-no-match");
    cx.run_until_parked();
    let viewport = cx
        .debug_bounds("settings-form-viewport")
        .expect("settings-form-viewport");
    let initial_width = cx
        .debug_bounds("settings-no-results")
        .expect("no-results state")
        .left()
        - viewport.left();
    assert!(
        (initial_width - px(250.)).abs() <= px(2.),
        "expected ~250px default sidebar, got {initial_width:?}"
    );

    // 1. Drag divider narrower in no-results, then open Activity.
    let (narrow_edge, narrow_width) =
        drag_settings_no_results_divider(cx, px(180.)).expect("narrow drag");
    assert!(
        narrow_width < initial_width - px(40.),
        "divider must move narrower: initial={initial_width:?}, after={narrow_width:?}"
    );
    cx.simulate_keystrokes("ctrl-j");
    cx.run_until_parked();
    assert!(studio.read_with(cx, |root, _| root.activity_open));
    assert_eq!(window_set_value_labels(cx), Some(Vec::<String>::new()));
    let mirror = cx
        .debug_bounds("settings-search-mirror")
        .expect("mirror behind Activity");
    assert_eq!(mirror.left(), viewport.left());
    assert!(
        (mirror.right() - narrow_edge).abs() <= px(0.5),
        "mirror right {:?} must match narrower sidebar edge {:?}",
        mirror.right(),
        narrow_edge
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // 2. Drag divider wider in no-results, then open Quick Launcher.
    let (wide_edge, wide_width) =
        drag_settings_no_results_divider(cx, px(330.)).expect("wide drag");
    assert!(
        wide_width > initial_width + px(40.),
        "divider must move wider: initial={initial_width:?}, after={wide_width:?}"
    );
    cx.simulate_keystrokes(LAUNCHER_KEY);
    cx.run_until_parked();
    assert!(studio.read_with(cx, |root, _| root.launcher_open()));
    let mirror = cx
        .debug_bounds("settings-search-mirror")
        .expect("mirror behind Launcher");
    assert_eq!(mirror.left(), viewport.left());
    assert!(
        (mirror.right() - wide_edge).abs() <= px(0.5),
        "mirror right {:?} must match wider sidebar edge {:?}",
        mirror.right(),
        wide_edge
    );

    // 3. Resize window while Quick Launcher is open in no-results; mirror tracks live split.
    cx.simulate_resize(size(px(960.), px(700.)));
    cx.run_until_parked();
    let resized_edge = cx
        .debug_bounds("settings-no-results")
        .expect("no-results after resize")
        .left();
    let resized_mirror = cx
        .debug_bounds("settings-search-mirror")
        .expect("mirror after resize");
    assert!(
        (resized_mirror.right() - resized_edge).abs() <= px(0.5),
        "mirror right {:?} must track resized sidebar edge {:?}",
        resized_mirror.right(),
        resized_edge
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(
        settings_state.read_with(cx, |state, app| state.query(app).to_string()),
        "zzzz-no-match"
    );
}
