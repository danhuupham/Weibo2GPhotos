use gpui::{
    AnyElement, App, Bounds, ElementId, Entity, Hsla, Pixels, Point, SharedString, Window, size,
};
use gpui_component::chart::PieChart;
use gpui_component::plot::{IntoPlot, Plot, PlotHover, TooltipState};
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
        self.hover.as_ref().map(|_| "photo-status-donut".into())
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

    #[test]
    fn leaving_the_window_drops_kits_cached_plot_cursor() {
        let ring = StatusRing::new(std::iter::empty(), 0, None);
        assert!(ring.id().is_none());
    }
}
