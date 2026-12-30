use std::{cell::Cell, rc::Rc};

use gpui::{Context, Quad, TestAppContext, VisualTestContext, WindowAppearance, point};
use gpui_component::ElementExt as _;

use super::*;
use crate::{
    appearance::DarkTheme,
    locale::{Language, lock_component_locale_for_test},
    preferences::Style,
    theme::{self, Preference},
};

struct Probe<F>(F);

impl<F: FnMut(&mut Window, &mut App) -> AnyElement + 'static> Render for Probe<F> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        div().relative().size_full().child((self.0)(window, cx))
    }
}

fn mount(
    cx: &mut TestAppContext,
    render: impl FnMut(&mut Window, &mut App) -> AnyElement + 'static,
) -> &mut VisualTestContext {
    cx.update(theme::init_kit);
    cx.add_window_view(|_, _| Probe(render)).1
}

fn redraw(cx: &mut VisualTestContext, reduced: bool) {
    cx.update(|window, app| {
        // Deliver any request from the old state before measuring the new frame.
        window.simulate_next_frame(app);
        app.set_reduce_motion(reduced);
        window.refresh();
    });
    cx.run_until_parked();
}

fn tick(cx: &mut VisualTestContext, millis: u64) -> usize {
    cx.background_executor
        .advance_clock(Duration::from_millis(millis));
    let callbacks = cx.update(|window, app| window.simulate_next_frame(app));
    cx.run_until_parked();
    callbacks
}

fn quads(cx: &mut VisualTestContext) -> Vec<Quad> {
    cx.update(|window, _| window.painted_quads())
}

#[gpui::test]
fn hover_icon_respects_disabled_and_reduced_motion_without_replaying(cx: &mut TestAppContext) {
    use gpui_component::{Disableable as _, IconName, button::Button};

    let disabled = Rc::new(Cell::new(true));
    let cx = mount(cx, {
        let disabled = disabled.clone();
        move |_, _| {
            Button::new("refresh")
                .debug_selector(|| "refresh".into())
                .label("Refresh")
                .disabled(disabled.get())
                .icon_tooltip("Refresh status")
                .hover_icon(IconName::RefreshCw)
        }
    });
    let bounds = cx.debug_bounds("refresh").unwrap();
    let enter = |cx: &mut VisualTestContext| {
        cx.simulate_mouse_move(bounds.center(), None, Default::default());
        cx.run_until_parked();
    };
    let leave = |cx: &mut VisualTestContext| {
        cx.simulate_mouse_move(bounds.bottom_right() * 2., None, Default::default());
        cx.run_until_parked();
    };
    enter(cx);
    assert_eq!(tick(cx, 50), 0, "disabled button");
    leave(cx);
    disabled.set(false);
    redraw(cx, false);
    enter(cx);
    assert!(tick(cx, 80) > 0);
    redraw(cx, true);
    assert_eq!(tick(cx, 30), 0, "interrupted gesture");
    leave(cx);
    enter(cx);
    assert_eq!(tick(cx, 30), 0, "reduced motion");
    redraw(cx, false);
    assert_eq!(tick(cx, 30), 0, "no replay under a stationary pointer");
    leave(cx);
    enter(cx);
    assert!(tick(cx, 80) > 0, "fresh entry");
    tick(cx, 500);
    assert_eq!(tick(cx, 32), 0);
}

#[gpui::test]
fn stagger_enter_caps_above_limit_with_zero_frames(cx: &mut TestAppContext) {
    let index = Rc::new(Cell::new(STAGGER_CAP_GRID));
    let sample = Rc::new(Cell::new(SlideFadeSample::default()));
    let cx = mount(cx, {
        let index = index.clone();
        let sample = sample.clone();
        move |window, app| {
            let value = stagger_enter(
                "tile",
                index.get(),
                STAGGER_CAP_GRID,
                STAGGER_STEP_GRID,
                point(Pixels::default(), window.rem_size()),
                fast_enter_transition(app),
                window,
                app,
            );
            sample.set(value);
            MotionOffset::new(
                div()
                    .size_5()
                    .bg(app.theme().primary)
                    .opacity(value.opacity),
                value.offset,
            )
            .into_any_element()
        }
    });
    assert_eq!(sample.get(), SlideFadeSample::default());
    assert_eq!(tick(cx, 1_000), 0);
    index.set(9_999);
    redraw(cx, false);
    assert_eq!(tick(cx, 1_000), 0);
    index.set(1);
    redraw(cx, false);
    assert_eq!(
        sample.get().opacity,
        0.,
        "same key had no state beyond the cap"
    );
    assert!(tick(cx, 12) > 0);
    assert_eq!(sample.get().opacity, 0., "the second item is delayed");
    assert!(tick(cx, 30) > 0);
    let mid = sample.get();
    assert!(mid.opacity > 0. && mid.opacity < 1. && !mid.settled);
    let tile = quads(cx)[0];
    assert!(tile.bounds.origin.y.0 > 0.);
    assert!((tile.background.as_solid().unwrap().a - mid.opacity).abs() < 0.001);
    assert!(tick(cx, 160) > 0);
    assert_eq!(sample.get(), SlideFadeSample::default());
    assert_eq!(quads(cx)[0].bounds.origin.y.0, 0.);
    assert_eq!(tick(cx, 500), 0);
    index.set(0);
    redraw(cx, true);
    assert_eq!(sample.get(), SlideFadeSample::default());
    assert_eq!(tick(cx, 500), 0);
}

#[gpui::test]
fn reveal_vertical_zero_frames_under_reduce_motion_and_no_mask_when_settled(
    cx: &mut TestAppContext,
) {
    let open = Rc::new(Cell::new(false));
    let cx = mount(cx, {
        let open = open.clone();
        move |window, app| {
            let color = app.theme().primary;
            reveal_vertical(
                "details",
                open.get(),
                || {
                    div()
                        .debug_selector(|| "details-child".into())
                        .w_full()
                        .h_10()
                        .bg(color)
                        .into_any_element()
                },
                window,
                app,
            )
        }
    });
    assert!(quads(cx).is_empty());
    assert_eq!(tick(cx, 50), 0);
    open.set(true);
    redraw(cx, false);
    #[cfg(debug_assertions)]
    assert!(cx.debug_bounds("details-child").unwrap().size.width > Pixels::default());
    assert!(tick(cx, 45) > 0);
    let mid = quads(cx)[0];
    assert!(mid.content_mask.bounds.size.height < mid.bounds.size.height);
    assert!(tick(cx, 500) > 0);
    let settled = quads(cx)[0];
    assert!(settled.content_mask.bounds.size.height > settled.bounds.size.height);
    assert_eq!(tick(cx, 500), 0);
    open.set(false);
    redraw(cx, false);
    assert!(tick(cx, 40) > 0);
    redraw(cx, true);
    assert!(quads(cx).is_empty());
    assert_eq!(tick(cx, 500), 0);
    open.set(true);
    redraw(cx, true);
    assert_eq!(
        quads(cx)[0].content_mask.bounds,
        settled.content_mask.bounds
    );
    assert_eq!(tick(cx, 500), 0);
}

#[gpui::test]
fn settled_reveal_closes_from_latest_height_without_clipping_focus(cx: &mut TestAppContext) {
    let open = Rc::new(Cell::new(true));
    let lines = Rc::new(Cell::new(2.));
    let cx = mount(cx, {
        let open = open.clone();
        let lines = lines.clone();
        move |window, app| {
            let color = app.theme().primary;
            let height = rems(lines.get());
            let details = reveal_vertical(
                "details",
                open.get(),
                || div().w_full().h(height).bg(color).into_any_element(),
                window,
                app,
            );
            div()
                .flex()
                .flex_col()
                .w_full()
                .child(details)
                .child(div().h_1().bg(app.theme().muted))
                .into_any_element()
        }
    });
    for count in [2., 3., 4., 4.] {
        lines.set(count);
        redraw(cx, false);
        let child = quads(cx)[0];
        assert!(child.content_mask.bounds.bottom() > child.bounds.bottom());
        assert_eq!(
            tick(cx, 500),
            0,
            "measuring a resting child must not wake the view"
        );
    }
    let full = quads(cx)[1].bounds.top();
    assert_eq!(full, quads(cx)[0].bounds.bottom());
    open.set(false);
    redraw(cx, false);
    let mut previous = quads(cx)[1].bounds.top();
    assert_eq!(
        previous, full,
        "the first closing frame retains the measured height"
    );
    for _ in 0..4 {
        assert!(tick(cx, 16) > 0);
        let next = quads(cx)[1].bounds.top();
        assert!(next <= previous && next.0 > 0., "{previous:?} -> {next:?}");
        previous = next;
    }
    assert!(previous < full);
    tick(cx, 500);
    assert_eq!(quads(cx).len(), 1);
    assert_eq!(quads(cx)[0].bounds.top().0, 0.);
    assert_eq!(tick(cx, 500), 0);
}

#[gpui::test]
fn rail_indicator_redirects_mid_flight_and_settles_with_zero_idle_frames(cx: &mut TestAppContext) {
    let active = Rc::new(Cell::new(0));
    let row_height = Rc::new(Cell::new(2_f32));
    let cx = mount(cx, {
        let slots = RailSlots::default();
        let active = active.clone();
        let row_height = row_height.clone();
        move |_, app| {
            let container = slots.clone();
            div()
                .relative()
                .flex()
                .flex_col()
                .w_48()
                .on_prepaint(move |bounds, _, _| container.record_container(bounds))
                .children((0..5).map(|ix| {
                    let slots = slots.clone();
                    div()
                        .h(rems(row_height.get()))
                        .on_prepaint(move |bounds, _, _| slots.record_item(ix, bounds))
                }))
                .child(RailIndicator::new(
                    "rail",
                    slots.clone(),
                    active.get(),
                    app.theme().primary,
                ))
                .into_any_element()
        }
    });
    let start = quads(cx)[0];
    let rem = cx.update(|window, _| f32::from(window.rem_size()) * window.scale_factor());
    let y = |cx: &mut VisualTestContext| quads(cx)[0].bounds.origin.y.0;
    assert_eq!(start.bounds.origin.y.0, 0.375 * rem);
    assert_eq!(tick(cx, 600), 0);
    active.set(4);
    redraw(cx, false);
    assert_eq!(
        y(cx),
        start.bounds.origin.y.0,
        "no jump after a long idle period"
    );
    assert!(tick(cx, 85) > 0);
    let midway = y(cx);
    assert!(midway > 2.375 * rem && midway < 8.375 * rem);
    active.set(1);
    redraw(cx, false);
    assert_eq!(y(cx), midway);
    assert!(tick(cx, 8) > 0);
    assert!(y(cx) > midway, "the redirected spring retains its velocity");
    assert!(tick(cx, 550) > 0);
    assert_eq!(y(cx), 2.375 * rem);
    assert_eq!(tick(cx, 500), 0);
    row_height.set(3.);
    redraw(cx, false);
    assert_eq!(y(cx), 3.375 * rem);
    assert_eq!(tick(cx, 500), 0);
    active.set(4);
    redraw(cx, true);
    assert_eq!(y(cx), 12.375 * rem);
    assert_eq!(tick(cx, 500), 0);
    active.set(5);
    redraw(cx, false);
    assert!(quads(cx).is_empty());
    assert_eq!(tick(cx, 500), 0);
}

#[gpui::test]
fn theme_transition_only_triggers_on_visual_change_and_skips_first_boot_and_reduce_motion(
    cx: &mut TestAppContext,
) {
    let _locale = lock_component_locale_for_test();
    cx.update(|app| {
        theme::init_kit(app);
        theme::update(app, Style::default(), WindowAppearance::Dark);
    });
    let cx = mount(cx, |window, app| {
        theme_crossfade_veil(window.rem_size() * 8., window, app)
    });
    let state = |cx: &mut VisualTestContext| {
        cx.update(|_, app| {
            app.try_global::<ThemeTransitionState>()
                .copied()
                .unwrap_or_default()
        })
    };
    let apply = |cx: &mut VisualTestContext, style: &Style| {
        cx.update(|window, app| {
            window.simulate_next_frame(app);
            theme::update(app, style.clone(), WindowAppearance::Dark);
            assert_eq!(Style::current(app), *style);
        });
        cx.run_until_parked();
    };
    assert!(!state(cx).active);
    let mut style = Style::default().with_language(Language::En);
    apply(cx, &style);
    style.size = 18;
    apply(cx, &style);
    assert!(!state(cx).active && quads(cx).is_empty());
    assert_eq!(tick(cx, 100), 0);
    let previous = cx.update(|_, app| (app.theme().background, theme::rail_surface(app)));
    style.color_scheme = Preference::Light;
    apply(cx, &style);
    let start = state(cx);
    assert!(start.active);
    assert_eq!((start.prev_background, start.prev_rail), previous);
    assert_eq!(quads(cx).len(), 2);
    let alpha = |cx: &mut VisualTestContext| quads(cx)[0].background.as_solid().unwrap().a;
    let initial = alpha(cx);
    assert!((initial - 0.85).abs() < 0.001);
    assert!(tick(cx, 90) > 0);
    assert!(alpha(cx) > 0. && alpha(cx) < initial);
    apply(cx, &style);
    assert_eq!(state(cx).generation, start.generation);
    style.color_scheme = Preference::Dark;
    for palette in [
        DarkTheme::CatppuccinMocha,
        DarkTheme::EverforestDark,
        DarkTheme::TokyoNight,
    ] {
        let prior = state(cx).generation;
        style.dark_theme = palette;
        apply(cx, &style);
        assert_eq!(state(cx).generation, prior + 1);
        cx.update(|_, app| {
            assert_eq!(
                app.theme().theme_name().as_ref(),
                palette.theme_name().unwrap()
            )
        });
        assert!(tick(cx, 40) > 0);
    }
    assert!(tick(cx, 150) > 0);
    assert!(quads(cx).is_empty() && !state(cx).active);
    assert!(cx.debug_bounds("studio-theme-crossfade").is_none());
    assert_eq!(tick(cx, 500), 0);
    style.color_scheme = Preference::Light;
    apply(cx, &style);
    assert!(state(cx).active);
    style.reduce_motion = true;
    style.color_scheme = Preference::Dark;
    apply(cx, &style);
    assert!(!state(cx).active && quads(cx).is_empty());
    assert_eq!(tick(cx, 500), 0);
}

#[gpui::test]
fn live_pulse_dot_is_static_under_reduce_motion_and_empty_when_idle(cx: &mut TestAppContext) {
    let active = Rc::new(Cell::new(false));
    let renders = Rc::new(Cell::new(0));
    let cx = mount(cx, {
        let active = active.clone();
        let renders = renders.clone();
        move |_, app| {
            renders.set(renders.get() + 1);
            live_pulse_dot("live", active.get(), app.theme().primary, app)
        }
    });
    assert!(quads(cx).is_empty());
    assert_eq!(tick(cx, 500), 0);
    active.set(true);
    redraw(cx, false);
    // GPUI splits rounded fills and borders into multiple masked strips.
    let dot = cx.update(|_, app| app.theme().primary);
    let halo_alpha = |cx: &mut VisualTestContext| {
        quads(cx)
            .into_iter()
            .find(|q| q.border_widths != Default::default())
            .map(|q| q.border_color.a)
    };
    let alpha = halo_alpha(cx).expect("live halo");
    assert!((alpha - dot.a * 0.55).abs() < 0.001);
    let mounted = renders.get();
    assert_eq!(tick(cx, 30), 0, "no uncapped frame request");
    assert_eq!(renders.get(), mounted);
    tick(cx, 20);
    assert!(renders.get() > mounted, "a timed wake drives the halo");
    assert!(halo_alpha(cx).unwrap() < alpha);
    redraw(cx, true);
    let reduced = renders.get();
    assert!(halo_alpha(cx).is_none());
    assert!(
        quads(cx)
            .iter()
            .any(|q| q.background.as_solid() == Some(dot))
    );
    assert_eq!(tick(cx, 2_000), 0);
    assert_eq!(renders.get(), reduced);
    redraw(cx, false);
    active.set(false);
    redraw(cx, false);
    let idle = renders.get();
    assert!(quads(cx).is_empty());
    assert_eq!(tick(cx, 2_000), 0);
    assert_eq!(renders.get(), idle);
}

#[gpui::test]
fn presence_slide_fade_reverses_mid_flight_and_settles_immediately_under_reduce_motion(
    cx: &mut TestAppContext,
) {
    let present = Rc::new(Cell::new(true));
    let sample = Rc::new(Cell::new(None));
    let cx = mount(cx, {
        let present = present.clone();
        let sample = sample.clone();
        move |window, app| {
            sample.set(presence_slide_fade(
                "notice",
                present.get(),
                point(Pixels::default(), -window.rem_size()),
                window,
                app,
            ));
            Empty.into_any_element()
        }
    });
    assert_eq!(sample.get().unwrap().opacity, 0.);
    assert!(tick(cx, 45) > 0);
    let entering = sample.get().unwrap();
    assert!(entering.opacity > 0. && entering.opacity < 1.);
    present.set(false);
    redraw(cx, false);
    assert_eq!(sample.get(), Some(entering));
    assert!(tick(cx, 35) > 0);
    let exiting = sample.get().unwrap();
    assert!(exiting.opacity < entering.opacity && exiting.opacity > 0.);
    present.set(true);
    redraw(cx, false);
    assert_eq!(sample.get(), Some(exiting));
    assert!(tick(cx, 150) > 0);
    assert_eq!(sample.get(), Some(SlideFadeSample::default()));
    assert_eq!(tick(cx, 500), 0);
    present.set(false);
    redraw(cx, false);
    assert!(tick(cx, 50) > 0);
    redraw(cx, true);
    assert!(sample.get().is_none());
    assert_eq!(tick(cx, 500), 0);
    present.set(true);
    redraw(cx, true);
    assert_eq!(sample.get(), Some(SlideFadeSample::default()));
    assert_eq!(tick(cx, 500), 0);
}

#[gpui::test]
fn thumbnail_and_metrics_settle_once_with_exact_counts(cx: &mut TestAppContext) {
    let target = Rc::new(Cell::new(0));
    let values = Rc::new(Cell::new((0, 0.)));
    let cx = mount(cx, {
        let target = target.clone();
        let values = values.clone();
        move |window, app| {
            values.set((
                animated_count("count", target.get(), window, app),
                thumb_fade_opacity("decoded", window, app),
            ));
            Empty.into_any_element()
        }
    });
    assert_eq!(values.get(), (0, 0.));
    target.set(16_777_217); // Not exactly representable by an f32.
    redraw(cx, false);
    assert!(tick(cx, 55) > 0);
    let (count, opacity) = values.get();
    assert!((1..target.get()).contains(&count));
    assert!(opacity > 0. && opacity < 1.);
    assert!(tick(cx, 150) > 0);
    assert_eq!(values.get(), (target.get(), 1.));
    redraw(cx, false);
    assert_eq!(tick(cx, 500), 0);
    target.set(-1);
    redraw(cx, true);
    assert_eq!(values.get(), (-1, 1.));
    assert_eq!(tick(cx, 500), 0);
    redraw(cx, false);
    assert_eq!(values.get(), (-1, 1.));
    assert_eq!(tick(cx, 0), 0, "the mounted thumbnail must not replay");
}

#[gpui::test]
fn offset_moves_the_hitbox_not_the_sibling_layout(cx: &mut TestAppContext) {
    let clicks = Rc::new(Cell::new(0));
    let cx = mount(cx, {
        let clicks = clicks.clone();
        move |window, app| {
            let clicks = clicks.clone();
            let button = div()
                .id("target")
                .size_4()
                .bg(app.theme().primary)
                .on_click(move |_, _, _| clicks.set(clicks.get() + 1));
            div()
                .flex()
                .flex_col()
                .child(offset(button, window.rem_size() * 2., Pixels::default()))
                .child(div().size_4().bg(app.theme().muted))
                .into_any_element()
        }
    });
    let rem = cx.update(|window, _| window.rem_size());
    let origin = point(rem * 0.5, rem * 0.5);
    let moved = point(rem * 2.5, rem * 0.5);
    let sibling = quads(cx)[1].bounds;
    cx.simulate_click(origin, Default::default());
    assert_eq!(clicks.get(), 0);
    cx.simulate_click(moved, Default::default());
    assert_eq!(clicks.get(), 1);
    redraw(cx, true);
    assert_eq!(quads(cx)[1].bounds, sibling);
    cx.simulate_click(origin, Default::default());
    assert_eq!(clicks.get(), 2);
}
