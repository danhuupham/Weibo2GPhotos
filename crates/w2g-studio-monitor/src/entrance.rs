//! Monitor list slots and inline feedback share one short, bounded entrance.

use gpui::{AnyElement, App, IntoElement, Pixels, RenderOnce, Window, div, point, prelude::*};
use gpui_component::ActiveTheme as _;
use w2g_studio_core::motion::{self, MotionOffset, SlideFadeSample};

/// Sample slots at the pane, not inside virtualized cells: scrolling, filtering and
/// refreshes must not remount a sequence or start one for a newly visible row.
#[derive(Default)]
pub(crate) struct ListEntrance {
    loaded_epoch: u64,
    slots: Vec<SlideFadeSample>,
}

impl ListEntrance {
    pub(crate) fn loaded(&mut self, count: usize) {
        if self.loaded_epoch == 0 {
            self.loaded_epoch += 1;
            self.slots.resize(
                count.min(motion::STAGGER_CAP_LIST),
                SlideFadeSample::default(),
            );
        }
    }

    pub(crate) fn sample(&mut self, name: &str, window: &mut Window, cx: &mut App) {
        for (ix, slot) in self.slots.iter_mut().enumerate() {
            *slot = motion::stagger_enter(
                format!("{name}-{}-{ix}", self.loaded_epoch),
                ix,
                motion::STAGGER_CAP_LIST,
                motion::STAGGER_STEP_LIST,
                point(Pixels::default(), window.rem_size() * 0.25),
                motion::fast_enter_transition(cx),
                window,
                cx,
            );
        }
        if self.slots.iter().all(|slot| slot.settled) {
            self.slots.clear();
        }
    }

    pub(crate) fn slot(&self, ix: usize) -> Option<SlideFadeSample> {
        self.slots.get(ix).copied().filter(|slot| !slot.settled)
    }

    pub(crate) fn row(&self, ix: usize, row: impl Styled + IntoElement) -> AnyElement {
        match self.slot(ix) {
            Some(slot) => {
                MotionOffset::new(row.opacity(slot.opacity), slot.offset).into_any_element()
            }
            None => row.into_any_element(),
        }
    }
}

#[derive(IntoElement)]
pub(crate) struct Banner {
    id: &'static str,
    content: AnyElement,
}

impl Banner {
    pub(crate) fn new(id: &'static str, content: impl IntoElement) -> Self {
        Self {
            id,
            content: content.into_any_element(),
        }
    }
}

impl RenderOnce for Banner {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        // Removed notices must also immediately lose their Retry action and accessible text.
        let distance = cx
            .theme()
            .motion_tokens()
            .distance_short
            .to_pixels(window.rem_size());
        let sample = motion::presence_slide_fade(
            self.id,
            true,
            point(Pixels::default(), -distance),
            window,
            cx,
        )
        .unwrap_or_default();
        MotionOffset::new(
            div().w_full().opacity(sample.opacity).child(self.content),
            sample.offset,
        )
    }
}
