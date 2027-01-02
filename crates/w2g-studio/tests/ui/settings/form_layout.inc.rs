#[gpui::test]
fn settings_draft_commands_stay_visible_and_follow_the_filtered_page(cx: &mut TestAppContext) {
    use w2g_desktop::config_service::ConfigGroup;

    let (studio, cx, home) = compact_settings(cx, Language::En).unwrap();
    let settings = studio
        .read_with(cx, |studio, _| studio.settings.clone())
        .unwrap();
    let config = home.path().join("config.toml");
    let original = "[search_trash]\ncollections = ['Receipts']\n";
    std::fs::write(&config, original).unwrap();
    settings.update_in(cx, SettingsPane::refresh);
    redraw(cx);
    select_page(cx, Section::Library(ConfigGroup::Search));
    assert!(
        tree(cx)
            .unwrap()
            .contains("including untracked and restored photos")
    );
    assert!(cx.debug_bounds("shared-limit-albums").is_none());
    assert!(!tree(cx).unwrap().contains("Review scheduled cleanup"));
    let form = cx.debug_bounds("settings-form-viewport").unwrap();
    let workspace = cx.debug_bounds("settings-workspace").unwrap();
    let commands = ["library-save", "library-revert"].map(|id| cx.debug_bounds(id).unwrap());
    for command in commands {
        assert!(command.top() >= form.bottom());
        assert!(workspace.contains(&command.origin) && workspace.contains(&command.bottom_right()));
    }
    let center_control = |cx: &mut VisualTestContext, id: &'static str| {
        let control = cx.debug_bounds(id).unwrap();
        scroll_at(
            cx,
            form.center(),
            f32::from(form.center().y - control.center().y),
        );
        cx.debug_bounds(id).unwrap()
    };
    center_control(cx, "collection-Receipts");
    click(cx, "collection-Receipts").unwrap();
    assert!(settings.read_with(cx, |pane, _| pane.is_dirty()));
    click(cx, "library-revert").unwrap();
    assert!(!settings.read_with(cx, |pane, _| pane.is_dirty()));
    let add = center_control(cx, "library-add");
    assert!(add.size.width < form.size.width / 2.);
    click(cx, "library-add").unwrap();
    assert!(settings.read_with(cx, |pane, _| pane.is_dirty()));
    cx.simulate_input("poster");
    center_control(cx, "keyword-filters-0");
    click(cx, "keyword-filters-0").unwrap();
    center_control(cx, "keyword-limit-0");
    assert!(
        tree(cx)
            .unwrap()
            .contains("a photo with no known owner is still eligible")
    );
    click(cx, "keyword-limit-0").unwrap();
    assert!(tree(cx).unwrap().contains("An empty list matches nothing"));
    scroll_at(cx, form.center(), -1_500.);
    assert_eq!(cx.debug_bounds("library-save"), Some(commands[0]));
    assert_eq!(cx.debug_bounds("library-revert"), Some(commands[1]));
    assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
    click(cx, "library-save").unwrap();
    assert!(!settings.read_with(cx, |pane, _| pane.is_dirty()));
    let saved = w2g_core::config::load_config_doc(&config).unwrap();
    assert_eq!(
        saved.search_trash.keywords["poster"],
        w2g_core::config_profiles::KeywordScope::Filtered {
            only: Some(vec![]),
            except: vec![]
        },
    );
    assert_eq!(saved.search_trash.collections, ["Receipts"]);
    assert_eq!(saved.search_trash.search_scope_summary().active_sources, 1);
    assert_eq!(saved.search_trash.include_albums, None);

    focus_search(cx);
    cx.simulate_input("no-such-setting");
    redraw(cx);
    assert!(cx.debug_bounds("settings-no-results").is_some());
    assert!(cx.debug_bounds("library-save").is_none());
    assert!(cx.debug_bounds("library-revert").is_none());
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("watch");
    redraw(cx);
    assert!(cx.debug_bounds("library-save").is_none());
    assert!(workspace.contains(&cx.debug_bounds("settings-save-schedule").unwrap().center()));
}

#[gpui::test]
fn appearance_select_navigates_by_keyboard_and_tabs_to_theme_search(cx: &mut TestAppContext) {
    use w2g_studio_core::appearance::LightTheme;

    let (_studio, cx, _home) = compact_settings(cx, Language::En).unwrap();
    select_page(cx, Section::Appearance);
    for (keys, expected) in [
        ("home enter", Preference::System),
        ("end enter", Preference::Dark),
        ("l enter", Preference::Light),
    ] {
        click(cx, "style-color-scheme").unwrap();
        cx.simulate_keystrokes(keys);
        redraw(cx);
        assert_eq!(
            cx.update(|_, app| Style::current(app).color_scheme),
            expected
        );
        assert!(cx.debug_bounds("style-option-Light").is_none());
    }

    click(cx, "style-color-scheme").unwrap();
    cx.simulate_keystrokes("end tab");
    redraw(cx);
    assert!(cx.debug_bounds("style-option-Dark").is_none());
    assert_eq!(
        cx.update(|_, app| Style::current(app).color_scheme),
        Preference::Light
    );

    cx.simulate_keystrokes("enter");
    redraw(cx);
    assert!(cx.debug_bounds("style-option-Default").is_some());
    cx.simulate_input("aurora");
    redraw(cx);
    assert!(cx.debug_bounds("style-option-Default").is_none());
    click(cx, "style-option-Aurora Light").unwrap();
    assert_eq!(
        cx.update(|_, app| Style::current(app).light_theme),
        LightTheme::AuroraLight
    );
}

#[gpui::test]
fn appearance_selects_share_one_lane_in_both_languages_and_window_sizes(cx: &mut TestAppContext) {
    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    for language in [Language::En, Language::Vi] {
        let (_studio, cx, _home) = compact_settings(cx, language).unwrap();
        select_page(cx, Section::Appearance);
        for (width, height) in [(960., 560.), (1280., 720.), (1600., 900.), (1920., 1080.)] {
            cx.simulate_resize(size(px(width), px(height)));
            redraw(cx);
            let viewport = cx.debug_bounds("settings-form-viewport").unwrap();
            let scheme = cx.debug_bounds("style-color-scheme").unwrap();
            let rem = cx.update(|window, _| window.rem_size());
            assert!(scheme.size.width >= rem * 12. && scheme.size.width <= rem * 15. + px(1.));
            eprintln!("appearance {language:?} {width}x{height}: dropdown {scheme:?}");
            assert!(scheme.left() >= viewport.left() && scheme.right() <= viewport.right());
            for id in [
                "style-light-theme-picker",
                "style-dark-theme-picker",
                "style-language-picker",
                "style-font-picker",
                "style-text-size-picker",
                "style-window-size-picker",
            ] {
                let field = cx
                    .debug_bounds(id)
                    .unwrap_or_else(|| panic!("missing {id}"));
                assert!(
                    f32::from(field.left() - scheme.left()).abs() <= 1.
                        && f32::from(field.right() - scheme.right()).abs() <= 1.
                        && (field.size.height - scheme.size.height).abs() <= px(1.),
                    "{language:?}, {width}px, {id}: {field:?} vs {scheme:?}"
                );
            }
        }
    }
}

#[gpui::test]
fn settings_forms_and_numeric_fields_stop_growing_on_wide_windows(cx: &mut TestAppContext) {
    use w2g_desktop::config_service::ConfigGroup;

    let (_studio, cx, _home) = compact_settings(cx, Language::Vi).unwrap();
    cx.simulate_resize(size(px(1600.), px(900.)));
    redraw(cx);
    let rem = cx.update(|window, _| window.rem_size());
    for (page, id, entry_id) in [
        (ConfigGroup::Photos, "min_score", "min_score-input"),
        (
            ConfigGroup::Performance,
            "wall_page_delay",
            "wall_page_delay-input",
        ),
        (
            ConfigGroup::Duplicates,
            "same_uid_threshold",
            "same_uid_threshold-input",
        ),
        (
            ConfigGroup::Duplicates,
            "cross_uid_threshold",
            "cross_uid_threshold-input",
        ),
    ] {
        select_page(cx, Section::Library(page));
        let field = cx.debug_bounds(id).unwrap();
        let entry = cx.debug_bounds(entry_id).unwrap();
        assert!(entry.size.width <= rem * 6. + px(1.));
        assert!(
            field.size.width >= rem * 12. && field.size.width <= rem * 16.,
            "{id}: {field:?}"
        );
    }
    let add = cx.debug_bounds("library-add").unwrap();
    let first = cx.debug_bounds("same_uid_threshold").unwrap();
    assert_eq!(add.left(), first.left());
    assert!(add.size.width < first.size.width);
    select_page(cx, Section::Storage);
    assert!(
        cx.debug_bounds("settings-storage-content")
            .unwrap()
            .size
            .width
            <= rem * 48.
    );
}

#[gpui::test]
fn library_and_appearance_footers_leave_last_settings_page_reachable(cx: &mut TestAppContext) {
    use w2g_desktop::config_service::ConfigGroup;

    let (_studio, cx, home) = scaled_compact_settings(cx, Language::En, 1.5).unwrap();
    let legacy = home.path().join("personal-workflow.md");
    std::fs::write(&legacy, "Synthetic private migration sentinel").unwrap();
    select_page(cx, Section::Appearance);
    click(cx, "style-color-scheme").unwrap();
    click(cx, "style-option-Light").unwrap();
    let photos = Section::Library(ConfigGroup::Photos);
    select_page(cx, photos);
    let save = cx.debug_bounds("library-save").unwrap();
    let apply = cx.debug_bounds("apply-style").unwrap();
    assert_eq!(save.left(), apply.left());
    assert!(save.bottom() < apply.top());
    focus_search(cx);
    cx.simulate_keystrokes("tab end enter");
    redraw(cx);
    assert!(cx.debug_bounds("settings-storage-content").is_some());
    assert!(cx.debug_bounds("library-save").is_none());

    // Use the real selected sidebar pointer target next to the footer.
    let workspace = cx.debug_bounds("settings-workspace").unwrap();
    let storage = cx.update(|window, app| {
        use gpui_component::ActiveTheme as _;
        let scale = window.scale_factor();
        let accent = app.theme().sidebar_accent;
        let row = window
            .painted_quads()
            .into_iter()
            .find(|quad| {
                quad.background.as_solid() == Some(accent)
                    && quad.bounds.left() >= workspace.left().scale(scale)
                    && quad.bounds.right() <= save.left().scale(scale)
                    && quad.bounds.size.width > (window.rem_size() * 5.).scale(scale)
                    && quad.bounds.size.height > window.rem_size().scale(scale)
            })
            .expect("selected Storage sidebar row");
        let center = row.bounds.center();
        point(px(center.x.0 / scale), px(center.y.0 / scale))
    });
    select_page(cx, photos);
    assert!(cx.debug_bounds("library-save").is_some());
    cx.simulate_mouse_move(storage, None, Modifiers::default());
    redraw(cx);
    cx.simulate_click(storage, Modifiers::default());
    redraw(cx);
    assert!(cx.debug_bounds("settings-storage-content").is_some());
    assert!(!tree(cx).unwrap().contains("AI Assistant"));
    focus_search(cx);
    cx.simulate_input("personal workflow");
    redraw(cx);
    assert!(cx.debug_bounds("settings-no-results").is_some());
    assert!(cx.debug_bounds("library-save").is_none());
    assert!(
        !tree(cx)
            .unwrap()
            .contains("Synthetic private migration sentinel")
    );
    assert_eq!(
        std::fs::read_to_string(legacy).unwrap(),
        "Synthetic private migration sentinel"
    );
    assert!(!home.path().join("agent").exists());
}
