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
        self.destination = (!cx.reduce_motion()).then_some(tab);
        cx.notify();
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
        // The native clock wakes this leaf at most four times in the fast token
        // interval. No outgoing workspace or gallery data is retained.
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
