#[cfg(debug_assertions)]
#[gpui::test]
fn appearance_light_and_dark_themes_stay_independent_without_layout_shift(cx: &mut TestAppContext) {
    use preferences::{Language, Style};

    let _locale = locale::lock_component_locale_for_test();
    cx.update(|app| {
        let mut style = Style::default();
        style.language = Language::En;
        app.set_global(style);
    });
    let temp = tempfile::tempdir().expect("isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    let (_, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Appearance);
    let language_before = cx
        .debug_bounds("style-language-picker")
        .expect("language picker below themes");

    click(cx, "style-light-theme-picker");
    click(cx, "style-option-Aurora Light");
    click(cx, "style-dark-theme-picker");
    click(cx, "style-option-Catppuccin Frappe");
    // Dark color scheme renders Catppuccin Frappe while retaining Aurora Light.
    cx.update(|_, app| {
        assert_eq!(theme::active_palette(app), "Catppuccin Frappe");
        let style = Style::current(app);
        assert_eq!(style.light_theme, appearance::LightTheme::AuroraLight);
        assert_eq!(style.dark_theme, appearance::DarkTheme::CatppuccinFrappe);
    });
    assert_eq!(
        cx.debug_bounds("style-language-picker"),
        Some(language_before),
        "both theme pickers stay visible without shifting Settings rows"
    );

    click(cx, "style-color-scheme");
    click(cx, "style-option-Light");
    cx.update(|_, app| assert_eq!(theme::active_palette(app), "Aurora Light"));
    assert_eq!(
        cx.debug_bounds("style-language-picker"),
        Some(language_before),
        "changing Color scheme must not shift Settings rows"
    );

    // Toolbar cycle button switches cleanly back through System -> Dark without losing either theme.
    click(cx, "studio-theme");
    let system_expected = match cx.update(|window, _| window.appearance()) {
        gpui::WindowAppearance::Light | gpui::WindowAppearance::VibrantLight => "Aurora Light",
        gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark => "Catppuccin Frappe",
    };
    cx.update(|_, app| assert_eq!(theme::active_palette(app), system_expected));
    assert_eq!(
        cx.debug_bounds("style-language-picker"),
        Some(language_before)
    );

    click(cx, "studio-theme");
    cx.update(|_, app| assert_eq!(theme::active_palette(app), "Catppuccin Frappe"));
    assert_eq!(
        cx.debug_bounds("style-language-picker"),
        Some(language_before)
    );
}

#[cfg(debug_assertions)]
#[gpui::test]
fn quick_launcher_and_activity_keep_shell_geometry_and_dismiss_on_backdrop(
    cx: &mut TestAppContext,
) {
    let _locale = locale::lock_component_locale_for_test();
    let temp = tempfile::tempdir().expect("isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).expect("StudioRoot"));
    let shell_bounds = |cx: &mut gpui::VisualTestContext| {
        [
            "studio-rail",
            "studio-toolbar",
            "workspace-heading",
            "studio-active-pane",
        ]
        .map(|selector| cx.debug_bounds(selector).expect(selector))
    };
    for (width, height) in [(960., 560.), (1440., 900.)] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        let baseline = shell_bounds(cx);

        // Quick Launcher opens without shifting shell chrome, blocks clicks on background
        // controls, closes on backdrop click, and restores focus to its opener.
        let launcher_focus = studio.read_with(cx, |root, _| root.launcher_button_focus.clone());
        cx.update(|window, app| launcher_focus.focus(window, app));
        cx.run_until_parked();
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-k"
        } else {
            "ctrl-k"
        });
        cx.run_until_parked();
        assert!(studio.read_with(cx, |root, _| root.launcher_open()));
        assert_eq!(
            shell_bounds(cx),
            baseline,
            "{width}x{height}: Quick Launcher must not shift the Studio shell"
        );
        let rail = cx.debug_bounds("studio-rail").expect("rail");
        // Click over a live background sidebar nav area (well below the 34px titlebar strip).
        cx.simulate_click(
            gpui::point(rail.center().x, rail.top() + px(140.)),
            gpui::Modifiers::none(),
        );
        cx.run_until_parked();
        assert!(
            studio.read_with(cx, |root, _| !root.launcher_open()),
            "{width}x{height}: clicking the backdrop closes Quick Launcher"
        );
        assert_eq!(
            studio.read_with(cx, |root, _| root.page),
            Workspace::Dashboard,
            "{width}x{height}: backdrop click over rail must not switch workspaces"
        );
        assert!(
            cx.update(|window, _| launcher_focus.is_focused(window)),
            "{width}x{height}: backdrop dismissal restores focus to Quick Launcher trigger"
        );
        assert_eq!(shell_bounds(cx), baseline);

        // Activity opens without shifting shell chrome, closes on backdrop click,
        // blocks background clicks, and restores focus to its opener.
        let activity_focus = studio.read_with(cx, |root, _| root.activity_button_focus.clone());
        cx.update(|window, app| activity_focus.focus(window, app));
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-j");
        cx.run_until_parked();
        assert!(studio.read_with(cx, |root, _| root.activity_open));
        assert_eq!(
            shell_bounds(cx),
            baseline,
            "{width}x{height}: Activity sheet must not shift the Studio shell"
        );
        cx.simulate_click(
            gpui::point(rail.center().x, rail.top() + px(140.)),
            gpui::Modifiers::none(),
        );
        cx.run_until_parked();
        assert!(
            studio.read_with(cx, |root, _| !root.activity_open),
            "{width}x{height}: clicking the backdrop closes Activity"
        );
        assert_eq!(
            studio.read_with(cx, |root, _| root.page),
            Workspace::Dashboard,
            "{width}x{height}: backdrop click over rail must not switch workspaces"
        );
        assert!(
            cx.update(|window, _| activity_focus.is_focused(window)),
            "{width}x{height}: backdrop dismissal restores focus to Activity trigger"
        );
        assert_eq!(shell_bounds(cx), baseline);
    }

    // Discard dialog also keeps the live shell stationary and refuses backdrop dismissal.
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Appearance);
    click(cx, "style-color-scheme");
    click(cx, "style-option-Light");
    let settings_baseline = shell_bounds(cx);
    cx.simulate_keystrokes("1");
    cx.run_until_parked();
    assert!(studio.read_with(cx, |root, _| root.discard_dialog.is_some()));
    assert_eq!(
        shell_bounds(cx),
        settings_baseline,
        "Discard dialog must not shift the Studio shell"
    );
    let rail = cx.debug_bounds("studio-rail").expect("rail");
    cx.simulate_click(
        gpui::point(rail.center().x, rail.top() + px(140.)),
        gpui::Modifiers::none(),
    );
    cx.run_until_parked();
    assert!(
        studio.read_with(cx, |root, _| root.discard_dialog.is_some()),
        "backdrop click below titlebar must not dismiss Discard"
    );
    assert!(cx.update(|window, cx| studio.read(cx).discard_keep_focus.is_focused(window)));
    assert_eq!(
        studio.read_with(cx, |root, _| root.page),
        Workspace::Settings
    );
}
