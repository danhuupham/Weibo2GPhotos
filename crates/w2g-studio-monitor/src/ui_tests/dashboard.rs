//! GPUI UI tests for Dashboard activity schedules.

use gpui::{Context, IntoElement, Render, Styled as _, Window, div, prelude::*, px};
use w2g_desktop::types::{
    AppStateDto, AuthStatusDto, CleanupScopeDto, LiveWatchState, LiveWatchStatusDto, ScheduleDto,
    ScheduledCleanup,
};
use w2g_studio_core::theme::paint_scope;

use crate::dashboard::view::render_activity;

const COMPACT_ACTIVITY_WIDTH: f32 = 420.;

struct ActivityFixture(AppStateDto, usize);

impl Render for ActivityFixture {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        self.1 += 1;
        let _palette = paint_scope(cx);
        div().size_full().p_3().child(
            div()
                .debug_selector(|| "dashboard-activity-fixture".to_owned())
                .w(px(COMPACT_ACTIVITY_WIDTH))
                .child(render_activity(&self.0, cx)),
        )
    }
}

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

#[gpui::test]
fn dashboard_halos_only_appear_during_work_and_never_wake_the_pane(cx: &mut gpui::TestAppContext) {
    use super::tick;
    cx.update(gpui_component::init);
    let (activity, cx) = cx.add_window_view(|_, _| ActivityFixture(fixture_app(), 0));
    cx.run_until_parked();
    tick(cx, 500);
    let renders = |cx: &gpui::VisualTestContext| activity.read_with(cx, |view, _| view.1);
    let idle = |cx: &mut gpui::VisualTestContext| {
        let before = renders(cx);
        let state = activity.read_with(cx, |view, _| {
            (view.0.live_watch.state, view.0.active_job.is_some())
        });
        assert_eq!(tick(cx, 500), 0, "pending frames: {state:?}");
        assert_eq!(renders(cx), before);
    };
    idle(cx);
    activity.update(cx, |view, cx| {
        view.0.live_watch.enabled = true;
        view.0.live_watch.state = LiveWatchState::Watching;
        view.0.live_watch.next_check_at = Some("2099-12-31 09:00:00".into());
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("dashboard-watch-pulse-dot").is_some());
    assert!(cx.debug_bounds("dashboard-watch-pulse").is_none());
    idle(cx);
    activity.update(cx, |view, cx| {
        view.0.live_watch.state = LiveWatchState::Polling;
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("dashboard-watch-pulse").is_some());
    idle(cx);
    cx.update(|_, app| app.set_reduce_motion(true));
    cx.run_until_parked();
    assert!(cx.debug_bounds("dashboard-watch-pulse").is_none());
    idle(cx);
    activity.update(cx, |view, cx| {
        view.0.live_watch.state = LiveWatchState::AuthExpired;
        cx.set_reduce_motion(false);
        cx.notify();
    });
    cx.run_until_parked();
    tick(cx, 200); // Settle the remounted idle status after re-enabling motion.
    idle(cx);
    for kind in [
        w2g_desktop::types::JobKind::Sync,
        w2g_desktop::types::JobKind::Vacuum,
    ] {
        activity.update(cx, |view, cx| {
            view.0.active_job = Some(w2g_desktop::types::ActiveJobDto {
                id: 7,
                run_id: None,
                kind,
                started_at: String::new(),
                stop_requested: false,
                dry_run: false,
                scope: None,
                progress: Default::default(),
            });
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("activity-job-pulse").is_some());
        idle(cx);
        activity.update(cx, |view, cx| {
            view.0.active_job = None;
            cx.notify();
        });
        cx.run_until_parked();
        tick(cx, 200);
        idle(cx);
    }
}

#[gpui::test]
fn dashboard_activity_shows_independent_times_and_omits_blocked_runs(
    cx: &mut gpui::TestAppContext,
) {
    let result = check_dashboard_activity_schedules(cx);
    assert!(result.is_ok(), "{result:?}");
}

fn check_dashboard_activity_schedules(cx: &mut gpui::TestAppContext) -> Result<(), String> {
    const WATCH: &str = "2026-12-19 09:00:15";
    const SYNC: &str = "2026-12-19 10:00";
    const CLEANUP: &str = "2026-12-19 11:00";
    let mut app = fixture_app();
    app.db_exists = true;
    app.live_watch.enabled = true;
    app.live_watch.state = LiveWatchState::Watching;
    app.live_watch.next_check_at = Some(WATCH.to_owned());
    app.schedule.auto_sync_enabled = true;
    app.schedule.next_sync_at = Some(SYNC.to_owned());
    app.schedule.auto_trash_enabled = true;
    app.schedule.next_trash_at = Some(CLEANUP.to_owned());
    app.schedule.cleanup_scope = Some(CleanupScopeDto {
        configured_mode: ScheduledCleanup::ArchiveToTrash,
        allowed_mode: Some(ScheduledCleanup::ArchiveToTrash),
        ..CleanupScopeDto::default()
    });

    cx.update(gpui_component::init);
    let (activity, cx) = cx.add_window_view(|_, _| ActivityFixture(app, 0));
    cx.simulate_resize(gpui::size(px(960.), px(560.)));
    cx.simulate_accessibility_activation();
    check_activity_text(
        &activity_tree(cx)?,
        &[
            "Next check",
            WATCH,
            "Next sync",
            SYNC,
            "Next cleanup",
            CLEANUP,
        ],
        &[],
    )?;
    check_activity_layout(cx)?;

    activity.update(cx, |fixture, cx| {
        fixture.0.live_watch.state = LiveWatchState::AuthExpired;
        fixture.0.live_watch.next_check_at = None;
        fixture.0.live_watch.last_error = Some("Watch needs a fresh login".to_owned());
        fixture.0.schedule.cleanup_scope = Some(CleanupScopeDto {
            configured_mode: ScheduledCleanup::ArchiveToTrash,
            allowed_mode: None,
            ..CleanupScopeDto::default()
        });
        cx.notify();
    });
    check_activity_text(
        &activity_tree(cx)?,
        &["Watch needs a fresh login", SYNC, "Blocked"],
        &[WATCH, CLEANUP],
    )?;

    activity.update(cx, |fixture, cx| {
        fixture.0.schedule.cleanup_scope = None;
        fixture.0.schedule.next_sync_at = None;
        cx.notify();
    });
    check_activity_text(
        &activity_tree(cx)?,
        &["Scope unavailable", "No next run available"],
        &[SYNC, CLEANUP],
    )?;

    activity.update(cx, |fixture, cx| {
        fixture.0.config_error = Some("Invalid synthetic settings".to_owned());
        fixture.0.live_watch.next_check_at = Some(WATCH.to_owned());
        fixture.0.schedule.next_sync_at = Some(SYNC.to_owned());
        cx.notify();
    });
    check_activity_text(
        &activity_tree(cx)?,
        &["Paused by configuration"],
        &[
            "Watch needs a fresh login",
            WATCH,
            SYNC,
            CLEANUP,
            "Scope unavailable",
            "No next run available",
        ],
    )
}

fn check_activity_text(tree: &str, expected: &[&str], absent: &[&str]) -> Result<(), String> {
    for &text in expected {
        if !tree.contains(text) {
            return Err(format!("Missing activity text {text:?}: {tree}"));
        }
    }
    for &text in absent {
        if tree.contains(text) {
            return Err(format!("Unexpected activity text {text:?}: {tree}"));
        }
    }
    Ok(())
}

fn check_activity_layout(cx: &mut gpui::VisualTestContext) -> Result<(), String> {
    fn check(holds: bool, failure: impl FnOnce() -> String) -> Result<(), String> {
        holds.then_some(()).ok_or_else(failure)
    }

    let card = cx
        .debug_bounds("dashboard-activity-fixture")
        .ok_or("render the compact activity card")?;
    check(card.size.width == px(COMPACT_ACTIVITY_WIDTH), || {
        format!("Unexpected compact card bounds: {card:?}")
    })?;
    let area = cx
        .debug_bounds("dashboard-schedules")
        .ok_or("render the schedule rows")?;
    check(
        area.left() >= card.left() && area.right() <= card.right(),
        || format!("Schedule area {area:?} exceeds card {card:?}"),
    )?;
    let mut bottom = area.top();
    for selector in [
        "dashboard-watch-status",
        "dashboard-watch-next",
        "dashboard-sync-status",
        "dashboard-cleanup-status",
    ] {
        let row = cx
            .debug_bounds(selector)
            .ok_or_else(|| format!("render schedule row {selector}"))?;
        check(
            row.left() == area.left() && row.right() == area.right(),
            || format!("Schedule row {selector} at {row:?} misaligned in {area:?}"),
        )?;
        check(row.top() >= bottom, || {
            format!("Schedule row {selector} at {row:?} overlaps previous row ending at {bottom:?}")
        })?;
        bottom = row.bottom();
    }
    check(bottom <= area.bottom(), || {
        format!("Last row ends at {bottom:?}, beyond schedule area {area:?}")
    })?;
    check(
        area.right() <= px(960.) && area.bottom() <= px(560.),
        || format!("Schedule area {area:?} exceeds the compact viewport"),
    )
}

fn activity_tree(cx: &mut gpui::VisualTestContext) -> Result<String, &'static str> {
    cx.run_until_parked();
    cx.update(|window, app| {
        window.draw(app).clear(app);
        window
            .debug_a11y_tree_json()
            .ok_or("render the schedule accessibility tree")
    })
}
