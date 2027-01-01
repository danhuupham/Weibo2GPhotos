use super::controls::{can_force, can_start, stop_request};
use super::metrics::{backlog_eta, daily_rate, storage_size, upload_tick_count};
use super::*;
use w2g_desktop::types::{ActiveJobDto, JobKind};
use w2g_desktop::types::{AuthStatusDto, JobProgressDto, LiveWatchStatusDto, ScheduleDto};
use w2g_studio_core::input::number;

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
fn fixture_overview(home: &std::path::Path) -> OverviewPayload {
    use w2g_db::{ReadOnlyDb, SyncDatabase};

    let path = home.join("fixture.sqlite3");
    SyncDatabase::open(&path).unwrap().close();
    let db = ReadOnlyDb::open(&path).unwrap();
    OverviewPayload {
        summary: db.query_overview_summary().unwrap(),
        series: db
            .query_upload_series(DEFAULT_RANGE.1, DEFAULT_RANGE.2)
            .unwrap(),
        db_path: String::new(),
        db_size_bytes: None,
    }
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[gpui::test]
fn photo_status_legend_matches_every_ring_tooltip_in_both_modes(cx: &mut gpui::TestAppContext) {
    use crate::ui_tests::{runtime, tick};
    use gpui::{Modifiers, VisualTestContext, point, size};
    use gpui_component::ActiveTheme as _;
    use w2g_studio_core::{
        locale,
        preferences::{Language, Style},
        route::PHOTO_STATUSES,
        theme,
    };

    let _locale = locale::lock_component_locale_for_test();
    let home = tempfile::tempdir().unwrap();
    let mut overview = fixture_overview(home.path());
    // Equal counts retain the BTreeMap's alphabetical order. The test API
    // takes a static selector; keep the existing route buttons as the targets.
    let statuses = [
        ("duplicate", "photo-status-duplicate"),
        ("failed", "photo-status-failed"),
        ("gif", "photo-status-gif"),
        ("invalid_ratio", "photo-status-invalid_ratio"),
        ("multi_face", "photo-status-multi_face"),
        ("no_face", "photo-status-no_face"),
        ("pending", "photo-status-pending"),
        ("trashed", "photo-status-trashed"),
        ("uploaded", "photo-status-uploaded"),
    ];
    assert_eq!(statuses.len(), PHOTO_STATUSES.len() - 1);
    assert!(
        PHOTO_STATUSES[1..]
            .iter()
            .all(|(key, _)| statuses.iter().any(|(status, _)| status == key))
    );
    overview.summary.photos_by_status =
        statuses.iter().map(|(key, _)| ((*key).into(), 1)).collect();
    overview.summary.photos_total = 9;
    cx.update(theme::init_kit);
    let (_, cx) = cx.add_window_view(|window, cx| {
        let mut style = Style::current(cx);
        style.language = Language::En;
        style.reduce_motion = true;
        theme::update(cx, style, window.appearance());
        let mut pane = DashboardPane::new(runtime(home.path()), cx);
        pane.hydrate(Arc::new(overview));
        pane
    });
    cx.simulate_resize(size(px(1600.), px(900.)));
    cx.simulate_accessibility_activation();

    for scheme in [theme::Preference::Light, theme::Preference::Dark] {
        cx.update(|window, app| {
            let mut style = Style::current(app);
            style.color_scheme = scheme;
            theme::update(app, style, window.appearance());
        });
        cx.run_until_parked();
        let ring = cx.debug_bounds("photo-status-ring").unwrap();
        let side = ring.size.width.min(ring.size.height);
        let radius = side * 0.344; // midpoint of Kit's 0.4 × 0.72..1 donut band
        for (i, &(status, selector)) in statuses.iter().enumerate() {
            let row = cx.debug_bounds(selector).unwrap();
            let matching_chips = |cx: &mut VisualTestContext| {
                cx.update(|window, app| {
                    window.draw(app).clear(app);
                    let bounds = row.scale(window.scale_factor());
                    let ink = theme::photo_status_color(status, app.theme());
                    let quads = window.painted_quads();
                    let swatch = quads
                        .iter()
                        .find(|q| {
                            bounds.contains(&q.bounds.center())
                                && q.background.as_solid() == Some(ink)
                        })
                        .unwrap_or_else(|| panic!("legend {scheme:?}: {status}"));
                    let mut chips = Vec::new();
                    for q in quads.iter().filter(|q| {
                        q.bounds.size == swatch.bounds.size && q.background.as_solid() == Some(ink)
                    }) {
                        if !chips.contains(&q.bounds) {
                            chips.push(q.bounds);
                        }
                    }
                    chips
                })
            };
            cx.simulate_mouse_move(ring.center(), None, Modifiers::none());
            cx.run_until_parked();
            let before = matching_chips(cx);
            // Kit starts its clockwise sweep at twelve o'clock. A tooltip
            // swatch uses the exact same slice_color as the painted arc.
            let angle = std::f32::consts::TAU * (i as f32 + 0.5) / 9.;
            cx.simulate_mouse_move(
                ring.center() + point(radius * angle.sin(), -radius * angle.cos()),
                None,
                Modifiers::none(),
            );
            cx.run_until_parked();
            tick(cx, 1000);
            assert_eq!(
                matching_chips(cx)
                    .iter()
                    .filter(|chip| !before.contains(chip))
                    .count(),
                1,
                "ring tooltip {scheme:?}: {status}"
            );
        }
    }
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[gpui::test]
fn dashboard_hydrates_once_and_replays_only_bars_for_a_new_range(cx: &mut gpui::TestAppContext) {
    use crate::ui_tests::{runtime, tick};
    use gpui::VisualTestContext;
    use gpui_component::ActiveTheme as _;

    let home = tempfile::tempdir().unwrap();
    let runtime = runtime(home.path());
    let mut data = fixture_overview(home.path());
    data.summary.photos_total = 12;
    data.summary.photos_by_status.insert("uploaded".into(), 12);
    data.series.uploads_per_day[0].count = 12;
    cx.update(gpui_component::init);
    let (pane, cx) = cx.add_window_view(|_, cx| DashboardPane::new(runtime, cx));
    cx.simulate_resize(gpui::size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    let bars = |cx: &mut VisualTestContext| {
        let plot = cx.debug_bounds("dashboard-upload-plot").unwrap();
        cx.update(|window, app| {
            let plot = plot.scale(window.scale_factor());
            window
                .painted_quads()
                .iter()
                .filter(|q| {
                    plot.contains(&q.bounds.center())
                        && q.background.as_solid() == Some(app.theme().primary)
                })
                .map(|q| q.bounds.size.height.0)
                .fold(0., f32::max)
        })
    };
    let cards = |cx: &mut VisualTestContext| {
        ["dashboard-metric-0", "dashboard-metric-3"].map(|id| cx.debug_bounds(id).unwrap().top())
    };
    pane.update(cx, |pane, cx| {
        pane.hydrate(Arc::new(data.clone()));
        cx.notify();
    });
    cx.run_until_parked();
    let start = cards(cx);
    assert!(tick(cx, 45) > 0);
    let mid = cards(cx);
    assert!(mid[0] < start[0] && mid[1] == start[1]);
    assert!(tick(cx, 260) > 0);
    let rising = bars(cx);
    assert!(tick(cx, 850) > 0);
    let settled = cards(cx);
    let full = bars(cx);
    assert!(settled[1] < mid[1] && rising > 0. && rising < full);
    assert_eq!(tick(cx, 500), 0);
    let target = cx.debug_bounds("dashboard-metric-0").unwrap();
    cx.simulate_mouse_move(target.center(), None, gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(tick(cx, 150) > 0);
    assert!(cards(cx)[0] < settled[0]);
    assert_eq!(cards(cx)[1], settled[1]);
    cx.simulate_mouse_move(gpui::Point::default(), None, gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(tick(cx, 150) > 0);
    assert_eq!(cards(cx), settled);
    pane.update(cx, |pane, cx| {
        data.summary
            .photos_by_status
            .insert("uploaded".into(), 1234);
        pane.hydrate(Arc::new(data));
        assert_eq!(pane.hydrated_epoch, 1);
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(cards(cx), settled);
    assert_eq!(bars(cx), full);
    let tree = cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
    assert!(tree.contains("Uploaded total: 1,234."));
    assert!(tick(cx, 300) > 0);
    assert_eq!(tick(cx, 500), 0);
    // Keep the same mounted plot and buckets, changing only the range metadata.
    let change_range = |cx: &mut VisualTestContext, range| {
        pane.update(cx, |pane, cx| {
            pane.range = range;
            let series = &mut Arc::make_mut(pane.overview.as_mut().unwrap()).series;
            series.chart_window_minutes = w2g_db::queries::upload_window_minutes(range.1, range.2);
            cx.notify();
        });
        cx.run_until_parked();
    };
    change_range(cx, RANGES[3]);
    assert!(bars(cx) < full);
    assert_eq!(cards(cx), settled);
    assert!(tick(cx, 1100) > 0);
    assert_eq!(bars(cx), full);
    cx.update(|_, app| app.set_reduce_motion(true));
    change_range(cx, RANGES[1]);
    assert_eq!(bars(cx), full);
    assert_eq!(tick(cx, 500), 0);
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[gpui::test]
fn dashboard_strip_reflows_at_large_text_without_losing_counts(cx: &mut gpui::TestAppContext) {
    use gpui_component::ActiveTheme as _;
    use w2g_studio_core::{
        locale,
        preferences::{Language, Style},
        theme,
    };

    let home = tempfile::tempdir().unwrap();
    let runtime = crate::ui_tests::runtime(home.path());
    let mut data = fixture_overview(home.path());
    for &(key, _) in &w2g_studio_core::route::PHOTO_STATUSES[1..] {
        data.summary.photos_by_status.insert(key.into(), 1);
    }
    data.summary.photos_total = 1_624_113;
    data.summary
        .photos_by_status
        .insert("uploaded".into(), 1_624_105);
    data.summary.uploaded_bytes = 6_120_000_000_000;
    data.series.uploads_per_day[0].count = 12;
    let _locale = locale::lock_component_locale_for_test();
    cx.update(theme::init_kit);
    let (_, cx) = cx.add_window_view(|window, cx| {
        let mut style = Style::current(cx);
        style.size = 18;
        style.language = Language::Vi;
        style.reduce_motion = true;
        theme::update(cx, style, window.appearance());
        window.set_rem_size(cx.theme().font_size);
        let mut pane = DashboardPane::new(runtime, cx);
        pane.hydrate(Arc::new(data));
        pane
    });
    cx.simulate_accessibility_activation();
    for (width, height, columns) in [(1440., 900., 4), (912., 480., 4), (592., 400., 2)] {
        cx.simulate_resize(gpui::size(px(width), px(height)));
        cx.run_until_parked();
        let metrics = [
            "dashboard-metric-0",
            "dashboard-metric-1",
            "dashboard-metric-2",
            "dashboard-metric-3",
        ]
        .map(|id| cx.debug_bounds(id).unwrap());
        for row in metrics.chunks(columns) {
            assert!(row[0].left() >= px(0.) && row[columns - 1].right() <= px(width));
            for pair in row.windows(2) {
                assert_eq!(pair[0].right(), pair[1].left());
                assert_eq!(pair[0].top(), pair[1].top());
                assert_eq!(pair[0].bottom(), pair[1].bottom());
            }
        }
        let activity = cx.debug_bounds("dashboard-upload-activity").unwrap();
        let status = cx.debug_bounds("dashboard-photo-status").unwrap();
        assert!(metrics[3].bottom() < activity.top());
        if columns == 2 {
            assert!(metrics[0].bottom() < metrics[2].top());
            assert!(activity.bottom() < status.top());
        } else {
            assert_eq!(activity.top(), status.top());
            assert_eq!(activity.bottom(), status.bottom());
            assert!(
                status.bottom() <= px(height),
                "{status:?} at {width}x{height}"
            );
        }
        cx.update(|window, app| {
            let tree = window.debug_a11y_tree_json().unwrap();
            assert!(tree.contains("1,624,105") && tree.contains("6.12 TB"));
            let quads = window.painted_quads();
            let scale = window.scale_factor();
            // GPUI splits an opaque plain border into filled strips before it
            // enters the scene. Inspect the actual 1px separator pixels.
            let rules = quads
                .iter()
                .filter(|q| {
                    q.background.as_solid() == Some(app.theme().border)
                        && q.bounds.size.width == px(1.).scale(scale)
                })
                .map(|q| q.bounds)
                .collect::<Vec<_>>();
            for metric in &metrics[1..columns] {
                let metric = metric.scale(scale);
                assert!(
                    rules.iter().any(|rule| {
                        (rule.left().0 - metric.left().0).abs() <= 1.
                            && rule.top() > metric.top()
                            && rule.bottom() < metric.bottom()
                            && rule.size.height.0 > metric.size.height.0 * 0.65
                    }),
                    "missing separator in {metric:?}; painted rules: {rules:?}"
                );
            }
        });
    }
}

#[test]
fn library_figures_keep_grouping_and_scale_to_terabytes() {
    assert_eq!(backlog_eta(0.0001), "ETA 1 min");
    assert_eq!(backlog_eta(0.5), "ETA 12.0 h");
    assert_eq!(backlog_eta(1.5), "ETA 1.5 d");
    assert_eq!(number(2_734_501), "2,734,501");
    assert_eq!(storage_size(17_900_000), "17.9 MB");
    assert_eq!(storage_size(4_530_000_000), "4.53 GB");
    assert_eq!(storage_size(6_120_000_000_000), "6.12 TB");
}

#[test]
fn daily_throughput_groups_after_rounding_to_tenths() {
    assert_eq!(daily_rate(0.), "0.0");
    assert_eq!(daily_rate(999.97), "1,000.0");
    assert_eq!(daily_rate(1_977.9), "1,977.9");
}

#[test]
fn stop_keeps_job_identity_and_is_graceful_by_default() {
    let request = stop_request(42, false);
    assert_eq!((request.force, request.job_id), (false, Some(42)));
    let confirmed = stop_request(42, true);
    assert_eq!((confirmed.force, confirmed.job_id), (true, Some(42)));
}

fn fixture_app() -> AppStateDto {
    AppStateDto {
        active_jobs: Vec::new(),
        active_job: None,
        maintenance_job: None,
        last_outcome: None,
        external_lock_holder: None,
        sync_start_blocked: None,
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

#[test]
fn copied_diagnostics_omit_provider_text_and_do_not_repeat_a_maintenance_job() {
    use w2g_studio_core::diagnostics::diagnostics;
    let mut app = fixture_app();
    let private = "private-fixture";
    app.db_path = private.to_owned();
    app.auth.gp_auth_detail = private.to_owned();
    let job = ActiveJobDto {
        id: 777,
        run_id: None,
        kind: JobKind::Vacuum,
        scope: None,
        started_at: private.to_owned(),
        stop_requested: true,
        dry_run: false,
        progress: JobProgressDto {
            album: Some(private.to_owned()),
            uid: Some(private.to_owned()),
            message: private.to_owned(),
            photos_failed: 3,
            ..JobProgressDto::default()
        },
    };
    app.active_job = Some(job.clone());
    app.maintenance_job = Some(job);
    app.last_outcome = Some(w2g_desktop::types::LastJobOutcomeDto {
        id: 778,
        kind: JobKind::Sync,
        ok: true,
        interrupted: false,
        details: None,
        scope: None,
        started_at: String::new(),
        finished_at: String::new(),
        local_summary: None,
        summary: format!("Synced: 2 uploaded, 3 matched, 1 failed {private}"),
        error: None,
    });
    let report = diagnostics(&app);
    assert!(report.contains("outcome=completed") && report.contains("job-level error=false"));
    assert!(!report.contains("success=") && !report.contains("uploaded"));
    assert_eq!(report.matches("Vacuum").count(), 1);
    assert!(report.contains("stopping=true") && !report.contains("failed=3"));
    assert!(!report.contains(private) && !report.contains("777"));

    let last = app.last_outcome.as_mut().unwrap();
    last.ok = false;
    last.interrupted = true;
    let stopped = diagnostics(&app);
    assert!(stopped.contains("job-level error=false") && stopped.contains("outcome=cancelled"));
    assert!(!stopped.contains(private));
}

#[test]
fn stop_confirmation_does_not_follow_a_replaced_or_maintenance_job() {
    let mut app = fixture_app();
    let mut job = ActiveJobDto {
        id: 42,
        run_id: None,
        kind: JobKind::Sync,
        scope: None,
        started_at: String::new(),
        stop_requested: false,
        dry_run: false,
        progress: JobProgressDto::default(),
    };
    assert!(can_start(&app));
    app.active_job = Some(job.clone());
    assert!(!can_start(&app));
    assert!(!can_force(&app, 42));
    job.stop_requested = true;
    app.active_job = Some(job.clone());
    assert!(can_force(&app, 42));
    job.id = 43;
    app.active_job = Some(job.clone());
    assert!(!can_force(&app, 42));
    job.kind = JobKind::Vacuum;
    app.active_job = None;
    app.maintenance_job = Some(job);
    assert!(!can_force(&app, 43));
    assert!(!can_start(&app));
}

#[test]
fn sync_start_checks_all_live_db_locked_jobs_but_not_previews_or_lock_free_lanes() {
    let mut app = fixture_app();
    let job = |id, kind, dry_run| ActiveJobDto {
        id,
        run_id: None,
        kind,
        scope: None,
        started_at: String::new(),
        stop_requested: false,
        dry_run,
        progress: JobProgressDto::default(),
    };
    for kind in [
        JobKind::SearchAndTrash,
        JobKind::SearchAndArchive,
        JobKind::SetCovers,
        JobKind::RestoreTrash,
        JobKind::AlbumRepair,
    ] {
        app.active_jobs = vec![job(1, kind, false), job(2, JobKind::CheckDb, false)];
        // The most recent maintenance job does not own the DB lock.
        app.maintenance_job = app.active_jobs.last().cloned();
        assert!(!can_start(&app), "{kind:?}");
        app.sync_start_blocked = Some(true);
        assert!(!can_start(&app), "authoritative {kind:?}");
        app.active_jobs[0].dry_run = true;
        app.sync_start_blocked = Some(false);
        assert!(can_start(&app), "dry {kind:?}");
        app.sync_start_blocked = None;
    }
    for kind in [
        JobKind::ArchiveToTrash,
        JobKind::SetSortOrder,
        JobKind::CheckDb,
    ] {
        app.active_jobs = vec![job(1, kind, false)];
        assert!(can_start(&app), "{kind:?} does not take the DB run lock");
    }
    // Both reset modes use the same public kind; only backend lane admission
    // distinguishes the wipe from a discovery reset.
    app.active_jobs = vec![job(1, JobKind::ResetAccount, false)];
    assert!(
        !can_start(&app),
        "legacy live reset is conservatively blocked"
    );
    app.sync_start_blocked = Some(true);
    assert!(!can_start(&app), "live wipe");
    app.sync_start_blocked = Some(false);
    assert!(can_start(&app), "live discovery reset");
    app.active_jobs[0].dry_run = true;
    assert!(can_start(&app), "preview");
    app.external_lock_holder = Some("external".into());
    assert!(!can_start(&app));
}

#[test]
fn upload_tick_count_keeps_integer_steps_for_small_peaks() {
    assert_eq!(upload_tick_count(1), 2);
    assert_eq!(upload_tick_count(2), 3);
    assert_eq!(upload_tick_count(4), 5);
    assert_eq!(upload_tick_count(9), 6);
    assert_eq!(upload_tick_count(10), 6);
    assert_eq!(upload_tick_count(50), 5);
}

#[test]
fn time_ranges_keep_their_existing_meaning() {
    assert_eq!(RANGES[0], ("12H", 1, Some(12)));
    assert_eq!(RANGES[2], ("3D", 3, None));
    assert_eq!(RANGES[6], ("72D", 72, None));
    for (label, days, hours) in RANGES {
        let (keys, _, step_minutes) = w2g_db::uploads_axis(days, hours);
        assert_eq!(keys.len(), 24, "{label} must fill the 24-slot chart");
        let step_secs = step_minutes * 60;
        assert!(step_secs > 0);
        assert!(
            86_400 % step_secs == 0 || step_secs % 86_400 == 0,
            "{label} step must align to day boundaries",
        );
    }
}
