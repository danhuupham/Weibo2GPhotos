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
        ["dashboard-metric-0", "dashboard-metric-3"].map(|id| cx.debug_bounds(id).unwrap().top())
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
    assert!(mid[0] < start[0] && mid[1] == start[1]);
    for selector in [None, Some("dashboard-chart-6D")] {
        if let Some(selector) = selector {
            let target = cx.debug_bounds(selector).unwrap();
            cx.simulate_click(target.center(), gpui::Modifiers::none());
            cx.run_until_parked();
            assert_eq!(pane.read_with(cx, |pane, _| pane.range.0), "6D");
            assert!(bars(cx).is_empty());
        }
        assert!(advance_motion(cx, 410) > 0);
        let rising = bars(cx);
        assert_eq!(rising.len(), 1);
        assert!(advance_motion(cx, 700) > 0);
        let full = settled_bar(cx);
        assert!(rising[0].top() > full.top());
        assert_eq!(rising[0].bottom(), full.bottom());
        assert!(cards(cx)[1] < mid[1]);
        assert_motion_idle(cx);
    }
    dashboard_reduce_motion(cx, true);
    let target = cx.debug_bounds("dashboard-chart-12H").unwrap();
    cx.simulate_click(target.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(pane.read_with(cx, |pane, _| pane.range.0), "12H");
    settled_bar(cx);
    assert_motion_idle(cx);
}

fn pulse_alpha(cx: &mut gpui::VisualTestContext, selector: &'static str) -> Option<f32> {
    let bounds = cx.debug_bounds(selector).expect(selector);
    cx.update(|window, app| {
        let bounds = bounds.scale(window.scale_factor());
        let primary = app.theme().primary;
        window.painted_quads().into_iter().find_map(|quad| {
            let halo = quad.border_color;
            (bounds.contains(&quad.bounds.center())
                && quad.border_widths != Default::default()
                && halo.h == primary.h
                && halo.s == primary.s
                && halo.l == primary.l
                && halo.a > 0.
                && halo.a < primary.a)
                .then_some(halo.a)
        })
    })
}

#[gpui::test]
fn dashboard_motion_live_pulses_stop_when_idle_or_reduced(cx: &mut gpui::TestAppContext) {
    use std::cell::Cell;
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
    // A capped GPUI animation wakes its owning view by timer, not by frame callback.
    let wakes = Rc::new(Cell::new(0));
    let _observe = cx.update(|_, app| {
        let wakes = wakes.clone();
        app.observe(&studio, move |_, _| wakes.set(wakes.get() + 1))
    });
    #[track_caller]
    fn assert_idle(cx: &mut gpui::VisualTestContext, wakes: &Cell<usize>) {
        assert_eq!(pulse_alpha(cx, "open-activity"), None);
        let before = wakes.get();
        assert_eq!(advance_motion(cx, 2000), 0);
        assert_eq!(wakes.get(), before);
        assert_motion_idle(cx);
    }
    let state = hydrated_loader_app();
    snapshot(cx, state.clone());
    dashboard_reduce_motion(cx, false);
    assert_idle(cx, &wakes);
    for kind in [JobKind::Sync, JobKind::Vacuum] {
        let mut running = state.clone();
        let job = ActiveJobDto {
            id: 42,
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
        let initial = pulse_alpha(cx, "open-activity").expect("active job");
        let before = wakes.get();
        advance_motion(cx, 120);
        assert!(wakes.get() > before);
        assert!(pulse_alpha(cx, "open-activity").unwrap() < initial);
        snapshot(cx, state.clone());
        assert_idle(cx, &wakes);
    }

    // Opening Activity refreshes the snapshot; deliver the watch after that read.
    cx.simulate_keystrokes("ctrl-j");
    cx.run_until_parked();
    advance_motion(cx, 500);
    let mut watching = state;
    watching.live_watch.enabled = true;
    watching.live_watch.state = LiveWatchState::Watching;
    snapshot(cx, watching);
    // Restoring the hydrated library after the empty snapshot also remounts its panels.
    advance_motion(cx, 500);
    assert!(pulse_alpha(cx, "open-activity").is_some());
    let initial = pulse_alpha(cx, "dashboard-watch-status").expect("watch in Activity");
    advance_motion(cx, 120);
    assert!(pulse_alpha(cx, "dashboard-watch-status").unwrap() < initial);
    dashboard_reduce_motion(cx, true);
    assert_eq!(pulse_alpha(cx, "dashboard-watch-status"), None);
    assert_idle(cx, &wakes);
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
            let blue = app.theme().blue;
            paths.0.borrow().iter().find_map(|paint| {
                let color = paint.color.as_solid()?;
                (color.h == blue.h && color.s == blue.s && color.l == blue.l)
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
