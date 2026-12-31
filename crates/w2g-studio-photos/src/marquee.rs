//! Pointer selection is a reversible, viewport-scoped gesture. Commit on release only.

use crate::{PhotoKey, PhotosPane, photo_key};
use gpui::prelude::*;
use gpui::{
    Bounds, ClickEvent, Context, DispatchPhase, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, Window, point, px, size,
};
use gpui_component::ActiveTheme as _;

#[derive(Clone, Copy)]
enum Mode {
    ReplaceVisible,
    Add,
    Toggle,
}

#[derive(Clone, Copy)]
pub(super) struct Drag {
    start: Point<Pixels>,
    end: Point<Pixels>,
    viewport: Bounds<Pixels>,
    offset: Point<Pixels>,
    generation: u64,
    query: u64,
    revision: u64,
    mode: Mode,
    moved: bool,
}

#[derive(Default)]
pub(super) enum Marquee {
    #[default]
    Idle,
    Tracking(Drag),
    // A canceled or completed drag must not become a tile click on release.
    Consumed,
}

impl Drag {
    fn move_to(&mut self, position: Point<Pixels>) {
        self.moved |= (position.x - self.start.x)
            .abs()
            .max((position.y - self.start.y).abs())
            >= px(4.);
        self.end = point(
            position
                .x
                .clamp(self.viewport.left(), self.viewport.right()),
            position
                .y
                .clamp(self.viewport.top(), self.viewport.bottom()),
        );
    }

    fn rectangle(&self) -> Bounds<Pixels> {
        let left = self.start.x.min(self.end.x);
        let top = self.start.y.min(self.end.y);
        Bounds::new(
            point(left, top),
            size(
                (self.start.x - self.end.x).abs(),
                (self.start.y - self.end.y).abs(),
            ),
        )
    }

    fn desired(&self, mut tile: Bounds<Pixels>, selected: bool) -> bool {
        tile.origin += self.viewport.origin + self.offset;
        if !tile.intersects(&self.viewport) {
            return selected;
        }
        let hit = self.start != self.end && tile.intersects(&self.rectangle());
        match self.mode {
            Mode::ReplaceVisible => hit,
            Mode::Add => selected || hit,
            Mode::Toggle => selected ^ hit,
        }
    }
}

impl Marquee {
    pub(super) fn tracking(&self) -> bool {
        matches!(self, Self::Tracking(_))
    }

    pub(super) fn active(&self) -> bool {
        matches!(self, Self::Tracking(drag) if drag.moved)
    }

    pub(super) fn cancel(&mut self) -> bool {
        if !self.tracking() {
            return false;
        }
        *self = Self::Consumed;
        true
    }

    pub(super) fn suppresses_click(&self, event: &ClickEvent) -> bool {
        matches!(event, ClickEvent::Mouse(_)) && matches!(self, Self::Consumed)
    }

    pub(super) fn selected(&self, tile: Bounds<Pixels>, selected: bool) -> bool {
        match self {
            Self::Tracking(drag) if drag.moved => drag.desired(tile, selected),
            _ => selected,
        }
    }
}

impl PhotosPane {
    pub(super) fn begin_marquee(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let viewport = self.gallery_scroll.bounds();
        if self.busy
            || self.results_loading(cx)
            || self.error.is_some()
            || self.page_items().is_empty()
            || self.layout.tiles.len() != self.page_items().len()
            || !viewport.contains(&event.position)
            || !self.accepts_rendered_action(self.workspace_generation, window, cx)
        {
            return;
        }
        let modifiers = event.modifiers;
        self.marquee = Marquee::Tracking(Drag {
            start: event.position,
            end: event.position,
            viewport,
            offset: self.gallery_scroll.offset(),
            generation: self.workspace_generation,
            query: self.query_id,
            revision: self.selection.revision,
            mode: if modifiers.shift {
                Mode::Add
            } else if modifiers.control || modifiers.platform {
                Mode::Toggle
            } else {
                Mode::ReplaceVisible
            },
            moved: false,
        });
        cx.notify();
    }

    fn marquee_valid(&self, drag: &Drag, window: &mut Window, cx: &mut Context<'_, Self>) -> bool {
        !self.busy
            && !self.results_loading(cx)
            && self.query_id == drag.query
            && self.selection.revision == drag.revision
            && self.gallery_scroll.bounds() == drag.viewport
            && self.gallery_scroll.offset() == drag.offset
            && self.layout.tiles.len() == self.page_items().len()
            && self.accepts_rendered_action(drag.generation, window, cx)
    }

    fn move_marquee(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Marquee::Tracking(mut drag) = self.marquee else {
            return;
        };
        if !event.dragging() || !self.marquee_valid(&drag, window, cx) {
            self.marquee.cancel();
        } else {
            drag.move_to(event.position);
            if drag.moved && !self.marquee.active() {
                self.focus.focus(window, cx);
            }
            self.marquee = Marquee::Tracking(drag);
        }
        cx.notify();
    }

    fn finish_marquee(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Marquee::Tracking(mut drag) = self.marquee else {
            return;
        };
        if !self.marquee_valid(&drag, window, cx) {
            self.marquee.cancel();
            cx.notify();
            return;
        }
        drag.move_to(event.position);
        self.marquee = if drag.moved {
            Marquee::Consumed
        } else {
            Marquee::Idle
        };
        if drag.moved {
            let page = self
                .page
                .as_ref()
                .expect("a marquee starts on loaded photos");
            let mut anchor: Option<PhotoKey> = None;
            let mut changed = false;
            for (photo, tile) in page.items.iter().zip(&self.layout.tiles) {
                let key = photo_key(photo);
                let selected = self.selection.selected.contains_key(&key);
                let desired = drag.desired(*tile, selected);
                if desired && !selected {
                    self.selection
                        .selected
                        .insert(key.clone(), photo.status.clone());
                    anchor = Some(key);
                    changed = true;
                } else if !desired && selected {
                    self.selection.selected.remove(&key);
                    changed = true;
                }
            }
            if changed {
                self.selection.finish_marquee(anchor);
            }
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    // A transparent canvas handles capture even when the pointer leaves the
    // scroll viewport. It has no hitbox and never consumes other controls' input.
    pub(super) fn marquee_overlay(&self, cx: &Context<'_, Self>) -> gpui::Canvas<()> {
        let pane = cx.weak_entity();
        let color = cx.theme().primary;
        gpui::canvas(
            |_, _, _| (),
            move |_, (), window, cx| {
                if let Ok(Some(drag)) = pane.read_with(cx, |pane, _| match pane.marquee {
                    Marquee::Tracking(drag)
                        if drag.moved
                            && pane.gallery_scroll.bounds() == drag.viewport
                            && pane.gallery_scroll.offset() == drag.offset =>
                    {
                        Some(drag)
                    }
                    _ => None,
                }) {
                    window.paint_quad(gpui::quad(
                        drag.rectangle(),
                        px(0.),
                        color.opacity(0.16),
                        px(1.),
                        color,
                        gpui::BorderStyle::default(),
                    ));
                }
                let target = pane.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                        let _ = target.update(cx, |pane, cx| {
                            if !matches!(pane.marquee, Marquee::Idle) {
                                pane.marquee = Marquee::Idle;
                                cx.notify();
                            }
                        });
                    }
                });
                let target = pane.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture
                        && target
                            .read_with(cx, |pane, _| pane.marquee.tracking())
                            .unwrap_or(false)
                    {
                        let _ = target.update(cx, |pane, cx| pane.move_marquee(event, window, cx));
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture
                        && event.button == MouseButton::Left
                        && pane
                            .read_with(cx, |pane, _| pane.marquee.tracking())
                            .unwrap_or(false)
                    {
                        let _ = pane.update(cx, |pane, cx| pane.finish_marquee(event, window, cx));
                    }
                });
            },
        )
        .absolute()
        .inset_0()
    }
}
