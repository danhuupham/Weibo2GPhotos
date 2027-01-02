#[gpui::test]
fn settings_search_routes_visible_english_and_vietnamese_labels(cx: &mut TestAppContext) {
    assert_eq!(
        check_localized_settings_search(cx),
        Some(()),
        "search Settings in English and Vietnamese"
    );
}

fn check_localized_settings_search(cx: &mut TestAppContext) -> Option<()> {
    use Section::{Appearance, Connections, Schedule};

    let (studio, cx, _temp) = compact_settings(cx, Language::Vi)?;
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    let focus = pane.read_with(cx, |pane, app| pane.settings.focus_handle(app));
    focus_search(cx);
    for (query, page) in [
        ("dong bo", Schedule),
        ("Đồng bộ", Schedule),
        ("syn", Schedule),
        ("sch", Schedule),
        ("Check Now", Schedule),
        ("Kiểm tra ngay", Schedule),
        ("Also move archived uploads to Trash", Schedule),
        (
            "Chuyển cả ảnh đã tải lên trong kho lưu trữ vào thùng rác",
            Schedule,
        ),
        ("Ayu Dark", Appearance),
        ("color sch", Appearance),
        ("Chế độ màu", Appearance),
        ("Solarized", Appearance),
        ("Default font", Appearance),
        ("Phông chữ mặc định", Appearance),
        ("phong chu mac dinh", Appearance),
        ("Reset to defaults", Appearance),
        ("appearance accessibility", Appearance),
        ("sync times", Schedule),
        ("Sync interval in hours", Schedule),
        ("cleanup interval", Schedule),
        ("Giờ dọn dẹp mỗi ngày", Schedule),
        ("gio dong bo moi ngay", Schedule),
        ("Weibo cookie", Connections),
        ("Google Photos token", Connections),
        ("Đăng nhập bằng QR", Connections),
        ("Connect Google Photos", Connections),
        ("Kết nối Google Photos", Connections),
        ("ket noi google photos", Connections),
    ] {
        // Use the real Search input with the test platform's Unicode clipboard.
        cx.update(|_, app| {
            app.write_to_clipboard(gpui::ClipboardItem::new_string(query.into()));
        });
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        redraw(cx);
        assert!(cx.update(|window, _| focus.is_focused(window)), "{query}");
        for (section, selector) in [
            (Schedule, "timer-0"),
            (Appearance, "style-light-theme-picker"),
            (Connections, "settings-connections-content"),
        ] {
            assert_eq!(
                cx.debug_bounds(selector).is_some(),
                page == section,
                "{query}: {section:?}"
            );
        }
    }
    Some(())
}

#[gpui::test]
fn launcher_opens_matching_settings_group_without_discarding_drafts(cx: &mut TestAppContext) {
    assert_eq!(check_launcher_settings_route(cx), Some(()));
}

fn check_launcher_settings_route(cx: &mut TestAppContext) -> Option<()> {
    let (studio, cx, _temp) = compact_settings(cx, Language::Vi)?;
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    select_page(cx, Section::Appearance);
    click(cx, "style-color-scheme")?;
    click(cx, "style-option-Sáng")?;
    focus_search(cx);
    cx.simulate_input("theme");
    redraw(cx);
    assert!(cx.debug_bounds("style-light-theme-picker").is_some());
    assert!(cx.debug_bounds("style-dark-theme-picker").is_some());
    let center = cx.debug_bounds("settings-form-viewport")?.center();
    scroll_at(cx, center, -1_500.);
    assert!(
        cx.debug_bounds("settings-form-viewport")?
            .contains(&cx.debug_bounds("reset-style")?.center())
    );

    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    });
    redraw(cx);
    cx.simulate_input("don dep dinh ky");
    assert!(tree(cx)?.contains("Cài đặt · Đồng bộ và lịch chạy"));
    cx.simulate_keystrokes("enter");
    redraw(cx);
    assert!(cx.debug_bounds("studio-launcher").is_none());
    assert!(cx.debug_bounds("timer-0").is_some());
    assert!(cx.debug_bounds("style-color-scheme").is_none());
    assert!(
        cx.debug_bounds("settings-form-viewport")?
            .contains(&cx.debug_bounds("timer-0")?.center())
    );
    assert!(pane.read_with(cx, |pane, app| {
        pane.previewing() && pane.settings.read(app).query(app).is_empty()
    }));

    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    });
    redraw(cx);
    cx.simulate_input("ngon ngu");
    assert!(tree(cx)?.contains("Cài đặt · Giao diện và ngôn ngữ"));
    cx.simulate_keystrokes("enter");
    redraw(cx);
    assert!(cx.debug_bounds("style-language-picker").is_some());
    assert!(cx.debug_bounds("style-color-scheme").is_some());
    assert!(pane.read_with(cx, |pane, _| pane.previewing()));
    Some(())
}

#[gpui::test]
fn empty_settings_search_keeps_focus_and_appearance_draft(cx: &mut TestAppContext) {
    assert_eq!(
        check_empty_settings_search(cx),
        Some(()),
        "use Settings search, clear it, and cancel an existing appearance draft"
    );
}

fn check_empty_settings_search(cx: &mut TestAppContext) -> Option<()> {
    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    let (studio, cx, _temp) = compact_settings(cx, Language::Vi)?;
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    let focus = pane.read_with(cx, |pane, app| pane.settings.focus_handle(app));
    let original = cx.update(|_, app| Style::current(app).color_scheme);
    select_page(cx, Section::Appearance);
    click(cx, "style-color-scheme")?;
    click(cx, "style-option-Sáng")?;
    let apply = cx.debug_bounds("apply-style")?;
    let cancel = cx.debug_bounds("cancel-style")?;
    assert!(cx.debug_bounds("settings-no-results").is_none());

    focus_search(cx);
    cx.simulate_input("qzxqzx");
    let results = tree(cx)?;
    let empty = cx.debug_bounds("settings-no-results")?;
    let viewport = cx.debug_bounds("settings-form-viewport")?;
    assert!(viewport.contains(&empty.center()));
    assert!(results.contains("Tìm kiếm…"));
    assert!(results.contains("Không có cài đặt phù hợp"));
    assert!(cx.update(|window, _| focus.is_focused(window)));
    assert_eq!(cx.debug_bounds("apply-style"), Some(apply));
    assert_eq!(cx.debug_bounds("cancel-style"), Some(cancel));

    cx.simulate_keystrokes("escape");
    redraw(cx);
    assert!(cx.debug_bounds("settings-no-results").is_none());
    assert!(!tree(cx)?.contains("Không có cài đặt phù hợp"));
    assert!(cx.update(|window, _| focus.is_focused(window)));
    cx.simulate_input("cỡ chữ");
    redraw(cx);
    assert_eq!(
        pane.read_with(cx, |pane, app| pane.settings.read(app).query(app)),
        "cỡ chữ"
    );
    assert!(cx.debug_bounds("style-light-theme-picker").is_some());
    assert!(cx.debug_bounds("style-dark-theme-picker").is_some());
    assert!(cx.debug_bounds("settings-no-results").is_none());
    assert_eq!(cx.debug_bounds("apply-style"), Some(apply));
    assert_eq!(cx.debug_bounds("cancel-style"), Some(cancel));
    assert_eq!(
        cx.update(|_, app| Style::current(app).color_scheme),
        Preference::Light
    );

    click(cx, "cancel-style")?;
    assert_eq!(
        cx.update(|_, app| Style::current(app).color_scheme),
        original
    );
    Some(())
}

fn compact_settings(
    cx: &mut TestAppContext,
    language: Language,
) -> Option<(
    Entity<StudioRoot>,
    &mut VisualTestContext,
    tempfile::TempDir,
)> {
    let temp = tempfile::tempdir().ok()?;
    let runtime = DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        temp.path().join("state.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    let studio = root.read_with(cx, |kit, _| StudioRoot::entity(kit))?;
    cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            let mut style = Style::current(cx);
            style.language = language;
            style.size = 18;
            style.reduce_motion = true;
            studio.change_style(style, window, cx);
        });
    });
    cx.simulate_keystrokes("6");
    redraw(cx);
    Some((studio, cx, temp))
}
