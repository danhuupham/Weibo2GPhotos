//! A short cue under the new workspace heading, painted on the existing toolbar divider.

use gpui::prelude::*;
use gpui::{Animation, AnimationExt, Context, Empty, Render, Window, div, px};
use gpui_component::ActiveTheme as _;
use w2g_studio_core::route::Workspace;

#[derive(Default)]
pub(super) struct NavigationCue {
    destination: Option<Workspace>,
}

impl NavigationCue {
    pub(super) fn enter(&mut self, tab: Workspace, cx: &mut Context<'_, Self>) {
        // GPUI's uncached workspace still lays out the whole window at a
        // cue wake. Keep charts, galleries and rosters on immediate selection.
        let animated = matches!(
            tab,
            Workspace::Issues | Workspace::History | Workspace::Settings
        );
        let destination = (animated && !cx.reduce_motion()).then_some(tab);
        if self.destination != destination {
            self.destination = destination;
            cx.notify();
        }
    }
}

impl Render for NavigationCue {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        // Dropping the keyed animation cancels its pending wake. Turning motion
        // back on must not replay a navigation that has already happened.
        if cx.reduce_motion() {
            self.destination = None;
        }
        let Some(tab) = self.destination else {
            return Empty.into_any_element();
        };
        let theme = cx.theme();
        let motion = theme.motion_tokens();
        let easing = motion.easing_exit.clone();
        let color = theme.list_highlight_foreground;
        // At most four stepped notifications in the fast token interval.
        // No outgoing workspace or data is retained.
        div()
            .absolute()
            .left_5()
            .bottom_0()
            .w_8()
            .h(px(2.))
            .rounded_full()
            .debug_selector(|| "workspace-nav-cue".into())
            .with_animation(
                tab.label(),
                Animation::new(motion.duration_fast)
                    .with_steps(4)
                    .with_easing(move |p| easing.sample(p)),
                move |line, p| line.bg(color.opacity((1. - p) * 0.72)),
            )
            .into_any_element()
    }
}

#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
mod tests {
    use super::*;
    use gpui::{Entity, TestAppContext, VisualTestContext};
    use std::{cell::Cell, rc::Rc, time::Duration};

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
    fn library_routes_cancel_the_cue_without_extra_full_window_renders(cx: &mut TestAppContext) {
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
            host.update(cx, |host, cx| {
                host.cue.update(cx, |cue, cx| cue.enter(destination, cx));
                cx.notify();
            });
            cx.run_until_parked();
        };
        let duration = cx.update(|_, app| app.theme().motion_tokens().duration_fast);
        for destination in [
            Workspace::Dashboard,
            Workspace::Photos,
            Workspace::Albums,
            Workspace::AlbumStatus,
        ] {
            enter(Workspace::History, cx);
            assert!(cx.debug_bounds("workspace-nav-cue").is_some());
            let initial = (wakes.get(), renders.get());
            clock.advance_clock(duration / 2);
            cx.run_until_parked();
            assert!(
                wakes.get() > initial.0 && renders.get() > initial.1,
                "control: a Kit cue really notifies and rerenders the window"
            );

            enter(destination, cx);
            assert!(
                cx.debug_bounds("workspace-nav-cue").is_none(),
                "{destination:?} must not mount a new animation"
            );
            let settled = (wakes.get(), renders.get());
            for _ in 0..4 {
                clock.advance_clock(duration / 4 + Duration::from_millis(1));
                cx.run_until_parked();
                assert_eq!(
                    (wakes.get(), renders.get()),
                    settled,
                    "{destination:?} kept an animation wake"
                );
            }
        }
    }
}
