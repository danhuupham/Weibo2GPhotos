#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[gpui::test]
fn tiny_status_bar_fits_and_opens_accounts(cx: &mut gpui::TestAppContext) {
    use w2g_studio_core::locale::lock_component_locale_for_test;
    use w2g_studio_core::preferences::{FontCatalog, Language, Style};

    const MONO: &str = "Space Mono";
    let _locale = lock_component_locale_for_test();
    let (home, _studio, pane, cx) =
        studio_loader_fixture(cx, gpui::size(px(640.), px(480.))).unwrap();
    cx.update(|window, app| {
        let mut style = Style::current(app);
        style.language = Language::Vi;
        style.size = 18;
        style.font = FontCatalog::get(app)
            .choices()
            .find(|font| font.family() == MONO)
            .unwrap();
        theme::update(app, style, window.appearance());
        app.refresh_windows();
    });
    let mut overview = empty_dashboard_overview(&home.path().join("fixture.sqlite3")).unwrap();
    Arc::make_mut(&mut overview).db_size_bytes = Some(2_000_000);
    for (weibo, google) in [
        (ConnectionStatus::Configured, ConnectionStatus::Configured),
        (
            ConnectionStatus::InvalidCookie,
            ConnectionStatus::LoginRequired,
        ),
    ] {
        pane.update(cx, |pane, cx| {
            let mut app = hydrated_loader_app();
            app.auth.weibo_status = weibo;
            app.auth.gp_auth_status = google;
            pane.app = Some(app);
            pane.overview = Some(overview.clone());
            cx.notify();
        });
        cx.run_until_parked();
        cx.update(|window, app| {
            assert_eq!(window.rem_size(), px(18.));
            assert_eq!(app.theme().font_family, MONO);
        });
        let tree = studio_loader_labels(cx).unwrap();
        assert!(
            tree.contains(&format!("v{}", w2g_desktop::updates::CURRENT_VERSION)),
            "The status bar must display the application version, not a leaf crate version"
        );
        let accounts = Language::Vi.translate("Credential status on this device");
        let summary = format!(
            "Weibo: {} · Google Photos: {}",
            Language::Vi.translate(weibo.label()),
            Language::Vi.translate(google.label()),
        );
        assert!(tree.contains(&format!("{accounts}: {summary}")));
        // Kit exposes the tooltip as the named button's accessibility description.
        assert!(tree.contains(&format!("{accounts}\\n{summary}")));
        let bar = cx.debug_bounds("studio-status-bar").unwrap();
        let details = cx.debug_bounds("studio-status-details").unwrap();
        let button = cx.debug_bounds("studio-accounts").unwrap();
        let services = cx.debug_bounds("studio-status-services").unwrap();
        assert!(bar.right() <= px(640.) && bar.bottom() <= px(480.));
        assert_eq!(bar.intersect(&details), details);
        assert_eq!(bar.intersect(&button), button);
        assert!(details.size.width > px(0.) && details.right() < button.left());
        assert!(services.size.width > px(0.));
        assert_eq!(button.intersect(&services), services);
    }
    let accounts = cx.debug_bounds("studio-accounts").unwrap();
    cx.simulate_click(accounts.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("settings-connections-content").is_some());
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
    assert_eq!(
        cx.debug_bounds("open-activity")?.size.height,
        cx.debug_bounds(ALL_ALBUMS_SYNC_LABEL)?.size.height
    );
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
    use w2g_db::demo::{Scenario, create};
    use w2g_studio::StudioRoot;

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
    let viewport = cx.debug_bounds("studio-notice-viewport").unwrap();
    let toolbar = cx.debug_bounds("studio-toolbar").unwrap();
    assert!(
        viewport.top() >= toolbar.bottom(),
        "the clip must prevent the entering receipt from intercepting toolbar input"
    );
    click_notice_test_control(cx, "open-activity");
    assert!(studio.read_with(cx, |studio, _| studio.activity_open));
    assert!(cx.debug_bounds("studio-notice-sync").is_none());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(bounds(cx), before);
    assert!(cx.debug_bounds("studio-notice-sync").is_some());

    crate::advance_motion(cx, 450);
    let toast = cx.debug_bounds("studio-notice-sync").unwrap();
    let gap = toast.top() - cx.debug_bounds("studio-toolbar").unwrap().bottom();
    assert!(
        (gpui::px(12.)..=gpui::px(18.)).contains(&gap),
        "settled top-right gap: {gap:?}"
    );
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
#[gpui::test]
fn entering_and_leaving_sync_receipt_never_covers_wrapped_toolbar(cx: &mut gpui::TestAppContext) {
    use w2g_studio_core::{
        locale::lock_component_locale_for_test,
        notices::{NoticeEvent, NoticeLevel, NoticeSource},
        preferences::{FontCatalog, Language, Style},
    };

    let _locale = lock_component_locale_for_test();
    let (_home, studio, pane, cx) =
        studio_loader_fixture(cx, gpui::size(px(640.), px(480.))).unwrap();
    cx.update(|window, app| {
        let mut style = Style::current(app);
        style.language = Language::Vi;
        style.size = 18;
        style.reduce_motion = false;
        style.font = FontCatalog::get(app)
            .choices()
            .find(|font| font.family() == "Space Mono")
            .unwrap();
        theme::update(app, style, window.appearance());
        app.refresh_windows();
    });
    pane.update(cx, |pane, cx| {
        pane.app = Some(hydrated_loader_app());
        cx.notify();
        cx.emit(NoticeEvent::Show(
            NoticeSource::Sync,
            NoticeLevel::Success,
            "Synthetic receipt".into(),
        ));
    });
    cx.run_until_parked();
    let toolbar = cx.debug_bounds("studio-toolbar").unwrap();
    assert!(
        toolbar.size.height > px(72.),
        "must exercise wrapped toolbar: {toolbar:?}"
    );
    let controls = ["open-activity", ALL_ALBUMS_SYNC_LABEL].map(|id| cx.debug_bounds(id).unwrap());
    let clear = |cx: &mut gpui::VisualTestContext, entering: bool| {
        if let Some(receipt) = cx.debug_bounds("studio-notice-sync") {
            let viewport = cx.debug_bounds("studio-notice-viewport").unwrap();
            assert!(viewport.top() >= toolbar.bottom());
            // The Kit slide intentionally starts outside the pane. Inspect the
            // painted surface's actual GPUI mask, not its raw animation box.
            cx.update(|window, _| {
                let scale = window.scale_factor();
                let card = receipt.scale(scale);
                let surface = window.painted_quads().into_iter().find(|quad| {
                    let near = |delta: gpui::ScaledPixels| delta.0.abs() <= 3. * scale;
                    near(quad.bounds.left() - card.left())
                        && near(quad.bounds.right() - card.right())
                        && near(quad.bounds.top() - card.top())
                        && near(quad.bounds.bottom() - card.bottom())
                });
                if let Some(quad) = surface {
                    let visible = quad.bounds.intersect(&quad.content_mask.bounds);
                    assert!(visible.is_empty() || visible.top() >= toolbar.bottom().scale(scale));
                    assert!(
                        controls
                            .iter()
                            .all(|control| !visible.intersects(&control.scale(scale)))
                    );
                } else {
                    assert!(
                        !viewport.intersects(&receipt),
                        "visible notification must have a painted surface: {receipt:?}"
                    );
                }
            });
        } else {
            assert!(!entering, "receipt must be mounted during entry");
        }
    };
    for ms in [0, 80, 200, 180] {
        crate::advance_motion(cx, ms);
        clear(cx, true);
    }
    click_notice_test_control(cx, "dismiss-studio-notice-sync");
    for ms in [0, 60, 100] {
        crate::advance_motion(cx, ms);
        clear(cx, false);
    }
    click_notice_test_control(cx, "open-activity");
    assert!(studio.read_with(cx, |studio, _| studio.activity_open));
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
    use w2g_desktop::types::{LastJobOutcomeDto, LiveWatchState};
    use w2g_studio::StudioRoot;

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
    let body = cx.debug_bounds("studio-activity-scroll").unwrap();
    let status = cx.debug_bounds("activity-job-status").unwrap();
    let last = cx.debug_bounds("activity-last-job").unwrap();
    let schedule = cx.debug_bounds("dashboard-schedules").unwrap();
    assert!(body.size.width < px(600.));
    assert!(status.bottom() <= last.top() && last.bottom() <= schedule.top());
    assert_eq!(status.left(), schedule.left());
    assert!(!tree.contains("Studio activity"));
    assert!(tree.contains("2026-01-01 13:00") && tree.contains("2026-01-01 14:00"));
    assert!(cx.debug_bounds("dashboard-watch-next").is_some());
    assert!(cx.debug_bounds("dashboard-sync-status").is_some());
    assert!(cx.debug_bounds("dashboard-cleanup-status").is_some());
}
