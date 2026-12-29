use gpui::{
    AnyElement, App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, IntoElement,
    LayoutId, Pixels, Point, Window, point,
};

/// Moves paint, accessibility bounds and hit testing without changing scroll extents.
pub struct MotionOffset {
    child: AnyElement,
    offset: Point<Pixels>,
}

impl MotionOffset {
    pub fn new(child: impl IntoElement, offset: Point<Pixels>) -> Self {
        Self {
            child: child.into_any_element(),
            offset,
        }
    }
}

/// Applies horizontal and vertical travel to a child after layout.
pub fn offset(child: impl IntoElement, dx: Pixels, dy: Pixels) -> MotionOffset {
    MotionOffset::new(child, point(dx, dy))
}

impl Element for MotionOffset {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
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
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if self.offset == Point::default() || cx.reduce_motion() {
            self.child.prepaint(window, cx);
        } else {
            window.with_element_offset(self.offset, |window| self.child.prepaint(window, cx));
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}
