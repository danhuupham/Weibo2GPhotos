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
        let color = app.theme().blue;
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
fn dashboard_distinguishes_library_range_failure_and_filtered_counts(
    cx: &mut gpui::TestAppContext,
) {
    use w2g_studio_core::preferences::{Language, Style};

    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    let (home, _studio, pane, cx) =
        studio_loader_fixture(cx, gpui::size(px(1440.), px(900.))).unwrap();
    let mut overview = populated_chart_fixture(&home.path().join("fixture.sqlite3"));
    let summary = &mut Arc::make_mut(&mut overview).summary;
    summary.photos_by_status = [
        ("uploaded", 366),
        ("pending", 26),
        ("failed", 13),
        ("no_face", 15),
        ("multi_face", 15),
        ("invalid_ratio", 15),
        ("gif", 15),
        ("duplicate", 20),
        ("trashed", 15),
    ]
    .map(|(status, count)| (status.to_owned(), count))
    .into();
    summary.photos_total = 500;
    // Caption counts must not masquerade as photo failures.
    summary.captions.applied = 326;
    summary.captions.missing = 20;
    summary.captions.failed = 20;
    pane.update(cx, |pane, cx| {
        pane.app = Some(hydrated_loader_app());
        pane.overview = Some(Arc::clone(&overview));
        cx.notify();
    });

    for language in [Language::En, Language::Vi] {
        cx.update(|window, app| {
            let mut style = Style::current(app);
            style.language = language;
            theme::update(app, style, window.appearance());
        });
        cx.run_until_parked();
        let uploaded = format!("{}: 366.", language.translate("Uploaded total"));
        let failed = format!("{}: 13.", language.translate("Failed photos"));
        let filtered = language
            .translate("Filtered photos: {}")
            .replace("{}", "80");
        let range = format!("{}: 11", language.translate("Uploaded in this range"));
        let tree: serde_json::Value =
            serde_json::from_str(&studio_loader_labels(cx).unwrap()).unwrap();
        let nodes = tree["nodes"].as_object().unwrap();
        let label = |role: &str, prefix: &str| -> String {
            nodes
                .values()
                .find_map(|node| {
                    let aria = &node["aria"];
                    let text = aria["label"].as_str()?;
                    (aria["role"] == role && text.starts_with(prefix)).then(|| text.to_owned())
                })
                .expect(prefix)
        };
        label("Button", &uploaded);
        assert_eq!(label("Button", &failed), format!("{failed} {filtered}"));
        assert_eq!(label("Group", &range), range);
        let (short, long) = match language {
            Language::Vi => ("12 giờ · 30 phút mỗi cột", "72 ngày · 72 giờ mỗi cột"),
            _ => ("12 hours · 30 min per bar", "72 days · 72 h per bar"),
        };
        for (key, description) in [("12H", short), ("72D", long)] {
            assert!(
                nodes.values().any(|node| {
                    let aria = &node["aria"];
                    aria["label"] == key && aria["description"] == description
                }),
                "missing chart duration for {key}: {description}"
            );
        }
        let summary = cx.debug_bounds("dashboard-metric-0").unwrap();
        let annotation = cx.debug_bounds("dashboard-range-total").unwrap();
        let plot = cx.debug_bounds("dashboard-upload-plot").unwrap();
        assert!(summary.bottom() < annotation.top() && annotation.bottom() < plot.top());
        assert!(annotation.size.height < summary.size.height / 2.);
        assert!(plot.size.height <= CHART_PLOT_HEIGHT);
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
    assert!(labels.contains("Uploaded in this range: 11"));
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
    assert!(labels.contains("Uploaded in this range: 0"));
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
fn dashboard_plot_fits_beside_status_at_each_preset(cx: &mut gpui::TestAppContext) {
    use w2g_studio_core::preferences::{Language, Style};

    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    let (home, _studio, pane, cx) =
        studio_loader_fixture(cx, gpui::size(px(960.), px(560.))).unwrap();
    pane.update(cx, |pane, cx| {
        pane.app = Some(hydrated_loader_app());
        let mut overview = populated_chart_fixture(&home.path().join("fixture.sqlite3"));
        let summary = &mut Arc::make_mut(&mut overview).summary;
        summary.photos_total = 12345;
        summary.photos_by_status.insert("no_face".into(), 12345);
        pane.overview = Some(overview);
        cx.notify();
    });
    for (width, height, size) in [
        (960., 560., 14),
        (960., 560., 16),
        (960., 560., 18),
        (1280., 720., 16),
        (1600., 900., 14),
        (1920., 1080., 18),
    ] {
        for language in [Language::En, Language::Vi] {
            for scheme in [theme::Preference::Light, theme::Preference::Dark] {
                cx.update(|window, app| {
                    let mut style = Style::current(app);
                    style.language = language;
                    style.size = size;
                    style.color_scheme = scheme;
                    theme::update(app, style, window.appearance());
                    app.refresh_windows();
                });
                cx.simulate_resize(gpui::size(px(width), px(height)));
                cx.run_until_parked();
                let plot = cx.debug_bounds("dashboard-upload-plot").unwrap();
                let status = cx.debug_bounds("dashboard-photo-status").unwrap();
                let activity = cx.debug_bounds("dashboard-upload-activity").unwrap();
                assert_eq!(activity.top(), status.top());
                assert_eq!(
                    activity.bottom(),
                    status.bottom(),
                    "{width}x{height}, {language:?}, {size}px"
                );
                let ranges = [
                    "dashboard-chart-12H",
                    "dashboard-chart-24H",
                    "dashboard-chart-3D",
                    "dashboard-chart-6D",
                    "dashboard-chart-12D",
                    "dashboard-chart-24D",
                    "dashboard-chart-72D",
                ]
                .map(|selector| cx.debug_bounds(selector).expect(selector));
                assert!(
                    ranges.windows(2).all(|pair| {
                        pair[0].size == pair[1].size
                            && pair[0].top() == pair[1].top()
                            && pair[0].right() < pair[1].left()
                    }),
                    "{width}x{height}, {language:?}: {ranges:?}"
                );
                assert!(ranges[0].left() > activity.left() && ranges[6].right() < activity.right());
                let summary = cx.debug_bounds("dashboard-metric-0").unwrap();
                let annotation = cx.debug_bounds("dashboard-range-total").unwrap();
                assert!(summary.bottom() < annotation.top() && summary.bottom() < status.top());
                assert!(annotation.bottom() < plot.top());
                assert!(annotation.size.height <= px(f32::from(size) * 1.5));
                assert!(plot.right() < status.left() && status.right() <= px(width));
                let ring = cx.debug_bounds("photo-status-ring").unwrap();
                let first = cx.debug_bounds("photo-status-no_face").unwrap();
                assert_eq!(status.intersect(&ring), ring);
                assert!(ring.bottom() < first.top());
                assert!(ring.size.width.min(ring.size.height) >= px(f32::from(size) * 3.));
                let long = cx.debug_bounds("photo-status-share-no_face").unwrap();
                let short = cx.debug_bounds("photo-status-share-pending").unwrap();
                assert_eq!(long.left(), short.left());
                assert!(long.right() <= status.right());
                let footer = cx.debug_bounds("studio-status-bar").unwrap();
                assert!(
                    plot.size.height > px(0.)
                        && plot.size.height <= CHART_PLOT_HEIGHT
                        && plot.bottom() <= footer.top(),
                    "{plot:?} at {width}x{height}, {language:?}, {scheme:?}, {size}px"
                );
            }
        }
    }
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[gpui::test]
fn dashboard_keeps_all_nine_status_routes_above_the_footer(cx: &mut gpui::TestAppContext) {
    use w2g_studio_core::preferences::{Language, Style};

    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    let (home, _studio, pane, cx) =
        studio_loader_fixture(cx, gpui::size(px(960.), px(560.))).unwrap();
    let mut overview = populated_chart_fixture(&home.path().join("fixture.sqlite3"));
    let summary = &mut Arc::make_mut(&mut overview).summary;
    summary.photos_by_status = [
        ("uploaded", 627),
        ("pending", 48),
        ("failed", 24),
        ("duplicate", 36),
        ("gif", 33),
        ("invalid_ratio", 33),
        ("multi_face", 33),
        ("no_face", 33),
        ("trashed", 33),
    ]
    .map(|(status, count)| (status.to_owned(), count))
    .into();
    summary.photos_total = 900;
    summary.backlog.rate_per_day = 1_977.9;
    summary.backlog.eta_days = Some(1.4);
    pane.update(cx, |pane, cx| {
        pane.app = Some(hydrated_loader_app());
        pane.overview = Some(overview);
        cx.notify();
    });
    for (width, height, size, language) in [
        (960., 560., 16, Language::En),
        (960., 560., 18, Language::Vi),
        (1600., 900., 16, Language::En),
    ] {
        cx.update(|window, app| {
            let mut style = Style::current(app);
            style.language = language;
            style.size = size;
            theme::update(app, style, window.appearance());
        });
        cx.simulate_resize(gpui::size(px(width), px(height)));
        cx.run_until_parked();
        let tree = studio_loader_labels(cx).unwrap();
        assert!(tree.contains("1,977.9"));
        let activity = cx.debug_bounds("dashboard-upload-activity").unwrap();
        let status = cx.debug_bounds("dashboard-photo-status").unwrap();
        let footer = cx.debug_bounds("studio-status-bar").unwrap();
        let plot = cx.debug_bounds("dashboard-upload-plot").unwrap();
        assert_eq!(activity.top(), status.top());
        assert_eq!(activity.bottom(), status.bottom());
        assert!(
            status.bottom() <= footer.top(),
            "{status:?} overlaps {footer:?} at {width}x{height}, {size}px"
        );
        assert_eq!(activity.intersect(&plot), plot);
        if height == 900. {
            assert_eq!(plot.size.height, px(460.));
        }
        for selector in [
            "photo-status-uploaded",
            "photo-status-pending",
            "photo-status-failed",
            "photo-status-duplicate",
            "photo-status-gif",
            "photo-status-invalid_ratio",
            "photo-status-multi_face",
            "photo-status-no_face",
            "photo-status-trashed",
        ] {
            let row = cx.debug_bounds(selector).expect(selector);
            assert!(
                row.size.height >= px(f32::from(size) * 1.5),
                "{selector}: {row:?}"
            );
            assert_eq!(
                status.intersect(&row),
                row,
                "{selector} at {width}x{height}, {size}px"
            );
        }
    }
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[gpui::test]
fn dashboard_status_ring_fills_spare_space_and_links_hover_to_routes(
    cx: &mut gpui::TestAppContext,
) {
    let (home, _studio, pane, cx) =
        studio_loader_fixture(cx, gpui::size(px(1600.), px(900.))).unwrap();
    let mut overview = populated_chart_fixture(&home.path().join("fixture.sqlite3"));
    let summary = &mut Arc::make_mut(&mut overview).summary;
    summary.photos_total = 2_000_000;
    summary.photos_by_status = [
        ("uploaded", 1_200_000),
        ("no_face", 300_000),
        ("trashed", 250_000),
        ("duplicate", 150_000),
        ("gif", 100_000),
    ]
    .map(|(key, count)| (key.to_owned(), count))
    .into();
    pane.update(cx, |pane, cx| {
        pane.app = Some(hydrated_loader_app());
        pane.overview = Some(overview);
        cx.notify();
    });
    cx.run_until_parked();
    let slot = cx.debug_bounds("photo-status-ring").unwrap();
    let uploaded = cx.debug_bounds("photo-status-uploaded").unwrap();
    let trashed = cx.debug_bounds("photo-status-trashed").unwrap();
    let last = cx.debug_bounds("photo-status-failed").unwrap();
    let panel = cx.debug_bounds("dashboard-photo-status").unwrap();
    let title = cx.debug_bounds("photo-status-heading").unwrap();
    let ranges = cx.debug_bounds("dashboard-chart-3D").unwrap();
    assert!((title.center().y - ranges.center().y).abs() < px(4.));
    let side = slot.size.width.min(slot.size.height);
    let radius = side * 0.4; // Kit's default outer radius for a square plot.
    assert!(
        radius >= px(70.),
        "ring should use spare panel space: {slot:?}"
    );
    assert!(slot.bottom() < uploaded.top());
    assert!(last.bottom() <= panel.bottom() && panel.bottom() - last.bottom() < last.size.height);
    let mut hover = |position, expected: Option<gpui::Bounds<gpui::Pixels>>| {
        cx.simulate_mouse_move(position, None, gpui::Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, app| {
            window.draw(app).clear(app);
            let quads = window.painted_quads();
            for row in [uploaded, trashed] {
                let highlighted = quads.iter().any(|quad| {
                    quad.bounds == row.scale(window.scale_factor())
                        && quad.background.as_solid() == Some(theme::card_hover_surface(app))
                });
                assert_eq!(highlighted, expected == Some(row), "{position:?}: {row:?}");
            }
        });
        assert_eq!(cx.debug_bounds("photo-status-ring"), Some(slot));
        assert_eq!(cx.debug_bounds("photo-status-uploaded"), Some(uploaded));
    };
    let center = slot.center();
    // A 70px offset falls beyond the old fixed donut, but on the enlarged ring.
    hover(center + gpui::point(px(70.), px(0.)), Some(uploaded));
    hover(center, None);
    hover(
        center + gpui::point(-radius * 0.8, -radius * 0.3),
        Some(trashed),
    );
    hover(slot.origin, None);
    hover(uploaded.center(), Some(uploaded));
    hover(last.center(), None);

    let routes = Rc::new(std::cell::RefCell::new(Vec::new()));
    let recorded = Rc::clone(&routes);
    let _subscription = cx.update(|_, app| {
        app.subscribe(&pane, move |_, route: &StudioRoute, _| {
            recorded.borrow_mut().push(route.clone());
        })
    });
    cx.simulate_click(trashed.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        *routes.borrow(),
        [StudioRoute::PhotosStatus("trashed".into())]
    );
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[gpui::test]
fn dashboard_metrics_are_keyboard_routes(cx: &mut gpui::TestAppContext) {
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
    let selected = |cx: &mut gpui::VisualTestContext, selector| {
        let bounds = cx.debug_bounds(selector).unwrap();
        cx.update(|window, app| {
            window.draw(app).clear(app);
            let bounds = bounds.scale(window.scale_factor());
            let tint = app.theme().primary;
            window
                .painted_quads()
                .iter()
                .any(|quad| quad.bounds == bounds && quad.background.as_solid() == Some(tint))
        })
    };
    assert_eq!(pane.read_with(cx, |pane, _| pane.range), DEFAULT_RANGE);
    assert!(selected(cx, "dashboard-chart-3D"));
    toggle(cx, "dashboard-chart-6D");
    assert!(!selected(cx, "dashboard-chart-3D"));
    assert!(selected(cx, "dashboard-chart-6D"));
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
    assert!(!selected(cx, "dashboard-chart-6D"));
    assert!(selected(cx, "dashboard-chart-12D"));
    // The outer end of the grouped control retains Kit's standard radius,
    // while the inner connecting edge remains square.
    toggle(cx, "dashboard-chart-12H");
    assert_eq!(
        pane.read_with(cx, |pane, _| pane.range),
        ("12H", 1, Some(12))
    );
    let first = cx.debug_bounds("dashboard-chart-12H").unwrap();
    cx.update(|window, app| {
        window.draw(app).clear(app);
        let scale = window.scale_factor();
        let bounds = first.scale(scale);
        let radius = app.theme().radius.scale(scale).0;
        assert!(
            window.painted_quads().iter().any(|quad| {
                quad.bounds == bounds
                    && quad.background.as_solid() == Some(app.theme().primary)
                    && (quad.corner_radii.top_left.0 - radius).abs() < 0.5
                    && (quad.corner_radii.bottom_left.0 - radius).abs() < 0.5
                    && quad.corner_radii.top_right.0 == 0.
                    && quad.corner_radii.bottom_right.0 == 0.
            }),
            "range group must use Kit's standard end-corner radius"
        );
    });
    assert!(!home.path().join("config.toml").exists());
}
