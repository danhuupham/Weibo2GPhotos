#[cfg(debug_assertions)]
fn screen(cx: &mut gpui::VisualTestContext) -> Option<String> {
    cx.run_until_parked();
    cx.update(|window, app| {
        window.draw(app).clear(app);
        window.debug_a11y_tree_json()
    })
}

#[cfg(debug_assertions)]
fn click(cx: &mut gpui::VisualTestContext, control: &'static str) {
    cx.run_until_parked();
    let bounds = w2g_studio_photos::test_support::photo_control_bounds(cx, control);
    assert!(bounds.is_some(), "missing control {control}");
    let position = bounds.unwrap_or_default().center();
    cx.simulate_click(position, gpui::Modifiers::none());
    cx.run_until_parked();
}

#[cfg(debug_assertions)]
fn assert_picker_search_prompt(cx: &mut gpui::VisualTestContext, expected: &str) {
    let placeholder = format!("\"placeholder\": \"{expected}\"");
    assert!(screen(cx).is_some_and(|tree| tree.contains(&placeholder)));
}

#[cfg(debug_assertions)]
fn pick_appearance_by_keyboard(
    cx: &mut gpui::VisualTestContext,
    picker: &'static str,
    prompt: &str,
    query: &str,
    option: &'static str,
    excluded: &'static str,
) {
    click(cx, picker);
    assert_picker_search_prompt(cx, prompt);
    cx.simulate_input(query);
    cx.run_until_parked();
    assert!(
        cx.debug_bounds(option).is_some(),
        "query must find {option}"
    );
    assert!(
        cx.debug_bounds(excluded).is_none(),
        "query must filter {excluded}"
    );
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds(option).is_none(),
        "confirm must close the list"
    );
}

#[cfg(debug_assertions)]
#[gpui::test]
fn settings_shortcut_saves_only_the_visible_language_or_appearance_draft(cx: &mut TestAppContext) {
    use preferences::{Language, Style};
    let _locale = locale::lock_component_locale_for_test();
    cx.update(|app| {
        let mut original = Style::current(app);
        original.language = Language::En;
        app.set_global(original);
    });
    let temp = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(temp.path());
    let path = runtime.preferences_path();
    let (_, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_accessibility_activation();
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    let save = if cfg!(target_os = "macos") {
        "cmd-s"
    } else {
        "ctrl-s"
    };
    let saved = || Style::parse(&std::fs::read(&path).unwrap()).unwrap();
    super::settings::select_page(cx, Section::Appearance);
    assert!(cx.debug_bounds("style-language-picker").is_some());
    // Toggling the preview back to the saved Dark scheme clears the draft without writing.
    click(cx, "style-color-scheme");
    click(cx, "style-option-Light");
    assert!(cx.debug_bounds("cancel-style").is_some());
    click(cx, "studio-theme");
    assert!(cx.debug_bounds("cancel-style").is_none());
    assert_eq!(
        cx.update(|_, app| Style::current(app).color_scheme),
        theme::Preference::Dark
    );
    assert!(!path.exists());
    click(cx, "style-color-scheme");
    click(cx, "style-option-Light");
    click(cx, "style-language-picker");
    click(cx, "style-option-Tiếng Việt");
    assert!(
        screen(cx).is_some_and(|tree| tree.contains("• Giao diện và trợ năng · Thay đổi chưa lưu"))
    );
    // Saving on another page never writes the hidden Appearance draft.
    super::settings::select_page(cx, Section::General);
    cx.simulate_keystrokes(save);
    cx.run_until_parked();
    assert!(!path.exists());

    super::settings::select_page(cx, Section::Appearance);
    cx.simulate_keystrokes(save);
    cx.run_until_parked();
    assert_eq!(saved().language, Language::Vi);
    assert_eq!(saved().color_scheme, theme::Preference::Light);

    click(cx, "style-language-picker");
    click(cx, "style-option-English");
    assert!(
        screen(cx)
            .is_some_and(|tree| tree.contains("• Appearance & accessibility · Unsaved changes"))
    );
    click_reset_appearance_defaults(cx);
    assert_eq!(
        cx.update(|_, app| Style::current(app).language),
        Language::En
    );
    assert_eq!(saved().color_scheme, theme::Preference::Light);
    click(cx, "cancel-style");
    assert_eq!(cx.update(|_, app| Style::current(app)), saved());
    assert!(!temp.path().join("config.toml").exists());
    assert!(!temp.path().join("state.sqlite3").exists());
}

#[cfg(debug_assertions)]
fn reveal_appearance_control(cx: &mut gpui::VisualTestContext, selector: &'static str) {
    // The real compact form scrolls independently of the persistent action
    // footer; a debug bound alone does not guarantee a pointer can reach it.
    for _ in 0..8 {
        let form = cx
            .debug_bounds("settings-form-viewport")
            .expect("Settings form");
        let target = cx.debug_bounds(selector).expect(selector);
        if form.contains(&target.center()) {
            return;
        }
        let delta = if target.center().y > form.bottom() {
            -220.
        } else {
            220.
        };
        cx.simulate_event(gpui::ScrollEvent {
            position: form.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(delta))),
            modifiers: gpui::Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        cx.run_until_parked();
        cx.update(|window, app| window.draw(app).clear(app));
    }
    panic!("the compact Settings form must make {selector} reachable");
}

#[cfg(debug_assertions)]
#[gpui::test]
fn window_preset_picker_previews_cancels_and_saves_in_both_languages(cx: &mut TestAppContext) {
    use preferences::{Language, Style, WindowSizeAvailability, WindowSizePreset};
    let _locale = locale::lock_component_locale_for_test();
    cx.update(|app| {
        let mut style = Style::default().with_language(Language::En);
        style.size = 18;
        style.window_size = WindowSizePreset::Standard;
        app.set_global(style);
        app.set_global(WindowSizeAvailability::from_client_budget(Some(size(
            px(1904.),
            px(992.),
        ))));
    });
    let temp = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(temp.path());
    let path = runtime.preferences_path();
    let (_, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_accessibility_activation();
    cx.simulate_resize(size(px(1600.), px(900.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Appearance);

    assert!(screen(cx).is_some_and(|tree| tree.contains("Standard (1280 × 720)")));
    reveal_appearance_control(cx, "style-window-size-picker");
    click(cx, "style-window-size-picker");
    assert!(
        cx.debug_bounds("style-option-Standard (1280 × 720)")
            .is_some()
    );
    assert!(cx.debug_bounds("style-option-Large (1600 × 900)").is_some());
    assert!(cx.debug_bounds("style-option-Small (960 × 560)").is_none());
    assert!(
        cx.debug_bounds("style-option-Extra Large (1920 × 1080)")
            .is_none()
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    pick_appearance_by_keyboard(
        cx,
        "style-window-size-picker",
        "Search options",
        "1600",
        "style-option-Large (1600 × 900)",
        "style-option-Standard (1280 × 720)",
    );
    assert_eq!(
        cx.update(|_, app| Style::current(app).window_size),
        WindowSizePreset::Large
    );
    // A narrow monitor still shows all six navigation items and the action
    // footer at 18px even though the old Small choice no longer exists.
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.update(|_, app| app.set_global(WindowSizeAvailability::BelowStandard));
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| Style::current(app).window_size),
        WindowSizePreset::Large
    );
    let tree = screen(cx).expect("render unavailable preferred size");
    assert!(tree.contains("Large (1600 × 900)"));
    assert!(tree.contains("This preferred size does not fit the measured work area"));
    reveal_appearance_control(cx, "style-window-size-picker");
    click(cx, "style-window-size-picker");
    assert!(
        cx.debug_bounds("style-option-Standard (1280 × 720)")
            .is_some()
    );
    assert!(cx.debug_bounds("style-option-Large (1600 × 900)").is_none());
    assert!(
        cx.debug_bounds("style-option-Extra Large (1920 × 1080)")
            .is_none()
    );
    // While the menu is open, a move to a roomier monitor refreshes choices.
    cx.update(|_, app| {
        app.set_global(WindowSizeAvailability::from_client_budget(Some(size(
            px(2544.),
            px(1352.),
        ))));
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("style-option-Large (1600 × 900)").is_some());
    let xl = cx
        .debug_bounds("style-option-Extra Large (1920 × 1080)")
        .expect("available Extra Large");
    // A monitor change can invalidate a pressed but not released row. Reject the
    // stale selection without overwriting the already-previewed Large preference.
    cx.update(|window, app| {
        let position = xl.center();
        window.dispatch_event(
            gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                button: gpui::MouseButton::Left,
                position,
                modifiers: gpui::Modifiers::none(),
                click_count: 1,
                first_mouse: false,
            }),
            app,
        );
        app.set_global(WindowSizeAvailability::BelowStandard);
        window.dispatch_event(
            gpui::PlatformInput::MouseUp(gpui::MouseUpEvent {
                button: gpui::MouseButton::Left,
                position,
                modifiers: gpui::Modifiers::none(),
                click_count: 1,
            }),
            app,
        );
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| Style::current(app).window_size),
        WindowSizePreset::Large
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    for selector in [
        "kbd:1",
        "kbd:2",
        "kbd:3",
        "kbd:4",
        "kbd:5",
        "kbd:6",
        "cancel-style",
        "apply-style",
    ] {
        let bounds = cx.debug_bounds(selector).expect(selector);
        assert!(
            bounds.top() >= px(0.) && bounds.bottom() <= px(560.),
            "{selector}: {bounds:?}"
        );
        assert!(
            bounds.left() >= px(0.) && bounds.right() <= px(960.),
            "{selector}: {bounds:?}"
        );
    }
    click(cx, "cancel-style");
    assert_eq!(
        cx.update(|_, app| Style::current(app).window_size),
        WindowSizePreset::Standard
    );
    assert!(!path.exists(), "cancel must not write the preview");

    cx.update(|_, app| {
        app.set_global(WindowSizeAvailability::from_client_budget(Some(size(
            px(2544.),
            px(1352.),
        ))));
    });
    cx.run_until_parked();
    reveal_appearance_control(cx, "style-language-picker");
    click(cx, "style-language-picker");
    click(cx, "style-option-Tiếng Việt");
    assert!(screen(cx).is_some_and(|tree| tree.contains("Kích thước cửa sổ")));
    reveal_appearance_control(cx, "style-window-size-picker");
    click(cx, "style-window-size-picker");
    assert!(cx.debug_bounds("style-option-Chuẩn (1280 × 720)").is_some());
    assert!(cx.debug_bounds("style-option-Lớn (1600 × 900)").is_some());
    assert!(cx.debug_bounds("style-option-Nhỏ (960 × 560)").is_none());
    assert!(
        cx.debug_bounds("style-option-Rất lớn (1920 × 1080)")
            .is_some()
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    pick_appearance_by_keyboard(
        cx,
        "style-window-size-picker",
        "Tìm tùy chọn",
        "1920",
        "style-option-Rất lớn (1920 × 1080)",
        "style-option-Chuẩn (1280 × 720)",
    );
    click(cx, "apply-style");
    let saved = Style::parse(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved.language, Language::Vi);
    assert_eq!(saved.window_size, WindowSizePreset::ExtraLarge);
    let bytes = std::fs::read(&path).unwrap();
    cx.update(|_, app| app.set_global(WindowSizeAvailability::BelowStandard));
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| Style::current(app).window_size),
        WindowSizePreset::ExtraLarge
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    let tree = screen(cx).expect("render saved unavailable preferred size");
    assert!(tree.contains("Rất lớn (1920 × 1080)"));
    assert!(tree.contains("Kích thước ưu tiên này không vừa vùng hiển thị khả dụng"));
    // An unverified work area must not advertise Extra Large, but regular
    // choices remain available to restore the new default on Linux.
    cx.update(|_, app| app.set_global(WindowSizeAvailability::Unknown));
    cx.run_until_parked();
    let tree = screen(cx).expect("show unverified fit");
    assert!(tree.contains("Rất lớn (1920 × 1080)"));
    assert!(tree.contains("Chưa xác minh được kích thước phù hợp"));
    reveal_appearance_control(cx, "style-window-size-picker");
    click(cx, "style-window-size-picker");
    assert!(cx.debug_bounds("style-option-Chuẩn (1280 × 720)").is_some());
    assert!(cx.debug_bounds("style-option-Lớn (1600 × 900)").is_some());
    assert!(
        cx.debug_bounds("style-option-Rất lớn (1920 × 1080)")
            .is_none()
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[cfg(debug_assertions)]
#[gpui::test]
fn localized_preferences_preview_cancel_and_apply_without_saving_jobs(cx: &mut TestAppContext) {
    use preferences::{Language, Style};
    let _locale = locale::lock_component_locale_for_test();
    cx.update(|app| {
        let mut style = Style::current(app);
        style.language = Language::En;
        app.set_global(style);
    });
    let temp = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(temp.path());
    let path = runtime.preferences_path();
    let (_, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_accessibility_activation();
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Appearance);
    pick_appearance_by_keyboard(
        cx,
        "style-language-picker",
        "Search options",
        "Việt",
        "style-option-Tiếng Việt",
        "style-option-English",
    );
    assert!(screen(cx).is_some_and(|tree| tree.contains("Giao diện và trợ năng")));
    assert_eq!(&*gpui_component::locale(), "vi");
    click(cx, "style-language-picker");
    assert_picker_search_prompt(cx, "Tìm tùy chọn");
    cx.simulate_keystrokes("escape");
    click(cx, "style-color-scheme");
    click(cx, "style-option-Sáng");
    click(cx, "cancel-style");
    assert_eq!(&*gpui_component::locale(), "en");
    click(cx, "style-language-picker");
    assert_picker_search_prompt(cx, "Search options");
    click(cx, "style-option-System");
    let system = Language::System.resolved();
    let heading = system.translate("Language");
    assert!(screen(cx).is_some_and(|tree| tree.contains(heading)));
    cx.update(|_, app| assert_eq!(Style::current(app).language, Language::System));
    assert_eq!(&*gpui_component::locale(), system.locale_id());
    click(cx, "cancel-style");
    cx.update(|_, app| assert_eq!(Style::current(app).language, Language::En));
    assert!(screen(cx).is_some_and(|tree| tree.contains("16 px (default)")));
    pick_appearance_by_keyboard(
        cx,
        "style-text-size-picker",
        "Search options",
        "14",
        "style-option-14 px",
        "style-option-18 px",
    );
    assert_eq!(cx.update(|_, app| Style::current(app).size), 14);
    click(cx, "cancel-style");
    assert_eq!(cx.update(|_, app| Style::current(app).size), 16);
    assert!(!path.exists());
    for (width, height) in [(960., 560.), (1440., 900.), (1600., 900.)] {
        cx.simulate_resize(size(px(width), px(height)));
        super::settings::select_page(cx, Section::Appearance);
        click(cx, "style-language-picker");
        click(cx, "style-option-Tiếng Việt");
        click(cx, "style-color-scheme");
        click(cx, "style-option-Sáng");
        assert!(screen(cx).is_some_and(|tree| tree.contains("16 px (mặc định)")));
        pick_appearance_by_keyboard(
            cx,
            "style-text-size-picker",
            "Tìm tùy chọn",
            "18",
            "style-option-18 px",
            "style-option-14 px",
        );
        let apply = cx.debug_bounds("apply-style").unwrap();
        assert!(apply.bottom() <= px(height) && apply.right() <= px(width));
        if width < 1600. {
            click(cx, "cancel-style");
        }
    }
    click(cx, "style-light-theme-picker");
    cx.simulate_input("Flexoki Light");
    cx.run_until_parked();
    assert!(cx.debug_bounds("style-option-Solarized Light").is_none());
    click(cx, "style-option-Flexoki Light");
    cx.update(|_, app| assert_eq!(theme::active_palette(app), "Flexoki Light"));
    click(cx, "style-dark-theme-picker");
    cx.simulate_input("Tokyo Night");
    cx.run_until_parked();
    assert!(cx.debug_bounds("style-option-Ayu Dark").is_none());
    click(cx, "style-option-Tokyo Night");
    // Changing Dark theme while Color scheme is Light preserves Flexoki Light immediately.
    cx.update(|_, app| assert_eq!(theme::active_palette(app), "Flexoki Light"));
    click(cx, "apply-style");
    let saved = Style::parse(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved.language, Language::Vi);
    assert_eq!(saved.color_scheme, theme::Preference::Light);
    assert_eq!(saved.light_theme, appearance::LightTheme::FlexokiLight);
    assert_eq!(saved.dark_theme, appearance::DarkTheme::TokyoNight);
    assert_eq!(saved.size, 18);
    assert!(!temp.path().join("config.toml").exists());
    assert!(!temp.path().join("state.sqlite3").exists());
    cx.simulate_keystrokes("ctrl-j");
    assert!(screen(cx).is_some_and(|tree| tree.contains("Sao chép chẩn đoán")));
    cx.simulate_keystrokes("ctrl-j");
    assert!(screen(cx).is_some_and(|tree| tree.contains("Giao diện và trợ năng")));
    cx.simulate_keystrokes("ctrl-j");
    click(cx, "copy-diagnostics");
    let report = cx.update(|_, cx| {
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap()
    });
    assert!(report.contains("Studio") && !report.contains("state.sqlite3"));
    cx.simulate_keystrokes("escape");
    assert!(screen(cx).is_some_and(|tree| tree.contains("Giao diện và trợ năng")));
}

#[cfg(debug_assertions)]
#[gpui::test]
fn searched_font_previews_cancels_and_applies_without_changing_colors(cx: &mut TestAppContext) {
    use preferences::{FontCatalog, Style};

    const CHOSEN: &str = "Fixture Typographic Family";
    const UNCHOSEN: &str = "Private Unchosen Font Sentinel";
    cx.update(|cx| {
        FontCatalog::get_or_load(cx, |_| [CHOSEN, UNCHOSEN].map(str::to_owned).to_vec());
    });
    let temp = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(temp.path());
    let path = runtime.preferences_path();
    let (_, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Appearance);
    let original = cx.update(|_, cx| (Style::current(cx), cx.theme().background));
    let select_font = |cx: &mut gpui::VisualTestContext, query: &str| {
        click(cx, "style-font-picker");
        cx.simulate_input(query);
        cx.run_until_parked();
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
    };
    select_font(cx, "Typographic Family");
    cx.update(|_, cx| {
        let style = Style::current(cx);
        assert_eq!(style.font.family(), CHOSEN);
        assert_eq!(cx.theme().font_family, CHOSEN);
        assert_eq!(cx.theme().background, original.1);
    });
    assert!(!path.exists());

    click(cx, "cancel-style");
    assert_eq!(
        cx.update(|_, cx| (Style::current(cx), cx.theme().background)),
        original
    );
    assert!(!path.exists());

    select_font(cx, "Be Vietnam Pro");
    let bundled = cx.update(|_, app| Style::current(app));
    assert_eq!(bundled.font.family(), "Be Vietnam Pro");
    click(cx, "apply-style");
    let saved = std::fs::read_to_string(path).unwrap();
    assert!(!saved.contains(UNCHOSEN));
    assert_eq!(Style::parse(saved.as_bytes()), Some(bundled));
}

#[cfg(debug_assertions)]
#[gpui::test]
fn community_preview_and_reset_restore_the_actual_default_colors(cx: &mut TestAppContext) {
    use preferences::{Style, Typeface};
    let temp = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(temp.path());
    let path = runtime.preferences_path();
    let (_, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Appearance);
    assert!(cx.debug_bounds("style-Accent-0").is_none());
    let color = |cx: &mut gpui::VisualTestContext| {
        cx.update(|_, cx| (cx.theme().background, Style::current(cx)))
    };
    let default = color(cx);
    click(cx, "style-dark-theme-picker");
    cx.simulate_input("Ayu Dark");
    cx.run_until_parked();
    click(cx, "style-option-Ayu Dark");
    let (kit_bg, preview) = color(cx);
    assert_ne!(kit_bg, default.0);
    assert_eq!(preview.dark_theme, appearance::DarkTheme::AyuDark);
    assert_eq!(preview.font, Typeface::System);
    click(cx, "cancel-style");
    assert_eq!(color(cx), default);
    assert!(!path.exists());

    click(cx, "style-dark-theme-picker");
    cx.simulate_input("Catppuccin Mocha");
    cx.run_until_parked();
    click(cx, "style-option-Catppuccin Mocha");
    click(cx, "apply-style");
    let saved = Style::parse(&std::fs::read(&path).unwrap()).unwrap();
    let saved_appearance = color(cx);
    assert_eq!(saved_appearance.1, saved);
    assert_ne!(saved_appearance.0, default.0);
    click_reset_appearance_defaults(cx);
    assert_eq!(color(cx), default);
    click(cx, "cancel-style");
    assert_eq!(color(cx), saved_appearance);
    assert_eq!(Style::parse(&std::fs::read(&path).unwrap()), Some(saved));
}

#[cfg(debug_assertions)]
fn click_reset_appearance_defaults(cx: &mut gpui::VisualTestContext) {
    let form = cx.debug_bounds("settings-form-viewport");
    assert!(form.is_some(), "render the Settings form");
    let form = form.unwrap_or_default();
    let reset_visible = |cx: &mut gpui::VisualTestContext| {
        cx.debug_bounds("reset-style")
            .is_some_and(|reset| form.contains(&reset.center()))
    };
    if !reset_visible(cx) {
        cx.simulate_event(gpui::ScrollEvent {
            position: form.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-1500.))),
            modifiers: gpui::Modifiers::default(),
            touch_phase: gpui::TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        cx.run_until_parked();
        cx.update(|window, app| {
            window.draw(app).clear(app);
        });
    }
    assert!(reset_visible(cx), "Reset should be reachable in Settings");
    click(cx, "reset-style");
}

#[gpui::test]
fn quit_flushes_the_last_apply_even_if_the_first_save_is_delayed(cx: &mut TestAppContext) {
    use preferences::{Language, Style};
    let temp = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(temp.path());
    let path = runtime.preferences_path();
    let (root, window) = cx.add_window_view(|win, cx| StudioRoot::new(runtime, false, win, cx));
    let mut latest = window.update(|_, cx| Style::current(cx));
    latest.language = Language::Vi;
    latest.size = 18;
    root.update(window, |studio, cx| {
        // Block the queue before the first save. Neither task can reach disk before quit.
        studio.style_write = Some(cx.spawn(async |_, _| std::future::pending().await));
        studio.save_style(Style::current(cx), cx);
        cx.set_global(latest.clone());
        studio.save_style(Style::current(cx), cx);
        cx.set_global(Style::default()); // A later uncommitted preview.
    });
    assert!(!path.exists());
    cx.quit();
    assert_eq!(Style::parse(&std::fs::read(path).unwrap()), Some(latest));
}

#[cfg(debug_assertions)]
#[gpui::test]
fn settings_search_and_discard_return_to_the_named_timer(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(temp.path());
    let (_, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    super::settings::focus_search(cx);
    cx.simulate_input("dong bo");
    assert!(screen(cx).is_some_and(
        |tree| tree.contains("Daily sync times") && !tree.contains("Paste GP_AUTH_DATA")
    ));
    super::settings::select_page(cx, Section::Schedule);
    click(cx, "timer-1");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("12:3");
    let tree = screen(cx).unwrap();
    assert!(tree.contains("12:3") && tree.contains("Unsaved changes"));
    let timer = cx.update(|window, cx| window.focused(cx).unwrap());
    cx.simulate_keystrokes("alt-1");
    let tree = screen(cx).unwrap();
    assert!(tree.contains("Keep editing"));
    cx.simulate_keystrokes("escape");
    cx.update(|window, _| assert!(timer.is_focused(window)));
    cx.simulate_input("4");
    assert!(
        screen(cx).is_some_and(|tree| tree.contains("12:34") && tree.contains("Daily sync times"))
    );
    assert!(!temp.path().join("config.toml").exists());
}
