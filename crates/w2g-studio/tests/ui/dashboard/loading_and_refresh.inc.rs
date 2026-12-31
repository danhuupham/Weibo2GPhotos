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
    assert!(tree.contains("Uploaded total. Checking Studio status…"));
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
    assert!(!failed.contains("Uploaded total. Checking Studio status…"));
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
#[gpui::test]
fn dashboard_pending_tracks_committed_photos_before_sync_finishes(cx: &mut gpui::TestAppContext) {
    use std::time::Duration;

    let clock = cx.executor();
    let (home, studio, dashboard, cx) =
        studio_loader_fixture(cx, gpui::size(px(1280.), px(720.))).unwrap();
    let path = home.path().join("state.sqlite3");
    w2g_db::SyncDatabase::open(&path).unwrap().close();
    let writer = rusqlite::Connection::open(&path).unwrap();
    studio.update_in(cx, StudioRoot::on_window_shown);
    cx.run_until_parked();
    assert!(studio_loader_labels(cx).unwrap().contains("Pending: 0."));

    let mut active = hydrated_loader_app();
    active.active_job = Some(ActiveJobDto {
        id: 9,
        run_id: None,
        kind: JobKind::Sync,
        scope: None,
        started_at: String::new(),
        stop_requested: false,
        dry_run: false,
        progress: JobProgressDto::default(),
    });
    let snapshot = |app: &AppStateDto, cx: &mut gpui::VisualTestContext| {
        let mut app = app.clone();
        app.db_version = w2g_db::db_version_token(&path);
        dashboard.update(cx, |pane, cx| pane.apply_snapshot_for_test(app, cx));
        // Drain ready tasks without advancing the fake clock to the timer.
        while clock.tick() {}
    };
    writer
        .execute_batch(
            "INSERT INTO posts(uid,post_id,status) VALUES('100','p','pending');
         INSERT INTO photos(uid,pid,post_id,status,attempts) VALUES
             ('100','1','p','pending',0), ('100','2','p','pending',2),
             ('100','3','p','uploaded',1), ('100','4','p','failed',3);",
        )
        .unwrap();
    snapshot(&active, cx);
    clock.advance_clock(Duration::from_secs(10));
    writer
        .execute_batch(
            "INSERT INTO photos(uid,pid,post_id,status) VALUES('100','5','p','pending');",
        )
        .unwrap();
    for _ in 0..4 {
        snapshot(&active, cx);
        assert!(studio_loader_labels(cx).unwrap().contains("Pending: 0."));
    }
    // A burst of notifications did not trigger (or indefinitely postpone) a scan.
    clock.advance_clock(Duration::from_secs(5));
    while clock.tick() {}
    let labels = studio_loader_labels(cx).unwrap();
    for label in [
        "Pending: 3.",
        "1 retrying",
        "Uploaded total: 1.",
        "Failed photos: 1.",
    ] {
        assert!(labels.contains(label), "missing {label}");
    }
    assert!(dashboard.read_with(cx, |pane, _| {
        pane.app.as_ref().unwrap().active_job.is_some()
    }));

    writer
        .execute_batch("UPDATE photos SET status='uploaded' WHERE status='pending'")
        .unwrap();
    snapshot(&active, cx);
    let mut idle = active;
    idle.active_job = None;
    snapshot(&idle, cx);
    let labels = studio_loader_labels(cx).unwrap();
    assert!(labels.contains("Pending: 0.") && labels.contains("Uploaded total: 4."));
}
