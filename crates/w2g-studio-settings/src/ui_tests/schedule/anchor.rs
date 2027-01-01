//! Exercise a real interval draft. No scheduler or live jobs are started.

use super::*;

#[gpui::test]
fn typed_local_anchor_validates_persists_and_keeps_picker_in_step(cx: &mut gpui::TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config.toml");
    let database = tmp.path().join("state.sqlite3");
    let original = "2027-01-11T04:31:00Z";
    let seed = format!(
        "[desktop]\nauto_sync_interval_hours = 2\nauto_sync_interval_start = \"{original}\"\n"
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
    assert!(
        tree.contains("YYYY-MM-DD HH:mm (24 giờ)")
            && tree.contains("Chọn ngày giờ bắt đầu đồng bộ")
    );
    let input = pane.read_with(cx, |pane, app| {
        assert_eq!(
            pane.anchor_request(0, app).unwrap().as_deref(),
            Some(original)
        );
        assert!(!pane.schedule_dirty);
        pane.anchors[0].input.clone()
    });
    let focus = cx.update(|_, app| input.focus_handle(app));
    cx.update(|window, app| focus.focus(window, app));
    let replace = |cx: &mut VisualTestContext, text: &str| {
        cx.update(|_, app| {
            app.write_to_clipboard(gpui::ClipboardItem::new_string(text.to_owned()))
        });
        cx.simulate_keystrokes("ctrl-a ctrl-v");
        cx.run_until_parked();
    };
    // The user's invalid text survives rendering and Save; the previously
    // selected instant cannot be silently applied.
    replace(cx, "2027-02-30 12:34");
    pane.update_in(cx, |pane, window, cx| pane.save_schedule(window, cx));
    pane.read_with(cx, |pane, app| {
        assert!(pane.schedule_dirty && pane.schedule_error.is_some());
        assert_eq!(input.read(app).value(), "2027-02-30 12:34");
        assert!(
            pane.anchors[0]
                .picker
                .read(app)
                .date_time()
                .start()
                .is_none()
        );
    });
    assert_eq!(std::fs::read_to_string(&config).unwrap(), seed);
    cx.simulate_keystrokes("ctrl-z");
    cx.run_until_parked();
    pane.read_with(cx, |pane, app| {
        assert_eq!(
            pane.anchor_request(0, app).unwrap().as_deref(),
            Some(original)
        )
    });

    let valid = "2028-02-29 12:34";
    replace(cx, valid);
    let expected = pane.read_with(cx, |pane, app| {
        let civil = pane.anchors[0]
            .picker
            .read(app)
            .date_time()
            .start()
            .unwrap();
        assert_eq!(civil.strftime("%Y-%m-%d %H:%M").to_string(), valid);
        let stamp = w2g_core::datetime::local_time_zone()
            .to_ambiguous_zoned_datetime(civil)
            .unambiguous()
            .unwrap()
            .timestamp()
            .to_string();
        assert_eq!(
            pane.anchor_request(0, app).unwrap().as_deref(),
            Some(stamp.as_str())
        );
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
