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
    cx.simulate_accessibility_activation();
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

    for (label, palette) in [
        ("Switch to dark mode", "Catppuccin Frappe"),
        ("Switch to light mode", "Aurora Light"),
    ] {
        assert!(screen(cx).is_some_and(|tree| tree.contains(label)));
        click(cx, "studio-theme");
        cx.update(|_, app| assert_eq!(theme::active_palette(app), palette));
        assert_eq!(
            cx.debug_bounds("style-language-picker"),
            Some(language_before)
        );
    }

    click(cx, "style-color-scheme");
    click(cx, "style-option-System");
    let target = cx.update(|_, app| {
        assert_eq!(Style::current(app).color_scheme, theme::Preference::System);
        if app.theme().is_dark() {
            theme::Preference::Light
        } else {
            theme::Preference::Dark
        }
    });
    click(cx, "studio-theme");
    cx.update(|_, app| assert_eq!(Style::current(app).color_scheme, target));
}

#[cfg(debug_assertions)]
#[gpui::test]
fn shell_hints_and_account_status_follow_their_controls(cx: &mut TestAppContext) {
    let _locale = locale::lock_component_locale_for_test();
    cx.update(|app| {
        StudioRoot::simulate_windows_caption_geometry(app);
        let mut style = preferences::Style::current(app);
        style.language = preferences::Language::Vi;
        style.size = 18;
        app.set_global(style);
    });
    let temp = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(temp.path());
    let (_, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let refresh = if cfg!(target_os = "macos") {
        "kbd:Cmd+R"
    } else {
        "kbd:Ctrl+R"
    };
    for (width, height) in [(960., 560.), (1100., 640.), (1440., 900.)] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        for (control, key) in [("refresh-studio", refresh), ("open-activity", "kbd:Ctrl+J")] {
            let target = cx.debug_bounds(control).expect(control);
            cx.simulate_mouse_move(target.center(), None, gpui::Modifiers::none());
            cx.executor()
                .advance_clock(std::time::Duration::from_secs(1));
            cx.run_until_parked();
            cx.update(|window, app| window.draw(app).clear(app));
            assert!(cx.debug_bounds(key).is_some(), "{width}: missing {key}");
        }
        cx.simulate_keystrokes("alt-3");
        cx.run_until_parked();
        let search = cx.debug_bounds("studio-search").unwrap();
        let actions = cx.debug_bounds("studio-theme").unwrap();
        assert_eq!(
            search.center().y,
            actions.center().y,
            "{width}: one toolbar row"
        );
        {
            let brand = cx.debug_bounds("studio-brand").unwrap();
            let toolbar = cx.debug_bounds("studio-toolbar").unwrap();
            let minimize = cx.debug_bounds("studio-window-minimize").unwrap();
            let close = cx.debug_bounds("studio-window-close").unwrap();
            assert_eq!(brand.top(), toolbar.top());
            assert_eq!(brand.bottom(), toolbar.bottom(), "{width}: {toolbar:?}");
            assert_eq!(brand.right(), toolbar.left());
            assert_eq!(close.right(), toolbar.right());
            assert_eq!(minimize.right(), close.left());
            assert!(
                search.right() < actions.left(),
                "{width}: {search:?} {actions:?}"
            );
            for control in [
                "workspace-heading",
                "refresh-studio",
                "open-activity",
                "Sync all albums",
            ] {
                let bounds = cx.debug_bounds(control).expect(control);
                assert_eq!(bounds.center().y, close.center().y, "{width}: {control}");
                assert!(
                    bounds.right() <= minimize.left(),
                    "{width}: {control} {bounds:?}, {minimize:?}, {search:?}"
                );
            }
        }
        click(cx, "studio-search");
        let footer = cx.debug_bounds("launcher-shortcut-footer").unwrap();
        assert!(
            footer.bottom() <= px(height) - px(32.),
            "{width}: {footer:?}"
        );
        cx.simulate_keystrokes("escape alt-6");
        super::settings::select_page(cx, Section::Appearance);
        assert!(cx.debug_bounds("settings-connections-content").is_none());
        cx.simulate_keystrokes("alt-2");
        cx.run_until_parked();
        click(cx, "studio-accounts");
        assert!(cx.debug_bounds("settings-connections-content").is_some());
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
fn quick_launcher_and_activity_keep_shell_geometry_and_dismiss_on_backdrop(
    cx: &mut TestAppContext,
) {
    let _locale = locale::lock_component_locale_for_test();
    cx.update(StudioRoot::simulate_windows_caption_geometry);
    let temp = tempfile::tempdir().expect("isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).expect("StudioRoot"));
    let shell_bounds = |cx: &mut gpui::VisualTestContext| {
        [
            "studio-rail",
            "studio-toolbar",
            "workspace-heading",
            "studio-search",
            "studio-active-pane",
            "studio-status-bar",
        ]
        .map(|selector| cx.debug_bounds(selector).expect(selector))
    };
    for (width, height) in [(960., 560.), (1280., 720.), (1600., 900.)] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        let baseline = shell_bounds(cx);

        let [rail, toolbar, title, search, pane, status] = baseline;
        let brand = cx.debug_bounds("studio-brand").unwrap();
        assert_eq!(brand.bottom(), toolbar.bottom());
        assert_eq!(brand.right(), toolbar.left());
        assert_eq!(status.left(), toolbar.left());
        assert_eq!(status.right(), toolbar.right());
        assert_eq!(status.top(), pane.bottom());
        assert_eq!(status.bottom(), rail.bottom());
        let accounts = cx.debug_bounds("studio-accounts").unwrap();
        assert!(status.contains(&accounts.center()));
        let actions = cx.debug_bounds("studio-theme").unwrap();
        assert!(title.right() < search.left() && search.right() < actions.left());
        assert_eq!(search.center().y, actions.center().y);
        assert!(search.size.width >= px(200.), "{width}: {search:?}");
        let key = if cfg!(target_os = "macos") {
            "kbd:Cmd+K"
        } else {
            "kbd:Ctrl+K"
        };
        let hint = cx.debug_bounds(key).expect("visible launcher shortcut");
        assert!(search.contains(&hint.center()) && hint.right() < search.right());
        click(cx, "studio-search");
        assert!(studio.read_with(cx, |root, _| root.launcher_open()));
        crate::settle_dialog_motion(cx);
        let first = cx.debug_bounds("kbd:Alt+1").expect("Dashboard shortcut");
        let last = cx.debug_bounds("kbd:Alt+6").expect("Settings shortcut");
        assert!(first.bottom() < last.top() && first.right() == last.right());
        let footer = cx.debug_bounds("launcher-shortcut-footer").unwrap();
        assert!(
            footer.bottom() <= px(height) - px(32.),
            "{width}: {footer:?}"
        );
        let shortcuts_y = cx.debug_bounds("kbd:Enter").unwrap().center().y;
        for key in ["kbd:↑/↓", "kbd:Enter", "kbd:Esc"] {
            let hint = cx.debug_bounds(key).expect(key);
            assert_eq!(footer.intersect(&hint), hint);
            assert_eq!(hint.center().y, shortcuts_y);
        }
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(shell_bounds(cx), baseline);
        crate::settle_dialog_motion(cx);
        click(cx, "studio-search");
        click(cx, "kbd:Esc");
        assert!(studio.read_with(cx, |root, _| !root.launcher_open()));
        assert_eq!(shell_bounds(cx), baseline);

        crate::settle_dialog_motion(cx);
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
        assert!(cx.debug_bounds("kbd:Ctrl+J").is_none());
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

    // Dismissing Discard cancels the route, not the draft.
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
    assert!(studio.read_with(cx, |root, app| {
        root.discard_dialog.is_none()
            && root.pending_route.is_none()
            && root.page == Workspace::Settings
            && root.has_unsaved_form(app)
    }));
    assert_eq!(shell_bounds(cx), settings_baseline);
}

#[cfg(debug_assertions)]
#[gpui::test]
fn compact_toolbar_preserves_search_and_accessible_agent_in_both_languages(
    cx: &mut TestAppContext,
) {
    use preferences::{Language, Style};

    let _locale = locale::lock_component_locale_for_test();
    for (language, label) in [(Language::En, "Agent"), (Language::Vi, "Trợ lý")] {
        cx.update(|app| {
            StudioRoot::simulate_windows_caption_geometry(app);
            app.set_global(Style::default().with_language(language));
        });
        let temp = tempfile::tempdir().expect("isolated Studio home");
        let runtime = fixture_runtime(temp.path());
        let (_, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        cx.simulate_accessibility_activation();
        // Exercise the same 960px client and caption budget on every host.
        let compact_width = 960.;
        let mut compact_agent_width = None;
        for (width, height) in [(compact_width, 560.), (1600., 900.)] {
            cx.simulate_resize(size(px(width), px(height)));
            cx.run_until_parked();
            let search = cx.debug_bounds("studio-search").unwrap();
            assert!(
                search.size.width >= px(200.),
                "{label}, {width}: {search:?}"
            );
            let selectors = [
                "workspace-heading",
                "studio-search",
                "studio-theme",
                "refresh-studio",
                "open-activity",
                "open-studio-agent",
                "Sync all albums",
            ];
            let bounds = selectors.map(|selector| cx.debug_bounds(selector).expect(selector));
            for pair in bounds.windows(2) {
                assert!(
                    pair[0].right() <= pair[1].left(),
                    "{label}, {width}: {pair:?}"
                );
                assert_eq!(pair[0].center().y, pair[1].center().y);
            }
            assert!(
                bounds[6].right() <= cx.debug_bounds("studio-window-minimize").unwrap().left(),
                "{label}, {width}: native caption controls must stay separate"
            );
            let agent = bounds[5];
            if let Some(compact) = compact_agent_width {
                assert!(
                    agent.size.width > compact,
                    "wide layout should restore the Agent label"
                );
            } else {
                compact_agent_width = Some(agent.size.width);
            }
            let tree: serde_json::Value = serde_json::from_str(&screen(cx).unwrap()).unwrap();
            assert!(
                tree["nodes"]
                    .as_object()
                    .unwrap()
                    .values()
                    .any(|node| node["aria"]["label"] == label),
                "{label}, {width}: Agent must retain its accessible name"
            );
            click(cx, "open-studio-agent");
            assert!(cx.debug_bounds("studio-agent-panel").is_some());
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            assert!(cx.debug_bounds("studio-agent-panel").is_none());
            assert_eq!(cx.debug_bounds("studio-search"), Some(search));
            assert_eq!(cx.debug_bounds("open-studio-agent"), Some(agent));
        }
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
fn studio_shell_respects_caption_budget_across_text_sizes_routes_and_languages(
    cx: &mut TestAppContext,
) {
    use preferences::{Language, Style};

    let _locale = locale::lock_component_locale_for_test();
    let mut failures = Vec::new();
    for language in [Language::En, Language::Vi] {
        for text_size in [14, 16, 18] {
            cx.update(|app| {
                StudioRoot::simulate_windows_caption_geometry(app);
                let mut style = Style::default().with_language(language);
                style.size = text_size;
                style.reduce_motion = true;
                app.set_global(style);
            });
            let temp = tempfile::tempdir().unwrap();
            let runtime = fixture_runtime(temp.path());
            let (root, cx) =
                cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
            let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
            cx.simulate_accessibility_activation();
            for (width, height) in [
                (640., 480.),
                (960., 560.),
                (1100., 640.),
                (1280., 720.),
                (1440., 900.),
                (1600., 900.),
                (1920., 1080.),
            ] {
                cx.simulate_resize(size(px(width), px(height)));
                for workspace in [
                    Workspace::Dashboard,
                    Workspace::Photos,
                    Workspace::Albums,
                    Workspace::AlbumStatus,
                    Workspace::Issues,
                    Workspace::History,
                    Workspace::Settings,
                ] {
                    studio.update_in(cx, |studio, w, cx| {
                        studio.navigate(StudioRoute::Workspace(workspace), w, cx);
                    });
                    cx.run_until_parked();
                    cx.update(|w, app| w.draw(app).clear(app));
                    assert!(studio.read_with(cx, |studio, _| studio.page == workspace));
                    let toolbar = cx.debug_bounds("studio-toolbar").unwrap();
                    let minimize = cx.debug_bounds("studio-window-minimize").unwrap();
                    let close = cx.debug_bounds("studio-window-close").unwrap();
                    assert_eq!(minimize.right(), close.left());
                    assert_eq!(toolbar.right(), close.right());
                    let mut ids = vec![
                        "workspace-heading",
                        "studio-search",
                        "studio-theme",
                        "refresh-studio",
                        "open-activity",
                        "open-studio-agent",
                        "Sync all albums",
                    ];
                    if workspace.tab() == Workspace::Albums {
                        ids.extend(["albums-library-tab", "albums-status-tab"]);
                    }
                    let bounds: Vec<_> = ids
                        .into_iter()
                        .map(|id| (id, cx.debug_bounds(id).expect(id)))
                        .collect();
                    let case = format!("{language:?}/{text_size}/{width}/{workspace:?}");
                    for (index, (id, b)) in bounds.iter().enumerate() {
                        if b.left() < toolbar.left()
                            || b.right() > minimize.left()
                            || b.top() < toolbar.top()
                            || b.bottom() > toolbar.bottom()
                            || (width >= 960. && b.center().y != close.center().y)
                        {
                            failures.push(format!(
                                "{case}: {id} {b:?} beyond {toolbar:?}, caption {minimize:?}"
                            ));
                        }
                        for (other_id, other) in &bounds[..index] {
                            if b.left() < other.right()
                                && b.right() > other.left()
                                && b.top() < other.bottom()
                                && b.bottom() > other.top()
                            {
                                failures.push(format!(
                                    "{case}: {id} overlaps {other_id}: {b:?} {other:?}"
                                ));
                            }
                        }
                    }
                    if workspace == Workspace::Albums && matches!(width, 960. | 1600.) {
                        let tree: serde_json::Value =
                            serde_json::from_str(&screen(cx).unwrap()).unwrap();
                        let labels = if language == Language::Vi {
                            [("Tab", "Trạng thái album"), ("Button", "Đồng bộ tất cả")]
                        } else {
                            [("Tab", "Album Status"), ("Button", "Sync all albums")]
                        };
                        for (role, label) in labels {
                            assert!(
                                tree["nodes"]
                                    .as_object()
                                    .unwrap()
                                    .values()
                                    .any(|node| node["aria"]["role"] == role
                                        && node["aria"]["label"] == label),
                                "{case}: missing full accessible {role} label {label}"
                            );
                        }
                    }
                    let search = cx.debug_bounds("studio-search").unwrap();
                    let hint = cx.debug_bounds("kbd:Ctrl+K").unwrap();
                    if !search.contains(&hint.center()) || hint.right() >= search.right() {
                        failures.push(format!(
                            "{case}: launcher shortcut clipped {search:?} {hint:?}"
                        ));
                    }
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} shell collisions:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
