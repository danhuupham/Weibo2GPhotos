#[gpui::test]
fn readonly_settings_routes_preserve_hidden_drafts_and_save_scope(cx: &mut TestAppContext) {
    assert_eq!(check_readonly_routes(cx), Some(()));
}

fn check_readonly_routes(cx: &mut TestAppContext) -> Option<()> {
    let (studio, cx, temp) = compact_settings(cx, Language::Vi)?;
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    let config = temp.path().join("config.toml");
    let original = "[desktop]\nlive_watch_interval_minutes = 60\nclose_to_tray = false\n";
    std::fs::write(&config, original).ok()?;
    pane.update_in(cx, |pane, window, cx| {
        let mut app = fixture();
        app.schedule.live_watch_interval_minutes = 60;
        app.schedule.close_to_tray = false;
        pane.flags
            .bind_general(GeneralSettings::from(&app.schedule));
        pane.bind_schedule_for_test(&app.schedule, window, cx);
        pane.app = Some(app);
        pane.flags.close_to_tray = true;
        pane.timers[TimerField::WatchMinutes as usize]
            .update(cx, |input, cx| input.set_value("37", window, cx));
        pane.refresh_dirty_for_test(cx);
        let mut style = Style::current(cx);
        style.color_scheme = if style.color_scheme == Preference::Light {
            Preference::Dark
        } else {
            Preference::Light
        };
        pane.preview(style, cx);
        assert!(pane.general_dirty_for_test() && pane.schedule_dirty && pane.previewing());
    });
    redraw(cx);
    let preview = cx.update(|_, app| Style::current(app));
    focus_search(cx);
    cx.simulate_input("chan doan");
    redraw(cx);
    assert!(cx.debug_bounds("settings-storage-content").is_some());
    assert!(cx.debug_bounds("settings-advanced-content").is_none());
    let save = if cfg!(target_os = "macos") {
        "cmd-s"
    } else {
        "ctrl-s"
    };
    cx.simulate_keystrokes(save);
    redraw(cx);
    assert_eq!(std::fs::read(&config).ok()?.as_slice(), original.as_bytes());
    let launcher = if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    };
    for (query, label, visible, hidden) in [
        (
            "tep cau hinh",
            "Cài đặt · Hệ thống · Tệp và chẩn đoán",
            "settings-storage-content",
            "settings-connections-content",
        ),
        (
            "local database",
            "Cài đặt · Hệ thống · Tệp và chẩn đoán",
            "settings-storage-content",
            "settings-connections-content",
        ),
        (
            "ket noi",
            "Cài đặt · Tài khoản",
            "settings-connections-content",
            "settings-storage-content",
        ),
    ] {
        cx.simulate_keystrokes(launcher);
        redraw(cx);
        cx.simulate_input(query);
        assert!(tree(cx)?.contains(label), "Launcher must find {query}");
        cx.simulate_keystrokes("enter");
        redraw(cx);
        assert!(cx.debug_bounds(visible).is_some() && cx.debug_bounds(hidden).is_none());
        cx.simulate_keystrokes(save);
        redraw(cx);
        assert_eq!(std::fs::read(&config).ok()?.as_slice(), original.as_bytes());
        assert!(pane.read_with(cx, |pane, app| {
            pane.general_dirty_for_test()
                && pane.schedule_dirty
                && pane.previewing()
                && pane.settings.read(app).query(app).is_empty()
                && pane.timers[TimerField::WatchMinutes as usize]
                    .read(app)
                    .value()
                    == "37"
        }));
        assert_eq!(cx.update(|_, app| Style::current(app)), preview);
    }
    Some(())
}

#[gpui::test]
fn clearing_settings_search_keeps_the_matching_page_and_search_focus(cx: &mut TestAppContext) {
    assert_eq!(check_clear_result_focus(cx), Some(()));
}

fn check_clear_result_focus(cx: &mut TestAppContext) -> Option<()> {
    let (studio, cx, _temp) = compact_settings(cx, Language::En)?;
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    let focus = pane.read_with(cx, |pane, app| pane.settings.focus_handle(app));
    select_page(cx, Section::General);
    focus_search(cx);
    cx.simulate_input("watch");
    redraw(cx);
    click(cx, "settings-watch-switch")?;
    click(cx, "settings-watch-switch")?;
    assert!(!cx.update(|window, _| focus.is_focused(window)));
    focus_search(cx);
    cx.simulate_keystrokes("escape");
    redraw(cx);
    assert!(cx.debug_bounds("settings-watch-switch").is_some());
    assert!(
        cx.update(|window, _| focus.is_focused(window)),
        "clearing search must focus the persistent search input"
    );
    Some(())
}

#[gpui::test]
fn section_navigation_replaces_unmounted_switch_focus_for_the_save_shortcut(
    cx: &mut TestAppContext,
) {
    assert_eq!(check_section_switch_focus(cx), Some(()));
}

fn check_section_switch_focus(cx: &mut TestAppContext) -> Option<()> {
    let (studio, cx, temp) = compact_settings(cx, Language::En)?;
    let config = temp.path().join("config.toml");
    std::fs::write(
        &config,
        "[desktop]\nlive_watch_enabled = false\nlive_watch_interval_minutes = 60\n",
    )
    .ok()?;
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    select_page(cx, Section::Schedule);
    pane.update_in(cx, |pane, window, cx| {
        let mut app = fixture();
        app.schedule.live_watch_enabled = false;
        app.schedule.live_watch_interval_minutes = 60;
        pane.flags
            .bind_general(GeneralSettings::from(&app.schedule));
        pane.bind_schedule_for_test(&app.schedule, window, cx);
        pane.app = Some(app);
        pane.timers[TimerField::WatchMinutes as usize]
            .update(cx, |input, cx| input.set_value("37", window, cx));
        pane.refresh_dirty_for_test(cx);
        cx.notify();
    });
    redraw(cx);
    click(cx, "settings-watch-switch")?;
    assert!(pane.read_with(cx, |pane, _| pane.flags.watch));
    click(cx, "settings-watch-switch")?;
    assert!(!pane.read_with(cx, |pane, _| pane.flags.watch));
    let switch = cx.update(|window, app| window.focused(app))?;
    let form = cx.debug_bounds("settings-form-viewport")?;
    cx.simulate_click(form.origin + point(px(80.), px(80.)), Modifiers::default());
    redraw(cx);
    assert!(
        pane.read_with(cx, |pane, app| pane.settings.read(app).selected_index()
            == section_index(Section::General))
    );
    assert!(
        cx.update(|window, app| window.focused(app).is_some() && !switch.is_focused(window)),
        "section navigation must replace the unmounted switch focus"
    );
    select_page(cx, Section::Schedule);
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-s"
    } else {
        "ctrl-s"
    });
    redraw(cx);
    let saved = w2g_core::config::load_config_doc(&config).ok()?.desktop;
    assert_eq!(saved.live_watch_interval_minutes, 37);
    assert!(!saved.live_watch_enabled);
    Some(())
}

#[gpui::test]
fn general_partial_save_does_not_accept_an_unreadable_config_fallback(cx: &mut TestAppContext) {
    let Some((studio, cx, _temp)) = compact_settings(cx, Language::En) else {
        panic!("mount actual Settings");
    };
    let pane = studio
        .read_with(cx, |studio, _| studio.settings.clone())
        .unwrap();
    pane.update_in(cx, |pane, window, cx| {
        let mut initial = fixture();
        initial.schedule.run_at_login = false;
        initial.schedule.close_to_tray = false;
        pane.flags
            .bind_general(GeneralSettings::from(&initial.schedule));
        pane.bind_schedule_for_test(&initial.schedule, window, cx);
        pane.app = Some(initial.clone());
        pane.flags.start_at_login = true;
        pane.flags.close_to_tray = true;
        assert!(pane.general_dirty_for_test());
        pane.general_error = Some(
            "Run at login changed, but the general settings were not saved: fixture failure"
                .to_owned(),
        );

        // Registry now reflects the actual successful startup change,
        // but the unreadable config reports the default tray value.
        let mut invalid = initial.clone();
        invalid.schedule.run_at_login = true;
        invalid.schedule.close_to_tray = true;
        invalid.config_error = Some("fixture config unreadable".to_owned());
        pane.reconcile_schedule_for_test(&invalid.schedule, false, window, cx);
        pane.app = Some(invalid);
        pane.refresh_dirty_for_test(cx);
        assert!(
            pane.general_dirty_for_test(),
            "unsaved tray must not look saved after a partial write"
        );
        assert!(!pane.general_flags_editable_for_test());
        assert_eq!(
            pane.general_request_for_test(),
            Some(GeneralUpdateReq {
                run_at_login: None,
                close_to_tray: Some(true)
            })
        );

        let mut restored = initial;
        restored.schedule.run_at_login = true;
        pane.reconcile_schedule_for_test(&restored.schedule, true, window, cx);
        pane.app = Some(restored);
        pane.refresh_dirty_for_test(cx);
        assert!(pane.general_dirty_for_test() && pane.general_flags_editable_for_test());
        assert_eq!(
            pane.general_request_for_test(),
            Some(GeneralUpdateReq {
                run_at_login: None,
                close_to_tray: Some(true)
            })
        );
        pane.revert_general_for_test(cx);
        assert!(!pane.general_dirty_for_test());
        assert!(pane.flags.start_at_login);
        assert!(!pane.flags.close_to_tray);
        assert!(pane.general_error.is_none());

        // A first snapshot from an unreadable config is not an editable baseline.
        pane.app = None;
        pane.last_valid_tray = None;
        let mut unreadable = fixture();
        unreadable.schedule.close_to_tray = true;
        unreadable.config_error = Some("fixture initial unreadable config".to_owned());
        pane.reconcile_schedule_for_test(&unreadable.schedule, false, window, cx);
        pane.app = Some(unreadable);
        assert!(pane.saved_general_for_test().is_none());
        assert!(!pane.general_flags_editable_for_test());
        assert!(!pane.general_dirty_for_test());
    });
}

#[gpui::test]
fn discarding_settings_reverts_the_unsent_group_during_another_save(cx: &mut TestAppContext) {
    let Some((studio, cx, _temp)) = compact_settings(cx, Language::En) else {
        panic!("mount actual Settings");
    };
    let pane = studio
        .read_with(cx, |studio, _| studio.settings.clone())
        .unwrap();
    for saving in [Section::Schedule, Section::General] {
        pane.update_in(cx, |pane, window, cx| {
            let mut app = fixture();
            app.schedule.close_to_tray = false;
            pane.flags
                .bind_general(GeneralSettings::from(&app.schedule));
            pane.bind_schedule_for_test(&app.schedule, window, cx);
            pane.app = Some(app);
            pane.flags.close_to_tray = true;
            pane.timers[TimerField::WatchMinutes as usize]
                .update(cx, |input, cx| input.set_value("37", window, cx));
            pane.refresh_dirty_for_test(cx);
            assert!(pane.general_dirty_for_test() && pane.schedule_dirty);
            pane.begin_settings_save_for_test(saving, cx);
            // The Studio discard confirmation calls this same handler.
            pane.revert(window, cx);
            assert_eq!(pane.saving_settings, Some(saving));
            assert_eq!(pane.general_dirty_for_test(), saving == Section::General);
            assert_eq!(pane.schedule_dirty, saving == Section::Schedule);
            pane.finish_settings_save_for_test(cx);
        });
    }
}

#[gpui::test]
fn discard_smoke_reaches_both_timers_from_the_settings_tree(cx: &mut TestAppContext) {
    assert_eq!(check_discard_navigation(cx), Some(()));
}

fn check_discard_navigation(cx: &mut TestAppContext) -> Option<()> {
    let (studio, cx, temp) = compact_settings(cx, Language::En)?;
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    pane.update_in(cx, |pane, window, cx| {
        let app = fixture();
        pane.bind_schedule_for_test(&app.schedule, window, cx);
        pane.app = Some(app);
        cx.notify();
    });
    // The native Windows and Linux discard journeys follow this tree focus.
    focus_search(cx);
    for (key, title) in [("tab", "Accounts"), ("down", "Sync & schedules")] {
        cx.simulate_keystrokes(key);
        let view: serde_json::Value = serde_json::from_str(&tree(cx)?).ok()?;
        let active = &view["nodes"][view["active_descendant_focus"].as_str()?]["aria"];
        assert_eq!(active["role"], "TreeItem");
        assert_eq!(active["label"], title);
    }
    cx.simulate_keystrokes("enter");
    let focus = pane.read_with(cx, |pane, app| {
        pane.timers[TimerField::WatchMinutes as usize].focus_handle(app)
    });
    tab_to_focus(cx, &focus, "tab")?;
    let view: serde_json::Value = serde_json::from_str(&tree(cx)?).ok()?;
    let active = &view["nodes"][view["gpui_focus"].as_str()?]["aria"];
    assert_eq!(active["label"], TimerField::WatchMinutes.name());

    let picker = pane.read_with(cx, |pane, _| pane.daily_picker_for_test(false));
    let focus = picker.read_with(cx, |picker, app| picker.focus_handle(app));
    tab_to_focus(cx, &focus, "tab")?;
    let view: serde_json::Value = serde_json::from_str(&tree(cx)?).ok()?;
    let active = &view["nodes"][view["gpui_focus"].as_str()?]["aria"];
    assert_eq!(active["role"], "TimeInput");

    // The segmented picker has a well-formed value and Add commits it to the
    // draft; reaching the same button twice cannot create duplicate daily slots.
    let slot = picker.read_with(cx, |picker, _| picker.time().strftime("%H:%M").to_string());
    for _ in 0..2 {
        // The first insertion adds a row above the picker. Reveal the actual
        // button again inside Kit's scroll clip, not the outer Settings pane;
        // its old offscreen coordinates can overlap the sticky Save button.
        let clip = cx.debug_bounds("scrollbar-overlay")?;
        let add = cx.debug_bounds("sync-toggle-add-time")?;
        if add.intersect(&clip) != add {
            scroll_at(
                cx,
                clip.center(),
                f32::from(clip.center().y - add.center().y),
            );
        }
        let add = cx.debug_bounds("sync-toggle-add-time")?;
        assert_eq!(add.intersect(&clip), add);
        click(cx, "sync-toggle-add-time")?;
        let request = pane
            .read_with(cx, SettingsPane::schedule_request_for_test)
            .ok()?;
        assert_eq!(
            request.auto_sync_times.as_slice(),
            std::slice::from_ref(&slot)
        );
        assert_eq!(request.auto_sync_interval_hours, 0);
        assert!(request.auto_sync_interval_start.is_none());
        assert!(pane.read_with(cx, |pane, _| pane.schedule_dirty));
        assert!(
            !temp.path().join("config.toml").exists(),
            "Add time must not save the draft"
        );
    }
    Some(())
}

#[gpui::test]
fn general_settings_is_separate_from_the_schedule_draft(cx: &mut TestAppContext) {
    assert_eq!(check_general_settings(cx), Some(()));
}

fn check_general_settings(cx: &mut TestAppContext) -> Option<()> {
    let (studio, cx, temp) = compact_settings(cx, Language::En)?;
    let config = temp.path().join("config.toml");
    let original = "[desktop]\nlive_watch_enabled = false\nlive_watch_interval_minutes = 60\nclose_to_tray = false\n";
    std::fs::write(&config, original).ok()?;
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    select_page(cx, Section::Schedule);
    pane.update_in(cx, |pane, window, cx| {
        let mut app = fixture();
        app.schedule.live_watch_enabled = false;
        app.schedule.live_watch_interval_minutes = 60;
        app.schedule.close_to_tray = false;
        pane.flags
            .bind_general(GeneralSettings::from(&app.schedule));
        pane.bind_schedule_for_test(&app.schedule, window, cx);
        pane.app = Some(app);
        pane.timers[TimerField::WatchMinutes as usize]
            .update(cx, |input, cx| input.set_value("37", window, cx));
        pane.refresh_dirty_for_test(cx);
        cx.notify();
    });
    redraw(cx);
    assert!(pane.read_with(cx, |pane, _| pane.schedule_dirty));
    assert!(tree(cx)?.contains("• Sync & schedules · Unsaved changes"));
    assert!(cx.debug_bounds("settings-close-to-tray").is_none());
    select_page(cx, Section::General);
    assert!(cx.debug_bounds("timer-0").is_none());
    let save = if cfg!(target_os = "macos") {
        "cmd-s"
    } else {
        "ctrl-s"
    };
    cx.simulate_keystrokes(save);
    redraw(cx);
    assert_eq!(std::fs::read_to_string(&config).ok()?, original);
    select_page(cx, Section::Schedule);
    assert!(pane.read_with(cx, |pane, app| {
        pane.schedule_dirty
            && pane.timers[TimerField::WatchMinutes as usize]
                .read(app)
                .value()
                == "37"
    }));
    // Dirty General and Schedule must each survive saving the other.
    // Only Windows exposes the real startup/window form; never alter
    // a real startup registration during the test.
    select_page(cx, Section::General);
    if cfg!(windows) {
        check_windows_general_draft(cx, &pane, &config, save)?;
    } else {
        assert!(cx.debug_bounds("settings-save-general").is_none());
        assert!(tree(cx)?.contains("Linux Studio has no tray"));
        // An external General preference may change while this
        // platform's hidden setting remains unavailable.
        let updated = original.replace("close_to_tray = false", "close_to_tray = true");
        std::fs::write(&config, updated).ok()?;
        select_page(cx, Section::Schedule);
        cx.simulate_keystrokes(save);
        redraw(cx);
        let saved = w2g_core::config::load_config_doc(&config).ok()?.desktop;
        assert!(saved.close_to_tray);
        assert_eq!(saved.live_watch_interval_minutes, 37);
    }

    // Search in unaccented Vietnamese opens the General group.
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    });
    redraw(cx);
    assert!(
        studio.read_with(cx, |studio, _| studio.launcher_open()),
        "the real launcher shortcut must open from General"
    );
    cx.simulate_input("khoi dong");
    assert!(tree(cx)?.contains("Settings · General"));
    cx.simulate_keystrokes("enter");
    redraw(cx);
    assert!(!studio.read_with(cx, |studio, _| studio.launcher_open()));
    assert!(cx.debug_bounds("settings-general-content").is_some());
    assert!(cx.debug_bounds("timer-0").is_none());
    Some(())
}

fn check_windows_general_draft(
    cx: &mut VisualTestContext,
    pane: &Entity<SettingsPane>,
    config: &std::path::Path,
    save: &str,
) -> Option<()> {
    click(cx, "settings-close-to-tray")?;
    assert!(pane.read_with(cx, |pane, _| pane.general_dirty_for_test()));
    select_page(cx, Section::Schedule);
    assert!(
        pane.read_with(cx, |pane, app| {
            pane.settings.read(app).selected_index() == section_index(Section::Schedule)
                && pane.schedule_dirty
                && pane
                    .schedule_request_for_test(app)
                    .is_ok_and(|req| req.live_watch_interval_minutes == 37)
        }),
        "the visible Schedule draft must still be ready"
    );
    assert!(cx.update(|window, app| window.focused(app).is_some()));
    cx.simulate_keystrokes(save);
    redraw(cx);
    assert!(
        pane.read_with(cx, |pane, _| pane.schedule_error.is_none()
            && !pane.schedule_dirty),
        "the actual Schedule save must complete"
    );
    let saved = w2g_core::config::load_config_doc(config).ok()?.desktop;
    assert_eq!(saved.live_watch_interval_minutes, 37);
    assert!(!saved.close_to_tray);
    assert!(pane.read_with(cx, |pane, _| pane.general_dirty_for_test()));

    // A blank numeric draft is permitted while editing but invalid to save.
    // It must not block a General save while the Schedule is hidden.
    pane.update_in(cx, |pane, window, cx| {
        pane.timers[TimerField::WatchMinutes as usize]
            .update(cx, |input, cx| input.set_value("", window, cx));
        pane.refresh_dirty_for_test(cx);
        cx.notify();
    });
    assert!(pane.read_with(cx, |pane, app| {
        pane.general_dirty_for_test()
            && pane.schedule_dirty
            && pane.schedule_request_for_test(app).is_err()
            && pane.timers[TimerField::WatchMinutes as usize]
                .read(app)
                .value()
                .is_empty()
    }));
    select_page(cx, Section::General);
    cx.simulate_keystrokes(save);
    redraw(cx);
    let saved = w2g_core::config::load_config_doc(config).ok()?.desktop;
    assert!(saved.close_to_tray);
    assert_eq!(saved.live_watch_interval_minutes, 37);
    assert!(pane.read_with(cx, |pane, app| {
        !pane.general_dirty_for_test()
            && pane.schedule_dirty
            && pane.schedule_request_for_test(app).is_err()
            && pane.timers[TimerField::WatchMinutes as usize]
                .read(app)
                .value()
                .is_empty()
    }));
    // Both saves produced receipts. The top-right card is a floating
    // overlay, so acknowledge both actual confirmations before clicking the
    // form again. The second toggle must really change the draft; a click
    // covered by a receipt is not a successful revert test.
    const GENERAL: (&str, &str) = ("studio-notice-general", "dismiss-studio-notice-general");
    assert_notice(cx, SCHEDULE.0, "Schedule saved.", true)?;
    assert!(tree(cx)?.contains("1 more notification"));
    dismiss(cx, SCHEDULE)?;
    assert_notice(cx, GENERAL.0, "General settings saved.", true)?;
    dismiss(cx, GENERAL)?;
    click(cx, "settings-close-to-tray")?;
    assert!(pane.read_with(cx, |pane, _| pane.general_dirty_for_test()));
    click(cx, "settings-revert-general")?;
    assert!(!pane.read_with(cx, |pane, _| pane.general_dirty_for_test()));
    assert!(cx.update(|window, app| {
        window
            .context_stack()
            .iter()
            .any(|context| context.contains("Studio"))
            && window.focused(app).is_some()
    }));
    assert!(pane.read_with(cx, |pane, _| pane.schedule_dirty));
    assert!(
        w2g_core::config::load_config_doc(config)
            .ok()?
            .desktop
            .close_to_tray
    );
    Some(())
}

#[gpui::test]
fn settings_save_shortcut_leaves_a_hidden_schedule_draft_untouched(cx: &mut TestAppContext) {
    assert_eq!(check_save_visible_settings(cx), Some(()));
}

fn check_save_visible_settings(cx: &mut TestAppContext) -> Option<()> {
    const ORIGINAL: &str =
        "[desktop]\nlive_watch_enabled = false\nlive_watch_interval_minutes = 60\n";
    let (studio, cx, temp) = compact_settings(cx, Language::En)?;
    let path = temp.path().join("config.toml");
    std::fs::write(&path, ORIGINAL).ok()?;
    select_page(cx, Section::Schedule);
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    pane.update_in(cx, |pane, window, cx| {
        let mut app = fixture();
        app.schedule.live_watch_enabled = false;
        app.schedule.live_watch_interval_minutes = 60;
        pane.bind_schedule_for_test(&app.schedule, window, cx);
        pane.app = Some(app);
        pane.timers[TimerField::WatchMinutes as usize]
            .update(cx, |input, cx| input.set_value("37", window, cx));
        pane.refresh_dirty_for_test(cx);
        cx.notify();
    });
    redraw(cx);
    assert!(pane.read_with(cx, |pane, _| pane.schedule_dirty));

    let save = if cfg!(target_os = "macos") {
        "cmd-s"
    } else {
        "ctrl-s"
    };
    select_page(cx, Section::Appearance);
    assert!(cx.debug_bounds("style-color-scheme").is_some());
    assert!(cx.debug_bounds("timer-0").is_none());
    cx.simulate_keystrokes(save);
    redraw(cx);
    assert_eq!(std::fs::read(&path).ok()?.as_slice(), ORIGINAL.as_bytes());
    assert!(pane.read_with(cx, |pane, app| {
        pane.schedule_dirty
            && pane.timers[TimerField::WatchMinutes as usize]
                .read(app)
                .value()
                == "37"
    }));

    // A unique visible result, not the underlying Appearance tab,
    // determines the handler while Settings search is active.
    focus_search(cx);
    cx.simulate_input("watch");
    redraw(cx);
    assert!(cx.debug_bounds("timer-0").is_some());
    assert!(cx.debug_bounds("style-color-scheme").is_none());
    cx.simulate_keystrokes(save);
    redraw(cx);
    let saved = w2g_core::config::load_config_doc(&path).ok()?.desktop;
    assert_eq!(saved.live_watch_interval_minutes, 37);
    assert!(!saved.live_watch_enabled);
    assert!(!pane.read_with(cx, |pane, _| pane.schedule_dirty));
    Some(())
}
