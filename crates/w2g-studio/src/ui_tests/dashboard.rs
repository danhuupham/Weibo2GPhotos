//! Cross-workspace `StudioRoot` GPUI tests for Dashboard.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{Entity, FocusHandle, KeyDownEvent, Window, px};
use gpui_component::{ActiveTheme as _, WindowExt as _};
use w2g_core::net::sina_cdn::CdnClient;
use w2g_db::queries::{OverviewPayload, UploadBucket};
use w2g_desktop::dashboard_cache::DashboardState;
use w2g_desktop::runtime::DesktopRuntime;
use w2g_desktop::types::{
    ActiveJobDto, AppStateDto, AuthStatusDto, ConnectionStatus, JobKind, JobProgressDto,
    LiveWatchStatusDto, ScheduleDto,
};
use w2g_studio_core::{
    route::{StudioRoute, Workspace},
    theme,
};
#[cfg(feature = "studio-demo")]
use w2g_studio_monitor::dashboard::test_support::can_start;
use w2g_studio_monitor::dashboard::{
    CHART_PLOT_HEIGHT, DEFAULT_RANGE, DashboardPane, RecordedStops,
    test_support::{ALL_ALBUMS_SYNC_LABEL, stop_request},
};

use super::activity::activity_tree;
use crate::root::StudioRoot;

fn fixture_app() -> AppStateDto {
    AppStateDto {
        active_jobs: Vec::new(),
        active_job: None,
        maintenance_job: None,
        last_outcome: None,
        external_lock_holder: None,
        db_exists: false,
        db_path: String::new(),
        config_path: String::new(),
        config_error: None,
        auth: AuthStatusDto::default(),
        schedule: ScheduleDto::default(),
        live_watch: LiveWatchStatusDto::default(),
        album_count: 0,
        rev: 0,
        db_version: String::new(),
    }
}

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
    for key in ["ctrl-enter", "shift-space", "alt-4", "ctrl-j"] {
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

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
fn empty_dashboard_overview(
    path: &std::path::Path,
) -> Result<Arc<OverviewPayload>, Box<dyn std::error::Error>> {
    use w2g_core::config_profiles::AlbumEntry;
    let db = w2g_db::SyncDatabase::open(path)?;
    db.albums.upsert_album_entry(
        None,
        AlbumEntry::new("Fixture album", vec!["100".to_owned()]),
    )?;
    db.close();
    let db = w2g_db::ReadOnlyDb::open(path)?;
    Ok(Arc::new(OverviewPayload {
        summary: db.query_overview_summary()?,
        series: db.query_upload_series(DEFAULT_RANGE.1, DEFAULT_RANGE.2)?,
        db_path: String::new(),
        db_size_bytes: None,
    }))
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
fn dashboard_plot_layout(
    cx: &mut gpui::VisualTestContext,
    selector: &'static str,
) -> Option<(gpui::Pixels, gpui::Pixels)> {
    let plot = cx.debug_bounds(selector)?;
    let next = cx.debug_bounds("dashboard-photo-status")?;
    Some((plot.size.height, next.top() - plot.bottom()))
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
type StudioLoaderFixture<'a> = (
    tempfile::TempDir,
    Entity<StudioRoot>,
    Entity<DashboardPane>,
    &'a mut gpui::VisualTestContext,
);

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
fn studio_loader_fixture(
    cx: &mut gpui::TestAppContext,
    viewport: gpui::Size<gpui::Pixels>,
) -> Result<StudioLoaderFixture<'_>, Box<dyn std::error::Error>> {
    use w2g_studio_core::preferences::{Language, Style};

    let home = tempfile::tempdir()?;
    let runtime = DesktopRuntime::with_credential_store(
        home.path().to_path_buf(),
        home.path().join("config.toml"),
        home.path().join("state.sqlite3"),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    cx.update(|app| {
        let mut style = Style::current(app);
        style.language = Language::En;
        style.reduce_motion = true;
        app.set_global(style);
    });
    let (root, cx) =
        cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, false, window, cx));
    cx.simulate_resize(viewport);
    cx.simulate_accessibility_activation();
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .ok_or("mount Studio")?;
    let dashboard = studio.read_with(cx, |studio, _| studio.dashboard.clone());
    Ok((home, studio, dashboard, cx))
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
fn studio_loader_labels(cx: &mut gpui::VisualTestContext) -> Option<String> {
    cx.update(|window, app| {
        window.refresh();
        window.draw(app).clear(app);
        window.debug_a11y_tree_json()
    })
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
fn hydrated_loader_app() -> AppStateDto {
    let mut app = fixture_app();
    app.db_exists = true;
    app.album_count = 1;
    app
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[gpui::test]
fn library_setup_requires_both_accounts_and_allows_visitors(cx: &mut gpui::TestAppContext) {
    use w2g_core::credentials::CredentialKey;
    use w2g_desktop::auth_probe::AuthProbe;

    let (home, _studio, dashboard, cx) =
        studio_loader_fixture(cx, gpui::size(px(960.), px(560.))).unwrap();
    cx.run_until_parked();
    let probe = AuthProbe::new(home.path().to_path_buf());
    let store = probe.credential_store();
    let google = w2g_gphotos::auth::REQUIRED_AUTH_KEYS
        .iter()
        .map(|key| format!("{key}=setup"))
        .collect::<Vec<_>>()
        .join("&");
    for (cookie, token, weibo, ready) in [
        (
            "[]",
            google.as_str(),
            ConnectionStatus::InvalidCookie,
            false,
        ),
        ("", google.as_str(), ConnectionStatus::Visitor, true),
        ("", "", ConnectionStatus::Visitor, false),
    ] {
        store.set(CredentialKey::WeiboCookie, cookie).unwrap();
        store.set(CredentialKey::GpAuthData, token).unwrap();
        probe.invalidate();
        let mut app = fixture_app();
        app.auth = probe.check_cached();
        assert_eq!(app.auth.weibo_status, weibo);
        assert_eq!(app.auth.gp_auth_ok, !token.is_empty());
        dashboard.update(cx, |pane, cx| {
            pane.app = Some(app);
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("dashboard-check-connections").is_some());
        assert_eq!(cx.debug_bounds("dashboard-setup-done-1").is_some(), ready);
    }
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[gpui::test]
fn initial_studio_loaders_give_way_to_ready_controls(cx: &mut gpui::TestAppContext) {
    let (home, studio, dashboard, cx) =
        studio_loader_fixture(cx, gpui::size(px(1440.), px(900.))).expect("mount Studio");
    dashboard.update(cx, |pane, cx| {
        pane.overview_task = Some(cx.spawn(async |_, _| std::future::pending().await));
        pane.state_task = Some(cx.spawn(async |_, _| std::future::pending().await));
        cx.notify();
    });
    cx.run_until_parked();

    let tree = studio_loader_labels(cx).expect("read Studio accessibility tree");
    assert!(tree.contains("Checking Studio status…"));
    assert!(tree.contains("Loading activity…"));
    assert!(tree.contains("Uploaded. Checking Studio status…"));
    assert!(cx.debug_bounds("photo-status-loading").is_some());
    let chart = cx
        .debug_bounds("chart-loading")
        .expect("reserve plot space");
    assert!(chart.size.height >= CHART_PLOT_HEIGHT);
    assert!(cx.debug_bounds("dashboard-chart-3D").is_some());
    assert!(cx.debug_bounds("studio-controls-loading").is_some());
    assert!(cx.debug_bounds(ALL_ALBUMS_SYNC_LABEL).is_none());

    // Open the real Sheet before either staged snapshot can settle.
    cx.simulate_keystrokes("ctrl-j");
    assert!(studio.read_with(cx, |studio, _| studio.activity_open));
    let activity = studio_loader_labels(cx).expect("read the pending Activity panel");
    assert!(activity.contains("Checking Studio status…"));
    assert!(cx.debug_bounds("activity-status-loading").is_some());

    dashboard.update(cx, |pane, cx| {
        pane.app = Some(hydrated_loader_app());
        pane.overview_task = None;
        pane.state_task = None;
        cx.notify();
    });
    let activity = studio_loader_labels(cx).expect("read the loaded Activity panel");
    assert!(!activity.contains("Checking Studio status…"));
    assert!(cx.debug_bounds("activity-status-loading").is_none());
    assert!(cx.debug_bounds("copy-diagnostics").is_some());

    cx.simulate_keystrokes("escape");
    assert!(studio.read_with(cx, |studio, _| !studio.activity_open));
    cx.run_until_parked();
    assert!(cx.debug_bounds("dashboard-chart-3D").is_some());
    assert!(cx.debug_bounds("studio-controls-loading").is_none());
    assert!(cx.debug_bounds(ALL_ALBUMS_SYNC_LABEL).is_some());
    assert!(!home.path().join("config.toml").exists());
    assert!(!home.path().join("state.sqlite3").exists());
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[gpui::test]
fn dashboard_retry_keeps_the_compact_plot_footprint_until_empty_settles(
    cx: &mut gpui::TestAppContext,
) {
    let (home, _studio, dashboard, cx) =
        studio_loader_fixture(cx, gpui::size(px(880.), px(900.))).expect("mount Studio");
    dashboard.update(cx, |pane, cx| {
        pane.app = Some(hydrated_loader_app());
        pane.overview_error = Some("offline fixture error".to_owned());
        cx.notify();
    });
    cx.run_until_parked();
    let failed = studio_loader_labels(cx).expect("read the settled error view");
    assert!(!failed.contains("Uploaded. Checking Studio status…"));
    assert!(cx.debug_bounds("chart-loading").is_none());
    assert!(cx.debug_bounds("photo-status-loading").is_none());

    let retry = cx
        .debug_bounds("dashboard-retry-overview")
        .expect("offer Retry after a settled error")
        .center();
    dispatch_retry_click(cx, retry);
    let loading = studio_loader_labels(cx).expect("read the retry view");
    assert!(loading.contains("Loading activity…"));
    assert!(cx.debug_bounds("chart-loading").is_some());
    assert!(cx.debug_bounds("dashboard-retry-overview").is_none());

    let pending = dashboard_plot_layout(cx, "chart-loading").expect("measure the pending plot");
    assert!(
        pending.1 > px(0.),
        "Photo status follows the chart in compact mode"
    );
    let overview = empty_dashboard_overview(&home.path().join("fixture.sqlite3"))
        .expect("read a local zero-activity snapshot");
    dashboard.update(cx, |pane, cx| {
        assert!(pane.overview_task.is_some() && pane.overview_error.is_none());
        pane.overview_task = None;
        pane.state_task = None;
        pane.overview = Some(overview);
        cx.notify();
    });
    let settled = studio_loader_labels(cx).expect("read the settled empty view");
    assert!(!settled.contains("Loading activity…"));
    assert_eq!(
        dashboard_plot_layout(cx, "chart-settled-empty"),
        Some(pending)
    );
    assert!(!home.path().join("config.toml").exists());
    assert!(!home.path().join("state.sqlite3").exists());
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
fn assert_dashboard_refresh_feedback(cx: &mut gpui::VisualTestContext, reading: bool) {
    assert_eq!(
        cx.debug_bounds("dashboard-refresh-loading")
            .is_some_and(|bounds| bounds.size.width > px(0.) && bounds.size.height > px(0.)),
        reading,
        "show visible progress only for the real overview read"
    );
    if reading {
        assert_eq!(
            cx.update(Window::simulate_next_frame),
            0,
            "a retained overview with reduced motion must not request animation frames"
        );
    }
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[gpui::test]
fn dashboard_refresh_retains_metrics_until_changed_overview_settles(cx: &mut gpui::TestAppContext) {
    use w2g_core::config_profiles::AlbumEntry;
    use w2g_studio_core::preferences::{Language, Style};

    let clock = cx.executor();
    let (home, studio, dashboard, cx) =
        studio_loader_fixture(cx, gpui::size(px(960.), px(560.))).unwrap();
    let path = home.path().join("state.sqlite3");
    let db = w2g_db::SyncDatabase::open(&path).unwrap();
    let add_album = |n: usize| {
        db.albums
            .upsert_album_entry(
                None,
                AlbumEntry::new(format!("Fixture {n}"), vec![n.to_string()]),
            )
            .unwrap();
    };
    add_album(1);
    studio.update_in(cx, StudioRoot::on_window_shown);
    cx.run_until_parked();

    let refresh = gpui::Keystroke::parse(if cfg!(target_os = "macos") {
        "cmd-r"
    } else {
        "ctrl-r"
    })
    .unwrap();
    for (ix, (width, height, language)) in [(960., 560., Language::Vi), (1440., 900., Language::En)]
        .into_iter()
        .enumerate()
    {
        let count = ix + 1;
        cx.update(|window, app| {
            let mut style = Style::current(app);
            style.language = language;
            theme::update(app, style, window.appearance());
        });
        cx.simulate_resize(gpui::size(px(width), px(height)));
        cx.run_until_parked();
        let metric = |n| format!("{}: {n}.", language.translate("Albums"));
        let loading = language.translate("Loading activity…");
        let labels = studio_loader_labels(cx).unwrap();
        assert!(labels.contains(&metric(count)));
        let layout = |cx: &mut gpui::VisualTestContext| {
            [
                "dashboard-chart-3D",
                "chart-settled-empty",
                "dashboard-photo-status",
            ]
            .map(|selector| cx.debug_bounds(selector).expect(selector))
        };
        let settled_layout = layout(cx);

        // A status-only refresh may coalesce. Commit new data so the production
        // scheduler must dispatch a new overview read, and the final count proves it did.
        let version = w2g_db::db_version_token(&path);
        add_album(count + 1);
        assert_ne!(w2g_db::db_version_token(&path), version);
        cx.update(|window, app| window.dispatch_keystroke(refresh.clone(), app));
        let mut observed_read = false;
        for _ in 0..256 {
            let (reading, busy) = dashboard.read_with(cx, |pane, _| {
                (pane.overview_task.is_some(), pane.state_task.is_some())
            });
            let labels = studio_loader_labels(cx).unwrap();
            assert_eq!(layout(cx), settled_layout);
            assert!(cx.debug_bounds("chart-loading").is_none());
            assert!(cx.debug_bounds("photo-status-loading").is_none());
            assert_eq!(labels.contains(loading), reading);
            assert_dashboard_refresh_feedback(cx, reading);
            if !busy && !reading {
                assert!(
                    observed_read,
                    "the status request did not trigger an overview read"
                );
                assert!(labels.contains(&metric(count + 1)));
                break;
            }
            assert!(labels.contains(&metric(count)));
            if reading && !observed_read && width > 1000. {
                let target = cx
                    .debug_bounds("dashboard-chart-3D")
                    .expect("chart range control stays accessible");
                dispatch_retry_click(cx, target.center());
                assert_eq!(dashboard.read_with(cx, |pane, _| pane.range), DEFAULT_RANGE);
            }
            observed_read |= reading;
            assert!(clock.tick(), "the outstanding request must be runnable");
        }
        dashboard.read_with(cx, |pane, _| {
            assert!(observed_read && pane.state_task.is_none() && pane.overview_task.is_none());
            assert!(pane.overview_error.is_none());
        });
        assert!(
            studio_loader_labels(cx)
                .unwrap()
                .contains(&metric(count + 1))
        );
    }
    // An unchanged Ctrl+R refreshes Studio status only. It must not
    // advertise an overview read or flash the progress slot.
    cx.update(|window, app| window.dispatch_keystroke(refresh, app));
    assert!(dashboard.read_with(cx, |pane, _| {
        pane.state_task.is_some() && pane.overview_task.is_none()
    }));
    for _ in 0..256 {
        studio_loader_labels(cx).unwrap();
        assert!(cx.debug_bounds("dashboard-refresh-loading").is_none());
        let busy = dashboard.read_with(cx, |pane, _| {
            assert!(pane.overview_task.is_none());
            pane.state_task.is_some()
        });
        if !busy {
            break;
        }
        assert!(clock.tick());
    }
    assert!(dashboard.read_with(cx, |pane, _| pane.state_task.is_none()));
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
fn populated_chart_fixture(path: &std::path::Path) -> Arc<OverviewPayload> {
    let mut data = empty_dashboard_overview(path).expect("synthetic overview");
    let buckets = &mut Arc::make_mut(&mut data).series.uploads_per_day;
    *buckets = (1..=24)
        .map(|day| UploadBucket {
            day: format!("2026-01-{day:02}"),
            count: match day {
                23 => 8,
                24 => 3,
                _ => 0,
            },
            processed: if day >= 23 { 11 } else { 0 },
        })
        .collect();
    data
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
fn painted_upload_bars(
    cx: &mut gpui::VisualTestContext,
    plot: gpui::Bounds<gpui::Pixels>,
) -> Vec<gpui::Bounds<gpui::ScaledPixels>> {
    cx.update(|window, app| {
        window.refresh();
        window.draw(app).clear(app);
        let scale = window.scale_factor();
        let plot = plot.scale(scale);
        let color = app.theme().success;
        let mut bars = window
            .painted_quads()
            .iter()
            .filter(|quad| {
                quad.background.as_solid() == Some(color)
                    && quad.bounds.size.width > px(2.).scale(scale)
                    && quad.bounds.size.height > px(2.).scale(scale)
                    && quad.bounds.left() >= plot.left()
                    && quad.bounds.right() <= plot.right()
                    && quad.bounds.top() >= plot.top()
                    && quad.bounds.bottom() <= plot.bottom()
                    && quad.content_mask.bounds.contains(&quad.bounds.center())
            })
            .map(|quad| quad.bounds)
            .collect::<Vec<_>>();
        bars.sort_by(|a, b| a.origin.x.0.total_cmp(&b.origin.x.0));
        bars
    })
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
fn painted_upload_tick_positions(
    cx: &mut gpui::VisualTestContext,
    plot: gpui::Bounds<gpui::Pixels>,
) -> ([f32; 5], f32) {
    cx.update(|window, app| {
        window.refresh();
        window.draw(app).clear(app);
        let scale = window.scale_factor();
        let plot = plot.scale(scale);
        let tolerance = px(2.).scale(scale).0;
        let mut rows = window
            .painted_quads()
            .iter()
            .filter(|quad| {
                quad.background.as_solid() == Some(app.theme().chart_grid)
                    && quad.bounds.size.height <= px(2.).scale(scale)
                    && quad.bounds.size.width >= px(3.).scale(scale)
                    && quad.bounds.left() >= plot.left()
                    && quad.bounds.right() <= plot.right()
                    && quad.bounds.center().y.0 >= plot.top().0 - tolerance
                    && quad.bounds.center().y <= plot.bottom()
                    && quad.content_mask.bounds.contains(&quad.bounds.center())
            })
            .map(|quad| quad.bounds.center().y.0)
            .collect::<Vec<_>>();
        rows.sort_by(f32::total_cmp);
        rows.dedup();
        let [top, three, two, one]: [f32; 4] = rows
            .try_into()
            .expect("four painted grid rows above the x-axis baseline");
        let step = (one - top) / 3.;
        assert!((three - top - step).abs() <= tolerance);
        assert!((two - three - step).abs() <= tolerance);
        assert!((one - two - step).abs() <= tolerance);
        ([one + step, one, two, three, top], tolerance)
    })
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[gpui::test]
fn hydrated_dashboard_exposes_exact_status_counts_as_buttons(cx: &mut gpui::TestAppContext) {
    let (home, _studio, pane, cx) =
        studio_loader_fixture(cx, gpui::size(px(1440.), px(900.))).unwrap();
    let mut overview = empty_dashboard_overview(&home.path().join("fixture.sqlite3")).unwrap();
    let summary = &mut Arc::make_mut(&mut overview).summary;
    summary.photos_total = 2_000_000;
    summary.photos_by_status = [
        ("uploaded".to_owned(), 1_199_999),
        ("pending".to_owned(), 800_000),
        ("failed".to_owned(), 1),
    ]
    .into();
    pane.update(cx, |pane, cx| {
        pane.app = Some(hydrated_loader_app());
        pane.overview = Some(overview);
        cx.notify();
    });
    cx.run_until_parked();
    let tree = studio_loader_labels(cx).expect("hydrated Dashboard accessibility tree");
    let tree: serde_json::Value = serde_json::from_str(&tree).expect("parse rendered tree");
    let nodes = tree["nodes"].as_object().expect("Dashboard nodes");
    for expected in [
        "Uploaded: 1,199,999 (60.0%)",
        "Pending: 800,000 (40.0%)",
        "Failed: 1 (<0.1%)",
    ] {
        assert!(
            nodes.values().any(|node| {
                node["aria"]["role"] == "Button" && node["aria"]["label"] == expected
            }),
            "missing rendered status route: {expected}"
        );
    }
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[gpui::test]
fn dashboard_upload_bar_chart_aligns_painted_bars_with_ticks(cx: &mut gpui::TestAppContext) {
    let (home, _studio, pane, cx) =
        studio_loader_fixture(cx, gpui::size(px(1440.), px(900.))).unwrap();
    let mut overview = empty_dashboard_overview(&home.path().join("fixture.sqlite3")).unwrap();
    Arc::make_mut(&mut overview).series.uploads_per_day = (0..=4)
        .map(|count| UploadBucket {
            day: format!("2026-01-{:02}", count + 1),
            count,
            processed: count,
        })
        .collect();
    let mut app = hydrated_loader_app();
    app.album_count = 1;
    pane.update(cx, |pane, cx| {
        pane.app = Some(app);
        pane.overview = Some(overview);
        cx.notify();
    });
    cx.run_until_parked();
    let plot = cx
        .debug_bounds("dashboard-upload-plot")
        .expect("native Kit bar chart for counts 0 through 4");
    let (ticks, tolerance) = painted_upload_tick_positions(cx, plot);
    let labels = studio_loader_labels(cx).expect("read the chart without hover");
    for value in 0..=4 {
        assert!(labels.contains(&format!("2026-01-{:02} · Uploaded: {value}", value + 1)));
    }
    let bars = painted_upload_bars(cx, plot);
    assert_eq!(
        bars.len(),
        4,
        "zero bucket has no bar, 1..=4 paint four bars"
    );
    for (ix, bar) in bars.iter().enumerate() {
        let value = ix + 1;
        assert!(
            (bar.top().0 - ticks[value]).abs() <= tolerance,
            "bar for {value} must align with its value-axis grid line: top {:?}, tick {}",
            bar.top(),
            ticks[value]
        );
    }
    assert!(!home.path().join("state.sqlite3").exists());
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[gpui::test]
fn kit_dashboard_bar_chart_shows_uploaded_counts_and_retains_plot(cx: &mut gpui::TestAppContext) {
    let (home, _studio, pane, cx) =
        studio_loader_fixture(cx, gpui::size(px(1440.), px(900.))).unwrap();
    let overview = populated_chart_fixture(&home.path().join("fixture.sqlite3"));
    let mut app = hydrated_loader_app();
    app.album_count = 1;
    pane.update(cx, |pane, cx| {
        pane.app = Some(app);
        pane.overview = Some(Arc::clone(&overview));
        cx.notify();
    });
    cx.run_until_parked();
    let read_plot_label = |cx: &mut gpui::VisualTestContext| {
        studio_loader_labels(cx).expect("render Dashboard accessibility tree")
    };
    let plot = cx
        .debug_bounds("dashboard-upload-plot")
        .expect("native Kit bar chart");
    assert_eq!(plot.size.height, CHART_PLOT_HEIGHT);
    let labels = read_plot_label(cx);
    assert!(labels.contains("2026-01-22 · Uploaded: 0"));
    assert!(labels.contains("2026-01-23 · Uploaded: 8"));
    assert!(labels.contains("2026-01-24 · Uploaded: 3"));
    assert!(!labels.contains("Filtered:"));
    let bars = painted_upload_bars(cx, plot);
    assert_eq!(bars.len(), 2, "only non-zero upload slots paint bars");
    assert!(
        bars[0].size.height > bars[1].size.height,
        "8 uploaded bar must be taller than 3 uploaded bar"
    );

    // Queue a background read without polling it. The plot and cached
    // values must remain mounted throughout refresh.
    pane.update(cx, |pane, cx| pane.load_overview_for_test(true, cx));
    let labels = read_plot_label(cx);
    assert!(labels.contains("2026-01-23 · Uploaded: 8"));
    assert!(cx.debug_bounds("chart-loading").is_none());
    assert!(cx.debug_bounds("dashboard-refresh-loading").is_some());
    assert_eq!(cx.debug_bounds("dashboard-upload-plot"), Some(plot));
    pane.read_with(cx, |pane, _| {
        assert!(Arc::ptr_eq(pane.overview.as_ref().unwrap(), &overview));
        assert!(pane.overview_task.is_some());
        assert_eq!(pane.range, DEFAULT_RANGE);
    });
    // An empty upload window renders the settled empty state.
    let empty = empty_dashboard_overview(&home.path().join("fixture.sqlite3")).unwrap();
    pane.update(cx, |pane, cx| {
        pane.overview_task = None;
        pane.overview = Some(empty);
        cx.notify();
    });
    cx.run_until_parked();
    let labels = read_plot_label(cx);
    assert!(labels.contains("No activity in this range."));
    assert!(cx.debug_bounds("dashboard-upload-plot").is_none());
    assert_eq!(
        cx.debug_bounds("chart-settled-empty").unwrap().size.height,
        CHART_PLOT_HEIGHT
    );
    assert!(!home.path().join("config.toml").exists());
    assert!(!home.path().join("state.sqlite3").exists());
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[gpui::test]
fn dashboard_group_box_kpis_are_keyboard_routes(cx: &mut gpui::TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let runtime = DesktopRuntime::with_credential_store(
        home.path().to_path_buf(),
        home.path().join("config.toml"),
        home.path().join("state.sqlite3"),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    cx.update(gpui_component::init);
    let (pane, cx) = cx.add_window_view(|_, cx| DashboardPane::new(runtime, cx));
    cx.simulate_resize(gpui::size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    let routes = Rc::new(std::cell::RefCell::new(Vec::new()));
    let recorded = Rc::clone(&routes);
    let _subscription = cx.update(|_, app| {
        app.subscribe(&pane, move |_, route: &StudioRoute, _| {
            recorded.borrow_mut().push(route.clone());
        })
    });
    let mut app = hydrated_loader_app();
    app.album_count = 1;
    pane.update(cx, |pane, cx| {
        pane.overview = Some(populated_chart_fixture(
            &home.path().join("fixture.sqlite3"),
        ));
        pane.app = Some(app);
        cx.notify();
    });
    cx.run_until_parked();
    let expected = [
        StudioRoute::PhotosStatus("uploaded".into()),
        StudioRoute::PhotosStatus("pending".into()),
        StudioRoute::Workspace(Workspace::Issues),
        StudioRoute::Workspace(Workspace::Albums),
    ];
    cx.update(Window::blur);
    for (ix, route) in expected.into_iter().enumerate() {
        let selector = [
            "dashboard-metric-0",
            "dashboard-metric-1",
            "dashboard-metric-2",
            "dashboard-metric-3",
        ][ix];
        assert!(cx.debug_bounds(selector).is_some());
        cx.update(Window::focus_next);
        press_force_dialog_key(cx, "ctrl-enter").unwrap();
        assert!(
            routes.borrow().is_empty(),
            "modified activation must not route"
        );
        press_force_dialog_key(cx, if ix % 2 == 0 { "enter" } else { "space" }).unwrap();
        assert_eq!(routes.borrow_mut().pop(), Some(route));
        assert!(
            routes.borrow().is_empty(),
            "each keyboard activation routes exactly once"
        );
    }
    assert!(!home.path().join("config.toml").exists());
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[gpui::test]
fn kit_dashboard_chart_controls_keep_exact_range(cx: &mut gpui::TestAppContext) {
    use gpui::Modifiers;

    let home = tempfile::tempdir().expect("create an offline Studio home");
    let runtime = DesktopRuntime::with_credential_store(
        home.path().to_path_buf(),
        home.path().join("config.toml"),
        home.path().join("state.sqlite3"),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    cx.update(gpui_component::init);
    let (pane, cx) = cx.add_window_view(|_, cx| DashboardPane::new(runtime, cx));
    cx.simulate_resize(gpui::size(px(960.), px(560.)));
    cx.run_until_parked();
    let toggle = |cx: &mut gpui::VisualTestContext, selector| {
        let bounds = cx.debug_bounds(selector).expect("render the chart control");
        cx.simulate_click(bounds.center(), Modifiers::default());
        cx.run_until_parked();
    };
    assert_eq!(pane.read_with(cx, |pane, _| pane.range), DEFAULT_RANGE);
    toggle(cx, "dashboard-chart-6D");
    assert_eq!(pane.read_with(cx, |pane, _| pane.range), ("6D", 6, None),);
    // Begin from known focus: four KPI routes followed by the five
    // ranged buttons ending at 12D.
    cx.update(|window, app| {
        window.blur(app);
        for _ in 0..9 {
            window.focus_next(app);
        }
    });
    press_force_dialog_key(cx, "enter").unwrap();
    assert_eq!(pane.read_with(cx, |pane, _| pane.range), ("12D", 12, None),);
    assert!(!home.path().join("config.toml").exists());
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test", feature = "studio-demo"))]
#[gpui::test]
fn external_lock_keeps_the_toolbar_and_workspace_fixed(cx: &mut gpui::TestAppContext) {
    for viewport in [
        gpui::size(px(960.), px(560.)),
        gpui::size(px(1440.), px(900.)),
    ] {
        assert!(
            check_external_lock_layout(cx, viewport).is_some(),
            "mount Studio at {viewport:?}, toggle the lock status, and inspect Activity"
        );
    }
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test", feature = "studio-demo"))]
fn check_external_lock_layout(
    cx: &mut gpui::TestAppContext,
    viewport: gpui::Size<gpui::Pixels>,
) -> Option<()> {
    use w2g_db::demo::Scenario;
    use w2g_studio_core::preferences::{Language, Style};

    const REASON_VI: &str = "Thư viện đang bị tiến trình khác khóa";
    const PRIVATE: &str = "fixture-lock-holder";
    let home = tempfile::tempdir().ok()?;
    let runtime = DesktopRuntime::demo(home.path(), Scenario::Normal);
    cx.update(|app| {
        let mut style = Style::current(app);
        style.language = Language::Vi;
        style.size = 18;
        style.reduce_motion = true;
        app.set_global(style);
    });
    let (root, cx) =
        cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, false, window, cx));
    cx.simulate_resize(viewport);
    cx.simulate_accessibility_activation();
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root))?;
    let pane = studio.read_with(cx, |studio, _| studio.dashboard.clone());
    pane.update(cx, |pane, cx| {
        pane.app = Some(hydrated_loader_app());
        // Activity refresh is synthetic; even an unexpected Sync click
        // can only reach Demo's offline start boundary.
        pane.state_task = Some(cx.spawn(async |_, _| std::future::pending().await));
        cx.notify();
    });
    cx.run_until_parked();

    let focus = pane.read_with(cx, |pane, _| pane.refresh_focus.clone());
    cx.update(|window, cx| {
        assert_eq!(window.rem_size(), px(18.));
        assert!(focus.is_rendered(window));
        focus.focus(window, cx);
    });
    let before = locked_toolbar_bounds(cx);
    assert!(before.iter().all(Option::is_some));
    for locked in [true, false, true] {
        pane.update(cx, |pane, cx| {
            let app = pane.app.as_mut().expect("synthetic Dashboard state");
            app.external_lock_holder = locked.then(|| PRIVATE.to_owned());
            assert_eq!(can_start(app), !locked);
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(locked_toolbar_bounds(cx), before);
        cx.update(|window, _| assert!(focus.is_focused(window)));
        let tree = studio_loader_labels(cx)?;
        assert_eq!(tree.contains(REASON_VI), locked);
        assert!(!tree.contains(PRIVATE));
        if locked {
            assert_locked_sync_does_not_start(cx, &pane)?;
            cx.update(|window, _| assert!(focus.is_focused(window)));
        }
    }

    cx.simulate_keystrokes("ctrl-j");
    cx.run_until_parked();
    let activity = studio_loader_labels(cx)?;
    assert!(activity.contains(REASON_VI) && !activity.contains(PRIVATE));
    assert!(cx.debug_bounds("activity-job-status").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("activity-job-status").is_none());
    assert_eq!(locked_toolbar_bounds(cx), before);
    cx.update(|window, _| assert!(focus.is_focused(window)));
    assert!(!home.path().join("config.toml").exists());
    assert!(!home.path().join("state.sqlite3").exists());
    Some(())
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test", feature = "studio-demo"))]
fn locked_toolbar_bounds(
    cx: &mut gpui::VisualTestContext,
) -> [Option<gpui::Bounds<gpui::Pixels>>; 5] {
    [
        "studio-toolbar",
        "workspace-heading",
        "dashboard-workspace",
        ALL_ALBUMS_SYNC_LABEL,
        "open-activity",
    ]
    .map(|selector| cx.debug_bounds(selector))
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test", feature = "studio-demo"))]
fn assert_locked_sync_does_not_start(
    cx: &mut gpui::VisualTestContext,
    pane: &Entity<DashboardPane>,
) -> Option<()> {
    let button = cx.debug_bounds(ALL_ALBUMS_SYNC_LABEL)?;
    cx.simulate_click(button.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("studio-notice-sync").is_none());
    pane.update(cx, |pane, cx| {
        assert!(pane.action_task.is_none());
        pane.handle_start_sync_for_test(cx);
        assert!(
            pane.action_task.is_none(),
            "the action boundary also rejects the lock"
        );
    });
    Some(())
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test", feature = "studio-demo"))]
#[gpui::test]
fn demo_sync_button_reports_the_offline_boundary(cx: &mut gpui::TestAppContext) {
    use crate::root::StudioRoot;
    use w2g_db::demo::{Scenario, create};

    let home = tempfile::tempdir().unwrap();
    let runtime = DesktopRuntime::demo(home.path(), Scenario::Normal);
    create(runtime.db_path(), Scenario::Normal, jiff::Timestamp::now()).unwrap();
    let (root, cx) =
        cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime.clone(), true, window, cx));
    cx.simulate_resize(gpui::size(px(960.), px(560.)));
    cx.run_until_parked();
    cx.simulate_accessibility_activation();
    let bounds = |cx: &mut gpui::VisualTestContext| {
        ["studio-toolbar", "dashboard-workspace"].map(|name| cx.debug_bounds(name))
    };
    let before = bounds(cx);
    assert!(before.iter().all(Option::is_some));
    let sync = cx.debug_bounds(ALL_ALBUMS_SYNC_LABEL).unwrap();
    cx.simulate_click(sync.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert_eq!(
        bounds(cx),
        before,
        "notice must not reflow the toolbar or page"
    );
    assert!(cx.debug_bounds("studio-notice-sync").is_some());
    assert!(studio_loader_labels(cx).is_some_and(|tree| tree.contains("offline Studio demo")));

    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .unwrap();
    studio.read_with(cx, |studio, cx| {
        let pane = studio.dashboard.read(cx);
        assert_eq!(pane.overview.as_ref().unwrap().summary.photos_total, 500);
    });
    // A toast cannot intercept the Activity toolbar control or its modal.
    click_notice_test_control(cx, "open-activity");
    assert!(studio.read_with(cx, |studio, _| studio.activity_open));
    assert!(cx.debug_bounds("studio-notice-sync").is_none());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(bounds(cx), before);
    assert!(cx.debug_bounds("studio-notice-sync").is_some());

    click_notice_test_control(cx, "dismiss-studio-notice-sync");
    assert!(cx.debug_bounds("studio-notice-sync").is_none());
    assert_eq!(
        bounds(cx),
        before,
        "dismissal must not reflow the toolbar or page"
    );
    assert!(runtime.app_state_sync().active_job.is_none());
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test", feature = "studio-demo"))]
fn click_notice_test_control(cx: &mut gpui::VisualTestContext, selector: &'static str) {
    let bounds = cx.debug_bounds(selector);
    assert!(bounds.is_some(), "missing control {selector}");
    if let Some(bounds) = bounds {
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        cx.run_until_parked();
    }
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[gpui::test]
fn wide_dashboard_keeps_schedules_visible_with_large_counts(cx: &mut gpui::TestAppContext) {
    use crate::root::StudioRoot;
    use w2g_desktop::types::{LastJobOutcomeDto, LiveWatchState};

    let home = tempfile::tempdir().expect("isolated Studio");
    let runtime = DesktopRuntime::with_credential_store(
        home.path().to_path_buf(),
        home.path().join("config.toml"),
        home.path().join("state.sqlite3"),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let mut data = DashboardState::new(
        runtime.db_path().to_path_buf(),
        Arc::new(CdnClient::try_new().expect("construct offline client")),
    )
    .overview_blocking(3, None, false)
    .expect("empty library");
    let summary = &mut Arc::make_mut(&mut data).summary;
    summary.uploaded_bytes = 6_120_000_000_000;
    summary.photos_by_status = [
        ("uploaded", 1_624_105),
        ("no_face", 410_028),
        ("trashed", 344_204),
        ("duplicate", 201_154),
        ("gif", 104_003),
    ]
    .into_iter()
    .map(|(key, n)| (key.to_owned(), n))
    .collect();
    summary.photos_total = summary.photos_by_status.values().sum();
    let mut app = fixture_app();
    app.db_exists = true;
    app.live_watch.enabled = true;
    app.live_watch.state = LiveWatchState::Watching;
    app.live_watch.next_check_at = Some("2026-01-01 12:30:00".into());
    app.schedule.auto_sync_enabled = true;
    app.schedule.next_sync_at = Some("2026-01-01 13:00".into());
    app.schedule.auto_trash_enabled = true;
    app.schedule.next_trash_at = Some("2026-01-01 14:00".into());
    app.schedule.cleanup_scope = Some(w2g_desktop::types::CleanupScopeDto {
        configured_mode: w2g_desktop::types::ScheduledCleanup::SearchAndTrash,
        allowed_mode: Some(w2g_desktop::types::ScheduledCleanup::SearchAndTrash),
        ..w2g_desktop::types::CleanupScopeDto::default()
    });
    app.last_outcome = Some(LastJobOutcomeDto {
        id: 1,
        kind: JobKind::Sync,
        ok: true,
        interrupted: false,
        details: None,
        scope: None,
        started_at: String::new(),
        finished_at: String::new(),
        local_summary: None,
        summary: "12 uploaded, 0 failed".into(),
        error: None,
    });

    let (root, cx) =
        cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, false, window, cx));
    cx.simulate_resize(gpui::size(px(1600.), px(900.)));
    cx.simulate_accessibility_activation();
    let dashboard = root.read_with(cx, |root, cx| {
        StudioRoot::entity(root)
            .expect("mounted Studio")
            .read(cx)
            .dashboard
            .clone()
    });
    dashboard.update(cx, |pane, cx| {
        pane.overview = Some(data);
        pane.app = Some(app.clone());
        cx.notify();
    });
    let tree = activity_tree(cx).expect("dashboard tree");
    assert!(tree.contains("1,624,105") && tree.contains("6.12 TB"));
    assert!(
        cx.debug_bounds("dashboard-schedules").is_none(),
        "schedules live in the Activity sheet rather than the Dashboard footer"
    );
    // Opening Activity reveals the live schedules without leaving Dashboard.
    cx.simulate_keystrokes("ctrl-j");
    cx.run_until_parked();
    dashboard.update(cx, |pane, cx| {
        pane.app = Some(app);
        cx.notify();
    });
    let tree = activity_tree(cx).expect("activity sheet tree");
    assert!(tree.contains("2026-01-01 13:00") && tree.contains("2026-01-01 14:00"));
    assert!(cx.debug_bounds("dashboard-watch-next").is_some());
    assert!(cx.debug_bounds("dashboard-sync-status").is_some());
    assert!(cx.debug_bounds("dashboard-cleanup-status").is_some());
}
