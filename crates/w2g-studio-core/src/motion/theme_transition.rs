use gpui::{AnyElement, App, ElementId, Empty, Global, Hsla, Pixels, Window, div, prelude::*};
use gpui_component::ActiveTheme as _;

use super::{Sequence, Transition};

/// The prior Studio surfaces, retained only for the current palette transition.
#[derive(Clone, Copy, Debug, Default)]
#[non_exhaustive]
pub struct ThemeTransitionState {
    pub prev_background: Hsla,
    pub prev_rail: Hsla,
    pub generation: u64,
    pub active: bool,
}

impl Global for ThemeTransitionState {}

impl ThemeTransitionState {
    pub(crate) fn start(cx: &mut App, prev_background: Hsla, prev_rail: Hsla) {
        let generation = cx
            .try_global::<Self>()
            .map_or(1, |state| state.generation.wrapping_add(1));
        cx.set_global(Self {
            prev_background,
            prev_rail,
            generation,
            active: true,
        });
    }

    pub(crate) fn cancel(cx: &mut App) {
        if cx.try_global::<Self>().is_some_and(|state| state.active) {
            cx.global_mut::<Self>().active = false;
        }
    }
}

/// Paints the outgoing rail and workspace over the new theme, below Kit's modal layers.
pub fn theme_crossfade_veil(rail_width: Pixels, window: &mut Window, cx: &mut App) -> AnyElement {
    let Some(state) = cx
        .try_global::<ThemeTransitionState>()
        .copied()
        .filter(|s| s.active)
    else {
        return Empty.into_any_element();
    };
    if cx.reduce_motion() {
        ThemeTransitionState::cancel(cx);
        return Empty.into_any_element();
    }
    let motion = cx.theme().motion_tokens();
    let policy = Transition::new(motion.duration_normal).easing(motion.easing_exit.clone());
    let id = ElementId::from(("studio-theme-crossfade", state.generation));
    let sample = Sequence::new(id, 1_f32)
        .with_step(0., policy)
        .sample(window, cx);
    if sample.is_finished() {
        ThemeTransitionState::cancel(cx);
        return Empty.into_any_element();
    }
    let alpha = (sample.into_value() * 0.85).clamp(0., 1.);
    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .flex()
        .debug_selector(|| "studio-theme-crossfade".into())
        .child(
            div()
                .w(rail_width)
                .flex_none()
                .bg(state.prev_rail.opacity(alpha)),
        )
        .child(div().flex_1().bg(state.prev_background.opacity(alpha)))
        .into_any_element()
}
