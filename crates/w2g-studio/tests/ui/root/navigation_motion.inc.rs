// Read the actual toolbar paint, not an expected value from the animation helper.
fn cue_alpha(cx: &mut gpui::VisualTestContext) -> f32 {
    let Some(bounds) = cx.debug_bounds("workspace-nav-cue") else {
        return 0.;
    };
    cx.update(|window, app| {
        window.draw(app).clear(app);
        let physical = bounds.scale(window.scale_factor());
        window
            .painted_quads()
            .iter()
            .filter(|quad| quad.bounds == physical)
            .filter_map(|quad| quad.background.as_solid())
            .map(|color| color.a)
            .fold(0., f32::max)
    })
}

#[gpui::test]
fn switching_workspaces_only_animates_a_bounded_toolbar_cue(cx: &mut TestAppContext) {
    use preferences::{Language, Style, WindowSizePreset};
    use std::time::Duration;

    let _locale = locale::lock_component_locale_for_test();
    let clock = cx.background_executor.clone();
    let home = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(home.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    cx.simulate_accessibility_activation();
    assert_eq!(cue_alpha(cx), 0., "no pulse on initial mount");

    for (width, height) in [
        WindowSizePreset::Compact,
        WindowSizePreset::Standard,
        WindowSizePreset::Large,
    ]
    .map(WindowSizePreset::dimensions)
    {
        cx.simulate_resize(size(px(f32::from(width)), px(f32::from(height))));
        for language in [Language::En, Language::Vi] {
            for scheme in [theme::Preference::Light, theme::Preference::Dark] {
                cx.update(|window, app| {
                    let mut style = Style::current(app);
                    style.language = language;
                    style.color_scheme = scheme;
                    theme::update(app, style, window.appearance());
                });
                // Interrupt the first two cues before a clock tick.
                for key in ["4", "5", "3"] {
                    cx.simulate_keystrokes(key);
                    cx.run_until_parked();
                }
                assert_eq!(studio.read_with(cx, |root, _| root.page), Workspace::Albums);
                let geometry = |cx: &mut gpui::VisualTestContext| {
                    [
                        "studio-rail",
                        "studio-toolbar",
                        "workspace-heading",
                        "studio-active-pane",
                    ]
                    .map(|selector| cx.debug_bounds(selector).expect(selector))
                };
                let shell = geometry(cx);
                let start = cue_alpha(cx);
                assert!(start > 0.5, "new destination actually painted: {start}");
                let duration = cx.update(|_, app| app.theme().motion_tokens().duration_fast);
                clock.advance_clock(duration / 2);
                cx.run_until_parked();
                let midway = cue_alpha(cx);
                assert!(
                    midway > 0. && midway < start,
                    "midway alpha {midway} from {start}"
                );
                assert_eq!(geometry(cx), shell);
                clock.advance_clock(duration / 2 + Duration::from_millis(1));
                cx.run_until_parked();
                assert_eq!(cue_alpha(cx), 0., "cue settled by the fast token deadline");
                let tree: serde_json::Value = serde_json::from_str(&screen(cx).unwrap()).unwrap();
                assert!(tree["nodes"].as_object().unwrap().values().any(|node| {
                    let aria = &node["aria"];
                    aria["role"] == "TreeItem"
                        && aria["selected"] == true
                        && aria["label"] == language.translate("Albums")
                }));
                // Selecting the Albums status subtab must not replay the top-level cue.
                click(cx, "albums-status-tab");
                assert_eq!(
                    studio.read_with(cx, |root, _| root.page),
                    Workspace::AlbumStatus
                );
                assert_eq!(cue_alpha(cx), 0.);
                assert_eq!(geometry(cx), shell);
            }
        }
    }
}

#[gpui::test]
fn reduce_motion_switch_interrupts_and_does_not_replay_the_current_workspace(
    cx: &mut TestAppContext,
) {
    use preferences::{Language, Style};
    let _locale = locale::lock_component_locale_for_test();
    cx.update(|app| app.set_global(Style::default().with_language(Language::En)));
    let home = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(home.path());
    let (_, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(1600.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Appearance);
    assert!(cue_alpha(cx) > 0.);
    let focused = (0..40).any(|_| {
        let tree: serde_json::Value = serde_json::from_str(&screen(cx).unwrap()).unwrap();
        let focus = tree["gpui_focus"].as_str().unwrap_or_default();
        let aria = &tree["nodes"][focus]["aria"];
        if aria["role"] == "Switch" && aria["label"] == "Reduce motion" {
            return true;
        }
        cx.simulate_keystrokes("tab");
        false
    });
    assert!(focused, "Tab reaches the real Reduce motion switch");
    press_key(cx, "enter").expect("press and release the focused Kit switch");
    cx.run_until_parked();
    assert!(cx.update(|_, app| app.reduce_motion() && Style::current(app).reduce_motion));
    assert_eq!(cue_alpha(cx), 0.);
    press_key(cx, "enter").expect("press and release the focused Kit switch");
    cx.run_until_parked();
    assert!(cx.update(|_, app| !app.reduce_motion() && !Style::current(app).reduce_motion));
    assert_eq!(
        cue_alpha(cx),
        0.,
        "enabling motion must not replay the old route"
    );
    cx.simulate_keystrokes("alt-5");
    cx.run_until_parked();
    assert!(cue_alpha(cx) > 0., "subsequent navigation animates again");
}

#[gpui::test]
fn gallery_selection_scroll_and_io_stay_stable_during_motion_and_overlays(cx: &mut TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use w2g_core::net::sina_cdn::CdnError;
    use w2g_desktop::dashboard_cache::CdnFetcher;

    struct CountingCdn(AtomicUsize);
    impl CdnFetcher for CountingCdn {
        fn fetch_bytes(&self, _: &str) -> Result<Vec<u8>, CdnError> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Err(CdnError::Fetch("offline fixture".into()))
        }
    }
    let home = tempfile::tempdir().unwrap();
    let db = home.path().join("state.sqlite3");
    drop(w2g_db::SyncDatabase::open(&db).unwrap());
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(
            "INSERT INTO albums(album_num,name) VALUES(1,'Fixture');
         INSERT INTO users(uid,album_num) VALUES('100',1);
         WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<10000)
         INSERT INTO photos(uid,pid,post_id,taken_ts,ext,status)
         SELECT '100',printf('p%05d',n),'post',n,'.jpg','uploaded' FROM ids;",
        )
        .unwrap();
    let mut runtime = fixture_runtime(home.path());
    let cdn = Arc::new(CountingCdn(AtomicUsize::new(0)));
    runtime.fixture_cdn = Some(cdn.clone());
    let clock = cx.background_executor.clone();
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    // Compact Photos intentionally scrolls the body; wide pages fit their viewport.
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("2");
    cx.run_until_parked();
    assert!(cue_alpha(cx) > 0.);
    let photos = studio.read_with(cx, |root, _| root.photos.clone().unwrap());
    assert_eq!(
        photos.read_with(cx, |p, _| p.page.as_ref().unwrap().total),
        10_000
    );
    click(cx, "photos-select-0");
    let body = cx.debug_bounds("photos-body").unwrap();
    cx.simulate_event(gpui::ScrollEvent {
        position: body.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-128.))),
        ..Default::default()
    });
    cx.run_until_parked();
    let state = |cx: &mut gpui::VisualTestContext| {
        photos.read_with(cx, |p, _| {
            (
                p.query_id,
                p.body_scroll.offset(),
                p.selection.selected.clone(),
                p.thumbnails.len(),
                cdn.0.load(Ordering::Relaxed),
            )
        })
    };
    let saved = state(cx);
    assert!(
        saved.1.y < px(0.) && saved.2.len() == 1 && saved.4 > 0,
        "{saved:?}"
    );
    let opener = cx.update(|w, app| w.focused(app).expect("focused gallery control"));
    let mut last_alpha = cue_alpha(cx);
    for (open, launcher) in [(LAUNCHER_KEY, true), ("ctrl-j", false)] {
        cx.simulate_keystrokes(open);
        cx.run_until_parked();
        let active = |s: &StudioRoot| {
            if launcher {
                s.launcher_open()
            } else {
                s.activity_open
            }
        };
        assert!(studio.read_with(cx, |s, _| active(s)));
        let overlay = cx.update(|w, app| w.focused(app).expect("focused overlay control"));
        assert_ne!(overlay, opener);
        // A real native-animation wake happens with the overlay still open.
        clock.advance_clock(Duration::from_millis(30));
        cx.run_until_parked();
        let now = cue_alpha(cx);
        assert!(
            now < last_alpha && now > 0.,
            "cue advanced from {last_alpha} to {now}"
        );
        last_alpha = now;
        assert!(studio.read_with(cx, |s, _| active(s)));
        assert!(cx.update(|w, _| overlay.is_focused(w)));
        assert_eq!(state(cx), saved);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(studio.read_with(cx, |s, _| !s.launcher_open() && !s.activity_open));
        assert!(cx.update(|w, _| opener.is_focused(w)));
    }
    for millis in [30, 30, 300] {
        clock.advance_clock(Duration::from_millis(millis));
        cx.run_until_parked();
        assert_eq!(
            state(cx),
            saved,
            "movement must not reload or scroll the gallery"
        );
        assert_eq!(cx.debug_bounds("photos-body"), Some(body));
    }
    assert_eq!(cue_alpha(cx), 0.);
}
