use std::{cell::RefCell, collections::HashMap, rc::Rc};

use gpui::{
    App, Bounds, ContentMask, Edges, Element, ElementId, GlobalElementId, Hsla, InspectorElementId,
    LayoutId, Pixels, Position, Style, Window, point, quad, size,
};

use super::{spring, spring_rail};

/// Geometry shared by the rail's prepaint probes and its trailing indicator sibling.
#[derive(Clone, Default)]
pub struct RailSlots(Rc<RefCell<RailSlotsInner>>);

#[derive(Default)]
struct RailSlotsInner {
    container: Option<Bounds<Pixels>>,
    items: HashMap<usize, Bounds<Pixels>>,
}

impl RailSlots {
    pub fn record_container(&self, bounds: Bounds<Pixels>) {
        self.0.borrow_mut().container = Some(bounds);
    }

    pub fn record_item(&self, index: usize, bounds: Bounds<Pixels>) {
        self.0.borrow_mut().items.insert(index, bounds);
    }

    fn take_active(&self, index: usize) -> Option<(Bounds<Pixels>, Bounds<Pixels>)> {
        let mut slots = self.0.borrow_mut();
        let active = slots.items.get(&index).copied();
        // A compact rail may omit probes next frame. Never reuse an old row's bounds.
        slots.items.clear();
        slots.container.take().zip(active)
    }
}

/// Paints a spring-driven accent after the rail, without adding a hitbox or tab stop.
pub struct RailIndicator {
    id: ElementId,
    slots: RailSlots,
    active_index: usize,
    color: Hsla,
}

impl RailIndicator {
    pub fn new(
        id: impl Into<ElementId>,
        slots: RailSlots,
        active_index: usize,
        color: Hsla,
    ) -> Self {
        Self {
            id: id.into(),
            slots,
            active_index,
            color,
        }
    }
}

struct RailState {
    active_index: usize,
    moving: bool,
}

impl Element for RailIndicator {
    type RequestLayoutState = ();
    type PrepaintState = Option<(Bounds<Pixels>, Bounds<Pixels>)>;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            position: Position::Absolute,
            inset: Edges::all(Pixels::default().into()),
            ..Style::default()
        };
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let (container, item) = self.slots.take_active(self.active_index)?;
        let rem = window.rem_size();
        let inset = rem * 0.375;
        let target_top = item.top() + inset;
        let target_height = (item.size.height - inset * 2.).max(rem * 0.5);
        window.with_element_state(global_id?, |previous: Option<RailState>, window| {
            let travel = previous
                .is_some_and(|state| state.moving || state.active_index != self.active_index);
            // Base builds GPUI's SpringConfig from the private response and damping
            // tokens and carries velocity across retargets. Idle resizes must snap.
            let policy = spring_rail(cx).with_travel(travel);
            let top = spring("rail-top", target_top, policy, window, cx);
            let height = spring("rail-height", target_height, policy, window, cx);
            let state = RailState {
                active_index: self.active_index,
                moving: top != target_top || height != target_height,
            };
            let origin = point(container.left() + rem * 0.125, top);
            let pill = Bounds::new(origin, size(rem * 0.1875, height));
            (Some((container, pill)), state)
        })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        geometry: &mut Self::PrepaintState,
        window: &mut Window,
        _: &mut App,
    ) {
        if let Some((container, pill)) = *geometry {
            window.with_content_mask(Some(ContentMask { bounds: container }), |window| {
                window.paint_quad(quad(
                    pill,
                    pill.size.width / 2.,
                    self.color,
                    0.,
                    self.color,
                    Default::default(),
                ));
            });
        }
    }
}
