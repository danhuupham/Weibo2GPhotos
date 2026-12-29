#[gpui::test]
fn dialog_motion_launcher_and_discard_restore_the_dirty_field(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(home.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Schedule);
    crate::advance_motion(cx, 500);
    click(cx, "timer-1");
    cx.simulate_keystrokes(SELECT_ALL_KEY);
    cx.simulate_input("12:34");
    let field = cx.update(|window, app| window.focused(app).expect("edited timer"));
    for reduced in [false, true] {
        cx.update(|_, app| app.set_reduce_motion(reduced));
        for (key, selector) in [(LAUNCHER_KEY, "studio-launcher"), ("alt-1", "keep-editing")] {
            cx.simulate_keystrokes(key);
            assert!(cx.debug_bounds(selector).is_some(), "{selector}");
            crate::dialog_motion::assert_fade_slide(cx, reduced);
            assert!(cx.update(|window, _| field.is_focused(window)));
            assert!(studio.read_with(cx, StudioRoot::has_unsaved_form));
            // Deliver the restored form's pending layout before checking for ongoing animation.
            crate::advance_motion(cx, 0);
            crate::assert_motion_idle(cx);
        }
    }
}

#[gpui::test]
fn dialog_motion_saved_album_plan_and_review_cancel_without_removal(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(home.path());
    runtime
        .upsert_album_sync(w2g_desktop::types::AlbumUpsertReq {
            original_name: None,
            name: "Motion fixture".to_owned(),
            han: None,
            uids: vec!["123456".to_owned()],
            overrides: w2g_core::config_profiles::AlbumOverrides::default(),
        })
        .expect("seed saved album");
    let observed = runtime.clone();
    let (_root, cx) =
        cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(1440.), px(1200.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("3");
    crate::advance_motion(cx, 500);
    click(cx, "album-stage-1");
    crate::advance_motion(cx, 500);
    for reduced in [false, true] {
        cx.update(|_, app| app.set_reduce_motion(reduced));
        for (action, content) in [
            ("inspect-album-plan", "sync-plan-content"),
            ("remove-profile", "album-review-detail"),
        ] {
            click(cx, action);
            assert!(cx.debug_bounds(content).is_some(), "{content}");
            crate::dialog_motion::assert_fade_slide(cx, reduced);
            // Deliver the restored form's pending layout before checking for ongoing animation.
            crate::advance_motion(cx, 0);
            crate::assert_motion_idle(cx);
        }
    }
    assert_eq!(observed.get_config_sync().albums[0].name, "Motion fixture");
}
