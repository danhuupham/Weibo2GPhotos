//! Studio motion policies and paint-only travel shared by the shell and workspaces.
//! Sample during render with a stable, window-local identity per animated value.

mod icon;
mod offset;
mod rail;
mod theme_transition;

#[cfg(all(test, feature = "gpui-ui-test"))]
mod tests;

use std::{cell::Cell, rc::Rc, time::Duration};

use gpui::{
    Animation, AnimationExt, AnyElement, App, ElementId, Empty, Hsla, Pixels, Point, Window, div,
    prelude::*, rems,
};
pub use gpui_base::{Easing, Sequence, Transition, TransitionId, spring, transition};
use gpui_base::{
    MotionStatus, Presence, PresencePhase, Spring, Stagger, StaggerOrigin, transition_with_status,
};
use gpui_component::{ActiveTheme as _, ElementExt as _};
use w2g_desktop::types::{AppStateDto, LiveWatchState};

pub use icon::{HoverIcon, HoverIconExt};
pub use offset::{MotionOffset, offset};
pub use rail::{RailIndicator, RailSlots};
pub use theme_transition::{ThemeTransitionState, theme_crossfade_veil};

pub const STAGGER_CAP_LIST: usize = 16;
pub const STAGGER_CAP_GRID: usize = 20;
pub const STAGGER_CAP_LAUNCHER: usize = 12;
pub const STAGGER_STEP_GRID: Duration = Duration::from_millis(16);
pub const STAGGER_STEP_LIST: Duration = Duration::from_millis(20);
pub const STAGGER_STEP_CARD: Duration = Duration::from_millis(28);
pub const LIVE_PULSE_PERIOD: Duration = Duration::from_millis(1600);
pub const LIVE_PULSE_MAX_FPS: f32 = 24.;
pub const WORKSPACE_SLIDE_REM: f32 = 0.5;
pub const SUBTAB_SLIDE_REM: f32 = 0.35;
pub const LOUPE_SLIDE_REM: f32 = 0.75;
pub const HOVER_LIFT_REM: f32 = 0.09375;

pub fn enter_transition(cx: &App) -> Transition {
    let motion = cx.theme().motion_tokens();
    Transition::new(motion.duration_normal).easing(motion.easing_enter.clone())
}

pub fn fast_enter_transition(cx: &App) -> Transition {
    let motion = cx.theme().motion_tokens();
    Transition::new(motion.duration_fast).easing(motion.easing_enter.clone())
}

pub fn exit_transition(cx: &App) -> Transition {
    let motion = cx.theme().motion_tokens();
    Transition::new(motion.duration_fast).easing(motion.easing_exit.clone())
}

pub fn move_transition(cx: &App) -> Transition {
    let motion = cx.theme().motion_tokens();
    Transition::new(motion.duration_normal).easing(motion.easing_move.clone())
}

pub fn spring_tactile(cx: &App) -> Spring {
    cx.theme().motion_tokens().spring_control.with_damping(0.86)
}

pub fn spring_rail(cx: &App) -> Spring {
    cx.theme().motion_tokens().spring_move
}

/// Presentation for one frame, independent of the child's layout and semantics.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct SlideFadeSample {
    pub opacity: f32,
    pub offset: Point<Pixels>,
    pub settled: bool,
}

impl SlideFadeSample {
    fn at(progress: f32, from: Point<Pixels>, settled: bool) -> Self {
        let opacity = progress.clamp(0., 1.);
        Self {
            opacity,
            offset: from * (1. - opacity),
            settled,
        }
    }
}

impl Default for SlideFadeSample {
    fn default() -> Self {
        Self {
            opacity: 1.,
            offset: Point::default(),
            settled: true,
        }
    }
}

/// Plays one entrance per mounted ID. Change the ID to replay it.
pub fn enter_slide_fade(
    id: impl Into<TransitionId>,
    from_offset: Point<Pixels>,
    transition: Transition,
    window: &mut Window,
    cx: &mut App,
) -> SlideFadeSample {
    // Keep the mounted key settled: re-enabling motion must not replay this entrance.
    let transition = if cx.reduce_motion() {
        Transition::new(Duration::ZERO)
    } else {
        transition
    };
    let sample = Sequence::new(id, 0_f32)
        .with_step(1., transition)
        .sample(window, cx);
    SlideFadeSample::at(*sample.value(), from_offset, sample.is_finished())
}

/// Delay for a leading-edge cascade; positions outside the viewport cap never wait.
pub fn stagger_delay(index: usize, cap: usize, step: Duration) -> Duration {
    if index >= cap {
        return Duration::ZERO;
    }
    Stagger::new(step, StaggerOrigin::First).delay(index, cap)
}

/// Skips even keyed state allocation for rows beyond the entrance budget.
pub fn stagger_enter(
    id: impl Into<TransitionId>,
    index: usize,
    cap: usize,
    step: Duration,
    from_offset: Point<Pixels>,
    base: Transition,
    window: &mut Window,
    cx: &mut App,
) -> SlideFadeSample {
    if cx.reduce_motion() || index >= cap {
        return SlideFadeSample::default();
    }
    enter_slide_fade(
        id,
        from_offset,
        base.delay(stagger_delay(index, cap, step)),
        window,
        cx,
    )
}

/// Clips only during travel: a resting open disclosure must not clip outward focus rings.
pub fn reveal_vertical(
    id: impl Into<ElementId>,
    open: bool,
    child: impl FnOnce() -> AnyElement,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    if cx.reduce_motion() {
        return if open {
            child()
        } else {
            Empty.into_any_element()
        };
    }
    let id = id.into();
    let progress = spring(
        (id.clone(), "reveal"),
        if open { 1_f32 } else { 0. },
        cx.theme().motion_tokens().spring_control,
        window,
        cx,
    )
    .clamp(0., 1.);
    if !open && progress <= 0.001 {
        return Empty.into_any_element();
    }
    // Measure the unshrunk child even at rest. Freeze that height for the inert exit
    // snapshot; the spring already requests frames, so measurement never needs a wake.
    let height = window.with_global_id(id, |key, window| {
        window.with_element_state(key, |height: Option<Rc<Cell<Pixels>>>, _| {
            let height = height.unwrap_or_default();
            (height.clone(), height)
        })
    });
    div()
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .when(!open || progress < 0.999, |frame| {
            frame
                .h(height.get() * progress)
                .overflow_hidden()
                .opacity(progress)
        })
        .child(
            div()
                .flex_none()
                .w_full()
                .when(open, |body| {
                    body.on_prepaint(move |bounds, _, _| height.set(bounds.size.height))
                })
                .child(child()),
        )
        .into_any_element()
}

/// Keeps a reversible entrance or exit mounted until absence is settled.
pub fn presence_slide_fade(
    id: impl Into<TransitionId>,
    present: bool,
    from_offset: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) -> Option<SlideFadeSample> {
    let id = id.into();
    // Kit 1.2 samples the previous leg with the supplied curve on a reversal.
    // Keep its curve for that frame; both legs use the same fast duration.
    let was_present = window.with_global_id(id.clone().into(), |key, window| {
        window.with_element_state(key, |previous: Option<bool>, _| {
            (previous.unwrap_or(present), present)
        })
    });
    let policy = if was_present {
        fast_enter_transition(cx)
    } else {
        exit_transition(cx)
    };
    let sample = Presence::new(id, present)
        .transition(policy)
        .sample(window, cx);
    sample.should_render().then(|| {
        SlideFadeSample::at(
            sample.progress,
            from_offset,
            sample.phase == PresencePhase::Present,
        )
    })
}

/// Live Watch stays visible between polls, but only active work gets a halo.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LiveIndicator {
    Watching,
    Working,
}

impl LiveIndicator {
    pub fn watch(app: &AppStateDto) -> Option<Self> {
        if app.config_error.is_some() || !app.live_watch.enabled {
            return None;
        }
        match app.live_watch.state {
            LiveWatchState::Watching => Some(Self::Watching),
            LiveWatchState::Polling | LiveWatchState::Syncing => Some(Self::Working),
            _ => None,
        }
    }

    /// Animate long-running work directly in the scene. Even a child view's frame
    /// notifications would otherwise dirty its ancestors and rebuild an uncached gallery.
    pub fn dot(self, name: &'static str, cx: &App) -> gpui::Div {
        use gpui::{TimedTransformation, Transformation, size, svg};
        const RING: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 12 12"><circle cx="6" cy="6" r="5.5" fill="none" stroke="currentColor"/></svg>"#;
        let color = cx.theme().primary;
        dot_frame()
            .debug_selector(move || format!("{name}-dot"))
            .when(self == Self::Working && !cx.reduce_motion(), |dot| {
                dot.child(
                    svg()
                        .absolute()
                        .inset_0()
                        .size_full()
                        .data(RING)
                        .text_color(color)
                        .debug_selector(move || name.to_owned())
                        .with_timed_transformation(
                            TimedTransformation::new(LIVE_PULSE_PERIOD)
                                .from(Transformation::scale(size(0.5, 0.5)).with_alpha(0.55))
                                .to(Transformation::alpha(0.))
                                .with_easing(gpui::Easing::EaseInOut)
                                .with_max_fps(LIVE_PULSE_MAX_FPS),
                        ),
                )
            })
            .child(div().size_1p5().rounded_full().bg(color))
    }
}

fn dot_frame() -> gpui::Div {
    div()
        .relative()
        .flex_none()
        .size_3()
        .flex()
        .items_center()
        .justify_center()
}

/// Renders a live-work indicator with no timer when idle or motion is reduced.
pub fn live_pulse_dot(id: impl Into<ElementId>, active: bool, color: Hsla, cx: &App) -> AnyElement {
    if !active {
        return Empty.into_any_element();
    }
    dot_frame()
        .when(!cx.reduce_motion(), |dot| {
            let easing = cx.theme().motion_tokens().easing_move.clone();
            dot.child(
                div()
                    .absolute()
                    .rounded_full()
                    .border_1()
                    .border_color(color)
                    .with_animation(
                        id,
                        Animation::new(LIVE_PULSE_PERIOD)
                            .repeat()
                            .with_max_fps(LIVE_PULSE_MAX_FPS)
                            .with_easing(move |p| easing.sample(p)),
                        |halo, p| {
                            let inset = rems(0.1875 * (1. - p));
                            halo.top(inset)
                                .right(inset)
                                .bottom(inset)
                                .left(inset)
                                .opacity(0.55 * (1. - p))
                        },
                    ),
            )
        })
        .child(div().size_1p5().rounded_full().bg(color))
        .into_any_element()
}

/// Animates visible digits only. Always use the exact target for accessibility labels.
pub fn animated_count(
    id: impl Into<TransitionId>,
    target: i64,
    window: &mut Window,
    cx: &mut App,
) -> i64 {
    if cx.reduce_motion() {
        return target;
    }
    let sample = transition_with_status(id, target as f32, move_transition(cx), window, cx);
    match sample.status {
        MotionStatus::Idle | MotionStatus::Finished => target,
        _ => sample.value.round() as i64,
    }
}

/// Call only once a decoded thumbnail is available, using the image's stable key.
pub fn thumb_fade_opacity(id: impl Into<TransitionId>, window: &mut Window, cx: &mut App) -> f32 {
    enter_slide_fade(id, Point::default(), fast_enter_transition(cx), window, cx).opacity
}
