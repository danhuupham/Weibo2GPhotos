//! Exercise a real interval draft. No scheduler or live jobs are started.

use super::*;

#[gpui::test]
fn time_only_anchor_types_and_preserves_the_exact_unedited_instant(cx: &mut gpui::TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config.toml");
    let database = tmp.path().join("state.sqlite3");
    let original = "2027-01-11T04:31:00Z";
    let seed = format!(
        "[desktop]\nlive_watch_interval_minutes = 120\nauto_sync_interval_hours = 480\nauto_sync_interval_start = \"{original}\"\n"
    );
    std::fs::write(&config, &seed).unwrap();
    let runtime = DesktopRuntime::with_credential_store(
        tmp.path().to_owned(),
        config.clone(),
        database.clone(),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    cx.update(gpui_component::init);
    let (pane, cx) = cx.add_window_view(|window, cx| {
        let mut style = Style::current(cx);
        style.language = Language::Vi;
        w2g_studio_core::theme::update(cx, style, window.appearance());
        SettingsPane::new(runtime.clone(), window, cx)
    });
    cx.simulate_resize(gpui::size(px(960.), px(560.)));
    cx.simulate_accessibility_activation();
    let snapshot = runtime.app_state_sync();
    pane.update_in(cx, |pane, window, cx| {
        pane.settings.update(cx, |state, cx| {
            state.set_selected_index(Section::Schedule.index(), cx)
        });
        pane.bind_schedule(&snapshot.schedule, window, cx);
        pane.app = Some(snapshot);
        pane.refresh_dirty(cx);
        cx.notify();
    });
    cx.run_until_parked();
    redraw(cx);
    let tree = cx
        .update(|window, _| window.debug_a11y_tree_json())
        .unwrap();
    assert!(tree.contains("Giờ bắt đầu đồng bộ (HH:mm)") && !tree.contains("YYYY-MM-DD"));
    let clock = pane.read_with(cx, |pane, app| {
        assert_eq!(pane.anchor_request(0).unwrap().as_deref(), Some(original));
        let saved = pane.schedule_request_for_test(app).unwrap();
        assert_eq!(
            (
                saved.live_watch_interval_minutes,
                saved.auto_sync_interval_hours
            ),
            (120, 480)
        );
        assert!(!pane.schedule_dirty);
        pane.anchors[0].clock.clone()
    });
    let focus = cx.update(|_, app| clock.focus_handle(app));
    cx.update(|window, app| focus.focus(window, app));
    cx.simulate_keystrokes("1 2 3 4");
    cx.run_until_parked();
    let expected = pane.read_with(cx, |pane, app| {
        assert_eq!(
            clock.read(app).time().strftime("%H:%M").to_string(),
            "12:34"
        );
        let stamp = pane.anchor_request(0).unwrap().unwrap();
        let civil = w2g_core::datetime::local_time_zone().to_datetime(stamp.parse().unwrap());
        assert_eq!(civil.strftime("%H:%M").to_string(), "12:34");
        assert!(pane.schedule_dirty);
        stamp
    });
    // Flush the user-facing Save path and independently read persisted TOML.
    pane.update_in(cx, |pane, window, cx| pane.save_schedule(window, cx));
    cx.run_until_parked();
    assert!(
        std::fs::read_to_string(&config)
            .unwrap()
            .contains(&expected)
    );
    assert!(!database.exists());
}
