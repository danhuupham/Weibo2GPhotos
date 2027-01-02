#[gpui::test]
fn hidden_startup_defers_dashboard_load_until_studio_is_shown(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    let (studio, cx) = cx.add_window_view(|window, cx| StudioRoot::new(runtime, false, window, cx));
    studio.update_in(cx, |studio, window, cx| studio.refresh_status(window, cx));
    cx.run_until_parked();
    studio.update_in(cx, |studio, window, cx| {
        assert!(!studio.dashboard.read(cx).has_loaded_state());
        studio.on_window_shown(window, cx);
    });
    cx.run_until_parked();
    studio.update(cx, |studio, cx| {
        assert!(studio.dashboard.read(cx).has_loaded_state());
    });
}

#[cfg(debug_assertions)]
#[gpui::test]
fn startup_sidebar_rows_after_hidden_restore(cx: &mut TestAppContext) {
    // A valid tiny first extent works too. A negative native extent used to
    // cache negative overdraw in Kit's Sidebar and leave all six rows blank.
    for (initial, restored) in [
        (size(px(1600.), px(-3200.)), size(px(1602.), px(932.))),
        (size(px(1.), px(1.)), size(px(960.), px(560.))),
    ] {
        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let runtime = fixture_runtime(temp.path());
        let handle = cx.open_window(initial, |window, cx| {
            StudioRoot::in_kit(runtime, false, window, cx)
        });
        let mut cx = gpui::VisualTestContext::from_window(*handle, cx);
        cx.simulate_visibility_change(gpui::WindowVisibility::Hidden);
        let studio = handle.root(&mut cx).unwrap().read_with(&cx, |root, _| {
            StudioRoot::entity(root).expect("mount Studio inside Kit")
        });
        cx.simulate_accessibility_activation();
        let hidden = screen(&mut cx).expect("paint the hidden-size fixture");
        assert!(!hidden.contains("\"role\": \"TreeItem\""));

        // Even if Show is dispatched before final native placement,
        // another frame at the unusable extent must not poison the rail.
        studio.update_in(&mut cx, StudioRoot::on_window_shown);
        screen(&mut cx).expect("paint while placement is pending");
        cx.simulate_resize(restored);
        cx.simulate_visibility_change(gpui::WindowVisibility::Visible);
        let shown = screen(&mut cx).expect("paint Studio after show");
        let tree: serde_json::Value = serde_json::from_str(&shown).unwrap();
        let rows: Vec<_> = tree["nodes"]
            .as_object()
            .unwrap()
            .values()
            .filter(|node| node["aria"]["role"] == "TreeItem")
            .collect();
        assert_eq!(
            rows.len(),
            Workspace::MAIN.len(),
            "navigation rows after restoring {initial:?}"
        );
        for page in Workspace::MAIN {
            assert!(
                rows.iter()
                    .any(|node| node["aria"]["label"] == tr(page.label())),
                "missing {page:?}"
            );
        }
        // Traverse the actual Sidebar's shared Tab stop and activate its
        // second row rather than bypassing it with a global shortcut.
        cx.simulate_keystrokes("tab down enter");
        cx.run_until_parked();
        assert!(studio.read_with(&cx, |studio, _| studio.page == Workspace::Photos));
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
fn sidebar_keyboard_navigation_after_hide_and_restore(cx: &mut TestAppContext) {
    for invalid_extent in [false, true] {
        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let runtime = fixture_runtime(temp.path());
        let handle = cx.open_window(size(px(1602.), px(932.)), |window, cx| {
            StudioRoot::in_kit(runtime, true, window, cx)
        });
        let mut cx = gpui::VisualTestContext::from_window(*handle, cx);
        let studio = handle.root(&mut cx).unwrap().read_with(&cx, |root, _| {
            StudioRoot::entity(root).expect("mount Studio inside Kit")
        });
        cx.simulate_accessibility_activation();
        screen(&mut cx).expect("paint normal Studio");
        cx.simulate_keystrokes("tab down");
        let tree: serde_json::Value =
            serde_json::from_str(&screen(&mut cx).expect("paint the focused navigation row"))
                .unwrap();
        let active = tree["active_descendant_focus"]
            .as_str()
            .expect("sidebar has a focused row before hiding");
        assert_eq!(tree["nodes"][active]["aria"]["label"], tr("Photos"));
        assert!(studio.read_with(&cx, |studio, _| studio.page == Workspace::Dashboard));

        cx.simulate_visibility_change(gpui::WindowVisibility::Hidden);
        if invalid_extent {
            cx.simulate_resize(size(px(1600.), px(-3200.)));
        }
        screen(&mut cx).expect("paint while hidden");
        if invalid_extent {
            cx.simulate_resize(size(px(1602.), px(932.)));
        }
        cx.simulate_visibility_change(gpui::WindowVisibility::Visible);
        studio.update_in(&mut cx, StudioRoot::on_window_shown);
        screen(&mut cx).expect("paint the restored navigation rail");
        // An ordinary hide retains the focused row. Kit's virtualized menu
        // loses its roving target when no item can be laid out; in that
        // case a keyboard user must still be able to reenter the rail.
        cx.simulate_keystrokes(if invalid_extent {
            "tab down enter"
        } else {
            "enter"
        });
        cx.run_until_parked();
        assert!(
            studio.read_with(&cx, |studio, _| studio.page == Workspace::Photos),
            "keyboard sidebar navigation failed after restore (invalid extent: {invalid_extent})"
        );
    }
}

#[gpui::test]
fn keyboard_navigation_mounts_each_workspace_and_controls_the_launcher(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    // Render enabled sync/cover and selected-album controls, not only the empty shell.
    let db = w2g_db::SyncDatabase::open(temp.path().join("state.sqlite3"))
        .expect("open fixture database");
    db.albums
        .create_album_entry(&w2g_core::config_profiles::AlbumEntry::new(
            "Studio fixture",
            vec!["99000001".to_owned()],
        ))
        .expect("seed one synthetic album");
    let runtime = fixture_runtime(temp.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    cx.run_until_parked();
    // Start on a nondefault tab so even the Dashboard key must cause a change.
    for (key, expected) in [
        ("6", Workspace::Settings),
        ("1", Workspace::Dashboard),
        ("2", Workspace::Photos),
        ("3", Workspace::Albums),
        ("4", Workspace::Issues),
        ("5", Workspace::History),
        ("6", Workspace::Settings),
    ] {
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        studio.update(cx, |studio, _| {
            assert_eq!(studio.page, expected);
            assert!(
                studio.active_pane().is_some(),
                "mounted workspace {expected:?}"
            );
            assert!(studio.pending_route.is_none());
        });
        if expected == Workspace::Albums {
            let row = cx
                .debug_bounds("album-roster-row-0")
                .expect("paint the configured album row");
            let list = cx.debug_bounds("album-roster-list").expect("roster list");
            assert!(row.left() >= list.left() && row.right() <= list.right());
            assert!(
                list.size.width - row.size.width <= px(32.),
                "row {row:?} should fill the inset roster list {list:?}"
            );
        }
    }

    cx.simulate_keystrokes("ctrl-k");
    studio.update(cx, |studio, _| assert!(studio.launcher_open()));
    cx.simulate_keystrokes("escape");
    studio.update(cx, |studio, _| {
        assert!(!studio.launcher_open());
        assert_eq!(studio.page, Workspace::Settings);
    });
}

#[cfg(debug_assertions)]
#[gpui::test]
fn workspace_digits_belong_to_focused_clock_text_and_picker(cx: &mut TestAppContext) {
    use gpui::Focusable as _;

    let temp = tempfile::tempdir().unwrap();
    drop(w2g_db::SyncDatabase::open(temp.path().join("state.sqlite3")).unwrap());
    let runtime = fixture_runtime(temp.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |kit, _| StudioRoot::entity(kit).unwrap());
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.update(|window, _| window.activate_window());
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Schedule);
    let clock = studio.read_with(cx, |studio, app| {
        studio
            .settings
            .as_ref()
            .unwrap()
            .read(app)
            .daily_picker_for_test(false)
    });
    cx.update(|window, app| clock.focus_handle(app).focus(window, app));
    cx.run_until_parked();
    // Dispatch real key events through the shell rather than mutating the draft. 12:34
    // advances to minutes; once complete, 56 replaces that last segment.
    for (key, hour, minute) in [
        ("1", 1, 0),
        ("2", 12, 0),
        ("3", 12, 3),
        ("4", 12, 34),
        ("5", 12, 5),
        ("6", 12, 56),
    ] {
        cx.simulate_keystrokes(key);
        cx.update(|window, app| {
            assert_eq!(studio.read(app).page, Workspace::Settings, "{key}");
            let field = clock.read(app);
            assert!(field.focus_handle(app).is_focused(window));
            assert_eq!((field.time().hour(), field.time().minute()), (hour, minute));
        });
    }

    // Explicit navigation still works, and other workspaces' text and
    // non-searchable dropdowns own unmodified keys too.
    cx.simulate_keystrokes("alt-2");
    click(cx, "photos-album");
    cx.simulate_input("123456");
    studio.read_with(cx, |studio, app| {
        assert_eq!(studio.page, Workspace::Photos);
        let photos = studio.photos.as_ref().unwrap().read(app);
        let picker = &photos.pickers.states[w2g_studio_photos::Picker::Album.index()];
        assert_eq!(picker.read(app).query(app).as_ref(), "123456");
        assert!(photos.filters.album.is_empty());
    });
    cx.simulate_keystrokes("escape");
    click(cx, "photos-status");
    assert!(cx.debug_bounds("photos-status-option-all").is_some());
    cx.simulate_keystrokes("1 2 3 4 5 6");
    assert!(cx.debug_bounds("photos-status-option-all").is_some());
    assert_eq!(
        studio.read_with(cx, |studio, _| studio.page),
        Workspace::Photos
    );
    cx.simulate_keystrokes("escape");
    cx.simulate_keystrokes("1");
    assert_eq!(
        studio.read_with(cx, |studio, _| studio.page),
        Workspace::Dashboard,
        "closed Select trigger must permit workspace navigation"
    );
    cx.simulate_keystrokes("5");
    assert_eq!(
        studio.read_with(cx, |studio, _| studio.page),
        Workspace::History
    );
}

#[cfg(debug_assertions)]
#[gpui::test]
fn rail_clicks_and_number_chords_follow_the_same_visible_order(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(temp.path());
    let (studio, cx) =
        cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = studio.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    cx.simulate_resize(size(px(1600.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    let routes = [
        ("kbd:1", "alt-1", Workspace::Dashboard),
        ("kbd:2", "alt-2", Workspace::Photos),
        ("kbd:3", "alt-3", Workspace::Albums),
        ("kbd:4", "alt-4", Workspace::Issues),
        ("kbd:5", "alt-5", Workspace::History),
        ("kbd:6", "alt-6", Workspace::Settings),
    ];
    let bounds = routes.map(|(row, _, _)| cx.debug_bounds(row).expect("rail shortcut target"));
    assert!(
        bounds
            .windows(2)
            .all(|pair| pair[0].bottom() < pair[1].top() && pair[0].right() == pair[1].right())
    );
    assert!(bounds[3].top() - bounds[2].bottom() > bounds[2].top() - bounds[1].bottom());
    let rail = cx.debug_bounds("studio-rail").unwrap();
    assert!(
        bounds[4].bottom() < rail.center().y,
        "History follows Issues"
    );
    assert!(bounds[5].bottom() <= rail.bottom());
    assert!(
        bounds[5].top() > rail.bottom() - px(80.),
        "Settings stays at the bottom"
    );
    assert!(cx.debug_bounds("kbd:Alt+2").is_none());
    cx.simulate_mouse_move(bounds[1].center(), None, gpui::Modifiers::none());
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    cx.update(|window, app| window.draw(app).clear(app));
    assert!(
        cx.debug_bounds("kbd:Alt+2").is_some(),
        "hover reveals the Photos shortcut"
    );
    cx.simulate_keystrokes("escape");
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    cx.update(|window, app| window.draw(app).clear(app));
    assert!(
        cx.debug_bounds("kbd:Alt+2").is_none(),
        "Escape dismisses the stationary tooltip"
    );
    cx.simulate_keystrokes("tab end enter");
    cx.run_until_parked();
    assert_eq!(studio.read_with(cx, |s, _| s.page), Workspace::Settings);
    cx.simulate_keystrokes("tab home down down down enter");
    cx.run_until_parked();
    assert_eq!(studio.read_with(cx, |s, _| s.page), Workspace::Issues);
    for (row, key, expected) in routes {
        let other = if expected == Workspace::Dashboard {
            "6"
        } else {
            "1"
        };
        cx.simulate_keystrokes(other);
        click(cx, row);
        assert_eq!(studio.read_with(cx, |s, _| s.page), expected);
        cx.simulate_keystrokes(other);
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        assert_eq!(studio.read_with(cx, |s, _| s.page), expected);
        let tree: serde_json::Value = serde_json::from_str(&screen(cx).unwrap()).unwrap();
        let nodes = tree["nodes"].as_object().unwrap();
        assert!(nodes.values().any(|node| {
            let aria = &node["aria"];
            aria["role"] == "TreeItem"
                && aria["selected"] == true
                && aria["label"] == tr(expected.label())
        }));
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
fn history_page_lists_persisted_job_runs(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let db = w2g_db::SyncDatabase::open(temp.path().join("state.sqlite3"))
        .expect("open fixture database");
    db.job_runs
        .insert(&w2g_db::NewJobRun {
            kind: "search_and_trash".to_owned(),
            outcome: "completed".to_owned(),
            ok: true,
            interrupted: false,
            dry_run: false,
            started_at: "2026-12-23 10:00:00".to_owned(),
            finished_at: "2026-12-23 10:01:00".to_owned(),
            summary: serde_json::to_string(&w2g_desktop::types::JobText::new(
                "Trashed {} of {} matched item(s)",
                ["2".into(), "2".into()],
            ))
            .expect("encode a Studio receipt"),
            error: Some("provider said 403 at /private/path".to_owned()),
            scope: None,
            phase: None,
            processed: Some(2),
            skipped: None,
            failed: Some(0),
            matched: Some(2),
            remaining: None,
        })
        .expect("seed one finished Studio job");
    db.close();
    let runtime = fixture_runtime(temp.path());
    let (studio, cx) = cx.add_window_view(|window, cx| StudioRoot::new(runtime, true, window, cx));
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    cx.simulate_keystrokes("5");
    cx.run_until_parked();
    studio.update(cx, |studio, _| {
        assert_eq!(studio.page, Workspace::History);
        assert!(studio.active_pane().is_some(), "mounted History");
    });
    assert!(cx.debug_bounds("history-page").is_some(), "paint History");
    assert!(
        cx.debug_bounds("history-run-job-1").is_some(),
        "list the persisted job run"
    );
    assert!(
        cx.debug_bounds("history-error-text-job-1").is_none(),
        "raw diagnostics stay collapsed"
    );
    click(cx, "history-error-job-1");
    assert!(
        cx.debug_bounds("history-error-text-job-1").is_some(),
        "the disclosure shows the full error"
    );

    // Rows keep typed data and translate at paint, so a language switch
    // re-renders them instead of showing the cached strings.
    let _locale = locale::lock_component_locale_for_test();
    cx.update(|window, app| {
        let mut style = preferences::Style::current(app);
        style.language = preferences::Language::Vi;
        app.set_global(style.clone());
        theme::update(app, style, window.appearance());
    });
    studio.update(cx, |_, cx| cx.notify());
    let tree = screen(cx).expect("repaint the History page");
    assert!(tree.contains("Đã hoàn tất"), "tree: {tree}");
    assert!(tree.contains("Đã chuyển vào thùng rác 2 trong 2 mục khớp"));
}

#[gpui::test]
fn full_sync_is_labeled_for_all_albums_even_in_scoped_views(cx: &mut TestAppContext) {
    use gpui::{Modifiers, size};

    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let db_path = temp.path().join("state.sqlite3");
    let db = w2g_db::SyncDatabase::open(&db_path).expect("open the fixture catalog");
    for (name, uid) in [("Studio fixture", "99000001"), ("Other album", "99000002")] {
        db.albums
            .create_album_entry(&w2g_core::config_profiles::AlbumEntry::new(
                name,
                vec![uid.to_owned()],
            ))
            .expect("seed a distinct local album");
    }
    db.close();
    let version = w2g_db::db_version_token(&db_path);
    let runtime = fixture_runtime(temp.path());
    let (root, cx) =
        cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime.clone(), true, window, cx));
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.run_until_parked();
    let studio = root.read_with(cx, |root, _| {
        StudioRoot::entity(root).expect("mount Studio inside Kit")
    });
    cx.simulate_keystrokes("3");
    cx.run_until_parked();
    let row = cx
        .debug_bounds("album-roster-row-0")
        .expect("show a configured album");
    cx.simulate_click(row.center(), Modifiers::default());
    cx.run_until_parked();

    let all = cx
        .debug_bounds("Sync all albums")
        .expect("the global action states its full scope");
    let scoped = cx
        .debug_bounds("sync-selected-album")
        .expect("the selected album keeps its separate action");
    assert_ne!(all.center(), scoped.center());

    cx.update(|window, cx| {
        studio.update(cx, |studio, cx| {
            studio.navigate(
                StudioRoute::PhotosAlbum("Studio fixture".to_owned()),
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Photos));
    assert!(cx.debug_bounds("Sync all albums").is_some());
    assert!(cx.debug_bounds("sync-selected-album").is_none());
    let app = runtime.app_state_sync();
    assert!(app.active_job.is_none() && app.last_outcome.is_none());
    assert_eq!(w2g_db::db_version_token(&db_path), version);
}

#[gpui::test]
fn dashboard_setup_opens_album_library_without_starting_sync(cx: &mut TestAppContext) {
    use gpui::{Modifiers, size};

    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    let (root, cx) =
        cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime.clone(), true, window, cx));
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    let studio = root.read_with(cx, |root, _| {
        StudioRoot::entity(root).expect("mount Studio inside Kit")
    });
    cx.debug_bounds("dashboard-open-album-library")
        .expect("show a first-run navigation button at compact size");

    // Sidebar, launcher, appearance, refresh, activity, optional Agent, global sync,
    // followed by the original first-run setup.
    cx.simulate_keystrokes("tab tab tab tab tab");
    cx.update(|window, app| {
        assert!(studio.read(app).activity_button_focus.is_focused(window));
    });
    cx.simulate_keystrokes("tab");
    let tree: serde_json::Value = serde_json::from_str(&cx.update(|w, app| {
        w.draw(app).clear(app);
        w.debug_a11y_tree_json()
            .expect("native control accessibility tree")
    }))
    .unwrap();
    let focused = tree["gpui_focus"]
        .as_str()
        .expect("Agent should be focused");
    assert_eq!(tree["nodes"][focused]["aria"]["label"], "Agent");
    cx.simulate_keystrokes("tab tab");
    let keystroke = gpui::Keystroke::parse("enter").expect("valid activation key");
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Dashboard));
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
    studio.read_with(cx, |studio, _| {
        assert_eq!(studio.page, Workspace::Albums);
        assert!(studio.pending_route.is_none());
    });

    cx.simulate_keystrokes("1");
    cx.run_until_parked();
    let connections = cx
        .debug_bounds("dashboard-check-connections")
        .expect("show the first-run connection check");
    cx.simulate_click(connections.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Settings));
    super::settings::select_page(cx, Section::Appearance);
    assert!(cx.debug_bounds("settings-connections-content").is_none());

    cx.simulate_keystrokes("alt-1");
    cx.run_until_parked();
    let connections = cx
        .debug_bounds("dashboard-check-connections")
        .expect("show connection check again");
    cx.simulate_click(connections.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Settings));
    assert!(
        cx.debug_bounds("settings-connections-content").is_some(),
        "the Dashboard shortcut must open Connections, not the last Settings section"
    );

    cx.simulate_keystrokes("alt-1");
    cx.run_until_parked();
    let setup = cx
        .debug_bounds("dashboard-open-album-library")
        .expect("show setup after returning to the Dashboard");
    cx.simulate_click(setup.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Albums));
    let app = runtime.app_state_sync();
    assert!(app.active_job.is_none() && app.last_outcome.is_none());
    assert!(!temp.path().join("config.toml").exists());
    assert!(!temp.path().join("state.sqlite3").exists());
}

#[cfg(debug_assertions)]
#[derive(Default)]
struct IssuePhotoArtwork(std::sync::Mutex<Vec<String>>);

#[cfg(debug_assertions)]
impl w2g_desktop::dashboard_cache::CdnFetcher for IssuePhotoArtwork {
    fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, w2g_core::net::sina_cdn::CdnError> {
        w2g_core::lock_mutex(&self.0).push(url.to_owned());
        Ok(W2G_LOGO_PNG.to_vec())
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
fn kit_issues_disclosures_and_routes_open_the_synthetic_photo(cx: &mut TestAppContext) {
    use gpui::{Modifiers, size};
    use w2g_core::models::PhotoStatus;
    use w2g_db::{PhotoRecord, SyncDatabase};

    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let db = SyncDatabase::open(temp.path().join("state.sqlite3")).unwrap();
    let mut failed = PhotoRecord::new("fixture-photo", "fixture-post", PhotoStatus::Failed);
    failed.last_error = Some("HTTP 503: Unavailable".into());
    for uid in ["fixture-user", "other-user"] {
        db.photos
            .record_batch_sync(
                uid,
                1,
                &["fixture-post"],
                std::slice::from_ref(&failed),
                None,
                &[],
            )
            .unwrap();
    }
    db.close();

    let artwork = Arc::new(IssuePhotoArtwork::default());
    let mut runtime = fixture_runtime(temp.path());
    runtime.fixture_cdn = Some(Arc::<IssuePhotoArtwork>::clone(&artwork));
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(1280.), px(800.)));
    cx.run_until_parked();
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .expect("Kit hosts the typed Studio view");
    assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Dashboard));
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    // The stock sidebar has one Tab stop; arrow navigation selects its fourth item.
    cx.simulate_keystrokes("home down down down enter");
    cx.run_until_parked();
    assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Issues));

    crate::advance_motion(cx, 600);
    let height = |cx: &mut gpui::VisualTestContext| {
        cx.debug_bounds("issue-category-http 503")
            .unwrap()
            .size
            .height
    };
    let collapsed = height(cx);
    let group = cx
        .debug_bounds("issue-group-http 503")
        .expect("show the synthetic HTTP failure category");
    assert!(
        cx.debug_bounds("issue-photo-fixture-user-fixture-photo")
            .is_none()
    );
    cx.simulate_click(group.center(), Modifiers::default());
    cx.run_until_parked();
    crate::advance_motion(cx, 50);
    let opening = height(cx);
    assert!(opening > collapsed);
    click(cx, "issue-group-http 503");
    assert_eq!(height(cx), opening, "reversal preserves the current height");
    crate::advance_motion(cx, 60);
    assert!(height(cx) > collapsed && height(cx) < opening);
    crate::advance_motion(cx, 600);
    assert_eq!(height(cx), collapsed);
    assert!(
        cx.debug_bounds("issue-photo-fixture-user-fixture-photo")
            .is_none()
    );
    crate::assert_motion_idle(cx);
    click(cx, "issue-group-http 503");
    crate::advance_motion(cx, 600);
    assert!(height(cx) > opening);
    crate::assert_motion_idle(cx);

    cx.simulate_accessibility_activation();
    let tree = screen(cx).unwrap();
    for (uid, button) in [
        ("fixture-user", "retry-failed-fixture-user-fixture-photo"),
        ("other-user", "retry-failed-other-user-fixture-photo"),
    ] {
        let question =
            format!("Queue failed photo fixture-photo from Weibo UID {uid} for the next sync?");
        assert!(tree.contains(&question));
        click(cx, button);
        assert_eq!(cx.pending_prompt().unwrap().0, question);
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
    }
    let open = cx
        .debug_bounds("issue-photo-fixture-user-fixture-photo")
        .expect("show Open photo after disclosure expands");
    cx.simulate_click(open.center(), Modifiers::default());
    cx.run_until_parked();
    studio.read_with(cx, |studio, cx| {
        assert_eq!(studio.page, Workspace::Photos);
        let photos = studio
            .photos
            .as_ref()
            .expect("hydrate the Photos pane")
            .read(cx);
        assert!(photos.has_loupe_detail("fixture-user", "fixture-photo"));
    });
    let requests = w2g_core::lock_mutex(&artwork.0);
    assert!(!requests.is_empty());
    assert!(
        requests
            .iter()
            .all(|url| url.ends_with("/fixture-photo.jpg"))
    );
    assert!(!temp.path().join("config.toml").exists());
}
