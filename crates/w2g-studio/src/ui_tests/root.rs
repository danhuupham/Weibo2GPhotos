//! Cross-workspace GPUI UI tests for `StudioRoot`.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AppContext as _, Context, Entity, IntoElement, KeyDownEvent, ParentElement as _, Pixels,
    Render, Styled as _, TestAppContext, Window, div, px, size,
};
use gpui_component::{ActiveTheme as _, Theme, WindowExt, input::InputState};
use w2g_core::credentials::{CredentialStore, MemoryCredentialStore};
use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio_core::{
    appearance,
    assets::W2G_LOGO_PNG,
    input::secret_input,
    locale::{self, tr},
    notices::{NoticeEvent, NoticeLevel, NoticeSource, Notices},
    preferences,
    route::{SettingsSection as Section, StudioRoute, Workspace},
    sync_plan,
    theme::{self, paint_scope},
};

use crate::root::{StudioRoot, logo_target_px, render_scaled_logo};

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
        assert!(studio.read_with(&cx, |studio, _| studio.page == Workspace::Issues));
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
        assert_eq!(tree["nodes"][active]["aria"]["label"], tr("Issues"));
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
            studio.read_with(&cx, |studio, _| studio.page == Workspace::Issues),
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
        ("2", Workspace::Issues),
        ("3", Workspace::History),
        ("4", Workspace::Photos),
        ("5", Workspace::Albums),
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
            assert!(
                row.size.width >= px(200.),
                "album row did not fill the roster"
            );
        }
    }

    cx.simulate_keystrokes("ctrl-k");
    studio.update(cx, |studio, _| assert!(studio.launcher.is_some()));
    cx.simulate_keystrokes("escape");
    studio.update(cx, |studio, _| {
        assert!(studio.launcher.is_none());
        assert_eq!(studio.page, Workspace::Settings);
    });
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
    cx.simulate_keystrokes("3");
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
    cx.simulate_keystrokes("5");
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
    cx.run_until_parked();
    let studio = root.read_with(cx, |root, _| {
        StudioRoot::entity(root).expect("mount Studio inside Kit")
    });
    cx.debug_bounds("dashboard-open-album-library")
        .expect("show a first-run navigation button at compact size");

    // Sidebar, launcher, appearance, refresh, activity, global sync,
    // followed by the original first-run setup.
    cx.simulate_keystrokes("tab tab tab tab tab");
    cx.update(|window, app| {
        assert!(studio.read(app).activity_button_focus.is_focused(window));
    });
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
    // The stock sidebar has one Tab stop; arrow navigation selects its second item.
    cx.simulate_keystrokes("home down enter");
    cx.run_until_parked();
    assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Issues));

    let group = cx
        .debug_bounds("issue-group-http 503")
        .expect("show the synthetic HTTP failure category");
    assert!(
        cx.debug_bounds("issue-photo-fixture-user-fixture-photo")
            .is_none()
    );
    cx.simulate_click(group.center(), Modifiers::default());
    cx.run_until_parked();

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

#[gpui::test]
fn theme_control_cycles_and_changes_the_active_palette(cx: &mut TestAppContext) {
    use gpui::Modifiers;
    use gpui_component::{ThemeMode, ThemeRegistry};

    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    let (studio, cx) = cx.add_window_view(|window, cx| StudioRoot::new(runtime, true, window, cx));
    cx.run_until_parked();
    let system_mode = ThemeMode::from(cx.update(|window, _| window.appearance()));
    for (expected, mode) in [
        (theme::Preference::Light, ThemeMode::Light),
        (theme::Preference::System, system_mode),
        (theme::Preference::Dark, ThemeMode::Dark),
    ] {
        let button = cx
            .debug_bounds("studio-theme")
            .expect("render the theme control");
        cx.simulate_click(button.center(), Modifiers::default());
        studio.update(cx, |studio, cx| {
            let _palette = paint_scope(cx);
            assert_eq!(studio.color_scheme, expected);
            let mut kit_default = Theme::default();
            let config = match mode {
                ThemeMode::Light => ThemeRegistry::global(cx).default_light_theme(),
                ThemeMode::Dark => ThemeRegistry::global(cx).default_dark_theme(),
            };
            kit_default.apply_config(config);
            let kit = cx.theme();
            assert_eq!(kit.background, kit_default.background, "{expected:?}");
            assert_eq!(
                kit.tokens.background.color, kit_default.tokens.background.color,
                "{expected:?}"
            );
            assert_eq!(kit.button_primary, kit_default.button_primary);
            assert_eq!(Theme::global(cx).mode, mode);
        });
    }
}

#[gpui::test]
fn escaping_keyboard_opened_launcher_restores_its_button_and_workspace_shortcuts(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    cx.run_until_parked();
    // Kit buttons activate on key-up; simulate_keystrokes sends only key-down.
    let enter = |cx: &mut gpui::VisualTestContext| {
        let keystroke = gpui::Keystroke::parse("enter").expect("valid activation key");
        cx.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
    };
    cx.simulate_keystrokes("alt-4 tab tab");
    enter(cx);
    cx.run_until_parked();
    assert!(studio.read_with(cx, |studio, _| studio.launcher.is_some()));
    cx.simulate_keystrokes("alt-5");
    assert_eq!(
        studio.read_with(cx, |studio, _| studio.page),
        Workspace::Photos
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(studio.read_with(cx, |studio, _| studio.launcher.is_none()));
    enter(cx);
    cx.run_until_parked();
    assert!(
        studio.read_with(cx, |studio, _| studio.launcher.is_some()),
        "Enter must reopen the launcher from its restored button"
    );
    cx.simulate_keystrokes("escape alt-5");
    cx.run_until_parked();
    assert_eq!(
        studio.read_with(cx, |studio, _| studio.page),
        Workspace::Albums
    );
}

#[gpui::test]
fn one_escape_with_a_query_restores_the_same_focus_in_the_kit_studio(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| {
        StudioRoot::entity(root).expect("mount the Studio inside Kit")
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("6 tab");
    let prior = cx.update(|window, cx| window.focused(cx).expect("focus the workspace"));
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    });
    cx.run_until_parked();
    cx.simulate_input("Photo");
    cx.run_until_parked();
    assert!(studio.read_with(cx, |studio, _| studio.launcher.is_some()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    studio.update(cx, |studio, _| {
        assert!(studio.launcher.is_none());
        assert_eq!(studio.page, Workspace::Settings);
        assert!(studio.pending_route.is_none());
    });
    cx.update(|window, _| assert!(prior.is_focused(window)));
}

#[gpui::test]
fn dismissing_the_unsaved_prompt_keeps_the_studio_shortcut_usable(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| {
        StudioRoot::entity(root).expect("mount the Studio inside Kit")
    });
    let shortcut = if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    };
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    for dismiss in ["enter", "escape"] {
        cx.update(|window, cx| {
            studio.update(cx, |studio, cx| {
                assert_eq!(studio.page, Workspace::Settings);
                // Mount the real pending prompt without changing or saving preferences.
                studio.pending_route = Some(StudioRoute::Workspace(Workspace::Issues));
                studio.focus.focus(window, cx);
                studio.open_discard(window, cx);
                cx.notify();
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(
                studio.read(cx).discard_keep_focus.is_focused(window),
                "Keep editing must be initially focused"
            );
        });
        assert!(press_key(cx, dismiss).is_some());
        cx.run_until_parked();
        cx.update(|window, cx| {
            let studio = studio.read(cx);
            assert!(studio.pending_route.is_none());
            assert_eq!(studio.page, Workspace::Settings);
            assert!(studio.focus.is_focused(window));
        });
        cx.simulate_keystrokes(shortcut);
        assert!(studio.read_with(cx, |studio, _| studio.launcher.is_some()));
        cx.simulate_keystrokes("escape");
        assert!(studio.read_with(cx, |studio, _| studio.launcher.is_none()));
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
fn launcher_refresh_reloads_the_visible_album_roster_only_on_enter(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let db = w2g_db::SyncDatabase::open(temp.path().join("state.sqlite3"))
        .expect("open fixture database");
    let runtime = fixture_runtime(temp.path());
    let (root, cx) =
        cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime.clone(), true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    cx.simulate_accessibility_activation();
    cx.simulate_keystrokes("alt-5");
    cx.run_until_parked();
    assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Albums));
    assert!(cx.debug_bounds("album-roster-row-0").is_none());

    let name = "Refresh roster fixture";
    db.albums
        .create_album_entry(&w2g_core::config_profiles::AlbumEntry::new(
            name,
            vec!["99000001".to_owned()],
        ))
        .expect("add one synthetic album outside Studio");
    let config = runtime.get_config_sync();
    let launcher = if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    };
    for key in ["escape", "enter"] {
        cx.simulate_keystrokes(launcher);
        cx.run_until_parked();
        cx.simulate_input("Refresh Studio");
        cx.run_until_parked();
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        assert!(
            studio.read_with(cx, |studio, _| studio.launcher.is_none()),
            "{key}"
        );
        assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Albums));
        assert_eq!(
            cx.debug_bounds("album-roster-row-0").is_some(),
            key == "enter"
        );
    }
    assert!(screen(cx).is_some_and(|tree| tree.contains(name)));
    assert_eq!(runtime.get_config_sync(), config);
    assert!(runtime.app_state_sync().active_job.is_none());
}

#[gpui::test]
fn launcher_search_cycles_the_theme_without_switching_workspaces(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    cx.simulate_keystrokes("ctrl-k");
    studio.update(cx, |studio, _| {
        assert_eq!(studio.page, Workspace::Settings);
        assert_eq!(studio.color_scheme, theme::Preference::Dark);
        assert!(studio.launcher.is_some());
    });
    cx.simulate_input("appearance theme");
    cx.simulate_keystrokes("enter");
    studio.update(cx, |studio, cx| {
        let _palette = paint_scope(cx);
        let mut expected_light = Theme::default();
        expected_light
            .apply_config(gpui_component::ThemeRegistry::global(cx).default_light_theme());
        assert_eq!(studio.color_scheme, theme::Preference::Light);
        assert_eq!(cx.theme().background, expected_light.background);
        assert_eq!(studio.page, Workspace::Settings);
        assert!(studio.launcher.is_none());
    });
}

#[cfg(debug_assertions)]
#[gpui::test]
fn photo_notices_never_appear_outside_photos(cx: &mut TestAppContext) {
    assert!(
        check_notice_routes(cx).is_some(),
        "Studio fixture should mount"
    );
}

#[cfg(debug_assertions)]
fn check_notice_routes(cx: &mut TestAppContext) -> Option<()> {
    const EARLY: &str = "Private photo detail fixture";
    const LATE: &str = "Private late photo detail fixture";
    let clock = cx.executor();
    let temp = tempfile::tempdir().ok()?;
    let runtime = fixture_runtime(temp.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root))?;
    let dashboard = studio.read_with(cx, |studio, _| studio.dashboard.clone());
    dashboard.update(cx, |_, cx| {
        cx.emit(NoticeEvent::Show(
            NoticeSource::Sync,
            NoticeLevel::Success,
            "Sync result fixture".into(),
        ));
    });
    cx.simulate_keystrokes("4");
    cx.run_until_parked();
    let photos = studio.read_with(cx, |studio, _| studio.photos.clone())?;
    photos.update(cx, |_, cx| {
        cx.emit(NoticeEvent::Show(
            NoticeSource::Photos,
            NoticeLevel::Error,
            EARLY.into(),
        ));
    });
    assert_photo_notice_projection(cx, EARLY, true)?;
    let mounted = cx.update(WindowExt::notifications);
    assert_eq!(mounted.len(), 2);

    cx.simulate_keystrokes("1");
    let first_frame = cx.update(|window, app| {
        window.draw(app).clear(app);
        window.debug_a11y_tree_json()
    })?;
    assert!(
        !first_frame.contains(EARLY),
        "first frame outside Photos is redacted"
    );
    assert_photo_notice_projection(cx, EARLY, false)?;
    clock.advance_clock(std::time::Duration::from_millis(199));
    assert_photo_notice_projection(cx, EARLY, false)?;
    assert!(
        cx.update(|window, app| {
            let exiting = window.notifications(app);
            mounted.iter().all(|note| exiting.contains(note))
        }),
        "private content is redacted even while the exiting toast is retained"
    );
    cx.simulate_keystrokes("6");
    assert_photo_notice_projection(cx, EARLY, false)?;
    cx.simulate_keystrokes("4");
    assert_photo_notice_projection(cx, EARLY, true)?;

    // A completion from the unmounted Photos pane still belongs there.
    cx.simulate_keystrokes("6");
    cx.run_until_parked();
    photos.update(cx, |_, cx| {
        cx.emit(NoticeEvent::Show(
            NoticeSource::Photos,
            NoticeLevel::Warning,
            LATE.into(),
        ));
    });
    assert_photo_notice_projection(cx, LATE, false)?;
    cx.simulate_keystrokes("4");
    assert_photo_notice_projection(cx, LATE, true)?;
    assert!(
        !screen(cx)?.contains(EARLY),
        "new completion replaced the old one"
    );
    Some(())
}

#[cfg(debug_assertions)]
fn assert_photo_notice_projection(
    cx: &mut gpui::VisualTestContext,
    private_message: &str,
    in_photos: bool,
) -> Option<()> {
    let tree = screen(cx)?;
    assert!(
        tree.contains("Sync result fixture"),
        "global Sync remains visible"
    );
    assert_eq!(tree.contains(private_message), in_photos);
    assert_eq!(cx.debug_bounds("studio-notice-photos").is_some(), in_photos);
    Some(())
}

#[cfg(debug_assertions)]
fn screen(cx: &mut gpui::VisualTestContext) -> Option<String> {
    cx.run_until_parked();
    cx.update(|window, app| {
        window.draw(app).clear(app);
        window.debug_a11y_tree_json()
    })
}

#[cfg(debug_assertions)]
fn click(cx: &mut gpui::VisualTestContext, control: &'static str) {
    cx.run_until_parked();
    let bounds = cx.debug_bounds(control);
    assert!(bounds.is_some(), "missing control {control}");
    let position = bounds.unwrap_or_default().center();
    cx.simulate_click(position, gpui::Modifiers::none());
    cx.run_until_parked();
}

#[cfg(debug_assertions)]
fn assert_picker_search_prompt(cx: &mut gpui::VisualTestContext, expected: &str) {
    let placeholder = format!("\"placeholder\": \"{expected}\"");
    assert!(screen(cx).is_some_and(|tree| tree.contains(&placeholder)));
}

#[cfg(debug_assertions)]
fn pick_appearance_by_keyboard(
    cx: &mut gpui::VisualTestContext,
    picker: &'static str,
    prompt: &str,
    query: &str,
    option: &'static str,
    excluded: &'static str,
) {
    click(cx, picker);
    assert_picker_search_prompt(cx, prompt);
    cx.simulate_input(query);
    cx.run_until_parked();
    assert!(
        cx.debug_bounds(option).is_some(),
        "query must find {option}"
    );
    assert!(
        cx.debug_bounds(excluded).is_none(),
        "query must filter {excluded}"
    );
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds(option).is_none(),
        "confirm must close the list"
    );
}

#[cfg(debug_assertions)]
#[gpui::test]
fn settings_shortcut_saves_only_the_visible_language_or_appearance_draft(cx: &mut TestAppContext) {
    use preferences::{Language, Style};
    let _locale = locale::lock_component_locale_for_test();
    cx.update(|app| {
        let mut original = Style::current(app);
        original.language = Language::En;
        app.set_global(original);
    });
    let temp = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(temp.path());
    let path = runtime.preferences_path();
    let (_, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_accessibility_activation();
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    let save = if cfg!(target_os = "macos") {
        "cmd-s"
    } else {
        "ctrl-s"
    };
    let saved = || Style::parse(&std::fs::read(&path).unwrap()).unwrap();
    super::settings::select_page(cx, Section::Appearance);
    assert!(cx.debug_bounds("style-language-picker").is_some());
    // The toolbar and Launcher share this command. Cycling from System
    // back to the saved Dark scheme clears the draft without writing.
    click(cx, "style-color-scheme");
    click(cx, "style-option-System");
    assert!(cx.debug_bounds("cancel-style").is_some());
    click(cx, "studio-theme");
    assert!(cx.debug_bounds("cancel-style").is_none());
    assert_eq!(
        cx.update(|_, app| Style::current(app).color_scheme),
        theme::Preference::Dark
    );
    assert!(!path.exists());
    click(cx, "style-color-scheme");
    click(cx, "style-option-Light");
    click(cx, "style-language-picker");
    click(cx, "style-option-Tiếng Việt");
    assert!(
        screen(cx).is_some_and(|tree| tree.contains("• Giao diện và trợ năng · Thay đổi chưa lưu"))
    );
    // Saving on another page never writes the hidden Appearance draft.
    super::settings::select_page(cx, Section::General);
    cx.simulate_keystrokes(save);
    cx.run_until_parked();
    assert!(!path.exists());

    super::settings::select_page(cx, Section::Appearance);
    cx.simulate_keystrokes(save);
    cx.run_until_parked();
    assert_eq!(saved().language, Language::Vi);
    assert_eq!(saved().color_scheme, theme::Preference::Light);

    click(cx, "style-language-picker");
    click(cx, "style-option-English");
    assert!(
        screen(cx)
            .is_some_and(|tree| tree.contains("• Appearance & accessibility · Unsaved changes"))
    );
    click_reset_appearance_defaults(cx);
    assert_eq!(
        cx.update(|_, app| Style::current(app).language),
        Language::En
    );
    assert_eq!(saved().color_scheme, theme::Preference::Light);
    click(cx, "cancel-style");
    assert_eq!(cx.update(|_, app| Style::current(app)), saved());
    assert!(!temp.path().join("config.toml").exists());
    assert!(!temp.path().join("state.sqlite3").exists());
}

#[cfg(debug_assertions)]
#[gpui::test]
fn localized_preferences_preview_cancel_and_apply_without_saving_jobs(cx: &mut TestAppContext) {
    use preferences::{Language, Style};
    let _locale = locale::lock_component_locale_for_test();
    cx.update(|app| {
        let mut style = Style::current(app);
        style.language = Language::En;
        app.set_global(style);
    });
    let temp = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(temp.path());
    let path = runtime.preferences_path();
    let (_, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_accessibility_activation();
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Appearance);
    pick_appearance_by_keyboard(
        cx,
        "style-language-picker",
        "Search options",
        "Việt",
        "style-option-Tiếng Việt",
        "style-option-English",
    );
    assert!(screen(cx).is_some_and(|tree| tree.contains("Giao diện và trợ năng")));
    assert_eq!(&*gpui_component::locale(), "vi");
    click(cx, "style-language-picker");
    assert_picker_search_prompt(cx, "Tìm tùy chọn");
    cx.simulate_keystrokes("escape");
    click(cx, "style-color-scheme");
    click(cx, "style-option-Sáng");
    click(cx, "cancel-style");
    assert_eq!(&*gpui_component::locale(), "en");
    click(cx, "style-language-picker");
    assert_picker_search_prompt(cx, "Search options");
    click(cx, "style-option-System");
    let system = Language::System.resolved();
    let heading = system.translate("Language");
    assert!(screen(cx).is_some_and(|tree| tree.contains(heading)));
    cx.update(|_, app| assert_eq!(Style::current(app).language, Language::System));
    assert_eq!(&*gpui_component::locale(), system.locale_id());
    click(cx, "cancel-style");
    cx.update(|_, app| assert_eq!(Style::current(app).language, Language::En));
    assert!(!path.exists());
    for (width, height) in [(960., 560.), (1440., 900.), (1600., 900.)] {
        cx.simulate_resize(size(px(width), px(height)));
        super::settings::select_page(cx, Section::Appearance);
        click(cx, "style-language-picker");
        click(cx, "style-option-Tiếng Việt");
        click(cx, "style-color-scheme");
        click(cx, "style-option-Sáng");
        pick_appearance_by_keyboard(
            cx,
            "style-text-size-picker",
            "Tìm tùy chọn",
            "Lớn",
            "style-option-Lớn",
            "style-option-Nhỏ",
        );
        let apply = cx.debug_bounds("apply-style").unwrap();
        assert!(apply.bottom() <= px(height) && apply.right() <= px(width));
        if width < 1600. {
            click(cx, "cancel-style");
        }
    }
    click(cx, "style-light-theme-picker");
    cx.simulate_input("Aurora Light");
    cx.run_until_parked();
    assert!(cx.debug_bounds("style-option-Solarized Light").is_none());
    click(cx, "style-option-Aurora Light");
    cx.update(|_, app| assert_eq!(theme::active_palette(app), "Aurora Light"));
    click(cx, "style-dark-theme-picker");
    cx.simulate_input("Solarized Dark");
    cx.run_until_parked();
    assert!(cx.debug_bounds("style-option-Ayu Dark").is_none());
    click(cx, "style-option-Solarized Dark");
    // Changing Dark theme while Color scheme is Light preserves Aurora Light immediately.
    cx.update(|_, app| assert_eq!(theme::active_palette(app), "Aurora Light"));
    click(cx, "apply-style");
    let saved = Style::parse(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved.language, Language::Vi);
    assert_eq!(saved.color_scheme, theme::Preference::Light);
    assert_eq!(saved.light_theme, appearance::LightTheme::AuroraLight);
    assert_eq!(saved.dark_theme, appearance::DarkTheme::SolarizedDark);
    assert_eq!(saved.size, 18);
    assert!(!temp.path().join("config.toml").exists());
    assert!(!temp.path().join("state.sqlite3").exists());
    cx.simulate_keystrokes("ctrl-j");
    assert!(screen(cx).is_some_and(|tree| tree.contains("Sao chép chẩn đoán")));
    cx.simulate_keystrokes("ctrl-j");
    assert!(screen(cx).is_some_and(|tree| tree.contains("Giao diện và trợ năng")));
    cx.simulate_keystrokes("ctrl-j");
    click(cx, "copy-diagnostics");
    let report = cx.update(|_, cx| {
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap()
    });
    assert!(report.contains("Studio") && !report.contains("state.sqlite3"));
    cx.simulate_keystrokes("escape");
    assert!(screen(cx).is_some_and(|tree| tree.contains("Giao diện và trợ năng")));
}

#[cfg(debug_assertions)]
#[gpui::test]
fn searched_font_previews_cancels_and_applies_without_changing_colors(cx: &mut TestAppContext) {
    use preferences::{FontCatalog, Style};

    const CHOSEN: &str = "Fixture Typographic Family";
    const UNCHOSEN: &str = "Private Unchosen Font Sentinel";
    cx.update(|cx| {
        FontCatalog::get_or_load(cx, |_| [CHOSEN, UNCHOSEN].map(str::to_owned).to_vec());
    });
    let temp = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(temp.path());
    let path = runtime.preferences_path();
    let (_, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Appearance);
    let original = cx.update(|_, cx| (Style::current(cx), cx.theme().background));
    let select_font = |cx: &mut gpui::VisualTestContext| {
        click(cx, "style-font-picker");
        cx.simulate_input("Typographic Family");
        cx.run_until_parked();
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
    };
    select_font(cx);
    let previewed = cx.update(|_, cx| {
        let style = Style::current(cx);
        assert_eq!(style.font.family(), CHOSEN);
        assert_eq!(cx.theme().font_family, CHOSEN);
        assert_eq!(cx.theme().background, original.1);
        style
    });
    assert!(!path.exists());

    click(cx, "cancel-style");
    assert_eq!(
        cx.update(|_, cx| (Style::current(cx), cx.theme().background)),
        original
    );
    assert!(!path.exists());

    select_font(cx);
    click(cx, "apply-style");
    let saved = std::fs::read_to_string(path).unwrap();
    assert!(!saved.contains(UNCHOSEN));
    assert_eq!(Style::parse(saved.as_bytes()), Some(previewed));
}

#[cfg(debug_assertions)]
#[gpui::test]
fn community_preview_and_reset_restore_the_actual_default_colors(cx: &mut TestAppContext) {
    use preferences::{Style, Typeface};
    let temp = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(temp.path());
    let path = runtime.preferences_path();
    let (_, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Appearance);
    assert!(cx.debug_bounds("style-Accent-0").is_none());
    let color = |cx: &mut gpui::VisualTestContext| {
        cx.update(|_, cx| (cx.theme().background, Style::current(cx)))
    };
    let default = color(cx);
    click(cx, "style-dark-theme-picker");
    cx.simulate_input("Ayu Dark");
    cx.run_until_parked();
    click(cx, "style-option-Ayu Dark");
    let (kit_bg, preview) = color(cx);
    assert_ne!(kit_bg, default.0);
    assert_eq!(preview.dark_theme, appearance::DarkTheme::AyuDark);
    assert_eq!(preview.font, Typeface::System);
    click(cx, "cancel-style");
    assert_eq!(color(cx), default);
    assert!(!path.exists());

    click(cx, "style-dark-theme-picker");
    cx.simulate_input("Catppuccin Mocha");
    cx.run_until_parked();
    click(cx, "style-option-Catppuccin Mocha");
    click(cx, "apply-style");
    let saved = Style::parse(&std::fs::read(&path).unwrap()).unwrap();
    let saved_appearance = color(cx);
    assert_eq!(saved_appearance.1, saved);
    assert_ne!(saved_appearance.0, default.0);
    click_reset_appearance_defaults(cx);
    assert_eq!(color(cx), default);
    click(cx, "cancel-style");
    assert_eq!(color(cx), saved_appearance);
    assert_eq!(Style::parse(&std::fs::read(&path).unwrap()), Some(saved));
}

#[cfg(debug_assertions)]
fn click_reset_appearance_defaults(cx: &mut gpui::VisualTestContext) {
    let form = cx.debug_bounds("settings-form-viewport");
    assert!(form.is_some(), "render the Settings form");
    let form = form.unwrap_or_default();
    let reset_visible = |cx: &mut gpui::VisualTestContext| {
        cx.debug_bounds("reset-style")
            .is_some_and(|reset| form.contains(&reset.center()))
    };
    if !reset_visible(cx) {
        cx.simulate_event(gpui::ScrollEvent {
            position: form.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-1500.))),
            modifiers: gpui::Modifiers::default(),
            touch_phase: gpui::TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        cx.run_until_parked();
        cx.update(|window, app| {
            window.draw(app).clear(app);
        });
    }
    assert!(reset_visible(cx), "Reset should be reachable in Settings");
    click(cx, "reset-style");
}

#[gpui::test]
fn quit_flushes_the_last_apply_even_if_the_first_save_is_delayed(cx: &mut TestAppContext) {
    use preferences::{Language, Style};
    let temp = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(temp.path());
    let path = runtime.preferences_path();
    let (root, window) = cx.add_window_view(|win, cx| StudioRoot::new(runtime, false, win, cx));
    let mut latest = window.update(|_, cx| Style::current(cx));
    latest.language = Language::Vi;
    latest.size = 18;
    root.update(window, |studio, cx| {
        // Block the queue before the first save. Neither task can reach disk before quit.
        studio.style_write = Some(cx.spawn(async |_, _| std::future::pending().await));
        studio.save_style(Style::current(cx), cx);
        cx.set_global(latest.clone());
        studio.save_style(Style::current(cx), cx);
        cx.set_global(Style::default()); // A later uncommitted preview.
    });
    assert!(!path.exists());
    cx.quit();
    assert_eq!(Style::parse(&std::fs::read(path).unwrap()), Some(latest));
}

#[cfg(debug_assertions)]
#[gpui::test]
fn settings_search_and_discard_return_to_the_named_timer(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(temp.path());
    let (_, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    super::settings::focus_search(cx);
    cx.simulate_input("dong bo");
    assert!(screen(cx).is_some_and(
        |tree| tree.contains("Daily sync times") && !tree.contains("Paste GP_AUTH_DATA")
    ));
    super::settings::select_page(cx, Section::Schedule);
    click(cx, "timer-1");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("12:3");
    let tree = screen(cx).unwrap();
    assert!(tree.contains("12:3") && tree.contains("Unsaved changes"));
    let timer = cx.update(|window, cx| window.focused(cx).unwrap());
    cx.simulate_keystrokes("alt-1");
    let tree = screen(cx).unwrap();
    assert!(tree.contains("Keep editing"));
    cx.simulate_keystrokes("escape");
    cx.update(|window, _| assert!(timer.is_focused(window)));
    cx.simulate_input("4");
    assert!(
        screen(cx).is_some_and(|tree| tree.contains("12:34") && tree.contains("Daily sync times"))
    );
    assert!(!temp.path().join("config.toml").exists());
}

#[cfg(debug_assertions)]
fn assert_discard_surface(
    cx: &mut gpui::VisualTestContext,
    id: &'static str,
    expected: fn(&Theme) -> gpui::Hsla,
) -> Option<()> {
    let center = cx.debug_bounds(id)?.center();
    cx.update(|window, app| {
        let center = center.scale(window.scale_factor());
        let surface = window
            .painted_quads()
            .into_iter()
            .filter(|quad| {
                !quad.background.is_transparent()
                    && quad.bounds.contains(&center)
                    && quad.content_mask.bounds.contains(&center)
            })
            .max_by_key(|quad| quad.order)?;
        assert_eq!(
            surface.background.as_solid(),
            Some(expected(app.theme())),
            "{id} surface at {center:?}",
        );
        Some(())
    })
}

#[cfg(debug_assertions)]
#[gpui::test]
fn discard_hover_keeps_focused_surface(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(temp.path());
    let (_root, cx) =
        cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Schedule);
    click(cx, "timer-1");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("12:34");
    assert!(!cx.simulate_close());
    cx.run_until_parked();

    let keep = cx.debug_bounds("keep-editing").unwrap().center();
    let discard = cx.debug_bounds("discard").unwrap().center();
    cx.simulate_mouse_move(keep, None, gpui::Modifiers::none());
    assert_discard_surface(cx, "keep-editing", |t| t.button_active)
        .expect("discard action painted");
    assert_discard_surface(cx, "discard", |t| t.button).expect("discard action painted");
    cx.simulate_keystrokes("tab");
    // GPUI may clear hover during keyboard traversal. A real mouse
    // move inside the now-unfocused action still shows its hover surface.
    cx.simulate_mouse_move(
        keep + gpui::point(px(1.), px(0.)),
        None,
        gpui::Modifiers::none(),
    );
    assert_discard_surface(cx, "keep-editing", |t| t.button_hover).expect("discard action painted");
    assert_discard_surface(cx, "discard", |t| t.button_active).expect("discard action painted");
    cx.simulate_mouse_move(discard, None, gpui::Modifiers::none());
    assert_discard_surface(cx, "discard", |t| t.button_active).expect("discard action painted");
    assert_discard_surface(cx, "keep-editing", |t| t.button).expect("discard action painted");
    cx.simulate_keystrokes("shift-tab");
    cx.simulate_mouse_move(
        discard + gpui::point(px(1.), px(0.)),
        None,
        gpui::Modifiers::none(),
    );
    assert_discard_surface(cx, "discard", |t| t.button_hover).expect("discard action painted");
    assert_discard_surface(cx, "keep-editing", |t| t.button_active)
        .expect("discard action painted");
    cx.simulate_keystrokes("escape");
    assert!(!temp.path().join("config.toml").exists());
}

#[cfg(debug_assertions)]
#[gpui::test]
fn discard_dialog_is_centered_and_modal_for_close_and_navigation(cx: &mut TestAppContext) {
    use preferences::{Language, Style};
    let _locale = locale::lock_component_locale_for_test();
    for language in [Language::En, Language::Vi] {
        for (width, height) in [(960., 560.), (1440., 900.)] {
            cx.update(|app| {
                let mut style = Style::current(app);
                style.language = language;
                app.set_global(style);
            });
            let temp = tempfile::tempdir().unwrap();
            let runtime = fixture_runtime(temp.path());
            let (root, cx) =
                cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
            let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
            cx.simulate_resize(size(px(1440.), px(900.)));
            cx.simulate_accessibility_activation();
            cx.run_until_parked();
            cx.simulate_keystrokes("6");
            super::settings::select_page(cx, Section::Schedule);
            click(cx, "timer-1");
            cx.simulate_keystrokes("ctrl-a");
            cx.simulate_input("12:34");
            assert!(studio.read_with(cx, StudioRoot::has_unsaved_form));
            let timer = cx.update(|window, cx| window.focused(cx).unwrap());
            cx.simulate_resize(size(px(width), px(height)));

            // Navigate from the real dirty field. A canceled review keeps its draft.
            cx.simulate_keystrokes("alt-1");
            assert!(studio.read_with(cx, |root, _| root.pending_route.is_some()));
            assert_discard_modal(cx, &studio, language, false)
                .expect("verify dirty-navigation modal");
            cx.simulate_keystrokes("escape");
            cx.update(|window, _| assert!(timer.is_focused(window)));
            assert!(screen(cx).is_some_and(|tree| tree.contains("12:34")));

            // Use the real window-close guard too; only an explicit action may close.
            assert!(!cx.simulate_close());
            assert_discard_modal(cx, &studio, language, true).expect("verify dirty-close modal");
            assert!(!cx.simulate_close(), "repeated Close cannot discard");
            cx.simulate_keystrokes("escape");
            cx.update(|window, _| assert!(timer.is_focused(window)));
            assert!(studio.read_with(cx, StudioRoot::has_unsaved_form));

            // A second actual navigation can discard, not save. Verify the destination.
            cx.simulate_keystrokes("alt-1");
            assert_discard_modal(cx, &studio, language, false)
                .expect("verify dirty-navigation modal");
            cx.simulate_keystrokes("tab");
            assert!(press_key(cx, "space").is_some());
            cx.run_until_parked();
            assert!(studio.read_with(cx, |root, app| {
                root.page == Workspace::Dashboard
                    && root.pending_route.is_none()
                    && !root.settings.as_ref().unwrap().read(app).is_dirty()
            }));
            assert!(!temp.path().join("config.toml").exists());

            // Return to dirty Settings and explicitly confirm Close.
            cx.simulate_resize(size(px(1440.), px(900.)));
            cx.simulate_keystrokes("6");
            super::settings::select_page(cx, Section::Schedule);
            click(cx, "timer-1");
            cx.simulate_keystrokes("ctrl-a");
            cx.simulate_input("12:34");
            cx.simulate_resize(size(px(width), px(height)));
            assert!(!cx.simulate_close());
            assert_discard_modal(cx, &studio, language, true).expect("verify dirty-close modal");
            let window = cx.update(|window, _| window.window_handle());
            if language == Language::En {
                cx.simulate_keystrokes("tab");
                assert!(press_key(cx, "enter").is_some());
            } else {
                click(cx, "discard");
            }
            assert!(!cx.windows().contains(&window));
            assert!(!temp.path().join("config.toml").exists());
        }
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
fn stale_discard_callbacks_cannot_resolve_a_new_review(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(temp.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Schedule);
    click(cx, "timer-1");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("12:34");
    assert!(studio.read_with(cx, StudioRoot::has_unsaved_form));

    cx.simulate_keystrokes("alt-1");
    let old = studio.read_with(cx, |root, _| root.discard_dialog.unwrap());
    // Rotate from a navigation review to native Close before rendering
    // another frame. These are the exact IDs a queued callback retains.
    cx.update(|window, app| {
        studio.update(app, |root, cx| {
            assert!(root.pending_route.is_some());
            root.resolve_discard(old, false, window, cx);
            assert!(!root.request_window_close(window, cx));
            let current = root.discard_dialog.unwrap();
            assert_ne!(current, old);
            for discard in [true, false] {
                root.resolve_discard(old, discard, window, cx);
                assert_eq!(root.discard_dialog, Some(current));
                assert!(root.close_review.is_some());
                assert!(root.pending_route.is_none());
                assert!(root.has_unsaved_form(cx));
            }
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    assert!(studio.read_with(cx, |root, app| {
        root.discard_dialog.is_none()
            && root.close_review.is_none()
            && root.page == Workspace::Settings
            && root.has_unsaved_form(app)
    }));
    assert!(!temp.path().join("config.toml").exists());
}

#[cfg(debug_assertions)]
fn assert_retired_toast_stack_focus(
    cx: &mut gpui::VisualTestContext,
    studio: &Entity<StudioRoot>,
    notices: &Entity<Notices>,
    receipt: &str,
) -> Option<()> {
    // Kit exposes a focusable outer anchor stack as well as the two
    // receipt controls. Its focus handle is retired when the stack exits.
    let (message, dismiss) = notices.read_with(cx, |notices, _| {
        Some((
            notices.test_message_focus(NoticeSource::Schedule)?,
            notices.test_dismiss_focus(NoticeSource::Schedule)?,
        ))
    })?;
    let workspace = studio.read_with(cx, |root, _| root.focus.clone());
    let stack = (0..100).find_map(|_| {
        let focused = cx.update(|window, app| {
            window.focused(app).filter(|focus| {
                focus != &message
                    && focus != &dismiss
                    && focus.contains(&message, window)
                    && focus.contains(&dismiss, window)
            })
        });
        if focused.is_none() {
            cx.simulate_keystrokes("tab");
            cx.run_until_parked();
        }
        focused
    });
    assert!(stack.is_some(), "Tab reaches the native receipt stack");
    let stack = stack?;
    assert!(cx.update(|window, _| {
        stack.is_focused(window) && stack.is_rendered(window) && !workspace.contains(&stack, window)
    }));
    assert!(!cx.simulate_close(), "dirty Close requires review");
    assert!(screen(cx).is_some_and(|tree| !tree.contains(receipt)));
    for _ in 0..3 {
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(400));
        cx.update(Window::simulate_next_frame);
        screen(cx)?;
    }
    assert!(cx.update(|window, _| !stack.is_rendered(window)));
    assert!(press_key(cx, "escape").is_some());
    assert!(screen(cx).is_some_and(|tree| tree.contains(receipt)));
    assert!(
        cx.update(|window, _| { workspace.is_rendered(window) && workspace.is_focused(window) }),
        "a retired outer stack must restore live Studio focus"
    );
    assert!(studio.read_with(cx, StudioRoot::has_unsaved_form));
    Some(())
}

#[cfg(debug_assertions)]
#[gpui::test]
fn dirty_close_restores_the_reprojected_notice_control_or_workspace(cx: &mut TestAppContext) {
    const RECEIPT: &str = "Synthetic schedule receipt";

    let temp = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(temp.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.update(|window, app| {
        let mut style = preferences::Style::current(app);
        style.reduce_motion = true;
        theme::update(app, style, window.appearance());
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Schedule);
    click(cx, "timer-1");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("12:34");
    assert!(studio.read_with(cx, StudioRoot::has_unsaved_form));
    let (settings, notices) = studio.read_with(cx, |root, _| {
        (root.settings.clone().unwrap(), root.notices.clone())
    });
    settings.update(cx, |_, cx| {
        cx.emit(NoticeEvent::Show(
            NoticeSource::Schedule,
            NoticeLevel::Success,
            RECEIPT.into(),
        ));
    });
    cx.run_until_parked();

    assert_retired_toast_stack_focus(cx, &studio, &notices, RECEIPT)
        .expect("verify focus after the exact native toast stack retires");

    for (dismiss, key, clear) in [
        (false, "escape", false),
        (true, "enter", false),
        (true, "escape", true),
    ] {
        let mounted_focus = |cx: &mut gpui::VisualTestContext| {
            notices.read_with(cx, |notices, _| {
                if dismiss {
                    notices.test_dismiss_focus(NoticeSource::Schedule)
                } else {
                    notices.test_message_focus(NoticeSource::Schedule)
                }
            })
        };
        let previous = mounted_focus(cx).expect("receipt control is mounted");
        for _ in 0..100 {
            if cx.update(|window, _| previous.is_focused(window)) {
                break;
            }
            cx.simulate_keystrokes("tab");
            cx.run_until_parked();
        }
        assert!(cx.update(|window, _| previous.is_focused(window)));
        assert!(!cx.simulate_close(), "dirty Close requires review");
        assert!(screen(cx).is_some_and(|tree| !tree.contains(RECEIPT)));
        if clear {
            settings.update(cx, |_, cx| {
                cx.emit(NoticeEvent::Clear(NoticeSource::Schedule));
            });
        }
        assert!(press_key(cx, key).is_some());
        cx.run_until_parked();
        assert!(studio.read_with(cx, |root, app| {
            root.close_review.is_none()
                && root.page == Workspace::Settings
                && root.has_unsaved_form(app)
        }));
        let restored = if clear {
            assert!(mounted_focus(cx).is_none());
            studio.read_with(cx, |root, _| root.focus.clone())
        } else {
            mounted_focus(cx).expect("receipt is reprojected")
        };
        assert_ne!(
            previous, restored,
            "a new projection owns a new focus handle"
        );
        assert!(
            cx.update(|window, _| { restored.is_rendered(window) && restored.is_focused(window) }),
            "Keep editing must restore a live control, not the retired receipt handle"
        );
        assert!(!temp.path().join("config.toml").exists());
    }
}

fn press_key(cx: &mut gpui::VisualTestContext, key: &'static str) -> Option<()> {
    let keystroke = gpui::Keystroke::parse(key).ok()?;
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    Some(())
}

#[cfg(debug_assertions)]
fn assert_discard_modal(
    cx: &mut gpui::VisualTestContext,
    studio: &Entity<StudioRoot>,
    language: preferences::Language,
    closing: bool,
) -> Option<()> {
    let keep = language.translate("Keep editing");
    let discard = language.translate(if closing {
        "Discard changes and close"
    } else {
        "Discard changes"
    });
    let frame = assert_discard_layout(cx, language, keep, discard)?;

    let assert_pending = |cx: &mut gpui::VisualTestContext| {
        studio.update(cx, |studio, app| {
            assert_eq!(studio.page, Workspace::Settings);
            assert_eq!(studio.close_review.is_some(), closing);
            assert_eq!(
                studio.pending_route,
                (!closing).then_some(StudioRoute::Workspace(Workspace::Dashboard))
            );
            assert!(studio.has_unsaved_form(app));
            assert!(studio.launcher.is_none() && !studio.activity_open);
        });
    };
    let assert_focus = |cx: &mut gpui::VisualTestContext, expected: &str| -> Option<()> {
        let tree = screen(cx)?;
        let tree = serde_json::from_str::<serde_json::Value>(&tree).ok()?;
        let id = tree["gpui_focus"].as_str()?;
        assert_eq!(tree["nodes"][id]["aria"]["role"].as_str(), Some("Button"));
        assert_eq!(tree["nodes"][id]["aria"]["label"].as_str(), Some(expected));
        Some(())
    };
    assert_focus(cx, keep)?;
    for (keys, label) in [
        ("tab", discard),
        ("tab", keep),
        ("shift-tab", discard),
        ("shift-tab", keep),
    ] {
        cx.simulate_keystrokes(keys);
        assert_focus(cx, label)?;
    }

    // A held-only key press must not become a synthetic click on key release.
    cx.simulate_keystrokes("tab");
    for (key, is_held) in [("enter", true), ("space", true), ("ctrl-enter", false)] {
        let keystroke = gpui::Keystroke::parse(key).ok()?;
        cx.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
        assert_pending(cx);
        assert_focus(cx, discard)?;
    }
    cx.simulate_keystrokes("shift-tab");
    assert_focus(cx, keep)?;

    // Click on the dimmed shell below the titlebar strip (y >= 34px), not the card.
    // No background command or discard dismissal may occur.
    cx.simulate_click(
        frame.origin + gpui::point(px(24.), frame.size.height - px(24.)),
        gpui::Modifiers::none(),
    );
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "alt-2 cmd-k ctrl-j cmd-r cmd-s"
    } else {
        "alt-2 ctrl-k ctrl-j ctrl-r ctrl-s"
    });
    assert!(screen(cx).is_some_and(|tree| tree.contains(keep) && tree.contains(discard)));
    assert_pending(cx);
    assert_focus(cx, keep)?;
    Some(())
}

#[cfg(debug_assertions)]
fn assert_discard_layout(
    cx: &mut gpui::VisualTestContext,
    language: preferences::Language,
    keep: &str,
    discard: &str,
) -> Option<gpui::Bounds<Pixels>> {
    let tree = screen(cx)?;
    let frame = cx.debug_bounds("studio-frame")?;
    let card = cx.debug_bounds("dialog-0")?;
    let content = cx.debug_bounds("discard-confirmation-content")?;
    let delta = card.center() - frame.center();
    assert!(
        f32::from(delta.x).abs() <= 1. && f32::from(delta.y).abs() <= 1.,
        "native dialog surface is not centered: {card:?} in {frame:?}"
    );
    assert!(cx.debug_bounds("dialog-layer").is_some());
    assert!(cx.debug_bounds("studio-rail").is_some());
    assert!(cx.debug_bounds("studio-toolbar").is_some());
    assert!(cx.debug_bounds("studio-active-pane").is_some());
    assert!(frame.contains(&card.origin) && frame.contains(&card.bottom_right()));
    assert!(card.contains(&content.origin) && card.contains(&content.bottom_right()));
    let expected_title_offset = cx.update(|window, _| window.rem_size() * 0.875);
    assert!((content.size.width - px(506.)).abs() <= px(1.));
    assert!((content.center().x - card.center().x).abs() <= px(2.));
    assert!((content.center().y - card.center().y - expected_title_offset).abs() <= px(2.));
    for id in ["keep-editing", "discard"] {
        let button = cx.debug_bounds(id)?;
        // GPUI's measured footprint includes the focus ring, which can
        // extend outside the inner group but must stay in the actual card.
        assert!(card.contains(&button.origin) && card.contains(&button.bottom_right()));
    }
    assert!(tree.contains(language.translate("Discard unsaved changes?")));
    assert!(tree.contains(language.translate("Settings")));
    let tree = serde_json::from_str::<serde_json::Value>(&tree).ok()?;
    let nodes = tree["nodes"].as_object()?;
    assert!(nodes.values().any(|node| {
        node["aria"]["role"] == "Dialog"
            && node["aria"]["label"] == language.translate("Discard unsaved changes?")
    }));
    assert!(nodes.values().any(|node| {
        node["aria"]["role"] == "Group"
            && node["aria"]["label"]
                == language.translate("Your edits in this work area have not been saved.")
    }));
    for expected in [keep, discard] {
        assert!(nodes.values().any(|node| {
            node["aria"]["role"] == "Button" && node["aria"]["label"].as_str() == Some(expected)
        }));
    }

    Some(frame)
}

#[cfg(debug_assertions)]
#[gpui::test]
fn window_close_defaults_to_keep_editing_and_discards_only_after_confirmation(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().unwrap();
    let runtime = fixture_runtime(temp.path());
    cx.update(|cx| {
        let mut style = preferences::Style::current(cx);
        style.language = preferences::Language::En;
        cx.set_global(style);
    });
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    assert!(cx.simulate_close(), "a clean window permits closing");

    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Schedule);
    click(cx, "timer-1");
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("12:34");
    assert!(studio.read_with(cx, StudioRoot::has_unsaved_form));
    let timer = cx.update(|window, cx| window.focused(cx).unwrap());

    // Simulate the successful hide-to-tray branch without a native tray.
    cx.update(|window, cx| StudioRoot::install_close_guard(&studio, window, cx, |_| true));
    assert!(!cx.simulate_close());
    assert!(studio.read_with(cx, |root, cx| {
        root.has_unsaved_form(cx) && root.close_review.is_none()
    }));
    cx.update(|window, cx| StudioRoot::install_close_guard(&studio, window, cx, |_| false));

    assert!(!cx.simulate_close());
    assert!(
        !cx.simulate_close(),
        "a repeated Close cannot confirm discard"
    );
    assert!(screen(cx).is_some_and(|tree| tree.contains("Discard changes and close")));
    cx.update(|window, cx| {
        let root = studio.read(cx);
        assert!(root.close_review.is_some());
        assert!(root.discard_keep_focus.is_focused(window));
    });
    assert!(press_key(cx, "enter").is_some());
    cx.update(|window, cx| {
        let root = studio.read(cx);
        assert!(root.close_review.is_none() && root.has_unsaved_form(cx));
        assert!(timer.is_focused(window));
    });
    assert!(screen(cx).is_some_and(|tree| tree.contains("12:34")));

    let window = cx.update(|window, _| window.window_handle());
    assert!(!cx.simulate_close());
    cx.run_until_parked();
    cx.simulate_keystrokes("tab");
    let held = gpui::Keystroke::parse("space").unwrap();
    cx.simulate_event(KeyDownEvent {
        keystroke: held.clone(),
        is_held: true,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke: held });
    assert!(
        cx.windows().contains(&window),
        "releasing a held-only key must not confirm discard"
    );
    assert!(studio.read_with(cx, |root, cx| {
        root.close_review.is_some() && root.has_unsaved_form(cx)
    }));
    assert!(press_key(cx, "enter").is_some());
    assert!(!cx.windows().contains(&window), "explicit discard closes");
    assert!(!temp.path().join("config.toml").exists());
}

#[cfg(all(windows, debug_assertions))]
#[gpui::test]
fn simulated_native_credential_answer_clears_only_the_chosen_service_once(cx: &mut TestAppContext) {
    use std::sync::Mutex;
    use w2g_core::{
        credentials::{CredentialError, CredentialKey},
        lock_mutex,
    };

    #[derive(Debug, PartialEq, Eq)]
    enum Mutation {
        Set(CredentialKey),
        Delete(CredentialKey),
    }

    #[derive(Debug, Default)]
    struct RecordingStore {
        entries: MemoryCredentialStore,
        mutations: Mutex<Vec<Mutation>>,
    }

    impl CredentialStore for RecordingStore {
        fn get(&self, key: CredentialKey) -> Result<Option<String>, CredentialError> {
            self.entries.get(key)
        }

        fn set(&self, key: CredentialKey, value: &str) -> Result<(), CredentialError> {
            lock_mutex(&self.mutations).push(Mutation::Set(key));
            self.entries.set(key, value)
        }

        fn delete(&self, key: CredentialKey) -> Result<(), CredentialError> {
            lock_mutex(&self.mutations).push(Mutation::Delete(key));
            self.entries.delete(key)
        }

        fn backend_label(&self) -> &'static str {
            self.entries.backend_label()
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let store = Arc::new(RecordingStore::default());
    store
        .entries
        .set(CredentialKey::WeiboCookie, "SUB=fixture")
        .unwrap();
    store
        .entries
        .set(CredentialKey::GpAuthData, "fixture")
        .unwrap();
    let injected_store = Arc::clone(&store);
    let runtime = fixture_with_store(temp.path(), injected_store);
    let (_, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    // TestPlatform can answer the native prompt but cannot deliver its
    // keyboard events. This checks the app's answer handling, not Windows keys.
    let clear_weibo = [Mutation::Delete(CredentialKey::WeiboCookie)];
    for (answer, remaining_weibo, expected_mutations) in [
        ("Cancel", Some("SUB=fixture"), &[][..]),
        ("Clear credential", None, &clear_weibo[..]),
    ] {
        click(cx, "clear-credential-0");
        assert_eq!(
            cx.pending_prompt().unwrap().0,
            "Clear the saved Weibo credential on this computer?"
        );
        assert_eq!(lock_mutex(&store.mutations).len(), 0);
        cx.simulate_prompt_answer(answer);
        cx.run_until_parked();
        assert_eq!(
            lock_mutex(&store.mutations).as_slice(),
            expected_mutations,
            "{answer}"
        );
        assert_eq!(
            store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
            remaining_weibo
        );
        assert_eq!(
            store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
            Some("fixture")
        );
    }
}

#[gpui::test]
fn secret_input_blocks_copy_cut_accessibility_and_native_text_services(cx: &mut TestAppContext) {
    use gpui::{ClipboardItem, EntityInputHandler as _, Focusable as _};

    struct Harness {
        state: Entity<InputState>,
    }

    impl Render for Harness {
        fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
            div().w(px(420.)).child(secret_input(
                &self.state,
                "Google Photos",
                "Paste GP_AUTH_DATA",
                false,
                window,
                cx,
            ))
        }
    }

    cx.update(StudioRoot::init_kit);
    let (view, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| InputState::new(window, cx).masked(true));
        Harness { state }
    });
    cx.simulate_accessibility_activation();
    cx.update(|window, app| {
        app.write_to_clipboard(ClipboardItem::new_string("kept".to_owned()));
        view.read(app)
            .state
            .read(app)
            .focus_handle(app)
            .focus(window, app);
    });
    let secret = "Ả活🎞secret-token";
    let utf16_len = secret.encode_utf16().count();
    let expected_mask = "•".repeat(utf16_len);
    cx.simulate_input(secret);
    let (copy, cut, select_all) = if cfg!(target_os = "macos") {
        ("cmd-c", "cmd-x", "cmd-a")
    } else {
        ("ctrl-c", "ctrl-x", "ctrl-a")
    };
    for attempt_unmask in [false, true] {
        if attempt_unmask {
            // Even if a caller accidentally unmasks the state, rendering
            // secret_input must restore masked(true) unconditionally.
            view.update_in(cx, |harness, window, cx| {
                harness
                    .state
                    .update(cx, |input, cx| input.set_masked(false, window, cx));
                cx.notify();
            });
        }
        cx.run_until_parked();
        cx.simulate_keystrokes(select_all);
        cx.simulate_keystrokes(copy);
        cx.simulate_keystrokes(cut);
        cx.update(|window, app| {
            let state = view.read(app).state.clone();
            assert!(
                state.read(app).presentation().is_masked(),
                "attempt_unmask={attempt_unmask}: underlying InputState must stay masked"
            );
            let mut adjusted = None;
            let visible = state.update(app, |input, cx| {
                input.text_for_range(0..utf16_len, &mut adjusted, window, cx)
            });
            assert_eq!(
                visible.as_deref(),
                Some(expected_mask.as_str()),
                "attempt_unmask={attempt_unmask}: native text services must always receive bullets"
            );
            assert_eq!(adjusted, Some(0..utf16_len));
            assert_eq!(
                app.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("kept"),
                "attempt_unmask={attempt_unmask}: clipboard must not receive secret text"
            );
            assert_eq!(
                state.read(app).value(),
                secret,
                "attempt_unmask={attempt_unmask}: Cut must not remove secret text"
            );
            window.refresh();
            window.draw(app).clear(app);
            let tree = window
                .debug_a11y_tree_json()
                .expect("accessibility tree for secret input");
            assert!(
                !tree.contains("secret-token") && !tree.contains("Ả活🎞"),
                "attempt_unmask={attempt_unmask}: accessibility tree must not expose secret value"
            );
        });
    }
}

fn fixture_runtime(home: &std::path::Path) -> DesktopRuntime {
    fixture_with_store(home, Arc::new(MemoryCredentialStore::default()))
}

#[cfg(debug_assertions)]
#[gpui::test]
fn appearance_light_and_dark_themes_stay_independent_without_layout_shift(cx: &mut TestAppContext) {
    use preferences::{Language, Style};

    let _locale = locale::lock_component_locale_for_test();
    cx.update(|app| {
        let mut style = Style::default();
        style.language = Language::En;
        app.set_global(style);
    });
    let temp = tempfile::tempdir().expect("isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    let (_, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Appearance);
    let language_before = cx
        .debug_bounds("style-language-picker")
        .expect("language picker below themes");

    click(cx, "style-light-theme-picker");
    click(cx, "style-option-Aurora Light");
    click(cx, "style-dark-theme-picker");
    click(cx, "style-option-Catppuccin Frappe");
    // Dark color scheme renders Catppuccin Frappe while retaining Aurora Light.
    cx.update(|_, app| {
        assert_eq!(theme::active_palette(app), "Catppuccin Frappe");
        let style = Style::current(app);
        assert_eq!(style.light_theme, appearance::LightTheme::AuroraLight);
        assert_eq!(style.dark_theme, appearance::DarkTheme::CatppuccinFrappe);
    });
    assert_eq!(
        cx.debug_bounds("style-language-picker"),
        Some(language_before),
        "both theme pickers stay visible without shifting Settings rows"
    );

    click(cx, "style-color-scheme");
    click(cx, "style-option-Light");
    cx.update(|_, app| assert_eq!(theme::active_palette(app), "Aurora Light"));
    assert_eq!(
        cx.debug_bounds("style-language-picker"),
        Some(language_before),
        "changing Color scheme must not shift Settings rows"
    );

    // Toolbar cycle button switches cleanly back through System -> Dark without losing either theme.
    click(cx, "studio-theme");
    let system_expected = match cx.update(|window, _| window.appearance()) {
        gpui::WindowAppearance::Light | gpui::WindowAppearance::VibrantLight => "Aurora Light",
        gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark => "Catppuccin Frappe",
    };
    cx.update(|_, app| assert_eq!(theme::active_palette(app), system_expected));
    assert_eq!(
        cx.debug_bounds("style-language-picker"),
        Some(language_before)
    );

    click(cx, "studio-theme");
    cx.update(|_, app| assert_eq!(theme::active_palette(app), "Catppuccin Frappe"));
    assert_eq!(
        cx.debug_bounds("style-language-picker"),
        Some(language_before)
    );
}

#[cfg(debug_assertions)]
#[gpui::test]
fn quick_launcher_and_activity_keep_shell_geometry_and_dismiss_on_backdrop(
    cx: &mut TestAppContext,
) {
    let _locale = locale::lock_component_locale_for_test();
    let temp = tempfile::tempdir().expect("isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).expect("StudioRoot"));
    let shell_bounds = |cx: &mut gpui::VisualTestContext| {
        [
            "studio-rail",
            "studio-toolbar",
            "workspace-heading",
            "studio-active-pane",
        ]
        .map(|selector| cx.debug_bounds(selector).expect(selector))
    };
    for (width, height) in [(960., 560.), (1440., 900.)] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        let baseline = shell_bounds(cx);

        // Quick Launcher opens without shifting shell chrome, blocks clicks on background
        // controls, closes on backdrop click, and restores focus to its opener.
        let launcher_focus = studio.read_with(cx, |root, _| root.launcher_button_focus.clone());
        cx.update(|window, app| launcher_focus.focus(window, app));
        cx.run_until_parked();
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-k"
        } else {
            "ctrl-k"
        });
        cx.run_until_parked();
        assert!(studio.read_with(cx, |root, _| root.launcher.is_some()));
        assert_eq!(
            shell_bounds(cx),
            baseline,
            "{width}x{height}: Quick Launcher must not shift the Studio shell"
        );
        let rail = cx.debug_bounds("studio-rail").expect("rail");
        // Click over a live background sidebar nav area (well below the 34px titlebar strip).
        cx.simulate_click(
            gpui::point(rail.center().x, rail.top() + px(140.)),
            gpui::Modifiers::none(),
        );
        cx.run_until_parked();
        assert!(
            studio.read_with(cx, |root, _| root.launcher.is_none()),
            "{width}x{height}: clicking the backdrop closes Quick Launcher"
        );
        assert_eq!(
            studio.read_with(cx, |root, _| root.page),
            Workspace::Dashboard,
            "{width}x{height}: backdrop click over rail must not switch workspaces"
        );
        assert!(
            cx.update(|window, _| launcher_focus.is_focused(window)),
            "{width}x{height}: backdrop dismissal restores focus to Quick Launcher trigger"
        );
        assert_eq!(shell_bounds(cx), baseline);

        // Activity opens without shifting shell chrome, closes on backdrop click,
        // blocks background clicks, and restores focus to its opener.
        let activity_focus = studio.read_with(cx, |root, _| root.activity_button_focus.clone());
        cx.update(|window, app| activity_focus.focus(window, app));
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-j");
        cx.run_until_parked();
        assert!(studio.read_with(cx, |root, _| root.activity_open));
        assert_eq!(
            shell_bounds(cx),
            baseline,
            "{width}x{height}: Activity sheet must not shift the Studio shell"
        );
        cx.simulate_click(
            gpui::point(rail.center().x, rail.top() + px(140.)),
            gpui::Modifiers::none(),
        );
        cx.run_until_parked();
        assert!(
            studio.read_with(cx, |root, _| !root.activity_open),
            "{width}x{height}: clicking the backdrop closes Activity"
        );
        assert_eq!(
            studio.read_with(cx, |root, _| root.page),
            Workspace::Dashboard,
            "{width}x{height}: backdrop click over rail must not switch workspaces"
        );
        assert!(
            cx.update(|window, _| activity_focus.is_focused(window)),
            "{width}x{height}: backdrop dismissal restores focus to Activity trigger"
        );
        assert_eq!(shell_bounds(cx), baseline);
    }

    // Discard dialog also keeps the live shell stationary and refuses backdrop dismissal.
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Appearance);
    click(cx, "style-color-scheme");
    click(cx, "style-option-Light");
    let settings_baseline = shell_bounds(cx);
    cx.simulate_keystrokes("1");
    cx.run_until_parked();
    assert!(studio.read_with(cx, |root, _| root.discard_dialog.is_some()));
    assert_eq!(
        shell_bounds(cx),
        settings_baseline,
        "Discard dialog must not shift the Studio shell"
    );
    let rail = cx.debug_bounds("studio-rail").expect("rail");
    cx.simulate_click(
        gpui::point(rail.center().x, rail.top() + px(140.)),
        gpui::Modifiers::none(),
    );
    cx.run_until_parked();
    assert!(
        studio.read_with(cx, |root, _| root.discard_dialog.is_some()),
        "backdrop click below titlebar must not dismiss Discard"
    );
    assert!(cx.update(|window, cx| studio.read(cx).discard_keep_focus.is_focused(window)));
    assert_eq!(
        studio.read_with(cx, |root, _| root.page),
        Workspace::Settings
    );
}

#[cfg(debug_assertions)]
fn supports_a11y_action(
    cx: &mut gpui::VisualTestContext,
    label: &str,
    action: &str,
) -> Option<bool> {
    let raw = screen(cx)?;
    let tree: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let found = tree["nodes"].as_object()?.values().any(|node| {
        node["aria"]["label"].as_str() == Some(label)
            && node["aria"]["on_action"]
                .as_array()
                .is_some_and(|actions| actions.iter().any(|item| item.as_str() == Some(action)))
    });
    Some(found)
}

#[cfg(debug_assertions)]
fn window_set_value_labels(cx: &mut gpui::VisualTestContext) -> Option<Vec<String>> {
    let raw = screen(cx)?;
    let tree: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let labels = tree["nodes"]
        .as_object()?
        .values()
        .filter(|node| {
            node["aria"]["on_action"]
                .as_array()
                .is_some_and(|actions| actions.iter().any(|item| item.as_str() == Some("SetValue")))
        })
        .map(|node| {
            node["aria"]["label"]
                .as_str()
                .unwrap_or("<unlabeled>")
                .to_owned()
        })
        .collect();
    Some(labels)
}

#[cfg(debug_assertions)]
fn active_settings_sidebar_item_bounds(
    cx: &mut gpui::VisualTestContext,
) -> Option<gpui::Bounds<gpui::ScaledPixels>> {
    let viewport = cx.debug_bounds("settings-form-viewport")?;
    cx.update(|window, app| {
        let scale = window.scale_factor();
        let accent = app.theme().sidebar_accent;
        let min_x = viewport.left().scale(scale);
        let max_x = (viewport.left() + px(360.)).scale(scale);
        let min_y = viewport.top().scale(scale);
        let max_y = viewport.bottom().scale(scale);
        window
            .painted_quads()
            .into_iter()
            .find(|quad| {
                quad.background.as_solid() == Some(accent)
                    && quad.bounds.origin.x >= min_x
                    && quad.bounds.origin.x <= max_x
                    && quad.bounds.origin.y >= min_y
                    && quad.bounds.origin.y <= max_y
                    && quad.bounds.size.height > gpui::ScaledPixels(10.)
            })
            .map(|quad| quad.bounds)
    })
}

#[cfg(all(debug_assertions, target_os = "macos"))]
const UNDO_KEY: &str = "cmd-z";
#[cfg(all(debug_assertions, not(target_os = "macos")))]
const UNDO_KEY: &str = "ctrl-z";
#[cfg(all(debug_assertions, target_os = "macos"))]
const REDO_KEY: &str = "cmd-shift-z";
#[cfg(all(debug_assertions, not(target_os = "macos")))]
const REDO_KEY: &str = "ctrl-y";
#[cfg(all(debug_assertions, target_os = "macos"))]
const SELECT_ALL_KEY: &str = "cmd-a";
#[cfg(all(debug_assertions, not(target_os = "macos")))]
const SELECT_ALL_KEY: &str = "ctrl-a";
#[cfg(all(debug_assertions, target_os = "macos"))]
const LAUNCHER_KEY: &str = "cmd-k";
#[cfg(all(debug_assertions, not(target_os = "macos")))]
const LAUNCHER_KEY: &str = "ctrl-k";

#[cfg(debug_assertions)]
#[gpui::test]
fn background_draft_inputs_preserve_undo_and_suppress_a11y_behind_modals(cx: &mut TestAppContext) {
    let _locale = locale::lock_component_locale_for_test();
    let temp = tempfile::tempdir().expect("isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    runtime
        .upsert_album_sync(w2g_desktop::types::AlbumUpsertReq {
            original_name: None,
            name: "Stable Album".to_owned(),
            han: None,
            uids: vec!["123456".to_owned()],
            overrides: w2g_core::config_profiles::AlbumOverrides::default(),
        })
        .expect("seed album");
    cx.update(|app| {
        let mut style = preferences::Style::default();
        style.language = preferences::Language::En;
        app.set_global(style);
    });
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).expect("StudioRoot"));
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();

    // 1. Type an edit into Albums -> Profile and select its trailing characters.
    cx.simulate_keystrokes("5");
    cx.run_until_parked();
    click(cx, "album-stage-1");
    let album_name = studio
        .read_with(cx, |root, _| root.albums.clone())
        .expect("AlbumsPane")
        .read_with(cx, |pane, _| pane.test_name_input());
    cx.update(|window, app| {
        album_name.update(app, |input, cx| input.focus(window, cx));
    });
    cx.simulate_keystrokes("end");
    cx.simulate_input(" Edited");
    cx.simulate_keystrokes("shift-left shift-left shift-left");
    cx.run_until_parked();
    assert_eq!(
        album_name.read_with(cx, |input, _| input.value().to_string()),
        "Stable Album Edited"
    );
    assert!(studio.read_with(cx, StudioRoot::has_unsaved_form));
    assert_eq!(
        supports_a11y_action(cx, "Album name", "SetValue"),
        Some(true),
        "Album name exposes SetValue before modal opens"
    );

    // 2. Discard suppresses background a11y nodes/actions without shifting shell or clearing history.
    let baseline = (
        cx.debug_bounds("studio-rail"),
        cx.debug_bounds("studio-toolbar"),
        cx.debug_bounds("studio-workspace"),
    );
    assert!(!cx.simulate_close());
    cx.run_until_parked();
    assert!(studio.read_with(cx, |root, _| root.discard_dialog.is_some()));
    assert_eq!(
        (
            cx.debug_bounds("studio-rail"),
            cx.debug_bounds("studio-toolbar"),
            cx.debug_bounds("studio-workspace"),
        ),
        baseline
    );
    assert_eq!(window_set_value_labels(cx), Some(Vec::<String>::new()));
    assert_eq!(supports_a11y_action(cx, "Album name", "Focus"), Some(false));
    cx.simulate_input(" IGNORED");
    cx.run_until_parked();
    let val = |cx: &mut gpui::VisualTestContext| {
        album_name.read_with(cx, |input, _| input.value().to_string())
    };
    assert_eq!(val(cx), "Stable Album Edited");

    // 3. Keep editing restores focus, selection, Undo, and Redo intact.
    click(cx, "keep-editing");
    assert!(studio.read_with(cx, |root, _| root.discard_dialog.is_none()));
    assert_eq!(
        supports_a11y_action(cx, "Album name", "SetValue"),
        Some(true)
    );
    cx.simulate_keystrokes("backspace");
    cx.run_until_parked();
    assert_eq!(val(cx), "Stable Album Edi");
    cx.simulate_keystrokes(UNDO_KEY);
    cx.run_until_parked();
    assert_eq!(val(cx), "Stable Album Edited");
    cx.simulate_keystrokes(UNDO_KEY);
    cx.run_until_parked();
    assert_eq!(val(cx), "Stable Album");
    cx.simulate_keystrokes(REDO_KEY);
    cx.run_until_parked();
    assert_eq!(val(cx), "Stable Album Edited");

    // 4. Activity and Quick Launcher also suppress background SetValue and preserve Undo.
    cx.simulate_keystrokes("ctrl-j");
    cx.run_until_parked();
    assert!(studio.read_with(cx, |root, _| root.activity_open));
    assert_eq!(window_set_value_labels(cx), Some(Vec::<String>::new()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.simulate_keystrokes(LAUNCHER_KEY);
    cx.run_until_parked();
    assert!(studio.read_with(cx, |root, _| root.launcher.is_some()));
    assert_eq!(
        supports_a11y_action(cx, "Album name", "SetValue"),
        Some(false)
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.simulate_keystrokes(UNDO_KEY);
    cx.run_until_parked();
    assert_eq!(val(cx), "Stable Album");
}

#[cfg(debug_assertions)]
#[gpui::test]
fn settings_schedule_draft_preserves_undo_and_suppresses_a11y_behind_discard(
    cx: &mut TestAppContext,
) {
    let _locale = locale::lock_component_locale_for_test();
    let temp = tempfile::tempdir().expect("isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    cx.update(|app| {
        let mut style = preferences::Style::default();
        style.language = preferences::Language::En;
        app.set_global(style);
    });
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).expect("StudioRoot"));
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();

    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Schedule);
    let sync_times = studio
        .read_with(cx, |root, _| root.settings.clone())
        .expect("SettingsPane")
        .read_with(cx, |pane, _| pane.test_sync_times_input());
    let original = sync_times.read_with(cx, |input, _| input.value().to_string());
    let sidebar_item =
        active_settings_sidebar_item_bounds(cx).expect("active Settings sidebar item quad");
    let timer_bounds = cx.debug_bounds("timer-1").expect("timer-1 bounds");
    click(cx, "timer-1");
    cx.simulate_keystrokes(SELECT_ALL_KEY);
    cx.simulate_input("12:34");
    cx.run_until_parked();
    assert_eq!(
        supports_a11y_action(cx, "Daily sync times", "SetValue"),
        Some(true)
    );

    assert!(!cx.simulate_close());
    cx.run_until_parked();
    assert!(studio.read_with(cx, |root, _| root.discard_dialog.is_some()));
    assert_eq!(
        window_set_value_labels(cx),
        Some(Vec::<String>::new()),
        "neither Settings timers nor Settings search may expose SetValue behind Discard"
    );
    let modal_sidebar_item = active_settings_sidebar_item_bounds(cx)
        .expect("active Settings sidebar item quad behind Discard");
    assert_eq!(
        modal_sidebar_item, sidebar_item,
        "Settings sidebar item shifted behind Discard"
    );
    assert_eq!(
        cx.debug_bounds("timer-1"),
        Some(timer_bounds),
        "timer-1 mirror shifted behind Discard"
    );
    let viewport = cx
        .debug_bounds("settings-form-viewport")
        .expect("settings-form-viewport");
    let sidebar_overflow = cx.update(|window, app| {
        let scale = window.scale_factor();
        let sidebar_bg = app.theme().sidebar;
        let min_x = viewport.left().scale(scale);
        let max_x = (viewport.left() + px(360.)).scale(scale);
        let max_y = (viewport.bottom() + px(1.)).scale(scale);
        window.painted_quads().into_iter().any(|quad| {
            quad.background.as_solid() == Some(sidebar_bg)
                && quad.bounds.origin.x >= min_x
                && quad.bounds.origin.x < max_x
                && quad.bounds.bottom() > max_y
        })
    });
    assert!(
        !sidebar_overflow,
        "Settings sidebar must not overflow below settings-form-viewport while Discard is open"
    );

    click(cx, "keep-editing");
    assert!(studio.read_with(cx, |root, _| root.discard_dialog.is_none()));
    assert_eq!(
        supports_a11y_action(cx, "Daily sync times", "SetValue"),
        Some(true),
        "Keep editing restores SetValue on Daily sync times"
    );
    cx.simulate_keystrokes(UNDO_KEY);
    cx.run_until_parked();
    assert_eq!(
        sync_times.read_with(cx, |input, _| input.value().to_string()),
        original,
        "Undo on Daily sync times must survive Discard -> Keep editing"
    );
}

#[cfg(debug_assertions)]
#[gpui::test]
fn settings_search_and_pickers_suppress_a11y_and_preserve_state_behind_modals(
    cx: &mut TestAppContext,
) {
    let _locale = locale::lock_component_locale_for_test();
    let temp = tempfile::tempdir().expect("isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    cx.update(|app| {
        let mut style = preferences::Style::default();
        style.language = preferences::Language::En;
        app.set_global(style);
    });
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).expect("StudioRoot"));
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();

    // 1. Populate Settings search with two undo steps and an active selection.
    cx.simulate_keystrokes("6");
    super::settings::select_page(cx, Section::Appearance);
    let settings_state = studio
        .read_with(cx, |root, _| root.settings.clone())
        .expect("SettingsPane")
        .read_with(cx, |pane, _| pane.test_settings_state());
    let search_focus = settings_state.read_with(cx, gpui::Focusable::focus_handle);
    cx.update(|window, app| search_focus.focus(window, app));
    cx.simulate_input("th");
    cx.simulate_input("x");
    cx.simulate_keystrokes("backspace");
    cx.simulate_input("eme");
    cx.simulate_keystrokes("shift-left shift-left shift-left");
    cx.run_until_parked();
    assert_eq!(
        settings_state.read_with(cx, |state, app| state.query(app).to_string()),
        "theme"
    );
    assert!(
        window_set_value_labels(cx).is_some_and(|labels| !labels.is_empty()),
        "Settings search exposes SetValue before modal opens"
    );
    assert_eq!(
        supports_a11y_action(cx, "Color scheme", "Expand"),
        Some(true)
    );

    // 2. Opening Activity suppresses Settings search SetValue/Focus and Appearance pickers.
    cx.simulate_keystrokes("ctrl-j");
    cx.run_until_parked();
    assert!(studio.read_with(cx, |root, _| root.activity_open));
    assert_eq!(
        window_set_value_labels(cx),
        Some(Vec::<String>::new()),
        "Settings search must expose no SetValue while Activity is open"
    );
    for picker in ["Color scheme", "Light theme", "Dark theme"] {
        for action in ["Expand", "Collapse", "Click"] {
            assert_eq!(
                supports_a11y_action(cx, picker, action),
                Some(false),
                "{picker} must not expose {action} while Activity is open"
            );
        }
    }

    // 3. Escape closes Activity and restores Settings search text, selection, and Undo intact.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(studio.read_with(cx, |root, _| !root.activity_open));
    assert_eq!(
        settings_state.read_with(cx, |state, app| state.query(app).to_string()),
        "theme"
    );
    cx.simulate_keystrokes("backspace");
    cx.run_until_parked();
    assert_eq!(
        settings_state.read_with(cx, |state, app| state.query(app).to_string()),
        "th",
        "Settings search selection must survive Activity overlay"
    );
    cx.simulate_keystrokes(UNDO_KEY);
    cx.run_until_parked();
    assert_eq!(
        settings_state.read_with(cx, |state, app| state.query(app).to_string()),
        "theme"
    );
    cx.simulate_keystrokes(UNDO_KEY);
    cx.run_until_parked();
    assert_eq!(
        settings_state.read_with(cx, |state, app| state.query(app).to_string()),
        "th",
        "Settings search pre-modal Undo history must survive Activity overlay"
    );

    // 4. Sync plan dialog suppresses background controls on open and restores them on Escape.
    let owner = studio.downgrade();
    cx.update(|window, app| {
        assert!(sync_plan::open(
            studio.read(app).runtime.clone(),
            None,
            move |cx| {
                let _ = owner.update(cx, |root, cx| root.invalidate_workspace_actions(cx));
            },
            window,
            app,
        ));
        studio.update(app, |root, cx| root.invalidate_workspace_actions(cx));
    });
    cx.run_until_parked();
    assert_eq!(window_set_value_labels(cx), Some(Vec::<String>::new()));
    assert_eq!(
        supports_a11y_action(cx, "Color scheme", "Expand"),
        Some(false)
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(
        supports_a11y_action(cx, "Color scheme", "Expand"),
        Some(true)
    );
}

#[cfg(debug_assertions)]
fn drag_settings_no_results_divider(
    cx: &mut gpui::VisualTestContext,
    target_width: Pixels,
) -> Option<(Pixels, Pixels)> {
    let viewport = cx.debug_bounds("settings-form-viewport")?;
    let boundary = cx.debug_bounds("settings-no-results")?.left();
    let drag_y = viewport.top() + px(120.);
    let target_x = viewport.left() + target_width;
    cx.simulate_mouse_down(
        gpui::point(boundary - px(1.), drag_y),
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    cx.simulate_mouse_move(
        gpui::point(boundary + px(8.), drag_y),
        Some(gpui::MouseButton::Left),
        gpui::Modifiers::none(),
    );
    cx.simulate_mouse_move(
        gpui::point(target_x, drag_y),
        Some(gpui::MouseButton::Left),
        gpui::Modifiers::none(),
    );
    cx.simulate_mouse_up(
        gpui::point(target_x, drag_y),
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    cx.run_until_parked();
    let after = cx.debug_bounds("settings-no-results")?.left();
    Some((after, after - viewport.left()))
}

#[cfg(debug_assertions)]
#[gpui::test]
fn settings_no_results_sidebar_resize_keeps_search_mirror_aligned_behind_modals(
    cx: &mut TestAppContext,
) {
    let _locale = locale::lock_component_locale_for_test();
    let temp = tempfile::tempdir().expect("isolated Studio home");
    let runtime = fixture_runtime(temp.path());
    cx.update(|app| {
        let mut style = preferences::Style::default();
        style.language = preferences::Language::En;
        app.set_global(style);
    });
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).expect("StudioRoot"));
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();

    // Enter Settings and search nonsense so zero pages match.
    cx.simulate_keystrokes("6");
    cx.run_until_parked();
    let settings_state = studio
        .read_with(cx, |root, _| root.settings.clone())
        .expect("SettingsPane")
        .read_with(cx, |pane, _| pane.test_settings_state());
    let search_focus = settings_state.read_with(cx, gpui::Focusable::focus_handle);
    cx.update(|window, app| search_focus.focus(window, app));
    cx.simulate_input("zzzz-no-match");
    cx.run_until_parked();
    let viewport = cx
        .debug_bounds("settings-form-viewport")
        .expect("settings-form-viewport");
    let initial_width = cx
        .debug_bounds("settings-no-results")
        .expect("no-results state")
        .left()
        - viewport.left();
    assert!(
        (initial_width - px(250.)).abs() <= px(2.),
        "expected ~250px default sidebar, got {initial_width:?}"
    );

    // 1. Drag divider narrower in no-results, then open Activity.
    let (narrow_edge, narrow_width) =
        drag_settings_no_results_divider(cx, px(180.)).expect("narrow drag");
    assert!(
        narrow_width < initial_width - px(40.),
        "divider must move narrower: initial={initial_width:?}, after={narrow_width:?}"
    );
    cx.simulate_keystrokes("ctrl-j");
    cx.run_until_parked();
    assert!(studio.read_with(cx, |root, _| root.activity_open));
    assert_eq!(window_set_value_labels(cx), Some(Vec::<String>::new()));
    let mirror = cx
        .debug_bounds("settings-search-mirror")
        .expect("mirror behind Activity");
    assert_eq!(mirror.left(), viewport.left());
    assert!(
        (mirror.right() - narrow_edge).abs() <= px(0.5),
        "mirror right {:?} must match narrower sidebar edge {:?}",
        mirror.right(),
        narrow_edge
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // 2. Drag divider wider in no-results, then open Quick Launcher.
    let (wide_edge, wide_width) =
        drag_settings_no_results_divider(cx, px(330.)).expect("wide drag");
    assert!(
        wide_width > initial_width + px(40.),
        "divider must move wider: initial={initial_width:?}, after={wide_width:?}"
    );
    cx.simulate_keystrokes(LAUNCHER_KEY);
    cx.run_until_parked();
    assert!(studio.read_with(cx, |root, _| root.launcher.is_some()));
    let mirror = cx
        .debug_bounds("settings-search-mirror")
        .expect("mirror behind Launcher");
    assert_eq!(mirror.left(), viewport.left());
    assert!(
        (mirror.right() - wide_edge).abs() <= px(0.5),
        "mirror right {:?} must match wider sidebar edge {:?}",
        mirror.right(),
        wide_edge
    );

    // 3. Resize window while Quick Launcher is open in no-results; mirror tracks live split.
    cx.simulate_resize(size(px(960.), px(700.)));
    cx.run_until_parked();
    let resized_edge = cx
        .debug_bounds("settings-no-results")
        .expect("no-results after resize")
        .left();
    let resized_mirror = cx
        .debug_bounds("settings-search-mirror")
        .expect("mirror after resize");
    assert!(
        (resized_mirror.right() - resized_edge).abs() <= px(0.5),
        "mirror right {:?} must track resized sidebar edge {:?}",
        resized_mirror.right(),
        resized_edge
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(
        settings_state.read_with(cx, |state, app| state.query(app).to_string()),
        "zzzz-no-match"
    );
}

#[test]
fn scaled_sidebar_logo_matches_physical_pixels_with_clean_bgra_alpha() {
    assert_eq!(logo_target_px(px(14.), 1.0), 28);
    assert_eq!(logo_target_px(px(16.), 1.0), 32);
    assert_eq!(logo_target_px(px(16.), 1.25), 40);
    assert_eq!(logo_target_px(px(18.), 1.5), 54);
    assert_eq!(logo_target_px(px(16.), 2.0), 64);

    for target in [32_u32, 48] {
        let image = render_scaled_logo(target);
        let size = image.size(0);
        assert_eq!(size.width, gpui::DevicePixels(target as i32));
        assert_eq!(size.height, gpui::DevicePixels(target as i32));
        let bytes = image.as_bytes(0).expect("BGRA frame bytes");
        assert_eq!(bytes.len(), (target * target * 4) as usize);
        let mut opaque = 0usize;
        let mut antialiased = 0usize;
        for px in bytes.as_chunks::<4>().0 {
            match px[3] {
                0 => assert_eq!(*px, [0, 0, 0, 0], "transparent pixels stay zeroed"),
                255 => opaque += 1,
                _ => antialiased += 1,
            }
        }
        assert!(opaque > 0, "logo must contain opaque artwork pixels");
        assert!(
            antialiased > 0,
            "Lanczos3 logo must produce smooth anti-aliased edge pixels"
        );
    }
}

fn fixture_with_store(home: &std::path::Path, store: Arc<dyn CredentialStore>) -> DesktopRuntime {
    DesktopRuntime::with_credential_store(
        home.to_path_buf(),
        home.join("config.toml"),
        home.join("state.sqlite3"),
        store,
        Arc::new(|| {}),
        Arc::new(|| {}),
    )
}

#[cfg(all(windows, test, feature = "gpui-ui-test", debug_assertions))]
#[gpui::test]
fn tray_wakes_on_an_idle_language_change_and_revert(cx: &mut TestAppContext) {
    use crate::root::{TrayLanguage, observe_tray_language};
    use std::cell::Cell;

    let wake_count = Rc::new(Cell::new(0));
    let _subscription = cx.update(|cx| {
        let mut style = preferences::Style::current(cx);
        style.language = TrayLanguage::En;
        cx.set_global(style);
        let wakes = Rc::clone(&wake_count);
        observe_tray_language(cx, move || wakes.set(wakes.get() + 1))
    });
    for (language, expected) in [
        (TrayLanguage::En, 0),
        (TrayLanguage::Vi, 1),
        (TrayLanguage::Vi, 1),
        (TrayLanguage::En, 2),
    ] {
        cx.update(|cx| {
            let mut style = preferences::Style::current(cx);
            style.language = language;
            cx.set_global(style);
        });
        cx.run_until_parked();
        assert_eq!(wake_count.get(), expected);
    }
}
