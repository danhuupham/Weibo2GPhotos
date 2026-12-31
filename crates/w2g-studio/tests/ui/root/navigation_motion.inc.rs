use crate::{advance_motion, assert_motion_idle};

const WORKSPACE_VISITS: [(&str, Workspace, &str); 6] = [
    ("2", Workspace::Photos, "kbd:2"),
    ("3", Workspace::Albums, "kbd:3"),
    ("4", Workspace::Issues, "kbd:4"),
    ("5", Workspace::History, "kbd:5"),
    ("6", Workspace::Settings, "kbd:6"),
    ("1", Workspace::Dashboard, "kbd:1"),
];

#[gpui::test]
fn hover_icons_play_once_without_moving_focus_or_controls(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(home.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    for (width, height) in [(1280., 720.), (960., 560.)] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        advance_motion(cx, 1200);
        let focus = cx.update(|window, app| window.focused(app));
        for selector in ["kbd:6", "refresh-studio", "kbd:2", "studio-theme"] {
            let bounds = cx.debug_bounds(selector).expect(selector);
            cx.simulate_mouse_move(bounds.center(), None, gpui::Modifiers::none());
            cx.run_until_parked();
            assert!(advance_motion(cx, 65) > 0, "no entry: {selector}");
            assert!(advance_motion(cx, 65) > 0, "no motion: {selector}");
            assert_eq!(cx.debug_bounds(selector), Some(bounds));
            assert_eq!(cx.update(|window, app| window.focused(app)), focus);
            advance_motion(cx, 600);
            assert_motion_idle(cx);
        }
        assert_eq!(
            studio.read_with(cx, |root, _| root.page),
            Workspace::Dashboard
        );
    }
    click(cx, "kbd:2");
    assert_eq!(studio.read_with(cx, |root, _| root.page), Workspace::Photos);
}

// The cue changes width, so query its bounds only after painting this frame.
fn cue_alpha(cx: &mut gpui::VisualTestContext) -> f32 {
    cx.update(|window, app| window.draw(app).clear(app));
    let Some(bounds) = cx.debug_bounds("workspace-nav-cue") else {
        return 0.;
    };
    cx.update(|window, _| {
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
fn workspace_motion_keeps_chrome_stable_across_presets_and_languages(cx: &mut TestAppContext) {
    use preferences::{Language, Style, WindowSizePreset};

    let _locale = locale::lock_component_locale_for_test();
    let home = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(home.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    cx.simulate_accessibility_activation();
    assert_eq!(cue_alpha(cx), 0., "no pulse on initial mount");

    // Keep testing the compact icon rail at the automatic small-screen
    // fallback, in addition to the three user-selectable sizes.
    for (width, height) in [
        (960, 560),
        WindowSizePreset::Standard.dimensions(),
        WindowSizePreset::Large.dimensions(),
        WindowSizePreset::ExtraLarge.dimensions(),
    ] {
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
                for key in ["6", "5", "4"] {
                    cx.simulate_keystrokes(key);
                    cx.run_until_parked();
                }
                assert_eq!(studio.read_with(cx, |root, _| root.page), Workspace::Issues);
                let geometry = |cx: &mut gpui::VisualTestContext| {
                    ["studio-rail", "studio-toolbar", "workspace-heading"]
                        .map(|selector| cx.debug_bounds(selector).expect(selector))
                };
                let shell = geometry(cx);
                let start = cue_alpha(cx);
                assert!(start > 0.5, "new destination actually painted: {start}");
                assert_active_rail_highlight(cx, "kbd:4");
                assert_search_shape(cx);
                let first_width = cx.debug_bounds("workspace-nav-cue").unwrap().size.width;
                let pane = cx.debug_bounds("studio-active-pane").unwrap();
                advance_motion(cx, 90);
                let midway = cue_alpha(cx);
                assert!(
                    midway > 0. && midway < start,
                    "midway alpha {midway} from {start}"
                );
                assert_eq!(geometry(cx), shell);
                assert!(cx.debug_bounds("workspace-nav-cue").unwrap().size.width > first_width);
                let moving = cx.debug_bounds("studio-active-pane").unwrap();
                assert_eq!(moving.size, pane.size);
                assert_eq!(moving.top(), pane.top());
                assert!(moving.left() > pane.left());
                advance_motion(cx, 90);
                assert_eq!(
                    cue_alpha(cx),
                    0.,
                    "cue settled by the normal token deadline"
                );
                assert!(cx.debug_bounds("workspace-nav-cue").is_none());
                assert_eq!(
                    cx.debug_bounds("studio-active-pane").unwrap().left(),
                    shell[1].left()
                );
                let tree: serde_json::Value = serde_json::from_str(&screen(cx).unwrap()).unwrap();
                assert!(tree["nodes"].as_object().unwrap().values().any(|node| {
                    let aria = &node["aria"];
                    aria["role"] == "TreeItem"
                        && aria["selected"] == true
                        && aria["label"] == language.translate("Issues")
                }));
                // A new destination replaces the interrupted History entrance.
                for (key, destination) in [
                    ("1", Workspace::Dashboard),
                    ("2", Workspace::Photos),
                    ("3", Workspace::Albums),
                ] {
                    cx.simulate_keystrokes("5");
                    cx.run_until_parked();
                    assert!(cue_alpha(cx) > 0.);
                    cx.simulate_keystrokes(key);
                    cx.run_until_parked();
                    assert_eq!(studio.read_with(cx, |root, _| root.page), destination);
                    assert!(cue_alpha(cx) > 0.);
                }
                let shell = geometry(cx);
                click(cx, "albums-status-tab");
                assert_eq!(
                    studio.read_with(cx, |root, _| root.page),
                    Workspace::AlbumStatus
                );
                assert!(cue_alpha(cx) > 0.);
                advance_motion(cx, 180);
                assert_eq!(cue_alpha(cx), 0.);
                assert_eq!(geometry(cx), shell);
            }
        }
    }
}

fn assert_active_rail_highlight(cx: &mut gpui::VisualTestContext, shortcut: &'static str) {
    let row = cx.debug_bounds(shortcut).expect("workspace shortcut");
    cx.update(|window, app| {
        let point = row.center().scale(window.scale_factor());
        let radius = app.theme().radius.scale(window.scale_factor()).0;
        let quads = window.painted_quads();
        let active = |quad: &&gpui::Quad| {
            quad.background.as_solid() == Some(app.theme().sidebar_accent)
                && quad.bounds.contains(&point)
        };
        assert!(
            quads
                .iter()
                .filter(active)
                .any(|quad| quad.content_mask.bounds.contains(&point)),
            "missing active highlight for {shortcut}"
        );
        // Rounded fills have separate rectangular interior and rounded edge quads.
        assert!(
            quads.iter().filter(active).any(|quad| {
                !quad.content_mask.bounds.is_empty()
                    && (quad.corner_radii.top_left.0 - radius).abs() < 0.5
                    && (quad.corner_radii.top_right.0 - radius).abs() < 0.5
                    && (quad.corner_radii.bottom_left.0 - radius).abs() < 0.5
                    && (quad.corner_radii.bottom_right.0 - radius).abs() < 0.5
            }),
            "missing theme-shaped active highlight for {shortcut}"
        );
    });
}

fn assert_search_shape(cx: &mut gpui::VisualTestContext) {
    let bounds = cx.debug_bounds("studio-search").expect("quick launcher");
    cx.update(|window, app| {
        let scale = window.scale_factor();
        let bounds = bounds.scale(scale);
        let radius = app.theme().radius.scale(scale).0;
        assert!(
            window.painted_quads().iter().any(|quad| {
                quad.bounds == bounds
                    && quad.background.as_solid() == Some(theme::segmented_track_surface(app))
                    && (quad.corner_radii.top_left.0 - radius).abs() < 0.5
                    && (quad.corner_radii.bottom_right.0 - radius).abs() < 0.5
            }),
            "quick launcher should use the theme's standard corner radius"
        );
    });
}

#[gpui::test]
fn workspace_motion_tracks_all_six_destinations_then_stops(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(home.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.run_until_parked();
    advance_motion(cx, 1100);
    let rest = cx.debug_bounds("studio-active-pane").unwrap();
    let distance = cx.update(|window, _| window.rem_size() * 0.5);
    for (key, destination, shortcut) in WORKSPACE_VISITS {
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        assert_eq!(studio.read_with(cx, |s, _| s.page), destination);
        let start = cue_alpha(cx);
        assert!(start > 0.5);
        let mut entry = rest;
        entry.origin.x += if destination == Workspace::Dashboard {
            -distance
        } else {
            distance
        };
        assert_eq!(cx.debug_bounds("studio-active-pane"), Some(entry));
        assert_active_rail_highlight(cx, shortcut);
        assert!(advance_motion(cx, 45) > 0);
        assert_active_rail_highlight(cx, shortcut);
        let midway = cue_alpha(cx);
        assert!(midway > 0. && midway < start);
        let pane = cx.debug_bounds("studio-active-pane").unwrap();
        assert_eq!(pane.size, rest.size);
        assert_eq!(pane.top(), rest.top());
        assert!(
            pane.left() > rest.left().min(entry.left())
                && pane.left() < rest.left().max(entry.left())
        );
        advance_motion(cx, 135);
        assert!(cx.debug_bounds("workspace-nav-cue").is_none());
        assert_eq!(cx.debug_bounds("studio-active-pane"), Some(rest));
        advance_motion(cx, 1000);
        assert_active_rail_highlight(cx, shortcut);
        assert_motion_idle(cx);
    }
}

#[gpui::test]
fn settings_sidebar_marks_the_new_section_immediately_and_remains_idle(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(home.path());
    let (_, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.simulate_keystrokes("6");
    cx.run_until_parked();
    advance_motion(cx, 600);
    let start = active_settings_sidebar_item_bounds(cx).expect("initial active Kit row");
    super::settings::select_page(cx, Section::Schedule);
    let active = active_settings_sidebar_item_bounds(cx).expect("active Kit sidebar fill");
    assert!(active.center().y > start.center().y);
    advance_motion(cx, 45);
    assert_eq!(active_settings_sidebar_item_bounds(cx), Some(active));
    advance_motion(cx, 600);
    assert_eq!(active_settings_sidebar_item_bounds(cx), Some(active));
    assert_motion_idle(cx);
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
fn initial_platform_reduce_motion_overrides_saved_off_for_all_workspaces(cx: &mut TestAppContext) {
    use preferences::{Language, Style};

    let _locale = locale::lock_component_locale_for_test();
    let home = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(home.path());
    let saved = Style::default().with_language(Language::En);
    assert!(!saved.reduce_motion);
    let path = runtime.preferences_path();
    let bytes = serde_json::to_vec(&saved).unwrap();
    std::fs::write(&path, &bytes).unwrap();

    // Seed the platform-reported preference before Studio's first theme
    // update; exercise the real persisted preference loader.
    cx.update(|app| {
        app.set_reduce_motion(true);
        StudioRoot::load_preferences(&runtime)(app);
        assert!(app.reduce_motion());
        assert!(!Style::current(app).reduce_motion);
    });
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    cx.simulate_accessibility_activation();
    assert!(cx.update(|_, app| app.reduce_motion() && !Style::current(app).reduce_motion));

    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.run_until_parked();
    let pane = cx.debug_bounds("studio-active-pane").unwrap();
    let wakes = std::rc::Rc::new(std::cell::Cell::new(0));
    let _watch = cx.update(|_, app| {
        let wakes = wakes.clone();
        app.observe(&studio, move |_, _| wakes.set(wakes.get() + 1))
    });
    for (key, destination, shortcut) in WORKSPACE_VISITS {
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        assert_eq!(studio.read_with(cx, |root, _| root.page), destination);
        assert_eq!(cx.debug_bounds("studio-active-pane"), Some(pane));
        assert!(cx.debug_bounds("workspace-nav-cue").is_none());
        assert_eq!(cue_alpha(cx), 0.);
        assert_active_rail_highlight(cx, shortcut);
        // Deliver first-layout work (gallery measurement and Kit tab stops) at t=0.
        advance_motion(cx, 0);
        let before = wakes.get();
        assert_motion_idle(cx);
        assert_eq!(wakes.get(), before, "{destination:?} must not animate");
        assert!(cx.debug_bounds("workspace-nav-cue").is_none());
        assert_eq!(cue_alpha(cx), 0.);
    }
    assert!(cx.update(|_, app| app.reduce_motion() && !Style::current(app).reduce_motion));
    assert_eq!(std::fs::read(path).unwrap(), bytes);
}

#[gpui::test]
fn gallery_selection_scroll_and_io_stay_stable_during_navigation_and_overlays(
    cx: &mut TestAppContext,
) {
    use std::sync::atomic::{AtomicUsize, Ordering};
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
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    // Kit's overlay scrollbar uses a wall clock, unlike the GPUI test clock
    // driving the workspace cue and selection transitions below. Keep its
    // track visible in this fixture so the wheel gesture cannot start that
    // unrelated timer/fade. The pointer is never on the scrollbar thumb.
    cx.update(|_, app| {
        Theme::set_scrollbar_mode(gpui_component::scroll::ScrollbarMode::Always, app);
    });
    // Compact Photos intentionally scrolls the body; wide pages fit their viewport.
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("5");
    cx.run_until_parked();
    assert!(cue_alpha(cx) > 0.);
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
    let mut settled = body;
    settled.origin.x += cx.update(|window, _| window.rem_size() * 0.5);
    cx.simulate_event(gpui::ScrollEvent {
        position: body.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-128.))),
        ..Default::default()
    });
    cx.run_until_parked();
    let pointer = cx.update(|window, _| window.mouse_position());
    assert!(body.contains(&pointer) && pointer.x < body.right() - px(40.));
    // The initial wheel scroll can request an adjacent masonry batch. Deliver
    // its deferred layout/IO at the same clock instant before measuring motion;
    // a real window has this frame loop even before opening an overlay.
    for _ in 0..4 {
        advance_motion(cx, 0);
    }
    assert!(photos.read_with(cx, |p, _| {
        let page = p.page.as_ref().unwrap();
        page.items.len() as i64 > page.per_page
    }));
    let state = |cx: &mut gpui::VisualTestContext| {
        photos.read_with(cx, |p, _| {
            (
                p.query_id,
                p.gallery_scroll.offset(),
                p.selection.selected.clone(),
                p.thumbnails.len(),
                cdn.0.load(Ordering::Relaxed),
                p.page
                    .as_ref()
                    .map(|page| (page.page, page.items.len(), page.total)),
            )
        })
    };
    let saved = state(cx);
    assert!(
        saved.1.y < px(0.) && saved.2.len() == 1 && saved.4 > 0,
        "{saved:?}"
    );
    let opener = cx.update(|w, app| w.focused(app).expect("focused gallery control"));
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
        advance_motion(cx, 30);
        assert!(cue_alpha(cx) > 0.);
        let moving = cx.debug_bounds("photos-body").unwrap();
        assert_eq!(moving.size, body.size);
        assert_eq!(moving.top(), body.top());
        assert!(moving.left() > body.left() && moving.left() <= settled.left());
        assert!(studio.read_with(cx, |s, _| active(s)));
        assert!(cx.update(|w, _| overlay.is_focused(w)));
        assert_eq!(state(cx), saved);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(studio.read_with(cx, |s, _| !s.launcher_open() && !s.activity_open));
        assert!(cx.update(|w, _| opener.is_focused(w)));
    }
    for millis in [120, 300, 300] {
        advance_motion(cx, millis);
        assert_eq!(
            state(cx),
            saved,
            "movement must not reload or scroll the gallery"
        );
        assert_eq!(cx.debug_bounds("photos-body"), Some(settled));
    }
    assert_eq!(cue_alpha(cx), 0.);

    assert!(cx.update(|_, app| {
        !app.reduce_motion()
            && app.theme().scrollbar_mode == gpui_component::scroll::ScrollbarMode::Always
    }));
    // No periodic redraw is acceptable after the navigation motion deadline,
    // even with the pointer still over the Photos gallery.
    for _ in 0..2 {
        assert_motion_idle(cx);
        assert_eq!(state(cx), saved);
        assert_eq!(cx.debug_bounds("photos-body"), Some(settled));
        assert!(cx.update(|w, _| opener.is_focused(w) && w.mouse_position() == pointer));
    }
}

#[gpui::test]
fn navigation_cue_keeps_overlay_focus_and_settles(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(home.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("5");
    cx.run_until_parked();
    let opener = cx.update(|w, app| w.focused(app).expect("focused workspace"));
    let mut previous = cue_alpha(cx);
    assert!(previous > 0.);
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
        let overlay = cx.update(|w, app| w.focused(app).expect("focused overlay"));
        assert_ne!(overlay, opener);
        advance_motion(cx, 30);
        let now = cue_alpha(cx);
        assert!(
            now < previous && now > 0.,
            "cue advanced from {previous} to {now}"
        );
        previous = now;
        assert!(studio.read_with(cx, |s, _| active(s)));
        assert!(cx.update(|w, _| overlay.is_focused(w)));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(studio.read_with(cx, |s, _| !s.launcher_open() && !s.activity_open));
        assert!(cx.update(|w, _| opener.is_focused(w)));
    }
    advance_motion(cx, 120);
    assert_eq!(cue_alpha(cx), 0.);
}
