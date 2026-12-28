#[gpui::test]
fn theme_control_cycles_and_changes_the_active_palette(cx: &mut TestAppContext) {
    use gpui::Modifiers;
    use gpui_component::{ThemeMode, ThemeRegistry};

    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    let (studio, cx) = cx.add_window_view(|window, cx| StudioRoot::new(runtime, true, window, cx));
    cx.run_until_parked();
    let system_mode = ThemeMode::from(cx.update(|window, _| window.appearance()));
    for (expected, mode) in [
        (theme::Preference::Light, ThemeMode::Light),
        (theme::Preference::System, system_mode),
        (theme::Preference::Dark, ThemeMode::Dark),
    ] {
        let button = cx
            .debug_bounds("studio-theme")
            .expect("render the theme control");
        cx.simulate_click(button.center(), Modifiers::default());
        studio.update(cx, |studio, cx| {
            let _palette = paint_scope(cx);
            assert_eq!(studio.color_scheme, expected);
            let mut kit_default = Theme::default();
            let config = match mode {
                ThemeMode::Light => ThemeRegistry::global(cx).default_light_theme(),
                ThemeMode::Dark => ThemeRegistry::global(cx).default_dark_theme(),
            };
            kit_default.apply_config(config);
            let kit = cx.theme();
            assert_eq!(kit.background, kit_default.background, "{expected:?}");
            assert_eq!(
                kit.tokens.background.color, kit_default.tokens.background.color,
                "{expected:?}"
            );
            assert_eq!(kit.button_primary, kit_default.button_primary);
            assert_eq!(Theme::global(cx).mode, mode);
        });
    }
}

#[gpui::test]
fn escaping_keyboard_opened_launcher_restores_its_button_and_workspace_shortcuts(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    cx.run_until_parked();
    // Kit buttons activate on key-up; simulate_keystrokes sends only key-down.
    let enter = |cx: &mut gpui::VisualTestContext| {
        let keystroke = gpui::Keystroke::parse("enter").expect("valid activation key");
        cx.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
    };
    cx.simulate_keystrokes("alt-4 tab tab");
    enter(cx);
    cx.run_until_parked();
    assert!(studio.read_with(cx, |studio, _| studio.launcher_open()));
    cx.simulate_keystrokes("alt-5");
    assert_eq!(
        studio.read_with(cx, |studio, _| studio.page),
        Workspace::Photos
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(studio.read_with(cx, |studio, _| !studio.launcher_open()));
    enter(cx);
    cx.run_until_parked();
    assert!(
        studio.read_with(cx, |studio, _| studio.launcher_open()),
        "Enter must reopen the launcher from its restored button"
    );
    cx.simulate_keystrokes("escape alt-5");
    cx.run_until_parked();
    assert_eq!(
        studio.read_with(cx, |studio, _| studio.page),
        Workspace::Albums
    );
}

#[gpui::test]
fn one_escape_with_a_query_restores_the_same_focus_in_the_kit_studio(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| {
        StudioRoot::entity(root).expect("mount the Studio inside Kit")
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("6 tab");
    let prior = cx.update(|window, cx| window.focused(cx).expect("focus the workspace"));
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    });
    cx.run_until_parked();
    cx.simulate_input("Photo");
    cx.run_until_parked();
    assert!(studio.read_with(cx, |studio, _| studio.launcher_open()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    studio.update(cx, |studio, _| {
        assert!(!studio.launcher_open());
        assert_eq!(studio.page, Workspace::Settings);
        assert!(studio.pending_route.is_none());
    });
    cx.update(|window, _| assert!(prior.is_focused(window)));
}

#[gpui::test]
fn dismissing_the_unsaved_prompt_keeps_the_studio_shortcut_usable(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| {
        StudioRoot::entity(root).expect("mount the Studio inside Kit")
    });
    let shortcut = if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    };
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    for dismiss in ["enter", "escape"] {
        cx.update(|window, cx| {
            studio.update(cx, |studio, cx| {
                assert_eq!(studio.page, Workspace::Settings);
                // Mount the real pending prompt without changing or saving preferences.
                studio.pending_route = Some(StudioRoute::Workspace(Workspace::Issues));
                studio.focus.focus(window, cx);
                studio.open_discard(window, cx);
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(
                studio.read(cx).discard_keep_focus.is_focused(window),
                "Keep editing must be initially focused"
            );
        });
        assert!(press_key(cx, dismiss).is_some());
        cx.run_until_parked();
        cx.update(|window, cx| {
            let studio = studio.read(cx);
            assert!(studio.pending_route.is_none());
            assert_eq!(studio.page, Workspace::Settings);
            assert!(studio.focus.is_focused(window));
        });
        cx.simulate_keystrokes(shortcut);
        assert!(studio.read_with(cx, |studio, _| studio.launcher_open()));
        cx.simulate_keystrokes("escape");
        assert!(studio.read_with(cx, |studio, _| !studio.launcher_open()));
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
fn launcher_refresh_reloads_the_visible_album_roster_only_on_enter(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let db = w2g_db::SyncDatabase::open(temp.path().join("state.sqlite3"))
        .expect("open fixture database");
    let runtime = fixture_runtime(temp.path());
    let (root, cx) =
        cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime.clone(), true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    cx.simulate_accessibility_activation();
    cx.simulate_keystrokes("alt-5");
    cx.run_until_parked();
    assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Albums));
    assert!(cx.debug_bounds("album-roster-row-0").is_none());

    let name = "Refresh roster fixture";
    db.albums
        .create_album_entry(&w2g_core::config_profiles::AlbumEntry::new(
            name,
            vec!["99000001".to_owned()],
        ))
        .expect("add one synthetic album outside Studio");
    let config = runtime.get_config_sync();
    let launcher = if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    };
    for key in ["escape", "enter"] {
        cx.simulate_keystrokes(launcher);
        cx.run_until_parked();
        cx.simulate_input("Refresh Studio");
        cx.run_until_parked();
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        assert!(
            studio.read_with(cx, |studio, _| !studio.launcher_open()),
            "{key}"
        );
        assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Albums));
        assert_eq!(
            cx.debug_bounds("album-roster-row-0").is_some(),
            key == "enter"
        );
    }
    assert!(screen(cx).is_some_and(|tree| tree.contains(name)));
    assert_eq!(runtime.get_config_sync(), config);
    assert!(runtime.app_state_sync().active_job.is_none());
}

#[gpui::test]
fn launcher_search_cycles_the_theme_without_switching_workspaces(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    cx.simulate_keystrokes("ctrl-k");
    studio.update(cx, |studio, _| {
        assert_eq!(studio.page, Workspace::Settings);
        assert_eq!(studio.color_scheme, theme::Preference::Dark);
        assert!(studio.launcher_open());
    });
    cx.simulate_input("appearance theme");
    cx.simulate_keystrokes("enter");
    studio.update(cx, |studio, cx| {
        let _palette = paint_scope(cx);
        let mut expected_light = Theme::default();
        expected_light
            .apply_config(gpui_component::ThemeRegistry::global(cx).default_light_theme());
        assert_eq!(studio.color_scheme, theme::Preference::Light);
        assert_eq!(cx.theme().background, expected_light.background);
        assert_eq!(studio.page, Workspace::Settings);
        assert!(!studio.launcher_open());
    });
}

#[cfg(debug_assertions)]
#[gpui::test]
fn photo_notices_never_appear_outside_photos(cx: &mut TestAppContext) {
    assert!(
        check_notice_routes(cx).is_some(),
        "Studio fixture should mount"
    );
}

#[cfg(debug_assertions)]
fn check_notice_routes(cx: &mut TestAppContext) -> Option<()> {
    const EARLY: &str = "Private photo detail fixture";
    const LATE: &str = "Private late photo detail fixture";
    let clock = cx.executor();
    let temp = tempfile::tempdir().ok()?;
    let runtime = fixture_runtime(temp.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root))?;
    let dashboard = studio.read_with(cx, |studio, _| studio.dashboard.clone());
    dashboard.update(cx, |_, cx| {
        cx.emit(NoticeEvent::Show(
            NoticeSource::Sync,
            NoticeLevel::Success,
            "Sync result fixture".into(),
        ));
    });
    cx.simulate_keystrokes("4");
    cx.run_until_parked();
    let photos = studio.read_with(cx, |studio, _| studio.photos.clone())?;
    photos.update(cx, |_, cx| {
        cx.emit(NoticeEvent::Show(
            NoticeSource::Photos,
            NoticeLevel::Error,
            EARLY.into(),
        ));
    });
    assert_photo_notice_projection(cx, EARLY, true)?;
    let mounted = cx.update(WindowExt::notifications);
    assert_eq!(mounted.len(), 2);

    cx.simulate_keystrokes("1");
    let first_frame = cx.update(|window, app| {
        window.draw(app).clear(app);
        window.debug_a11y_tree_json()
    })?;
    assert!(
        !first_frame.contains(EARLY),
        "first frame outside Photos is redacted"
    );
    assert_photo_notice_projection(cx, EARLY, false)?;
    clock.advance_clock(std::time::Duration::from_millis(199));
    assert_photo_notice_projection(cx, EARLY, false)?;
    assert!(
        cx.update(|window, app| {
            let exiting = window.notifications(app);
            mounted.iter().all(|note| exiting.contains(note))
        }),
        "private content is redacted even while the exiting toast is retained"
    );
    cx.simulate_keystrokes("6");
    assert_photo_notice_projection(cx, EARLY, false)?;
    cx.simulate_keystrokes("4");
    assert_photo_notice_projection(cx, EARLY, true)?;

    // A completion from the unmounted Photos pane still belongs there.
    cx.simulate_keystrokes("6");
    cx.run_until_parked();
    photos.update(cx, |_, cx| {
        cx.emit(NoticeEvent::Show(
            NoticeSource::Photos,
            NoticeLevel::Warning,
            LATE.into(),
        ));
    });
    assert_photo_notice_projection(cx, LATE, false)?;
    cx.simulate_keystrokes("4");
    assert_photo_notice_projection(cx, LATE, true)?;
    assert!(
        !screen(cx)?.contains(EARLY),
        "new completion replaced the old one"
    );
    Some(())
}

#[cfg(debug_assertions)]
fn assert_photo_notice_projection(
    cx: &mut gpui::VisualTestContext,
    private_message: &str,
    in_photos: bool,
) -> Option<()> {
    let tree = screen(cx)?;
    assert!(
        tree.contains("Sync result fixture"),
        "global Sync remains visible"
    );
    assert_eq!(tree.contains(private_message), in_photos);
    assert_eq!(cx.debug_bounds("studio-notice-photos").is_some(), in_photos);
    Some(())
}
