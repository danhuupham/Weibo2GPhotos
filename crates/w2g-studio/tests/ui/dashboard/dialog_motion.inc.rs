#[gpui::test]
fn dialog_motion_force_stop_restores_focus_without_dispatch(cx: &mut gpui::TestAppContext) {
    use w2g_studio_core::preferences::Style;

    let (_home, _studio, dashboard, cx) =
        studio_loader_fixture(cx, gpui::size(px(1280.), px(800.))).expect("mount Studio");
    let requests = setup_force_stop(&dashboard, cx);
    for reduced in [false, true] {
        cx.update(|window, app| {
            let mut style = Style::current(app);
            style.reduce_motion = reduced;
            theme::update(app, style, window.appearance());
        });
        let opener = open_force_stop_from_toolbar(&dashboard, cx).expect("Force Stop trigger");
        crate::dialog_motion::assert_fade_slide(cx, reduced);
        assert!(cx.update(|window, _| opener.is_focused(window)));
        assert!(requests.borrow().is_empty());
    }
    // The synthetic job is still active; only reduced motion also stops its live pulse.
    crate::assert_motion_idle(cx);
}
