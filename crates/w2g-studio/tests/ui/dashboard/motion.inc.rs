use crate::{advance_motion, assert_motion_idle};

fn dashboard_reduce_motion(cx: &mut gpui::VisualTestContext, reduced: bool) {
    cx.update(|window, app| {
        let mut style = w2g_studio_core::preferences::Style::current(app);
        style.reduce_motion = reduced;
        theme::update(app, style, window.appearance());
    });
    cx.run_until_parked();
}

#[gpui::test]
fn dashboard_motion_staggers_totals_and_rises_to_ticks_after_range_changes(
    cx: &mut gpui::TestAppContext,
) {
    let (home, _studio, pane, cx) =
        studio_loader_fixture(cx, gpui::size(px(1440.), px(900.))).unwrap();
    let path = home.path().join("state.sqlite3");
    w2g_db::SyncDatabase::open(&path).unwrap().close();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(
            "INSERT INTO albums(album_num,name) VALUES(1,'Fixture');
             INSERT INTO users(uid,album_num) VALUES('100',1);
             INSERT INTO photos(uid,pid,post_id,status,uploaded_ms)
             SELECT '100',value,'post','uploaded',unixepoch('now','-1 hour')*1000
             FROM json_each('[1,2,3,4]');",
        )
        .unwrap();
    dashboard_reduce_motion(cx, false);
    pane.update(cx, |pane, cx| {
        pane.app = Some(hydrated_loader_app());
        pane.load_overview_for_test(true, cx);
    });
    cx.run_until_parked();
    let cards = |cx: &mut gpui::VisualTestContext| {
        [
            "dashboard-metric-0",
            "dashboard-metric-1",
            "dashboard-metric-2",
            "dashboard-metric-3",
        ]
        .map(|id| cx.debug_bounds(id).expect(id))
    };
    let bars = |cx: &mut gpui::VisualTestContext| {
        let plot = cx.debug_bounds("dashboard-upload-plot").unwrap();
        painted_upload_bars(cx, plot)
    };
    let settled_bar = |cx: &mut gpui::VisualTestContext| {
        let plot = cx.debug_bounds("dashboard-upload-plot").unwrap();
        let (ticks, tolerance) = painted_upload_tick_positions(cx, plot);
        let painted = bars(cx);
        assert_eq!(painted.len(), 1);
        assert!((painted[0].top().0 - ticks[4]).abs() <= tolerance);
        painted[0]
    };
    let start = cards(cx);
    assert!(bars(cx).is_empty());
    assert!(advance_motion(cx, 45) > 0);
    let mid = cards(cx);
    assert!(mid[0].top() < start[0].top() && mid[3] == start[3]);
    let assert_bar_rises = |cx: &mut gpui::VisualTestContext| {
        assert!(advance_motion(cx, 410) > 0);
        let rising = bars(cx);
        assert_eq!(rising.len(), 1);
        assert!(advance_motion(cx, 700) > 0);
        let full = settled_bar(cx);
        assert!(rising[0].top() > full.top());
        assert_eq!(rising[0].bottom(), full.bottom());
        assert_motion_idle(cx);
    };
    assert_bar_rises(cx);
    let resting = cards(cx);
    assert!(resting[3].top() < mid[3].top());

    let panels = |cx: &mut gpui::VisualTestContext| {
        ["dashboard-upload-activity", "dashboard-photo-status"]
            .map(|id| cx.debug_bounds(id).unwrap())
    };
    let resting_panels = panels(cx);
    let target = cx.debug_bounds("dashboard-chart-6D").unwrap();
    dispatch_retry_click(cx, target.center());
    let pending = studio_loader_labels(cx).unwrap();
    assert!(pending.contains("Uploaded total: 4."));
    assert!(cx.debug_bounds("chart-loading").is_some());
    assert!(cx.debug_bounds("dashboard-upload-plot").is_none());
    assert!(cx.debug_bounds("photo-status-loading").is_none());
    assert_eq!(cards(cx), resting);
    assert_eq!(panels(cx), resting_panels);
    cx.run_until_parked();
    assert_eq!(panels(cx), resting_panels);
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.range.0, "6D");
        assert_eq!(pane.hydrated_epoch_for_test(), 1);
    });
    assert_eq!(cards(cx), resting);
    cx.update(|window, app| {
        let quads = window.painted_quads();
        for bounds in resting {
            // Reloading the range must not repaint the flat KPI strip as raised cards.
            assert!(!quads.iter().any(|quad| {
                quad.bounds == bounds.scale(window.scale_factor())
                    && quad.background.as_solid() == Some(theme::card_surface(app))
            }));
        }
    });
    assert!(bars(cx).is_empty());
    assert_bar_rises(cx);
    assert_eq!(cards(cx), resting);

    dashboard_reduce_motion(cx, true);
    let target = cx.debug_bounds("dashboard-chart-12H").unwrap();
    cx.simulate_click(target.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(pane.read_with(cx, |pane, _| pane.range.0), "12H");
    settled_bar(cx);
    assert_motion_idle(cx);
}

#[gpui::test]
fn dashboard_motion_live_pulses_stop_when_idle_or_reduced(cx: &mut gpui::TestAppContext) {
    use w2g_desktop::types::LiveWatchState;

    let (_home, studio, pane, cx) =
        studio_loader_fixture(cx, gpui::size(px(1600.), px(900.))).unwrap();
    let snapshot = |cx: &mut gpui::VisualTestContext, state: AppStateDto| {
        pane.update(cx, |pane, cx| {
            pane.app = Some(state);
            cx.notify();
        });
        cx.run_until_parked();
    };
    let assert_quiet = |cx: &mut gpui::VisualTestContext, pulsing: bool| {
        assert_eq!(cx.debug_bounds("toolbar-live-pulse").is_some(), pulsing);
        let renders = studio.read_with(cx, |root, _| root.render_count);
        for _ in 0..3 {
            assert_eq!(advance_motion(cx, 120), 0);
        }
        assert_eq!(
            studio.read_with(cx, |root, _| root.render_count),
            renders,
            "scene animation must not rebuild StudioRoot or its active workspace"
        );
    };
    let state = hydrated_loader_app();
    snapshot(cx, state.clone());
    dashboard_reduce_motion(cx, false);
    assert_quiet(cx, false);
    for kind in [JobKind::Sync, JobKind::Vacuum] {
        let mut running = state.clone();
        let job = ActiveJobDto {
            id: 42,
            run_id: None,
            kind,
            scope: None,
            started_at: String::new(),
            stop_requested: false,
            dry_run: false,
            progress: JobProgressDto::default(),
        };
        if kind == JobKind::Sync {
            running.active_job = Some(job);
        } else {
            running.maintenance_job = Some(job);
        }
        snapshot(cx, running);
        assert_quiet(cx, true);
        snapshot(cx, state.clone());
        assert_quiet(cx, false);
    }

    // Opening Activity refreshes the snapshot; deliver the watch after that read.
    cx.simulate_keystrokes("ctrl-j");
    cx.run_until_parked();
    advance_motion(cx, 500);
    let mut watching = state;
    watching.live_watch.enabled = true;
    watching.live_watch.state = LiveWatchState::Watching;
    watching.live_watch.next_check_at = Some("2099-12-31 09:00:00".into());
    snapshot(cx, watching.clone());
    // Restoring the hydrated library after the empty snapshot also remounts its panels.
    advance_motion(cx, 500);
    assert!(cx.debug_bounds("toolbar-live-pulse-dot").is_some());
    assert!(cx.debug_bounds("dashboard-watch-pulse-dot").is_some());
    assert!(cx.debug_bounds("dashboard-watch-pulse").is_none());
    assert_quiet(cx, false);
    watching.live_watch.state = LiveWatchState::Polling;
    snapshot(cx, watching);
    assert!(cx.debug_bounds("dashboard-watch-pulse").is_some());
    assert_quiet(cx, true);
    dashboard_reduce_motion(cx, true);
    assert!(cx.debug_bounds("dashboard-watch-pulse").is_none());
    assert_quiet(cx, false);
}

#[test]
fn dashboard_motion_status_ring_sweeps_clockwise() {
    use gpui::{
        AppContext as _, DevicePixels, HeadlessAppContext, PlatformHeadlessRenderer, Scene, Size,
    };
    use std::{cell::RefCell, time::Duration};

    // The regular test window exposes quads, but Kit draws pie slices as paths.
    #[derive(Clone, Default)]
    struct Paths(Rc<RefCell<Vec<gpui::PathPaint>>>);
    impl PlatformHeadlessRenderer for Paths {
        fn sprite_atlas(&self) -> Arc<dyn gpui::PlatformAtlas> {
            Arc::new(gpui::HeadlessAtlas::default())
        }

        fn render_scene(&mut self, scene: &Scene, _: Size<DevicePixels>) -> gpui::Result<()> {
            let mut paints = self.0.borrow_mut();
            paints.clear();
            for path in &scene.paths {
                path.append_to(&mut paints, &mut Vec::new(), &mut Vec::new());
            }
            Ok(())
        }

        fn render_scene_to_image(
            &mut self,
            scene: &Scene,
            size: Size<DevicePixels>,
        ) -> gpui::Result<image::RgbaImage> {
            self.render_scene(scene, size)?;
            // Record submitted geometry only; no pixel readback is required.
            Ok(image::RgbaImage::default())
        }
    }

    let paths = Paths::default();
    let mut cx = HeadlessAppContext::with_platform(Arc::new(gpui::NoopTextSystem), Arc::new(()), {
        let paths = paths.clone();
        move || Ok(Some(Box::new(paths.clone())))
    });
    let home = tempfile::tempdir().unwrap();
    let runtime = DesktopRuntime::with_credential_store(
        home.path().to_path_buf(),
        home.path().join("config.toml"),
        home.path().join("state.sqlite3"),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let mut data = empty_dashboard_overview(&home.path().join("fixture.sqlite3")).unwrap();
    let summary = &mut Arc::make_mut(&mut data).summary;
    summary.photos_total = 10;
    summary.photos_by_status.insert("uploaded".into(), 10);
    let window = cx
        .open_window(gpui::size(px(1600.), px(900.)), |window, app| {
            let root = app.new(|cx| StudioRoot::in_kit(runtime, false, window, cx));
            let studio = StudioRoot::entity(root.read(app)).unwrap();
            let pane = studio.read(app).dashboard.clone();
            pane.update(app, |pane, cx| {
                pane.app = Some(hydrated_loader_app());
                pane.overview = Some(data);
                cx.notify();
            });
            root
        })
        .unwrap();
    let mut ring = |millis| {
        cx.advance_clock(Duration::from_millis(millis));
        cx.update_window(window.into(), |_, window, app| {
            window.simulate_next_frame(app);
            window.refresh();
            window.draw(app).clear(app);
            window.render_to_image().unwrap();
            let uploaded = w2g_studio_core::theme::photo_status_color("uploaded", app.theme());
            paths.0.borrow().iter().find_map(|paint| {
                let color = paint.color.as_solid()?;
                (color.h == uploaded.h && color.s == uploaded.s && color.l == uploaded.l)
                    .then_some(paint.bounds)
            })
        })
        .unwrap()
    };
    assert!(ring(0).is_none());
    let first = ring(75).expect("the sweep starts on the right of twelve o'clock");
    let full = ring(1000).expect("completed status ring");
    assert!(first.left().0 >= full.center().x.0 - 2. && first.center().x > full.center().x);
    assert!(first.size.width < full.size.width && first.size.height < full.size.height);
}
