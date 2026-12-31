#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[gpui::test]
fn force_stop_dialog_requires_unmodified_activation_of_the_explicit_choice(
    cx: &mut gpui::TestAppContext,
) {
    let (_home, studio, dashboard, cx) =
        studio_loader_fixture(cx, gpui::size(px(960.), px(560.))).expect("mount Studio");
    let requests = setup_force_stop(&dashboard, cx);
    let before = force_stop_bounds(cx);
    assert!(before.iter().all(Option::is_some));
    let trigger = cx
        .debug_bounds("force-stop-trigger")
        .expect("Force Stop trigger");
    cx.simulate_mouse_move(gpui::point(px(1.), px(1.)), None, gpui::Modifiers::none());
    cx.update(|window, app| {
        window.draw(app).clear(app);
        let bounds = trigger.scale(window.scale_factor());
        let caution = app.theme().tokens.danger.background.opacity(0.1);
        assert!(
            window
                .painted_quads()
                .iter()
                .any(|quad| { quad.bounds == bounds && quad.background == caution }),
            "the destructive review opener must use Kit's danger outline"
        );
    });
    let opener = open_force_stop_from_toolbar(&dashboard, cx)
        .expect("open dialog from rendered Force Stop trigger");
    let expired = dashboard.read_with(cx, |pane, _| {
        pane.force_review_dialog_id().expect("open force review")
    });
    assert_eq!(force_stop_bounds(cx), before);
    press_force_dialog_key(cx, "enter").expect("valid test keystroke");
    assert!(
        !force_stop_dialog_is_open(cx),
        "Enter on default Cancel only closes"
    );
    cx.update(|window, _| assert!(opener.is_focused(window)));

    press_force_dialog_key(cx, "enter").expect("valid test keystroke");
    assert!(
        force_stop_dialog_is_open(cx),
        "the restored trigger opens with Enter"
    );
    cx.update(|window, app| {
        dashboard.update(app, |pane, cx| {
            pane.confirm_force_stop_for_test(expired, window, cx);
        });
    });
    assert!(
        force_stop_dialog_is_open(cx),
        "an old callback must not close the same job's new review"
    );
    assert!(
        requests.borrow().is_empty(),
        "the old review cannot confirm the same job"
    );
    cx.simulate_keystrokes("tab");
    for key in ["ctrl-enter", "shift-space", "alt-2", "ctrl-j"] {
        press_force_dialog_key(cx, key).expect("valid test keystroke");
        assert!(
            force_stop_dialog_is_open(cx),
            "{key} must not dismiss or run"
        );
    }
    assert!(requests.borrow().is_empty());
    studio.read_with(cx, |studio, _| {
        assert_eq!(studio.page, Workspace::Dashboard);
        assert!(
            !studio.activity_open,
            "Ctrl+J must not open Activity under the alert"
        );
    });
    press_force_dialog_key(cx, "escape").expect("valid test keystroke");
    assert!(!force_stop_dialog_is_open(cx));
    assert!(requests.borrow().is_empty());
    assert_eq!(force_stop_bounds(cx), before);
    cx.update(|window, _| assert!(opener.is_focused(window)));

    let _ = open_force_stop_from_toolbar(&dashboard, cx)
        .expect("open dialog from rendered Force Stop trigger");
    cx.simulate_keystrokes("tab");
    press_force_dialog_key(cx, "space").expect("valid test keystroke");
    assert!(!force_stop_dialog_is_open(cx));
    assert_eq!(requests.borrow().as_slice(), [stop_request(42, true)]);
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[gpui::test]
fn replaced_sync_closes_its_force_stop_dialog_without_dispatch(cx: &mut gpui::TestAppContext) {
    let (_home, _studio, dashboard, cx) =
        studio_loader_fixture(cx, gpui::size(px(960.), px(560.))).expect("mount Studio");
    let requests = setup_force_stop(&dashboard, cx);
    let original_trigger = open_force_stop_from_toolbar(&dashboard, cx)
        .expect("open dialog from rendered Force Stop trigger");
    cx.simulate_keystrokes("tab");
    replace_stopping_sync(&dashboard, cx).expect("replace the fixture stopping sync");
    assert!(!force_stop_dialog_is_open(cx));
    assert!(dashboard.read_with(cx, |pane, _| pane.force_review_dialog_id().is_none()));
    assert!(requests.borrow().is_empty());

    let refresh = dashboard.read_with(cx, |pane, _| pane.refresh_focus.clone());
    cx.update(|window, _| {
        assert!(refresh.is_rendered(window) && refresh.is_focused(window));
        assert!(!original_trigger.is_rendered(window));
    });
    cx.simulate_keystrokes("tab");
    cx.update(|window, cx| {
        let next = window
            .focused(cx)
            .expect("Tab works after automatic dismissal");
        assert!(next.is_rendered(window));
        assert_ne!(next, refresh);
        assert_ne!(next, original_trigger);
    });

    let replacement_trigger = open_force_stop_from_toolbar(&dashboard, cx)
        .expect("open dialog from rendered Force Stop trigger");
    assert_ne!(replacement_trigger, original_trigger);
    cx.simulate_keystrokes("tab");
    press_force_dialog_key(cx, "enter").expect("valid test keystroke");
    assert!(!force_stop_dialog_is_open(cx));
    assert_eq!(requests.borrow().as_slice(), [stop_request(43, true)]);
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[gpui::test]
fn replaced_sync_does_not_move_focus_out_of_another_dialog(cx: &mut gpui::TestAppContext) {
    let (_home, _studio, dashboard, cx) =
        studio_loader_fixture(cx, gpui::size(px(960.), px(560.))).expect("mount Studio");
    let requests = setup_force_stop(&dashboard, cx);
    let _ = open_force_stop_from_toolbar(&dashboard, cx)
        .expect("open dialog from rendered Force Stop trigger");
    cx.update(|window, cx| {
        window.open_alert_dialog(cx, |alert, _, _| alert.title("Another decision"));
    });
    cx.run_until_parked();
    let other = cx.update(|window, cx| window.focused(cx).expect("focus the top dialog"));
    replace_stopping_sync(&dashboard, cx).expect("replace the fixture stopping sync");
    assert!(dashboard.read_with(cx, |pane, _| pane.force_review_dialog_id().is_none()));
    assert!(studio_loader_labels(cx).is_some_and(|tree| tree.contains("Another decision")));
    cx.update(|window, _| assert!(other.is_focused(window)));
    assert!(requests.borrow().is_empty());
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
fn replace_stopping_sync(
    dashboard: &Entity<DashboardPane>,
    cx: &mut gpui::VisualTestContext,
) -> Option<()> {
    dashboard.update(cx, |pane, cx| {
        let mut next = pane.app.clone()?;
        next.active_job.as_mut()?.id = 43;
        pane.apply_snapshot_for_test(next, cx);
        Some(())
    })?;
    cx.run_until_parked();
    Some(())
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
fn setup_force_stop(
    pane: &Entity<DashboardPane>,
    cx: &mut gpui::VisualTestContext,
) -> RecordedStops {
    let requests = RecordedStops::default();
    pane.update(cx, |pane, cx| {
        let mut app = fixture_app();
        app.active_job = Some(ActiveJobDto {
            id: 42,
            run_id: None,
            kind: JobKind::Sync,
            scope: None,
            started_at: String::new(),
            stop_requested: true,
            dry_run: false,
            progress: JobProgressDto::default(),
        });
        pane.overview_db_version = Some(app.db_version.clone());
        pane.app = Some(app.clone());
        pane.recorded_stops = Some(Rc::clone(&requests));
        pane.apply_snapshot_for_test(app, cx);
    });
    cx.run_until_parked();
    requests
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
fn open_force_stop_from_toolbar(
    dashboard: &Entity<DashboardPane>,
    cx: &mut gpui::VisualTestContext,
) -> Option<FocusHandle> {
    let opener = dashboard.read_with(cx, |pane, _| pane.force_trigger_focus_for_test())?;
    cx.update(|window, cx| {
        assert!(
            opener.is_rendered(window),
            "the real toolbar button owns this handle"
        );
        opener.focus(window, cx);
    });
    press_force_dialog_key(cx, "enter").ok()?;
    assert!(
        force_stop_dialog_is_open(cx),
        "the Kit alert must actually mount"
    );
    Some(opener)
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
fn force_stop_dialog_is_open(cx: &mut gpui::VisualTestContext) -> bool {
    cx.run_until_parked();
    studio_loader_labels(cx).is_some_and(|tree| tree.contains("Force stop this sync job?"))
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
fn force_stop_bounds(cx: &mut gpui::VisualTestContext) -> [Option<gpui::Bounds<gpui::Pixels>>; 3] {
    [
        "studio-toolbar",
        "dashboard-workspace",
        "force-stop-trigger",
    ]
    .map(|name| cx.debug_bounds(name))
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
fn press_force_dialog_key(
    cx: &mut gpui::VisualTestContext,
    key: &'static str,
) -> Result<(), gpui::InvalidKeystrokeError> {
    use gpui::{KeyUpEvent, Keystroke};
    let keystroke = Keystroke::parse(key)?;
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(KeyUpEvent { keystroke });
    Ok(())
}

// A conservative width for long schedules, including scrollbar and frame insets.

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
fn dispatch_retry_click(cx: &mut gpui::VisualTestContext, position: gpui::Point<gpui::Pixels>) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput};

    cx.update(|window, app| {
        // Exercise the real button but leave both queued reads unpolled.
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position,
                modifiers: Modifiers::none(),
                click_count: 1,
                first_mouse: false,
            }),
            app,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position,
                modifiers: Modifiers::none(),
                click_count: 1,
            }),
            app,
        );
    });
}
