fn check_routes(cx: &mut TestAppContext) -> Option<()> {
    const EARLY: &str = "Schedule completion fixture";
    const SAVED: &str = "Saved Google Photos credential.";
    const CANARY: &str = "fixture-private@example.invalid";
    let (studio, cx, _temp) = compact_settings(cx, Language::En)?;
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    pane.update(cx, |_, cx| show_notice(NoticeSource::Schedule, EARLY, cx));
    assert_notice(cx, SCHEDULE.0, EARLY, true)?;

    cx.simulate_keystrokes("ctrl-j");
    assert_notice(cx, SCHEDULE.0, EARLY, false)?;
    cx.simulate_keystrokes("ctrl-j");
    assert_notice(cx, SCHEDULE.0, EARLY, true)?;

    // A second receipt waits without replacing the first.
    pane.update(cx, |_, cx| {
        show_notice(NoticeSource::Watch, "Check requested", cx)
    });
    assert_notice(cx, WATCH.0, "Check requested", false)?;
    assert!(tree(cx)?.contains("1 more notification"));
    dismiss(cx, SCHEDULE)?;
    assert_notice(cx, WATCH.0, "Check requested", true)?;
    cx.simulate_keystrokes("1");
    assert_notice(cx, WATCH.0, "Check requested", false)?;
    pane.update_in(cx, |pane, window, cx| {
        // Deliver a synthetic response at the real completion boundary:
        // no credential request, keyring write, or provider call.
        pane.credentials = Some(CredentialsForm {
            inputs: Service::ALL.map(|svc| {
                let draft = if matches!(svc, Service::GooglePhotos) {
                    "fixture"
                } else {
                    ""
                };
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .default_value(draft)
                        .placeholder(tr(svc.placeholder()))
                        .masked(true)
                })
            }),
            dirty: true,
            saving: true,
            error: None,
        });
        pane.credentials_saved_for_test(
            CredentialEdit::Save(Service::GooglePhotos),
            Ok(CredentialsUpdateResp {
                summary: format!("Saved Google Photos auth data for {CANARY}."),
                auth: AuthStatusDto::default(),
                updated_gp_auth: true,
                updated_weibo_cookie: false,
            }),
            window,
            cx,
        );
    });
    assert_notice(cx, CREDENTIALS.0, SAVED, false)?;

    cx.simulate_keystrokes("6");
    assert_notice(cx, WATCH.0, "Check requested", false)?;
    assert_notice(cx, CREDENTIALS.0, SAVED, true)?;
    assert!(!tree(cx)?.contains(CANARY));
    // Keep the same completion; no keyring request or backend success message is replayed.
    cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            let mut style = Style::current(cx);
            style.language = Language::Vi;
            studio.change_style(style, window, cx);
        });
    });
    assert_notice(
        cx,
        CREDENTIALS.0,
        "Đã lưu thông tin đăng nhập Google Photos.",
        true,
    )?;
    assert!(!tree(cx)?.contains(CANARY));
    cx.simulate_keystrokes("1");
    assert_notice(cx, CREDENTIALS.0, SAVED, false)?;
    cx.simulate_keystrokes("6");
    assert_notice(
        cx,
        CREDENTIALS.0,
        "Đã lưu thông tin đăng nhập Google Photos.",
        false,
    )?;
    Some(())
}

#[gpui::test]
fn quick_launcher_from_focused_receipt_restores_receipt_focus(cx: &mut TestAppContext) {
    let (studio, cx, _temp) = compact_settings(cx, Language::En).unwrap();
    let pane = studio
        .read_with(cx, |studio, _| studio.settings.clone())
        .unwrap();
    pane.update(cx, |_, cx| {
        show_notice(NoticeSource::Schedule, "Schedule saved.", cx)
    });
    assert_notice(cx, SCHEDULE.0, "Schedule saved.", true).unwrap();

    let notices = studio.read_with(cx, |studio, _| studio.notices.clone());
    let focus = notices
        .read_with(cx, |notices, _| {
            notices.test_message_focus(NoticeSource::Schedule)
        })
        .unwrap();
    focus_search(cx);
    focus_by_tab(cx, &focus);
    assert!(cx.update(|window, _| focus.is_focused(window)));
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    });
    redraw(cx);
    assert!(studio.read_with(cx, |studio, _| studio.launcher_open()));
    assert_notice(cx, SCHEDULE.0, "Schedule saved.", false).unwrap();
    cx.simulate_input("khoi dong");
    assert!(tree(cx).unwrap().contains("Settings · General"));
    cx.simulate_keystrokes("escape");
    redraw(cx);
    assert!(!studio.read_with(cx, |studio, _| studio.launcher_open()));
    assert_notice(cx, SCHEDULE.0, "Schedule saved.", true).unwrap();
    let restored = notices
        .read_with(cx, |notices, _| {
            notices.test_message_focus(NoticeSource::Schedule)
        })
        .unwrap();
    assert_ne!(focus, restored, "the original projection was redacted");
    assert!(cx.update(|window, _| restored.is_focused(window)));
}

#[gpui::test]
fn settings_notice_aligns_at_top_right_and_expires(cx: &mut TestAppContext) {
    let (studio, cx, _temp) = scaled_compact_settings(cx, Language::En, 1.25).unwrap();
    select_page(cx, Section::Schedule);
    let pane = studio
        .read_with(cx, |studio, _| studio.settings.clone())
        .unwrap();
    pane.update(cx, |_, cx| {
        show_notice(NoticeSource::Schedule, "Schedule saved.", cx)
    });
    assert_notice(cx, SCHEDULE.0, "Schedule saved.", true).unwrap();
    let notices = studio.read_with(cx, |studio, _| studio.notices.clone());
    let scroll = notices
        .read_with(cx, |notices, _| {
            notices.test_message_scroll(NoticeSource::Schedule)
        })
        .unwrap();
    for (width, height) in [(640., 480.), (960., 560.), (1440., 900.)] {
        cx.simulate_resize(size(px(width), px(height)));
        redraw(cx);
        let toolbar = cx.debug_bounds("studio-toolbar").unwrap();
        let footer = cx.debug_bounds("studio-status-bar").unwrap();
        let viewport = cx.update(|window, _| window.fully_visible_bounds());
        let row = cx.debug_bounds(SCHEDULE.0).unwrap();
        let message = cx.debug_bounds("studio-notice-message-schedule").unwrap();
        let close = cx.debug_bounds(SCHEDULE.1).unwrap();
        let rem = cx.update(|window, _| window.rem_size());
        assert!((viewport.right() - row.right() - rem).abs() <= px(3.));
        assert!(row.top() >= toolbar.bottom() && row.bottom() < footer.top());
        assert!(row.size.width >= rem * 23.);
        assert!(close.size.height >= rem * 1.5);
        assert_eq!(scroll.max_offset().y, px(0.));
        assert!((message.center().y - close.center().y).abs() <= px(1.));
    }
    let close = cx.debug_bounds(SCHEDULE.1).unwrap();
    cx.simulate_mouse_move(close.center(), None, Modifiers::none());
    crate::advance_motion(cx, 6_000);
    assert_notice(cx, SCHEDULE.0, "Schedule saved.", true).unwrap();
    cx.simulate_mouse_move(point(px(0.), px(0.)), None, Modifiers::none());
    crate::advance_motion(cx, 6_000);
    assert_notice(cx, SCHEDULE.0, "Schedule saved.", false).unwrap();
    cx.simulate_keystrokes("ctrl-j ctrl-j");
    assert_notice(cx, SCHEDULE.0, "Schedule saved.", false).unwrap();
}

fn check_rejected_schedule(cx: &mut TestAppContext) -> Option<()> {
    const SAVED: &str = "Schedule saved.";
    const WATCH_SENT: &str = "Live Feed Watch check requested.";
    let (studio, cx, temp) = compact_settings(cx, Language::En)?;
    select_page(cx, Section::Schedule);
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    pane.update_in(cx, |pane, window, cx| {
        let app = fixture();
        pane.bind_schedule_for_test(&app.schedule, window, cx);
        pane.app = Some(app);
        pane.refresh_dirty_for_test(cx);
        show_notice(NoticeSource::Schedule, SAVED, cx);
        show_notice(NoticeSource::Watch, WATCH_SENT, cx);
    });

    let save = if cfg!(target_os = "macos") {
        "cmd-s"
    } else {
        "ctrl-s"
    };
    cx.simulate_keystrokes(save);
    assert_notice(cx, SCHEDULE.0, SAVED, true)?;
    assert_notice(cx, WATCH.0, WATCH_SENT, false)?;
    assert!(tree(cx)?.contains("1 more notification"));
    pane.update_in(cx, |pane, window, cx| {
        // Set a snapshot directly to isolate the Save path from InputEvent::Change.
        pane.timers[TimerField::WatchMinutes as usize].update(cx, |input, cx| {
            input.set_value("invalid fixture", window, cx);
        });
        pane.refresh_dirty_for_test(cx);
    });
    assert!(pane.read_with(cx, |pane, _| pane.schedule_dirty));
    cx.simulate_keystrokes(save);
    assert_notice(cx, SCHEDULE.0, SAVED, false)?;
    assert_notice(cx, WATCH.0, WATCH_SENT, true)?;
    assert!(pane.read_with(cx, |pane, _| {
        pane.schedule_error
            .as_ref()
            .is_some_and(|error| error.display().contains("must be a whole number"))
    }));
    assert!(!temp.path().join("config.toml").exists());
    Some(())
}

fn check_overflow(cx: &mut TestAppContext) -> Option<()> {
    let sync_error = "The sync job could not be cancelled because the current request timed out. Wait for the job to stop before trying again. ".repeat(8);
    let (studio, cx, _temp) = compact_settings(cx, Language::Vi)?;
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    pane.update_in(cx, |pane, window, cx| {
        let app = fixture();
        pane.bind_schedule_for_test(&app.schedule, window, cx);
        pane.app = Some(app);
        pane.timers[TimerField::WatchMinutes as usize]
            .update(cx, |input, cx| input.set_value("73", window, cx));
        pane.refresh_dirty_for_test(cx);
        assert!(pane.schedule_dirty);
        cx.notify();
    });
    select_page(cx, Section::Appearance);
    pane.update(cx, |pane, cx| {
        let mut style = Style::current(cx);
        style.dark_theme = DarkTheme::AyuDark;
        pane.preview(style, cx);
    });
    redraw(cx);
    let form = cx.debug_bounds("settings-form-viewport")?;
    scroll_at(cx, form.center(), -1_500.);
    let reset = cx.debug_bounds("reset-style")?;
    assert!(form.contains(&reset.center()));

    let notices = studio.read_with(cx, |studio, _| studio.notices.clone());
    seed_overflow_notices(&notices, &sync_error, cx);
    redraw(cx);
    assert!(tree(cx)?.contains("Còn 4 thông báo"));
    check_compact_page_navigation(cx);

    let form = cx.debug_bounds("settings-form-viewport")?;
    let scroll = notices.read_with(cx, |notices, _| {
        notices.test_message_scroll(NoticeSource::Sync)
    })?;
    check_priority_text(cx, &notices, &scroll, &sync_error)?;
    scroll_at(cx, form.center(), -1500.);
    click(cx, "reset-style")?;
    assert_eq!(
        cx.update(|_, app| Style::current(app).dark_theme),
        DarkTheme::Default,
        "the Settings button remains operable with five notices"
    );
    assert!(!tree(cx)?.contains("Appearance completion fixture"));
    let remaining_label = cx.update(|_, app| {
        let _locale = paint_scope(app);
        w2g_studio_core::locale::message("{} more notifications", &[&3])
    });
    assert!(
        tree(cx)?.contains(&remaining_label),
        "Reset clears only its queued Appearance receipt"
    );
    // Resetting restores the default 16px text size; recapture the
    // steady button bounds so subsequent notice dismissal still
    // proves the form does not move.
    let reset = cx.debug_bounds("reset-style")?;
    assert!(form.contains(&reset.center()));
    project_notice(
        &notices,
        NoticeSource::Appearance,
        NoticeLevel::Success,
        "Appearance reset fixture",
        cx,
    );
    assert_notice(cx, APPEARANCE.0, "Appearance reset fixture", false)?;
    let pending_label = cx.update(|_, app| {
        let _locale = paint_scope(app);
        w2g_studio_core::locale::message("{} more notifications", &[&4])
    });
    assert!(tree(cx)?.contains(&pending_label));
    // Reset also restores normal motion for every queued receipt.
    assert!(!cx.update(|_, app| app.reduce_motion()));
    dismiss(cx, SYNC)?;
    assert_notice(cx, SCHEDULE.0, "Schedule completion fixture", true)?;
    let oldest = notices.read_with(cx, |notices, _| {
        notices.test_dismiss_focus(NoticeSource::Schedule)
    })?;
    focus_search(cx);
    focus_by_tab(cx, &oldest);
    // Recapture after Tab traversal settles the Settings scroll position
    // so notice dismissal still proves notifications never shift the form.
    let reset = cx.debug_bounds("reset-style")?;
    assert!(form.contains(&reset.center()));
    press_enter(cx)?;
    assert!(cx.debug_bounds(SCHEDULE.0).is_none());
    assert!(cx.update(|window, app| window.focused(app).is_some() && !oldest.is_focused(window)));
    assert_notice(cx, CREDENTIALS.0, "Credentials completion fixture", true)?;
    for (ids, label) in [
        (CREDENTIALS, "Credentials completion fixture"),
        (WATCH, "Watch completion fixture"),
        (APPEARANCE, "Appearance reset fixture"),
    ] {
        assert_notice(cx, ids.0, label, true)?;
        dismiss(cx, ids)?;
        assert_eq!(cx.debug_bounds("reset-style"), Some(reset));
    }
    for ids in [SCHEDULE, SYNC, APPEARANCE, WATCH, CREDENTIALS] {
        assert!(cx.debug_bounds(ids.0).is_none());
    }
    assert!(
        cx.debug_bounds("settings-form-viewport")?
            .contains(&cx.debug_bounds("reset-style")?.center())
    );
    Some(())
}

// A preview and notices must leave the whole page tree reachable.
fn check_compact_page_navigation(cx: &mut VisualTestContext) {
    focus_search(cx);
    cx.simulate_keystrokes("tab end enter");
    redraw(cx);
    assert!(cx.debug_bounds("settings-storage-content").is_some());
    cx.simulate_keystrokes("ctrl-j");
    redraw(cx);
    cx.simulate_keystrokes("ctrl-j");
    redraw(cx);
    assert!(cx.debug_bounds("settings-storage-content").is_some());
    select_page(cx, Section::Appearance);
}

fn seed_overflow_notices(notices: &Entity<Notices>, sync_error: &str, cx: &mut VisualTestContext) {
    // The global error takes priority while Settings successes remain queued,
    // retaining independent dismissal and a fresh timer when displayed.
    project_notice(
        notices,
        NoticeSource::Sync,
        NoticeLevel::Error,
        sync_error,
        cx,
    );
    for (source, label) in [
        (NoticeSource::Schedule, "Schedule completion fixture"),
        (NoticeSource::Credentials, "Credentials completion fixture"),
        (NoticeSource::Watch, "Watch completion fixture"),
        (NoticeSource::Appearance, "Appearance completion fixture"),
    ] {
        project_notice(notices, source, NoticeLevel::Success, label, cx);
    }
}

fn project_notice(
    notices: &Entity<Notices>,
    source: NoticeSource,
    level: NoticeLevel,
    text: &str,
    cx: &mut VisualTestContext,
) {
    cx.update(|window, app| {
        notices.update(app, |notices, cx| {
            notices.update(&NoticeEvent::Show(source, level, text.into()), window, cx);
        });
    });
    redraw(cx);
}

fn check_priority_text(
    cx: &mut VisualTestContext,
    notices: &Entity<Notices>,
    scroll: &gpui::ScrollHandle,
    label: &str,
) -> Option<()> {
    let message = cx.debug_bounds("studio-notice-message-sync")?;
    let dismiss = cx.debug_bounds(SYNC.1)?;
    let viewport = cx.update(|window, _| window.fully_visible_bounds());
    assert!(viewport.contains(&message.origin) && viewport.contains(&message.bottom_right()));
    assert!(
        viewport.contains(&dismiss.center()),
        "priority Dismiss stays reachable"
    );
    assert!(tree(cx)?.contains(label));
    let max = scroll.max_offset().y;
    assert!(max > px(0.), "the fixture must exceed the message viewport");
    scroll_at(cx, message.center(), -f32::from(max + px(1.)));
    assert_eq!(
        scroll.offset().y,
        -max,
        "the final line is reachable by wheel"
    );
    // Tab back from the real Dismiss control to the receipt body; a
    // keyboard-only user can page in both directions without moving the form.
    let button = notices.read_with(cx, |notices, _| {
        notices.test_dismiss_focus(NoticeSource::Sync)
    })?;
    focus_by_tab(cx, &button);
    cx.simulate_keystrokes("shift-tab");
    let pages = (f32::from(max) / f32::from(message.size.height)).ceil() as usize;
    for _ in 0..=pages {
        cx.simulate_keystrokes("pageup");
        redraw(cx);
    }
    assert_eq!(scroll.offset().y, px(0.));
    cx.simulate_keystrokes("pagedown");
    redraw(cx);
    assert!(
        scroll.offset().y < px(0.),
        "the focused message takes Page Down"
    );
    Some(())
}

fn focus_by_tab(cx: &mut VisualTestContext, target: &gpui::FocusHandle) {
    for _ in 0..100 {
        if cx.update(|window, _| target.is_focused(window)) {
            return;
        }
        cx.simulate_keystrokes("tab");
        redraw(cx);
    }
    panic!("The mounted Kit dismissal must be reachable by Tab");
}

fn press_enter(cx: &mut VisualTestContext) -> Option<()> {
    let enter = gpui::Keystroke::parse("enter").ok()?;
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: enter.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke: enter });
    redraw(cx);
    Some(())
}

fn assert_notice(
    cx: &mut VisualTestContext,
    id: &'static str,
    label: &str,
    visible: bool,
) -> Option<()> {
    assert_eq!(tree(cx)?.contains(label), visible);
    assert_eq!(cx.debug_bounds(id).is_some(), visible);
    Some(())
}

fn dismiss(cx: &mut VisualTestContext, (id, button): (&'static str, &'static str)) -> Option<()> {
    // Every promoted receipt starts its own 400ms Kit entry. When motion
    // is enabled, click the settled on-screen control, not its raw slide box.
    if !cx.update(|_, app| app.reduce_motion()) {
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(450));
        cx.update(Window::simulate_next_frame);
        redraw(cx);
    }
    let control = cx.debug_bounds(button)?;
    let host = cx.debug_bounds("studio-notice-viewport")?;
    assert!(
        host.contains(&control.center()),
        "{button} must be reachable inside the visible notice pane: control={control:?}, viewport={host:?}"
    );
    click(cx, button)?;
    assert!(cx.debug_bounds(id).is_none(), "{id} remains after Dismiss");
    // Prove redaction before allowing Kit's actual exit/reflow to settle.
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(400));
    redraw(cx);
    cx.update(Window::simulate_next_frame);
    redraw(cx);
    Some(())
}

fn click(cx: &mut VisualTestContext, selector: &'static str) -> Option<()> {
    let bounds = cx.debug_bounds(selector)?;
    cx.simulate_click(bounds.center(), Modifiers::default());
    redraw(cx);
    Some(())
}

fn scroll_at(cx: &mut VisualTestContext, position: Point<Pixels>, delta_y: f32) {
    cx.simulate_event(gpui::ScrollEvent {
        position,
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(delta_y))),
        modifiers: Modifiers::default(),
        touch_phase: gpui::TouchPhase::Moved,
        source: gpui::ScrollSource::Pointer,
    });
    redraw(cx);
}

fn redraw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

fn tree(cx: &mut VisualTestContext) -> Option<String> {
    redraw(cx);
    cx.update(|window, _| window.debug_a11y_tree_json())
}
