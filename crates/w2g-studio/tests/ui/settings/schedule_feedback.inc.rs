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
            ..CleanupScopeDto::default()
        });
        pane.flags
            .bind_general(GeneralSettings::from(&app.schedule));
        pane.bind_schedule_for_test(&app.schedule, window, cx);
        pane.app = Some(app.clone());
        pane.timers[TimerField::WatchMinutes as usize].update(cx, |input, cx| {
            input.set_value("51", window, cx);
        });
        pane.refresh_dirty_for_test(cx);
        assert!(pane.schedule_dirty);
        let scope = app.schedule.cleanup_scope.as_mut();
        if let Some(scope) = scope {
            scope.configured_mode = ScheduledCleanup::SearchAndTrash;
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
        assert!(!pane.flags.include_archive);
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
        assert_eq!(request.live_watch_interval_minutes, 51);
        assert_eq!(request.auto_trash_interval_hours, 24);
        assert_eq!(request.auto_trash_times, ["05:00"]);
        Some(())
    })
}

#[gpui::test]
fn archive_checkbox_reverts_saves_and_relocalizes(cx: &mut TestAppContext) {
    assert!(check_archive_checkbox(cx).is_some());
}

fn check_archive_checkbox(cx: &mut TestAppContext) -> Option<()> {
    let (studio, cx, temp) = compact_settings(cx, Language::En)?;
    let config = temp.path().join("config.toml");
    // A pre-upgrade enabled Archive-only clock must not run newly broadened Search automatically.
    std::fs::write(
        &config,
        "[desktop]\nauto_trash_enabled = true\nauto_trash_times = ['04:00']\n[search_trash]\nscheduled_cleanup = 'archive_to_trash'\n[search_trash.keywords]\nposter = 'all'\n",
    ).ok()?;
    w2g_db::SyncDatabase::open(temp.path().join("state.sqlite3")).ok()?;
    select_page(cx, Section::Schedule);
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    pane.update_in(cx, SettingsPane::refresh);
    redraw(cx);
    let checkbox = "settings-include-archive";
    let reveal = |cx: &mut VisualTestContext| -> Option<()> {
        let form = cx.debug_bounds("settings-form-viewport")?;
        scroll_at(cx, form.center(), -2_000.);
        let control = cx.debug_bounds(checkbox)?;
        if control.intersect(&form) != control {
            scroll_at(
                cx,
                form.center(),
                f32::from(form.center().y - control.center().y),
            );
        }
        Some(())
    };
    reveal(cx)?;
    let original = pane.read_with(cx, |pane, _| pane.flags);
    assert!(original.include_archive && !original.cleanup);
    assert!(tree(cx)?.contains("Also move archived uploads to Trash"));
    assert!(
        cx.debug_bounds("settings-cleanup-archive-warning")
            .is_some()
    );
    click(cx, checkbox)?;
    assert!(
        cx.debug_bounds("settings-cleanup-archive-warning")
            .is_none()
    );
    let change = pane
        .read_with(cx, SettingsPane::schedule_request_for_test)
        .ok()?
        .cleanup_change?;
    assert_eq!(change.mode, Some(ScheduledCleanup::SearchAndTrash));
    assert_eq!(change.enabled, None);
    click(cx, "settings-revert-schedule")?;
    assert!(pane.read_with(cx, |pane, _| !pane.schedule_dirty
        && pane.flags.include_archive));
    reveal(cx)?;
    assert!(
        cx.debug_bounds("settings-cleanup-archive-warning")
            .is_some()
    );

    cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            let mut style = Style::current(cx);
            style.language = Language::Vi;
            studio.change_style(style, window, cx);
        });
    });
    redraw(cx);
    reveal(cx)?;
    assert!(tree(cx)?.contains("Chuyển cả ảnh đã tải lên trong kho lưu trữ vào thùng rác"));
    click(cx, checkbox)?;
    click(cx, "settings-save-schedule")?;
    let saved = w2g_core::config::load_config_doc(&config).ok()?;
    assert_eq!(
        saved.search_trash.scheduled_cleanup,
        ScheduledCleanup::SearchAndTrash
    );
    assert!(!saved.desktop.auto_trash_enabled);
    assert_eq!(saved.desktop.auto_trash_times, ["04:00"]);
    assert!(saved.search_trash.keywords.contains_key("poster"));
    // Enable, then deliver a same-count scope refresh before Save. The actual checkbox
    // gesture pinned the original rules; a background poll must not bless the new ones.
    let form = cx.debug_bounds("settings-form-viewport")?;
    let switch = cx.debug_bounds("cleanup-toggle-switch")?;
    scroll_at(
        cx,
        form.center(),
        f32::from(form.center().y - switch.center().y),
    );
    let switch = cx.debug_bounds("cleanup-toggle-switch")?;
    cx.simulate_click(
        point(switch.left() + px(8.), switch.center().y),
        Modifiers::default(),
    );
    redraw(cx);
    let external = std::fs::read_to_string(&config)
        .ok()?
        .replace("poster", "portrait");
    std::fs::write(&config, &external).ok()?;
    pane.update_in(cx, SettingsPane::refresh);
    redraw(cx);
    let change = pane
        .read_with(cx, SettingsPane::schedule_request_for_test)
        .ok()?
        .cleanup_change?;
    assert_eq!(change.enabled, Some(true));
    assert!(change.enable_scope?.keywords.contains_key("poster"));
    click(cx, "settings-save-schedule")?;
    assert!(pane.read_with(cx, |pane, _| pane.schedule_dirty));
    assert_eq!(std::fs::read_to_string(&config).ok()?, external);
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
            configured_mode: ScheduledCleanup::Both,
            allowed_mode: Some(ScheduledCleanup::ArchiveToTrash),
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
        app.write_to_clipboard(gpui::ClipboardItem::new_string("169".into()));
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
        "interval cannot exceed 168 hours"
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
                .is_some_and(|scope| scope.configured_mode == ScheduledCleanup::Both)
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
        cx.debug_bounds("settings-include-archive")?,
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
    let saved_bytes = b"[desktop]\nauto_sync_enabled = false\ncleanup_enabled = false\n[search_trash]\nscheduled_cleanup = \"both\"\n[search_trash.keywords]\nposter = \"all\"\n";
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
    assert!(description.contains("Search sources: 1 of 1 active;"));
    assert!(description.contains("1 unfiltered, 0 filtered, 0 skipped."));
    assert!(description.contains("untracked or restored"));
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
