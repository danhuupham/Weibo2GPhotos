//! One gesture per pointer entry. Only the SVG moves, never the control or its hitbox.

use std::{cell::Cell, rc::Rc, time::Instant};

use gpui::{
    AnyElement, App, ElementId, IntoElement, RenderOnce, SharedString, Transformation, Window,
    point, prelude::*, radians, size,
};
use gpui_component::{ActiveTheme as _, Icon, IconName, button::Button, tooltip::Tooltip};

use super::HOVER_LIFT_REM;

#[derive(Clone, Copy, PartialEq)]
enum Gesture {
    Turn(f32),
    Tilt(f32),
    Nudge(f32, f32),
    Pulse(f32),
}

impl Gesture {
    fn transform(self, progress: f32, rem: gpui::Pixels) -> Transformation {
        // One-way turns end on a symmetry of the glyph. Other gestures come back.
        let beat = 4. * progress * (1. - progress);
        match self {
            Self::Turn(angle) => Transformation::rotate(radians(angle.to_radians() * progress)),
            Self::Tilt(angle) => Transformation::rotate(radians(angle.to_radians() * beat)),
            Self::Nudge(x, y) => {
                let distance = rem * HOVER_LIFT_REM * beat;
                Transformation::translate(point(distance * x, distance * y))
            }
            Self::Pulse(amount) => {
                let scale = 1. + amount * beat;
                Transformation::scale(size(scale, scale))
            }
        }
    }
}

/// Pairs a Kit icon or an embedded SVG with its hover gesture.
#[derive(Clone)]
pub struct HoverIcon {
    icon: Icon,
    gesture: Gesture,
}

impl From<Icon> for HoverIcon {
    fn from(icon: Icon) -> Self {
        Self {
            icon,
            gesture: Gesture::Pulse(0.12),
        }
    }
}

impl From<IconName> for HoverIcon {
    fn from(name: IconName) -> Self {
        use Gesture::{Nudge, Pulse, Tilt, Turn};
        let gesture = match name {
            IconName::RefreshCw => Turn(360.),
            IconName::Settings => Turn(60.),
            IconName::Plus => Turn(90.),
            IconName::Sun => Turn(45.),
            IconName::Moon | IconName::Palette => Tilt(-18.),
            IconName::FolderOpen | IconName::Delete => Tilt(-10.),
            IconName::FileText => Tilt(9.),
            IconName::ArrowLeft => Nudge(-1., 0.),
            IconName::ArrowRight | IconName::ChevronRight | IconName::Play => Nudge(1., 0.),
            IconName::ChevronDown => Nudge(0., 1.),
            IconName::GalleryVerticalEnd => Nudge(0., -1.),
            IconName::ExternalLink => Nudge(0.85, -0.85),
            IconName::Copy => Nudge(-0.7, -0.7),
            IconName::Close => Pulse(-0.12),
            _ => Pulse(0.12),
        };
        Self {
            icon: Icon::new(name),
            gesture,
        }
    }
}

impl HoverIcon {
    /// Tilt a custom glyph by the given angle in degrees, then return to rest.
    pub fn tilt(icon: Icon, degrees: f32) -> Self {
        Self {
            icon,
            gesture: Gesture::Tilt(degrees),
        }
    }

    /// Move a custom glyph vertically by one hover step, then return to rest.
    pub fn vertical(icon: Icon, down: bool) -> Self {
        Self {
            icon,
            gesture: Gesture::Nudge(0., if down { 1. } else { -1. }),
        }
    }

    /// Bind the icon and its pointer listener to the same native control.
    pub fn bind(
        self,
        id: impl Into<ElementId>,
        window: &mut Window,
        cx: &App,
    ) -> (Icon, impl Fn(&bool, &mut Window, &mut App) + 'static) {
        type Play = Rc<Cell<Option<(Instant, Gesture)>>>;
        let play = window.with_global_id(id.into(), |key, window| {
            window.with_element_state(key, |play: Option<Play>, _| {
                let play = play.unwrap_or_default();
                (play.clone(), play)
            })
        });
        let Self { mut icon, gesture } = self;
        if let Some((start, previous)) = play.get() {
            let tokens = cx.theme().motion_tokens();
            let duration = match gesture {
                Gesture::Turn(360.) => tokens.duration_slow * 2,
                Gesture::Turn(_) | Gesture::Tilt(_) => tokens.duration_normal * 2,
                _ => tokens.duration_slow,
            };
            let elapsed = cx
                .background_executor()
                .now()
                .saturating_duration_since(start);
            if cx.reduce_motion() || previous != gesture || elapsed >= duration {
                play.set(None);
            } else {
                let progress = tokens
                    .easing_move
                    .sample(elapsed.as_secs_f32() / duration.as_secs_f32());
                icon = icon.transform(gesture.transform(progress, window.rem_size()));
                window.request_animation_frame();
            }
        }
        let owner = window.current_view();
        (icon, move |inside, _, cx| {
            // A theme swap can put a new glyph under a stationary pointer.
            if *inside
                && !cx.reduce_motion()
                && play.get().is_none()
                && !cx
                    .try_global::<super::ThemeTransitionState>()
                    .is_some_and(|s| s.active)
            {
                play.set(Some((cx.background_executor().now(), gesture)));
                cx.notify(owner);
            }
        })
    }
}

/// Finish a Kit button with a moving icon, retaining Kit's sizing and disabled/loading guards.
pub trait HoverIconExt {
    /// Describe a changed button state without replacing its command name or showing a tooltip.
    fn accessible_description(self, description: impl Into<SharedString>) -> Self;

    /// Set the hint and accessible description for a button that already has a name.
    fn icon_tooltip(self, label: impl Into<SharedString>) -> Self;

    /// Attach this last, after sizing, accessibility and click handling.
    fn hover_icon(self, icon: impl Into<HoverIcon>) -> AnyElement;
}

// Kit's Button wraps a stateful base button but only forwards InteractiveElement.
struct ButtonHint(Button);

impl InteractiveElement for ButtonHint {
    fn interactivity(&mut self) -> &mut gpui::Interactivity {
        self.0.interactivity()
    }
}

impl StatefulInteractiveElement for ButtonHint {}

impl HoverIconExt for Button {
    fn accessible_description(self, description: impl Into<SharedString>) -> Self {
        ButtonHint(self).aria_description(description).0
    }

    fn icon_tooltip(self, label: impl Into<SharedString>) -> Self {
        // Kit 1.2's managed tooltip takes the only hover listener. Use GPUI's separate slot.
        let label = label.into();
        ButtonHint(self)
            .aria_description(label.clone())
            .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
            .0
    }

    fn hover_icon(self, icon: impl Into<HoverIcon>) -> AnyElement {
        IconButton {
            button: self,
            icon: icon.into(),
        }
        .into_any_element()
    }
}

#[derive(IntoElement)]
struct IconButton {
    button: Button,
    icon: HoverIcon,
}

impl RenderOnce for IconButton {
    fn render(mut self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Some(id) = self.button.interactivity().element_id.clone() else {
            return self.button.icon(self.icon.icon);
        };
        let (icon, hover) = self.icon.bind(id, window, cx);
        self.button.icon(icon).on_hover(hover)
    }
}
