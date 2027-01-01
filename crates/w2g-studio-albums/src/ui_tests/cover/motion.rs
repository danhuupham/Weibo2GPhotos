use super::*;
use gpui_component::WindowExt as _;
use std::time::Duration;
use w2g_studio_core::preferences::Style;

pub(super) fn tick(cx: &mut VisualTestContext, millis: u64) -> usize {
    cx.background_executor
        .advance_clock(Duration::from_millis(millis));
    let callbacks = cx.update(|window, app| window.simulate_next_frame(app));
    cx.run_until_parked();
    callbacks
}

fn bounds(cx: &mut VisualTestContext, selector: &'static str) -> gpui::Bounds<gpui::Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing {selector}"))
}

fn gallery(cx: &mut TestAppContext, reduced: bool) -> CoverFixture<'_> {
    cx.update(|app| {
        let mut style = Style::current(app);
        style.reduce_motion = reduced;
        app.set_global(style);
    });
    let (home, path, pane, cx) = open_cover_fixture(cx, &[("Motion", "222222")]).unwrap();
    // Deliver Kit's initial list and tab measurement callbacks before mounting the gallery.
    tick(cx, 0);
    seed_cover_sheet_candidates(&path, "Motion", &pane, cx).unwrap();
    (home, path, pane, cx)
}

#[gpui::test]
fn stage_tabs_slide_in_opposite_directions_without_changing_scroll(cx: &mut TestAppContext) {
    let (_home, _db, pane, cx) = gallery(cx, false);
    cx.simulate_resize(size(px(960.), px(480.)));
    tick(cx, 500);
    let scroll = pane.read_with(cx, |pane, _| pane.stage_scroll.clone());
    let header = bounds(cx, "album-stage-1");
    for (selector, direction) in [("album-stage-1", 1_f32), ("album-stage-0", -1.)] {
        click_cover_control(cx, selector);
        let start = bounds(cx, "album-stage-body");
        let max = scroll.max_offset();
        scroll.set_offset(point(px(0.), -max.y));
        let offset = scroll.offset();
        assert!(tick(cx, 20) > 0);
        let mid = bounds(cx, "album-stage-body");
        tick(cx, 160);
        let end = bounds(cx, "album-stage-body");
        assert!((start.left() - mid.left()) * direction > px(0.));
        assert!((mid.left() - end.left()) * direction > px(0.));
        assert_eq!(bounds(cx, "album-stage-1"), header);
        assert_eq!((scroll.offset(), scroll.max_offset()), (offset, max));
        let epoch = pane.read_with(cx, |pane, _| pane.stage_epoch);
        click_cover_control(cx, selector);
        assert_eq!(pane.read_with(cx, |pane, _| pane.stage_epoch), epoch);
    }
}

#[gpui::test]
fn roster_stagger_stops_at_sixteen_and_does_not_restart_on_refresh(cx: &mut TestAppContext) {
    let albums = (0..20)
        .map(|i| (format!("Profile {i:02}"), format!("2000{i:02}")))
        .collect::<Vec<_>>();
    let names = albums
        .iter()
        .map(|(name, uid)| (name.as_str(), uid.as_str()))
        .collect::<Vec<_>>();
    let (_home, _db, pane, cx) = open_cover_fixture(cx, &names).unwrap();
    cx.simulate_resize(size(px(1600.), px(1400.)));
    cx.run_until_parked();
    let first = bounds(cx, "album-roster-content-0");
    let last = bounds(cx, "album-roster-content-15");
    let capped = bounds(cx, "album-roster-content-16");
    tick(cx, 12);
    assert!(bounds(cx, "album-roster-content-0").top() < first.top());
    assert_eq!(bounds(cx, "album-roster-content-15"), last);
    tick(cx, 500);
    let settled = bounds(cx, "album-roster-content-15");
    assert!(settled.top() < last.top());
    assert_eq!(bounds(cx, "album-roster-content-16"), capped);
    let epoch = pane.read_with(cx, |pane, _| pane.roster_epoch);
    assert_ne!(epoch, 0);
    pane.update_in(cx, AlbumsPane::refresh);
    cx.run_until_parked();
    assert_eq!(pane.read_with(cx, |pane, _| pane.roster_epoch), epoch);
    assert_eq!(bounds(cx, "album-roster-content-15"), settled);
    assert_eq!(tick(cx, 500), 0);
}

#[gpui::test]
fn thumbnails_fade_once_and_a_durable_pick_flashes_without_reloading_tiles(
    cx: &mut TestAppContext,
) {
    let (_home, db, pane, cx) = gallery(cx, false);
    let reads =
        |pane: &AlbumsPane, _: &gpui::App| (pane.cover_page_epoch, pane.covers.tile_generation);
    let before = pane.read_with(cx, reads);
    let first = bounds(cx, "cover-thumb-1-start");
    let second = bounds(cx, "cover-candidate-2");
    assert!(tick(cx, 10) > 0);
    assert!(bounds(cx, "cover-thumb-1-fading").top() < first.top());
    assert_eq!(bounds(cx, "cover-candidate-2"), second);
    tick(cx, 500);
    let ready = bounds(cx, "cover-thumb-1-visible");
    assert_eq!(ready.size, first.size);
    assert!(ready.top() < first.top());
    assert_eq!(tick(cx, 500), 0);
    cx.simulate_mouse_move(ready.center(), None, Modifiers::none());
    tick(cx, 140);
    assert!(bounds(cx, "cover-thumb-1-visible").top() < ready.top());
    assert_eq!(pane.read_with(cx, reads), before);
    cx.simulate_mouse_move(point(px(0.), px(0.)), None, Modifiers::none());
    tick(cx, 150);
    click_cover_control(cx, "cover-candidate-1");
    assert_eq!(
        read_album_cover(&db, "Motion").unwrap().as_deref(),
        Some("media-01")
    );
    assert_eq!(
        pane.read_with(cx, |pane, _| pane.cover_page_epoch),
        before.0
    );
    let ring = bounds(cx, "cover-pick-ring");
    let badge = bounds(cx, "cover-picked-badge");
    assert!(ready.contains(&ring.center()));
    assert!(cx.debug_bounds("cover-thumb-1-visible").is_some());
    tick(cx, 100);
    assert!(bounds(cx, "cover-picked-badge").top() < badge.top());
    assert!(cx.debug_bounds("cover-pick-ring").is_some());
    tick(cx, 500);
    assert!(cx.debug_bounds("cover-pick-ring").is_none());
    assert_eq!(tick(cx, 500), 0);
    click_cover_page(cx, "next");
    assert_eq!(
        pane.read_with(cx, |pane, _| pane.cover_page_epoch),
        before.0 + 1
    );
    let pill = bounds(cx, "cover-current-saved");
    tick(cx, 500);
    assert!(bounds(cx, "cover-current-saved").top() < pill.top());
    assert!(cx.debug_bounds("cover-pick-ring").is_none());
}

#[gpui::test]
fn cover_badge_waits_for_the_refreshed_pick_in_both_spring_directions(cx: &mut TestAppContext) {
    let executor = cx.executor();
    // TestScheduler::advance_clock runs queued jobs first. Advance only its clock
    // so the actual focused read stays queued while we draw the pending frames.
    let clock = executor.dispatcher().as_test().unwrap().scheduler().clock();
    let (_home, _db, pane, cx) = gallery(cx, false);
    tick(cx, 500);
    for tile in ["cover-candidate-1", "cover-candidate-2"] {
        let previous = cx.debug_bounds("cover-picked-badge");
        click_before_cover_tasks(cx, tile);
        // Stop after the write, before the focused read can replace the old gallery.
        for _ in 0..256 {
            if pane.read_with(cx, |pane, _| pane.covers.loading) {
                break;
            }
            assert!(executor.tick(), "cover write must still be runnable");
        }
        assert!(pane.read_with(cx, |pane, _| pane.covers.loading && !pane.covers.picking));
        draw_album_frame(cx);
        // Kit measures the new receipt on one frame and springs to its
        // measured height on subsequent frames. Drive the real frame cadence
        // without running the queued read; the badge must stay put throughout.
        for _ in 0..50 {
            clock.advance(Duration::from_millis(20));
            cx.update(|window, app| window.simulate_next_frame(app));
            draw_album_frame(cx);
            assert_eq!(cx.debug_bounds("cover-picked-badge"), previous);
            assert!(cx.debug_bounds("cover-pick-ring").is_none());
        }
        assert_eq!(cx.update(|window, app| window.simulate_next_frame(app)), 0);

        clock.advance(Duration::from_millis(500));
        draw_album_frame(cx);
        assert!(pane.read_with(cx, |pane, _| pane.covers.loading));
        assert_eq!(cx.debug_bounds("cover-picked-badge"), previous);
        assert!(cx.debug_bounds("cover-pick-ring").is_none());
        cx.run_until_parked();
        assert!(!pane.read_with(cx, |pane, _| pane.covers.loading));
        let badge = bounds(cx, "cover-picked-badge");
        let candidate = bounds(cx, tile);
        assert!(candidate.contains(&badge.center()));
        assert!(candidate.contains(&bounds(cx, "cover-pick-ring").center()));
        tick(cx, 100);
        // Measure the pop relative to the tile so its hover lift cannot pass this check.
        let offset = bounds(cx, "cover-picked-badge").top() - bounds(cx, tile).top();
        assert!(offset < badge.top() - candidate.top());
        // Settle the tile's hover lift before sampling the previous badge on the next pick.
        cx.simulate_mouse_move(point(px(0.), px(0.)), None, Modifiers::none());
        tick(cx, 500);
        assert!(cx.debug_bounds("cover-pick-ring").is_none());
        assert_eq!(tick(cx, 500), 0);
    }
}

#[gpui::test]
fn rapidly_reopened_album_review_owns_focus_while_old_buttons_exit(cx: &mut TestAppContext) {
    let (_home, _db, pane, cx) = gallery(cx, false);
    pane.update(cx, |pane, _| pane.covers.job_trace = Some(Vec::new()));
    tick(cx, 500);
    click_cover_control(cx, "apply-covers");
    tick(cx, 220);
    let review = |pane: &AlbumsPane, _: &gpui::App| {
        (
            pane.confirmation.as_ref().unwrap().review_id(),
            pane.cancel_focus.clone(),
            pane.save_focus.review.clone(),
        )
    };
    let (old, old_cancel, old_scope) = pane.read_with(cx, review);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let enter = Keystroke::parse("enter").unwrap();
    press_enter(cx, &enter);
    tick(cx, 16);
    let (new, cancel, scope) = pane.read_with(cx, review);
    assert_ne!(old_cancel, cancel);
    assert_ne!(old_scope, scope);
    cx.update(|window, _| {
        assert!(cancel.is_focused(window));
        assert!(!old_cancel.is_rendered(window) && !old_scope.is_rendered(window));
        for id in ["album-confirm-cancel", "album-confirm"] {
            let button = gpui_base::test_support::find(window, &[], &(id, old).into())
                .expect("the previous review is still fading out");
            assert_eq!(button.disabled(), Some(true));
        }
    });
    for (key, id) in [
        ("tab", "album-confirm"),
        ("tab", "album-confirm-cancel"),
        ("shift-tab", "album-confirm"),
    ] {
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        cx.update(|window, app| {
            assert!(scope.contains_focused(window, app));
            let button = gpui_base::test_support::find(window, &[], &(id, new).into()).unwrap();
            assert_eq!(button.focused(), Some(true));
        });
    }
    press_enter(cx, &enter);
    pane.read_with(cx, |pane, _| {
        assert!(pane.confirmation.is_none());
        assert_eq!(pane.covers.job_trace.as_ref().unwrap().len(), 1);
    });
}

#[gpui::test]
fn cover_review_exits_inert_and_working_pulse_stops_on_completion(cx: &mut TestAppContext) {
    let (_home, _db, pane, cx) = gallery(cx, false);
    tick(cx, 500);
    click_cover_control(cx, "cover-candidate-1");
    tick(cx, 500);
    assert!(cx.debug_bounds("cover-pick-ring").is_none());
    let (sender, receiver) = async_channel::bounded(1);
    pane.update(cx, |pane, _| pane.covers.job_result = Some(receiver));
    let stage = bounds(cx, "album-stage-content");
    click_cover_control(cx, "apply-covers");
    tick(cx, 220);
    let review = pane.read_with(cx, |pane, _| {
        pane.confirmation.as_ref().unwrap().review_id()
    });
    click_cover_control(cx, "album-confirm");
    assert!(!cx.update(|window, app| window.has_active_dialog(app)));
    assert!(cx.debug_bounds("cover-job-pending").is_some());
    pane.update_in(cx, |pane, window, cx| {
        pane.answer_rendered(review, true, window, cx)
    });
    tick(cx, 220);
    assert!(cx.debug_bounds("album-confirm").is_none());
    assert_eq!(bounds(cx, "album-stage-content"), stage);
    assert!(pane.read_with(cx, |pane, _| pane.covers.applying));
    let halo = |cx: &mut VisualTestContext| {
        let pending = bounds(cx, "cover-job-pending");
        cx.update(|window, _| {
            let area = pending.scale(window.scale_factor());
            window
                .painted_quads()
                .iter()
                .find(|q| {
                    area.contains(&q.bounds.center()) && q.border_widths != Default::default()
                })
                .map(|q| q.border_color.a)
        })
    };
    let alpha = halo(cx).expect("working halo");
    tick(cx, 100);
    assert!(halo(cx).unwrap() < alpha);
    sender.try_send(Ok("Started".into())).unwrap();
    cx.run_until_parked();
    assert!(cx.debug_bounds("cover-job-pending").is_none());
    assert!(
        cx.debug_bounds("cover-pick-ring").is_some(),
        "Apply confirms the same saved tile again"
    );
    assert_eq!(bounds(cx, "album-stage-content"), stage);
    tick(cx, 500);
    assert!(cx.debug_bounds("cover-pick-ring").is_none());
    // The native receipt may finish its own enter/exit after the ring. Test
    // a quiescent window after the five-second receipt has actually expired.
    cx.simulate_mouse_move(point(px(0.), px(0.)), None, Modifiers::none());
    tick(cx, 5500);
    tick(cx, 250);
    assert!(cx.debug_bounds("studio-notice-cover").is_none());
    assert_eq!(tick(cx, 2000), 0);
}

#[gpui::test]
fn reduced_motion_renders_final_album_states_without_animation_frames(cx: &mut TestAppContext) {
    let (_home, _db, pane, cx) = gallery(cx, true);
    assert!(cx.debug_bounds("cover-thumb-1-visible").is_some());
    assert_eq!(tick(cx, 500), 0);
    click_cover_control(cx, "cover-candidate-1");
    assert!(cx.debug_bounds("cover-picked-badge").is_some());
    assert!(cx.debug_bounds("cover-pick-ring").is_none());
    assert_eq!(tick(cx, 500), 0);
    pane.update(cx, |pane, cx| {
        pane.covers.picking = true;
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("cover-job-pending").is_some());
    assert_eq!(tick(cx, 2000), 0);
    click_cover_control(cx, "album-stage-1");
    assert!(cx.debug_bounds("cover-job-pending").is_none());
    assert_eq!(
        bounds(cx, "album-stage-body").left(),
        bounds(cx, "album-stage-content").left()
    );
    // The newly mounted Kit profile controls measure once even with no animation.
    tick(cx, 0);
    assert_eq!(tick(cx, 500), 0);
}
