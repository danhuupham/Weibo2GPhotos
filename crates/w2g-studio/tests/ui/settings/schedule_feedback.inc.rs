#[gpui::test]
fn schedule_feedback_preserves_draft_scope_and_action_layout(cx: &mut TestAppContext) {
    assert!(
        check_schedule_feedback_layout(cx).is_some(),
        "mount the compact Schedule and exercise its real draft and Save controls"
    );
}

#[gpui::test]
fn watch_timer_edit_follows_an_external_cleanup_update(cx: &mut TestAppContext) {
    assert!(check_unedited_cleanup_refresh(cx).is_some());
}

fn check_unedited_cleanup_refresh(cx: &mut TestAppContext) -> Option<()> {
    let (studio, cx, _temp) = compact_settings(cx, Language::En)?;
    select_page(cx, Section::Schedule);
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    pane.update_in(cx, |pane, window, cx| {
        let mut app = fixture();
        app.schedule.cleanup_scope = Some(CleanupScopeDto {
            configured_mode: ScheduledCleanup::Both,
            archive_allowed: true,
            ..CleanupScopeDto::default()
        });
        pane.flags
            .bind_general(GeneralSettings::from(&app.schedule));
        pane.bind_schedule_for_test(&app.schedule, window, cx);
        pane.app = Some(app.clone());
        pane.timers[TimerField::WatchMinutes as usize].update(cx, |input, cx| {
            input.set_value("61", window, cx);
        });
        pane.refresh_dirty_for_test(cx);
        assert!(pane.schedule_dirty);
        let scope = app.schedule.cleanup_scope.as_mut();
        if let Some(scope) = scope {
            scope.configured_mode = ScheduledCleanup::SearchAndTrash;
            scope.archive_allowed = false;
        }
        app.schedule.auto_sync_enabled = true;
        app.schedule.auto_sync_times = vec!["06:25".to_owned()];
        app.schedule.auto_sync_interval_hours = 8;
        app.schedule.run_at_login = true;
        app.schedule.close_to_tray = true;
        app.schedule.auto_trash_interval_hours = 24;
        app.schedule.auto_trash_times = vec!["05:00".to_owned()];
        pane.reconcile_schedule_for_test(&app.schedule, true, window, cx);
        pane.app = Some(app);
        pane.refresh_dirty_for_test(cx);
        assert_eq!(pane.cleanup_mode_choice, ScheduledCleanup::SearchAndTrash);
        assert!(pane.schedule_dirty);
        let request = pane.schedule_request_for_test(cx).ok()?;
        assert_eq!(request.cleanup_change, None);
        assert_eq!(request.run_at_login, None);
        assert_eq!(request.close_to_tray, None);
        assert_eq!(
            pane.flags.general(),
            GeneralSettings {
                run_at_login: true,
                close_to_tray: true
            }
        );
        assert!(!pane.general_dirty_for_test());
        assert!(request.auto_sync_enabled);
        assert_eq!(request.auto_sync_times, ["06:25"]);
        assert_eq!(request.auto_sync_interval_hours, 8);
        assert_eq!(request.live_watch_interval_minutes, 61);
        assert_eq!(request.auto_trash_interval_hours, 24);
        assert_eq!(request.auto_trash_times, ["05:00"]);
        Some(())
    })
}

#[gpui::test]
fn blocked_archive_needs_an_explicit_picker_confirmation(cx: &mut TestAppContext) {
    assert!(check_same_mode_archive_consent(cx).is_some());
}

fn check_same_mode_archive_consent(cx: &mut TestAppContext) -> Option<()> {
    let (studio, cx, temp) = compact_settings(cx, Language::En)?;
    let config = temp.path().join("config.toml");
    std::fs::write(
        &config,
        "[desktop]\nauto_trash_enabled = true\nauto_trash_interval_hours = 1\n[search_trash]\nscheduled_cleanup = \"archive_to_trash\"\n",
    ).ok()?;
    w2g_db::SyncDatabase::open(temp.path().join("state.sqlite3")).ok()?;
    select_page(cx, Section::Schedule);
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    pane.update_in(cx, SettingsPane::refresh);
    redraw(cx);
    assert!(tree(cx)?.contains("Archive to Trash is blocked."));
    assert!(!tree(cx)?.contains("Sweeps tracked uploads"));

    let choose = |cx: &mut VisualTestContext| {
        let form = cx.debug_bounds("settings-form-viewport")?;
        scroll_at(cx, form.center(), -1_500.);
        click(cx, "settings-cleanup-mode")?;
        click(cx, "cleanup-mode-option-archive_to_trash")
    };
    choose(cx)?;
    let pending = pane
        .read_with(cx, SettingsPane::schedule_request_for_test)
        .ok()?;
    assert_eq!(
        pending.cleanup_change.and_then(|change| change.mode),
        Some(ScheduledCleanup::ArchiveToTrash)
    );
    assert!(tree(cx)?.contains("Sweeps tracked uploads"));
    let form = cx.debug_bounds("settings-form-viewport")?;
    scroll_at(cx, form.center(), -1_500.);
    click(cx, "settings-revert-schedule")?;
    assert!(tree(cx)?.contains("Archive to Trash is blocked."));

    cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            let mut style = Style::current(cx);
            style.language = Language::Vi;
            studio.change_style(style, window, cx);
        });
    });
    redraw(cx);
    assert!(tree(cx)?.contains("Chưa cho phép chuyển ảnh lưu trữ vào thùng rác."));
    let reverted = pane
        .read_with(cx, SettingsPane::schedule_request_for_test)
        .ok()?;
    assert!(reverted.cleanup_change.is_none());
    assert!(
        !w2g_core::config::load_config_doc(&config)
            .ok()?
            .search_trash
            .scheduled_archive_allow_all_albums
    );

    choose(cx)?;
    let form = cx.debug_bounds("settings-form-viewport")?;
    scroll_at(cx, form.center(), -1_500.);
    click(cx, "settings-save-schedule")?;
    redraw(cx);
    let saved = w2g_core::config::load_config_doc(&config)
        .ok()?
        .search_trash;
    assert_eq!(saved.scheduled_cleanup, ScheduledCleanup::ArchiveToTrash);
    assert!(saved.scheduled_archive_allow_all_albums);
    assert!(!saved.scheduled_search_allow_all_albums);
    Some(())
}

#[gpui::test]
fn cleanup_mode_select_updates_draft_warning_request_and_revert(cx: &mut TestAppContext) {
    assert!(
        check_cleanup_mode_select_and_revert(cx).is_some(),
        "select a cleanup mode in Studio, preview the warning, verify the typed save request, and revert"
    );
}

fn check_cleanup_mode_select_and_revert(cx: &mut TestAppContext) -> Option<()> {
    let (studio, cx, temp) = compact_settings(cx, Language::En)?;
    let cfg_path = temp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        "[desktop]\nauto_trash_enabled = true\nauto_trash_interval_hours = 1\n\n[search_trash]\nscheduled_search_allow_all_albums = true\n[search_trash.keywords]\nposter = \"all\"\n",
    )
    .ok()?;
    w2g_db::SyncDatabase::open(temp.path().join("state.sqlite3")).ok()?;

    select_page(cx, Section::Schedule);
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    pane.update_in(cx, SettingsPane::refresh);
    redraw(cx);
    assert!(
        tree(cx)?.contains("1 search source active across all tracked albums."),
        "initial scope summary should report the active source"
    );
    assert!(
        cx.debug_bounds("settings-cleanup-archive-warning")
            .is_none()
    );

    let form = cx.debug_bounds("settings-form-viewport")?;
    scroll_at(cx, form.center(), -1_500.);
    click(cx, "settings-cleanup-mode")?;
    click(cx, "cleanup-mode-option-both")?;

    assert!(pane.read_with(cx, |pane, _| pane.schedule_dirty));
    assert_eq!(
        pane.read_with(cx, |pane, _| pane.cleanup_mode_choice),
        ScheduledCleanup::Both
    );
    assert!(
        cx.debug_bounds("settings-cleanup-archive-warning")
            .is_some(),
        "selecting Both must show the Archive warning before saving"
    );
    let req = pane
        .read_with(cx, SettingsPane::schedule_request_for_test)
        .ok()?;
    assert_eq!(
        req.cleanup_change.and_then(|change| change.mode),
        Some(ScheduledCleanup::Both)
    );

    scroll_at(cx, form.center(), -1_500.);
    click(cx, "settings-revert-schedule")?;
    assert!(
        !pane.read_with(cx, |pane, _| pane.schedule_dirty),
        "Revert Draft must clear dirty state"
    );
    assert_eq!(
        pane.read_with(cx, |pane, _| pane.cleanup_mode_choice),
        ScheduledCleanup::SearchAndTrash
    );
    assert!(
        cx.debug_bounds("settings-cleanup-archive-warning")
            .is_none(),
        "reverting to Search & Trash must hide the Archive warning"
    );

    // Switching Studio language refreshes Cleanup mode option labels live.
    cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            let mut style = Style::current(cx);
            style.language = Language::Vi;
            studio.change_style(style, window, cx);
        });
    });
    redraw(cx);
    assert!(
        tree(cx)?.contains("1 nguồn tìm kiếm đang hoạt động trên mọi album đang theo dõi."),
        "Vietnamese scope summary should update after language switch"
    );
    assert!(
        pane.read_with(cx, |pane, app| {
            pane.cleanup_mode_select.read(app).selected_value()
                == Some(&ScheduledCleanup::SearchAndTrash)
                && pane.cleanup_mode_language == Language::Vi
        }),
        "cleanup mode picker must preserve selection and update language"
    );
    Some(())
}

fn check_schedule_feedback_layout(cx: &mut TestAppContext) -> Option<()> {
    const INTERVAL: &str = "timer-4";
    let (studio, cx, temp) = compact_settings(cx, Language::Vi)?;
    // Platform activation is distinct from simulated focus and a11y.
    // GPUI suppresses focus listeners while a test window is inactive.
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    assert!(cx.update(|window, _| window.is_window_active()));
    select_page(cx, Section::Schedule);
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    pane.update_in(cx, |pane, window, cx| {
        let mut app = fixture();
        app.schedule.cleanup_scope = Some(CleanupScopeDto {
            configured_mode: ScheduledCleanup::ArchiveToTrash,
            allowed_mode: Some(ScheduledCleanup::ArchiveToTrash),
            archive_allowed: true,
            ..CleanupScopeDto::default()
        });
        app.schedule.auto_trash_enabled = true;
        app.schedule.auto_trash_interval_hours = 1;
        app.schedule.auto_trash_interval_start = Some("2027-01-01T00:00:00Z".into());
        app.schedule.live_watch_enabled = true;
        app.live_watch.enabled = true;
        pane.bind_schedule_for_test(&app.schedule, window, cx);
        pane.app = Some(app);
        pane.refresh_dirty_for_test(cx);
        cx.notify();
    });
    redraw(cx);
    // Kit's list clips below the page heading and above the sticky footer.
    // The outer Settings bounds also include both non-interactive regions.
    let clip = cx.debug_bounds("scrollbar-overlay")?;
    scroll_at(cx, clip.center(), -1_500.);
    let timer = cx.debug_bounds(INTERVAL)?;
    if timer.intersect(&clip) != timer {
        scroll_at(
            cx,
            clip.center(),
            f32::from(clip.center().y - timer.center().y),
        );
    }
    let geometry = schedule_anchors(cx)?;
    let timer = cx.debug_bounds(INTERVAL)?;
    assert_eq!(timer.intersect(&clip), timer);
    click(cx, INTERVAL)?;
    let focus = pane.read_with(cx, |pane, app| {
        Focusable::focus_handle(
            pane.timers[TimerField::CleanupHours as usize].read(app),
            app,
        )
    });
    assert!(cx.update(|window, _| focus.is_focused(window)));
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("x");
    redraw(cx);
    assert_eq!(schedule_anchors(cx)?, geometry);
    assert_eq!(
        pane.read_with(cx, |pane, app| {
            pane.timers[TimerField::CleanupHours as usize]
                .read(app)
                .value()
        }),
        "1",
        "letters cannot enter the interval input"
    );
    cx.update(|_, app| {
        app.write_to_clipboard(gpui::ClipboardItem::new_string("721".into()));
    });
    cx.simulate_keystrokes("ctrl-a ctrl-v");
    redraw(cx);
    assert_eq!(
        pane.read_with(cx, |pane, app| {
            pane.timers[TimerField::CleanupHours as usize]
                .read(app)
                .value()
        }),
        "1",
        "interval cannot exceed 720 hours"
    );
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("2");
    redraw(cx);
    assert_eq!(schedule_anchors(cx)?, geometry);
    assert!(tree(cx)?.contains("Thay đổi dọn dẹp chưa lưu."));
    assert!(cx.update(|window, _| focus.is_focused(window)));

    check_invalid_cleanup_hours(cx, &geometry, &focus)?;
    check_watch_feedback_layout(&pane, cx, &geometry)?;
    assert!(cx.update(|window, _| focus.is_focused(window)));
    check_schedule_status_keyboard(&pane, cx)?;
    check_fitting_watch_status_wheel(&pane, cx)?;
    assert!(
        pane.read_with(cx, |pane, _| pane.app.as_ref().is_some_and(|app| {
            app.schedule
                .cleanup_scope
                .is_some_and(|scope| scope.configured_mode == ScheduledCleanup::ArchiveToTrash)
        }))
    );
    assert!(!temp.path().join("config.toml").exists());
    assert!(!temp.path().join("state.sqlite3").exists());
    Some(())
}

fn check_invalid_cleanup_hours(
    cx: &mut VisualTestContext,
    geometry: &[gpui::Bounds<Pixels>; 8],
    focus: &gpui::FocusHandle,
) -> Option<()> {
    let save = if cfg!(target_os = "macos") {
        "cmd-s"
    } else {
        "ctrl-s"
    };
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_keystrokes("backspace");
    cx.simulate_keystrokes(save);
    redraw(cx);
    assert_eq!(&schedule_anchors(cx)?, geometry);
    let invalid = tree(cx)?;
    assert!(invalid.contains("Khoảng dọn dẹp phải là số nguyên."));
    assert!(!invalid.contains("must be a whole number"));
    let archive_warning = cx.update(|_, app| {
        let _palette = paint_scope(app);
        tr(ARCHIVE_WARNING)
    });
    assert!(invalid.contains(archive_warning));
    assert!(cx.update(|window, _| focus.is_focused(window)));
    Some(())
}

fn check_watch_feedback_layout(
    pane: &Entity<SettingsPane>,
    cx: &mut VisualTestContext,
    geometry: &[gpui::Bounds<Pixels>; 8],
) -> Option<()> {
    const FAIL: &str = "Dữ liệu thử: không thể kiểm tra bảng tin.";
    // Exercise the real viewport with synthetic task states; do not
    // schedule a write or dispatch Live Feed Watch to a provider.
    pane.update(cx, |pane, cx| {
        pane.checking = true;
        pane.saving_settings = Some(Section::Schedule);
        pane.schedule_error = None;
        cx.notify();
    });
    redraw(cx);
    assert_eq!(&schedule_anchors(cx)?, geometry);
    let pending = tree(cx)?;
    assert!(pending.contains("Đang lưu…"));

    pane.update(cx, |pane, cx| {
        pane.checking = false;
        pane.saving_settings = None;
        pane.watch_error = Some(FAIL.repeat(20));
        cx.notify();
    });
    redraw(cx);
    assert_eq!(&schedule_anchors(cx)?, geometry);
    scroll_at(cx, geometry[0].center(), 1_500.);
    let watch = cx.debug_bounds("settings-watch-status")?;
    assert!(geometry[0].contains(&watch.center()));
    assert!(tree(cx)?.contains(FAIL));
    let scroll = pane.read_with(cx, |pane, _| pane.watch_status_scroll.clone());
    scroll_at(cx, watch.center(), -2_000.);
    let end = scroll.offset().y;
    assert!(end < px(0.) && end == -scroll.max_offset().y);
    assert_eq!(cx.debug_bounds("settings-watch-status"), Some(watch));
    // At the lower edge, the next wheel step belongs to the form.
    scroll_at(cx, watch.center(), -32.);
    assert_eq!(scroll.offset().y, end);
    assert!(cx.debug_bounds("settings-watch-status")?.top() < watch.top());
    Some(())
}

fn check_schedule_status_keyboard(
    pane: &Entity<SettingsPane>,
    cx: &mut VisualTestContext,
) -> Option<()> {
    let (schedule_focus, schedule_scroll, watch_focus, watch_scroll) =
        pane.read_with(cx, |pane, _| {
            (
                pane.schedule_status_focus.clone(),
                pane.schedule_status_scroll.clone(),
                pane.watch_status_focus.clone(),
                pane.watch_status_scroll.clone(),
            )
        });
    pane.update(cx, |pane, cx| {
        pane.schedule_error = Some(ScheduleProblem::Backend(
            "Dữ liệu thử: lịch phải dùng số nguyên. ".repeat(20),
        ));
        pane.schedule_status_scroll.set_offset(Point::default());
        pane.watch_status_scroll.set_offset(Point::default());
        cx.notify();
    });
    redraw(cx);
    // Leave the actual focused cleanup interval; do not directly focus
    // either status region. Shift-Tab exercises the reverse route.
    tab_to_focus(cx, &schedule_focus, "tab")?;
    assert_status_reveal(cx, "settings-schedule-status", &schedule_focus, "tab")?;
    assert_status_paging(cx, "settings-schedule-status", &schedule_scroll)?;
    tab_to_focus(cx, &watch_focus, "shift-tab")?;
    assert_status_reveal(cx, "settings-watch-status", &watch_focus, "shift-tab")?;
    assert_status_paging(cx, "settings-watch-status", &watch_scroll)?;
    Some(())
}

fn tab_to_focus(cx: &mut VisualTestContext, target: &gpui::FocusHandle, key: &str) -> Option<()> {
    assert!(!cx.update(|window, _| target.is_focused(window)));
    // Bound traversal even if the compact form adds another control.
    for _ in 0..16 {
        cx.simulate_keystrokes(key);
        redraw(cx);
        if cx.update(|window, _| target.is_focused(window)) {
            return Some(());
        }
    }
    None
}

fn assert_status_reveal(
    cx: &mut VisualTestContext,
    id: &'static str,
    focus: &gpui::FocusHandle,
    navigation: &str,
) -> Option<()> {
    let forward = navigation == "tab";
    cx.simulate_keystrokes(if forward { "shift-tab" } else { "tab" });
    redraw(cx);
    assert!(!cx.update(|window, _| focus.is_focused(window)));

    // Deliberately put the next tab stop entirely outside the scroll
    // viewport without changing the current focus.
    let form = cx.debug_bounds("settings-form-viewport")?;
    scroll_at(cx, form.center(), if forward { 1_500. } else { -1_500. });
    let hidden = cx.debug_bounds(id)?;
    assert!(
        if forward {
            hidden.top() >= form.bottom()
        } else {
            hidden.bottom() <= form.top()
        },
        "{id} was not offscreen before {navigation}: {hidden:?} in {form:?}"
    );

    cx.simulate_keystrokes(navigation);
    redraw(cx);
    assert!(cx.update(|window, _| focus.is_focused(window)));
    let shown = cx.debug_bounds(id)?;
    assert_eq!(cx.debug_bounds("settings-form-viewport"), Some(form));
    assert!(
        shown.top() >= form.top() && shown.bottom() <= form.bottom(),
        "{navigation} must reveal {id}: {shown:?} in {form:?}"
    );
    Some(())
}

fn assert_status_paging(
    cx: &mut VisualTestContext,
    id: &'static str,
    scroll: &gpui::ScrollHandle,
) -> Option<()> {
    let viewport = cx.debug_bounds(id)?;
    let form = cx.debug_bounds("settings-form-viewport")?;
    assert!(form.contains(&viewport.center()));
    let anchors = schedule_anchors(cx)?;
    assert_eq!(scroll.offset().y, px(0.));
    cx.simulate_keystrokes("pagedown");
    redraw(cx);
    assert!(
        scroll.offset().y < px(0.),
        "Page Down must scroll the focused {id}"
    );
    assert_eq!(cx.debug_bounds(id), Some(viewport));
    assert_eq!(schedule_anchors(cx)?, anchors);
    cx.simulate_keystrokes("pageup");
    redraw(cx);
    assert_eq!(scroll.offset().y, px(0.));
    assert_eq!(schedule_anchors(cx)?, anchors);
    Some(())
}

fn check_fitting_watch_status_wheel(
    pane: &Entity<SettingsPane>,
    cx: &mut VisualTestContext,
) -> Option<()> {
    pane.update(cx, |pane, cx| {
        if let Some(app) = pane.app.as_mut() {
            app.live_watch.enabled = false;
            app.live_watch.last_error = None;
        }
        pane.flags.watch = false;
        pane.watch_error = None;
        cx.notify();
    });
    redraw(cx);
    let form = cx.debug_bounds("settings-form-viewport")?;
    scroll_at(cx, form.center(), 1_500.);
    let watch = cx.debug_bounds("settings-watch-status")?;
    assert!(form.contains(&watch.center()));
    let scroll = pane.read_with(cx, |pane, _| pane.watch_status_scroll.clone());
    assert_eq!(scroll.max_offset().y, px(0.));
    scroll_at(cx, watch.center(), -32.);
    assert_eq!(scroll.offset().y, px(0.));
    assert!(cx.debug_bounds("settings-watch-status")?.top() < watch.top());
    Some(())
}

fn schedule_anchors(cx: &mut VisualTestContext) -> Option<[gpui::Bounds<Pixels>; 8]> {
    Some([
        cx.debug_bounds("settings-form-viewport")?,
        cx.debug_bounds("watch-check")?,
        cx.debug_bounds("settings-watch-status")?,
        cx.debug_bounds("settings-cleanup-mode")?,
        cx.debug_bounds("settings-cleanup-effective-scope")?,
        cx.debug_bounds("settings-cleanup-archive-warning")?,
        cx.debug_bounds("settings-save-schedule")?,
        cx.debug_bounds("settings-revert-schedule")?,
    ])
}

#[gpui::test]
fn cleanup_now_requires_confirmation_and_clean_saved_scope(cx: &mut TestAppContext) {
    assert!(check_manual_schedule_actions(cx).is_some());
}

fn check_manual_schedule_actions(cx: &mut TestAppContext) -> Option<()> {
    use w2g_desktop::types::{ActiveJobDto, JobKind, JobProgressDto};

    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    let (studio, cx, temp) = compact_settings(cx, Language::En)?;
    let config = temp.path().join("config.toml");
    let db_path = temp.path().join("state.sqlite3");
    let saved_bytes = b"[desktop]\nauto_sync_enabled = false\nauto_trash_enabled = false\n[search_trash]\nscheduled_cleanup = \"both\"\nscheduled_search_allow_all_albums = true\nscheduled_archive_allow_all_albums = true\n[search_trash.keywords]\nposter = \"all\"\n";
    std::fs::write(&config, saved_bytes).ok()?;
    w2g_db::SyncDatabase::open(&db_path).ok()?;
    cx.simulate_resize(size(px(1602.), px(932.)));
    select_page(cx, Section::Schedule);
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    let runtime = studio.read_with(cx, |studio, _| studio.runtime.clone());
    pane.update_in(cx, SettingsPane::refresh);
    redraw(cx);

    // Automatic clocks are off; the manual action must nevertheless disclose
    // the saved unrestricted search and Archive scope, not just the mode.
    pane.read_with(cx, |pane, _| {
        let schedule = &pane.app.as_ref().expect("loaded status").schedule;
        assert!(!schedule.auto_sync_enabled && !schedule.auto_trash_enabled);
        let scope = schedule.cleanup_scope.expect("saved cleanup scope");
        assert_eq!(scope.allowed_mode, Some(ScheduledCleanup::Both));
        assert_eq!(scope.active_search_sources, 1);
        assert_eq!(scope.unrestricted_search_sources, 1);
        assert!(scope.archive_allowed);
    });
    let reveal_action = |cx: &mut VisualTestContext, selector: &'static str| -> Option<()> {
        let viewport = cx.debug_bounds("settings-form-viewport")?;
        scroll_at(
            cx,
            viewport.center(),
            if selector == "sync-toggle-run-now" {
                1_500.
            } else {
                -1_500.
            },
        );
        let action = cx.debug_bounds(selector)?;
        if action.intersect(&viewport) != action {
            scroll_at(
                cx,
                viewport.center(),
                f32::from(viewport.center().y - action.center().y),
            );
        }
        let action = cx.debug_bounds(selector)?;
        assert_eq!(action.intersect(&viewport), action);
        Some(())
    };
    let actions_enabled = |cx: &mut VisualTestContext, label: &str| -> Option<bool> {
        reveal_action(
            cx,
            if label == "Sync now" {
                "sync-toggle-run-now"
            } else {
                "cleanup-toggle-run-now"
            },
        )?;
        let tree: serde_json::Value = serde_json::from_str(&tree(cx)?).ok()?;
        let node = tree["nodes"]
            .as_object()?
            .values()
            .find(|node| node["aria"]["role"] == "Button" && node["aria"]["label"] == label)?;
        Some(
            node["aria"]["on_action"]
                .as_array()
                .is_some_and(|actions| actions.iter().any(|action| action == "Click")),
        )
    };
    assert_eq!(actions_enabled(cx, "Sync now"), Some(true));
    assert_eq!(actions_enabled(cx, "Cleanup now"), Some(true));

    reveal_action(cx, "cleanup-toggle-run-now")?;
    let before = w2g_db::db_version_token(&db_path);
    click(cx, "cleanup-toggle-run-now")?;
    crate::settle_dialog_motion(cx);
    let dialog_tree = tree(cx)?;
    let dialog: serde_json::Value = serde_json::from_str(&dialog_tree).ok()?;
    let alert = dialog["nodes"].as_object()?.values().find(|node| {
        node["aria"]["role"] == "AlertDialog" && node["aria"]["label"] == "Run saved cleanup now?"
    })?;
    let description = alert["aria"]["description"].as_str()?;
    assert!(description.contains("may move photos to Trash"));
    assert!(description.contains("Search sources: 1 active out of 1;"));
    assert!(description.contains("1 across all tracked albums, 0 with album filters; 0 skipped."));
    assert!(description.contains(ARCHIVE_WARNING));
    let focused = &dialog["nodes"][dialog["gpui_focus"].as_str()?]["aria"];
    assert_eq!(focused["role"], "Button");
    assert_eq!(focused["label"], "Cancel");
    cx.simulate_keystrokes("escape");
    crate::settle_dialog_motion(cx);
    assert!(!tree(cx)?.contains("Run saved cleanup now?"));
    assert!(runtime.app_state_sync().activity_jobs().next().is_none());
    assert_eq!(std::fs::read(&config).ok()?.as_slice(), saved_bytes);
    assert_eq!(w2g_db::db_version_token(&db_path), before);
    let db = w2g_db::ReadOnlyDb::open(&db_path).ok()?;
    assert!(db.get_recent_job_runs(1).ok()?.is_empty());
    assert!(db.get_recent_runs(1).ok()?.is_empty());

    let saved = pane.read_with(cx, |pane, _| pane.app.clone())?;
    pane.update(cx, |pane, cx| {
        let mut blocked = saved.clone();
        blocked
            .schedule
            .cleanup_scope
            .as_mut()
            .unwrap()
            .allowed_mode = None;
        pane.app = Some(blocked);
        cx.notify();
    });
    assert_eq!(actions_enabled(cx, "Cleanup now"), Some(false));
    assert_eq!(actions_enabled(cx, "Sync now"), Some(true));

    pane.update(cx, |pane, cx| {
        let mut busy = saved.clone();
        busy.sync_start_blocked = Some(true);
        busy.active_jobs.push(ActiveJobDto {
            id: 1,
            run_id: None,
            kind: JobKind::Sync,
            started_at: "fixture".into(),
            stop_requested: false,
            dry_run: false,
            scope: None,
            progress: JobProgressDto::default(),
        });
        pane.app = Some(busy);
        cx.notify();
    });
    assert_eq!(actions_enabled(cx, "Sync now"), Some(false));
    assert_eq!(actions_enabled(cx, "Cleanup now"), Some(false));

    pane.update(cx, |pane, cx| {
        let app = pane.app.as_mut().unwrap();
        app.active_jobs[0].kind = JobKind::RestoreTrash;
        app.active_jobs[0].dry_run = true;
        app.sync_start_blocked = Some(false);
        cx.notify();
    });
    assert_eq!(actions_enabled(cx, "Sync now"), Some(true));
    assert_eq!(actions_enabled(cx, "Cleanup now"), Some(false));
    pane.update(cx, |pane, cx| {
        let mut reserved = saved.clone();
        reserved.sync_start_blocked = Some(true);
        pane.app = Some(reserved);
        cx.notify();
    });
    assert_eq!(actions_enabled(cx, "Sync now"), Some(false));
    assert_eq!(actions_enabled(cx, "Cleanup now"), Some(false));

    pane.update(cx, |pane, cx| {
        pane.app = Some(saved);
        pane.flags.cleanup = !pane.flags.cleanup;
        pane.refresh_dirty_for_test(cx);
        cx.notify();
    });
    assert!(pane.read_with(cx, |pane, _| pane.schedule_dirty));
    assert_eq!(actions_enabled(cx, "Cleanup now"), Some(false));
    assert_eq!(actions_enabled(cx, "Sync now"), Some(true));
    Some(())
}
