use gpui::{
    AnyElement, App, Bounds, ElementId, Entity, Hsla, Pixels, Point, SharedString, Window, size,
};
use gpui_component::chart::PieChart;
use gpui_component::plot::{IntoPlot, Plot, PlotAppear, PlotHover, TooltipState};
use w2g_studio_core::input::number;

use super::status_share;

#[derive(Default)]
pub(super) struct StatusHover {
    pub(super) slice: Option<usize>,
    pub(super) legend: Option<SharedString>,
}

pub(super) struct StatusSlice {
    pub(super) count: i64,
    pub(super) name: SharedString,
    pub(super) color: Hsla,
}

/// Keep Kit's hit testing, hover motion and tooltip in the same fitted ring.
#[derive(IntoPlot)]
pub(super) struct StatusRing {
    chart: PieChart<StatusSlice>,
    hover: Option<Entity<StatusHover>>,
}

impl StatusRing {
    pub(super) fn new(
        slices: impl Iterator<Item = StatusSlice>,
        total: i64,
        hover: Option<Entity<StatusHover>>,
    ) -> Self {
        let chart = PieChart::new(slices)
            .value(|slice| slice.count as f32)
            .color(|slice| slice.color)
            .tooltip_name(|slice| slice.name.clone())
            .tooltip_value(move |slice, _, _| {
                format!(
                    "{} ({})",
                    number(slice.count),
                    status_share(slice.count, total)
                )
                .into()
            })
            .inner_radius_ratio(0.72);
        Self { chart, hover }
    }
}

// Kit derives the outer radius from height alone. Fit the shorter axis and
// leave its built-in allowance for the lifted slice on every side.
fn ring_bounds(slot: Bounds<Pixels>) -> Bounds<Pixels> {
    let side = slot.size.width.min(slot.size.height);
    Bounds::centered_at(slot.center(), size(side, side))
}

impl Plot for StatusRing {
    fn id(&self) -> Option<ElementId> {
        Some("photo-status-donut".into())
    }

    fn interactive(&self) -> bool {
        self.hover.is_some()
    }

    fn appear(&mut self, appear: PlotAppear, window: &mut Window, cx: &mut App) {
        Plot::appear(&mut self.chart, appear, window, cx);
    }

    fn appear_generation(&self) -> Option<u64> {
        self.chart.appear_generation()
    }

    fn paint(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        self.chart.paint(ring_bounds(bounds), window, cx);
    }

    fn tooltip_state(
        &self,
        position: Point<Pixels>,
        bounds: Bounds<Pixels>,
        cx: &App,
    ) -> Option<TooltipState> {
        let ring = ring_bounds(bounds);
        self.chart
            .tooltip_state(position + bounds.origin - ring.origin, ring, cx)
    }

    fn hover(&mut self, hover: Option<&PlotHover>, window: &mut Window, cx: &mut App) {
        self.chart.hover(hover, window, cx);
        let slice = hover
            .filter(|hover| hover.is_hovered())
            .map(|hover| hover.state().index);
        if let Some(state) = &self.hover
            && state.read(cx).slice != slice
        {
            let state = state.clone();
            cx.defer(move |cx| {
                state.update(cx, |state, cx| {
                    state.slice = slice;
                    cx.notify();
                })
            });
        }
    }

    fn tooltip(
        &self,
        state: &TooltipState,
        cursor: Point<Pixels>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        self.chart.tooltip(state, cursor, bounds, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[gpui::test]
    fn status_ring_appears_once_across_client_area_leave_and_reentry(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::ui_tests::tick;
        use gpui::{div, prelude::*};
        use gpui_component::ActiveTheme as _;

        struct Ring {
            pointer_in_client_area: bool,
        }
        impl Render for Ring {
            fn render(
                &mut self,
                window: &mut Window,
                cx: &mut gpui::Context<'_, Self>,
            ) -> impl IntoElement {
                let hover = self
                    .pointer_in_client_area
                    .then(|| window.use_keyed_state("hover", cx, |_, _| StatusHover::default()));
                let slice = StatusSlice {
                    count: 1,
                    name: "Uploaded".into(),
                    color: cx.theme().primary,
                };
                div()
                    .size_full()
                    .child(StatusRing::new(std::iter::once(slice), 1, hover))
            }
        }
        cx.update(gpui_component::init);
        let (view, win) = cx.add_window_view(|_, _| Ring {
            pointer_in_client_area: true,
        });
        win.run_until_parked();
        assert!(tick(win, 200) > 0);
        assert!(tick(win, 1000) > 0);
        assert_eq!(tick(win, 500), 0);

        // Native title-bar crossings change pointer eligibility, not the data or pane.
        // Test backends do not issue native client-area enter/leave notifications.
        for inside in [false, true, false, true] {
            if inside {
                win.update(|window, _| window.activate_window());
            } else {
                win.deactivate_window();
            }
            view.update(win, |view, cx| {
                view.pointer_in_client_area = inside;
                cx.notify();
            });
            win.run_until_parked();
            // PlotElement can request a frame to update hitbox visibility, but
            // an already completed sweep must not keep requesting more.
            tick(win, 50);
            assert_eq!(tick(win, 50), 0, "unexpected repaint after inside={inside}");
        }

        cx.update(|app| app.set_reduce_motion(true));
        let (_, reduced) = cx.add_window_view(|_, _| Ring {
            pointer_in_client_area: true,
        });
        reduced.run_until_parked();
        tick(reduced, 50);
        assert_eq!(tick(reduced, 50), 0, "reduced motion must skip the sweep");
    }

    #[test]
    fn outside_the_window_the_ring_has_identity_but_no_tooltip_hitbox() {
        let ring = StatusRing::new(std::iter::empty(), 0, None);
        assert!(
            !ring.interactive(),
            "stale native cursor must not hit the plot"
        );
        assert_eq!(ring.id(), Some("photo-status-donut".into()));
    }
}
