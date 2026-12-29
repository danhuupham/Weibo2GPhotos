//! A short cue under the new workspace heading, painted on the existing toolbar divider.

use gpui::prelude::*;
use gpui::{Context, ElementId, Empty, Render, Window, div, rems};
use gpui_component::ActiveTheme as _;
use w2g_studio_core::motion::{Easing, Sequence, Transition};
use w2g_studio_core::route::Workspace;

#[derive(Default)]
pub(super) struct NavigationCue {
    destination: Option<Workspace>,
    generation: u64,
}

impl NavigationCue {
    pub(super) fn enter(&mut self, page: Workspace, cx: &mut Context<'_, Self>) {
        if cx.reduce_motion() {
            self.destination = None;
        } else if self.destination != Some(page) {
            self.destination = Some(page);
            self.generation = self.generation.wrapping_add(1);
            cx.notify();
        }
    }
}

impl Render for NavigationCue {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        if cx.reduce_motion() || self.destination.is_none() {
            self.destination = None;
            return Empty.into_any_element();
        }
        let duration = cx.theme().motion_tokens().duration_normal;
        let sample = Sequence::new(
            ElementId::from(("workspace-nav-cue", self.generation)),
            0_f32,
        )
        .with_step(1., Transition::new(duration).easing(Easing::Linear))
        .sample(window, cx);
        if sample.is_finished() {
            self.destination = None;
            return Empty.into_any_element();
        }
        let progress = sample.into_value();
        let motion = cx.theme().motion_tokens();
        let width = 0.75 + (2.5 - 0.75) * motion.easing_enter.sample(progress);
        let alpha = 0.85 * (1. - motion.easing_exit.sample(progress));
        div()
            .absolute()
            .left_5()
            .bottom_0()
            .w(rems(width))
            .h_0p5()
            .rounded_full()
            .debug_selector(|| "workspace-nav-cue".into())
            .bg(cx.theme().list_highlight_foreground.opacity(alpha))
            .into_any_element()
    }
}

#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
mod tests {
    use super::*;
    use gpui::{Entity, TestAppContext, VisualTestContext};
    use std::{cell::Cell, rc::Rc};

    struct CueHost {
        cue: Entity<NavigationCue>,
        renders: Rc<Cell<usize>>,
    }

    impl Render for CueHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            div().relative().size_full().child(self.cue.clone())
        }
    }

    #[gpui::test]
    fn every_workspace_cue_glides_then_stops_and_respects_reduced_motion(cx: &mut TestAppContext) {
        let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
        cx.update(gpui_component::init);
        let clock = cx.background_executor.clone();
        let renders = Rc::new(Cell::new(0));
        let (host, cx) = cx.add_window_view(|_, cx| CueHost {
            cue: cx.new(|_| NavigationCue::default()),
            renders: Rc::clone(&renders),
        });
        let cue = host.read_with(cx, |host, _| host.cue.clone());
        let wakes = Rc::new(Cell::new(0));
        let _subscription = cx.update(|_, app| {
            let wakes = Rc::clone(&wakes);
            app.observe(&cue, move |_, _| wakes.set(wakes.get() + 1))
        });
        let enter = |destination, cx: &mut VisualTestContext| {
            cue.update(cx, |cue, cx| cue.enter(destination, cx));
            cx.run_until_parked();
        };
        let tick = |duration, cx: &mut VisualTestContext| {
            clock.advance_clock(duration);
            let callbacks = cx.update(Window::simulate_next_frame);
            cx.run_until_parked();
            callbacks
        };
        let duration = cx.update(|_, app| app.theme().motion_tokens().duration_normal);
        let assert_idle = |cx: &mut VisualTestContext| {
            assert!(cx.debug_bounds("workspace-nav-cue").is_none());
            assert!(cue.read_with(cx, |cue, _| cue.destination.is_none()));
            let settled = (wakes.get(), renders.get());
            assert_eq!(tick(duration, cx), 0);
            assert_eq!((wakes.get(), renders.get()), settled);
        };
        let painted = |cx: &mut VisualTestContext| {
            let width = cx.debug_bounds("workspace-nav-cue").unwrap().size.width;
            let alpha =
                cx.update(|window, _| window.painted_quads()[0].background.as_solid().unwrap().a);
            (width, alpha)
        };
        let destinations = [
            Workspace::Dashboard,
            Workspace::Photos,
            Workspace::Albums,
            Workspace::AlbumStatus,
            Workspace::Issues,
            Workspace::History,
            Workspace::Settings,
        ];
        for destination in destinations {
            enter(destination, cx);
            let start = painted(cx);
            assert!(tick(duration / 8, cx) > 0);
            let early = painted(cx);
            assert!(early.0 > start.0 && early.1 < start.1);
            enter(destination, cx);
            assert_eq!(painted(cx), early, "refresh must not restart the cue");
            assert!(tick(duration / 8 * 3, cx) > 0);
            let mid = painted(cx);
            assert!(mid.0 > early.0 && mid.1 < early.1 && mid.1 > 0.);
            assert!(tick(duration / 2, cx) > 0);
            assert_idle(cx);
        }
        enter(Workspace::History, cx);
        let start = painted(cx);
        tick(duration / 2, cx);
        enter(Workspace::Albums, cx);
        enter(Workspace::History, cx);
        assert_eq!(painted(cx), start, "a new visit replays the cue");
        cx.update(|window, app| {
            window.simulate_next_frame(app);
            app.set_reduce_motion(true);
            window.refresh();
        });
        cx.run_until_parked();
        assert_idle(cx);
        let reduced = (wakes.get(), renders.get());
        for destination in destinations {
            enter(destination, cx);
            assert_idle(cx);
        }
        assert_eq!((wakes.get(), renders.get()), reduced);
    }
}
