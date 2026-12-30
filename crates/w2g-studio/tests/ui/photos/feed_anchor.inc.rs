#[gpui::test]
fn refresh_and_dashboard_round_trip_keep_deep_gallery_rows_in_place(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("state.sqlite3");
    seed_cleanup_pages(&path, 239).unwrap();
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        home.path().to_path_buf(),
        home.path().join("config.toml"),
        path.clone(),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    cx.update(|app| {
        let mut style = Style::default();
        style.reduce_motion = true;
        app.set_global(style);
    });
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.simulate_keystrokes("alt-2");
    cx.run_until_parked();
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .unwrap();
    let pane = studio.read_with(cx, |studio, _| studio.photos.as_ref().unwrap().clone());
    pane.update_in(cx, |pane, window, cx| pane.focus.focus(window, cx));
    for _ in 0..32 {
        cx.simulate_keystrokes("pagedown");
        settle_gallery_layout(cx);
        if pane.read_with(cx, |pane, _| pane.page.as_ref().unwrap().page >= 4) {
            break;
        }
    }
    let snapshot = |cx: &mut VisualTestContext| {
        let sample = cx.debug_bounds("photos-media-16").unwrap();
        pane.read_with(cx, |pane, _| {
            let page = pane.page.as_ref().unwrap();
            assert!(page.page >= 4 && page.items.len() as i64 > page.per_page);
            (
                page.items.iter().map(photo_key).collect::<Vec<_>>(),
                pane.gallery_scroll.offset(),
                sample,
            )
        })
    };
    let before = snapshot(cx);
    let refresh = if cfg!(target_os = "macos") {
        "cmd-r"
    } else {
        "ctrl-r"
    };
    cx.simulate_keystrokes(refresh);
    settle_gallery_layout(cx);
    assert_eq!(
        snapshot(cx),
        before,
        "refresh must not collapse to the oldest retained batch"
    );
    cx.simulate_keystrokes("alt-1");
    cx.run_until_parked();
    assert!(cx.debug_bounds("photos-gallery").is_none());
    cx.simulate_keystrokes("alt-2");
    settle_gallery_layout(cx);
    assert_eq!(
        snapshot(cx),
        before,
        "returning to Photos must restore identical retained rows and screen positions"
    );
}
