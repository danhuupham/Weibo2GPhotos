//! State management, async loading, and viewport preservation for `AlbumStatusPane`.

use std::sync::Arc;

use gpui::{AppContext as _, Context, Focusable, Pixels, ScrollStrategy, Window, point, px};
use gpui_component::table::{TableEvent, TableState};

use super::data::{AlbumStatus, Snapshot, StatusReader};
use super::table::{ROW_H, StatusTable};
use super::{AlbumStatusPane, Detail};

impl AlbumStatusPane {
    pub(crate) fn with_reader(
        reader: Arc<dyn StatusReader>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let pane = cx.weak_entity();
        let table = cx.new(|cx| {
            TableState::new(StatusTable::new(pane, cx), window, cx)
                .row_selectable(true)
                .col_selectable(false)
                .loop_selection(false)
                .col_resizable(false)
                .col_movable(false)
                .sortable(false)
        });
        let scroll = table.read(cx).vertical_scroll_handle.clone();
        let horizontal_scroll = table.read(cx).horizontal_scroll_handle.clone();
        let table_events = cx.subscribe(&table, |view, _, event, cx| {
            if let TableEvent::SelectRow(index) = *event {
                view.select_index(index, cx);
            }
        });
        Self {
            reader,
            focus: cx.focus_handle(),
            close_details_focus: cx.focus_handle(),
            scroll,
            horizontal_scroll,
            table,
            _table_events: table_events,
            value: Snapshot::default(),
            entrance: Default::default(),
            loading: false,
            error: None,
            selected: 0,
            detail: Detail::Closed,
            pending_status: None,
            pending_details: None,
        }
    }

    pub fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        self.error = None;
        cx.notify();
        let reader = Arc::clone(&self.reader);
        let work = cx
            .background_executor()
            .spawn(async move { reader.status() });
        self.pending_status = Some(cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |screen, cx| {
                screen.loading = false;
                match result {
                    Ok(next) => screen.replace_status(next, cx),
                    Err(error) => screen.error = Some(error),
                }
                cx.notify();
            });
        }));
    }

    fn replace_status(&mut self, snapshot: Snapshot, cx: &mut Context<'_, Self>) {
        let previous = self
            .value
            .rows
            .get(self.selected)
            .map(|row| row.name.as_str());
        let retained =
            previous.and_then(|name| snapshot.rows.iter().position(|row| row.name == name));
        self.preserve_viewport(&snapshot.rows, retained);
        if retained.is_none() {
            self.close_details();
        }
        self.selected = retained.unwrap_or_default();
        self.entrance.loaded(snapshot.rows.len());
        self.value = snapshot;
        if self.detail != Detail::Closed {
            // The album is still selected. Cancel the old request, not its
            // last successful result, while reading the refreshed binding.
            self.pending_details = None;
            self.open_details(cx);
        }
        self.table.update(cx, |table, cx| {
            table.delegate_mut().rows = Arc::clone(&self.value.rows);
            table.refresh(cx);
            if self.value.rows.is_empty() {
                table.clear_selection(cx);
            } else {
                // This Kit API does not scroll. Explicit keyboard selection
                // and the independently retained viewport stay separate.
                table.set_selected_row(self.selected, cx);
            }
        });
    }

    fn preserve_viewport(&self, incoming: &[AlbumStatus], selected: Option<usize>) {
        let mut scroll = self.scroll.0.borrow_mut();
        // Only an explicit selection can have queued a reveal. If that row moved before
        // GPUI painted, retarget that request rather than replacing it with a refresh jump.
        if let Some(mut reveal) = scroll.deferred_scroll_to_item.take()
            && let Some(selected) = selected
        {
            reveal.item_index = selected;
            scroll.deferred_scroll_to_item = Some(reveal);
            return;
        }
        let offset = scroll.base_handle.offset();
        if incoming.is_empty() {
            scroll.base_handle.set_offset(point(offset.x, px(0.)));
            return;
        }

        // UniformList stores a pixel offset. Its rows have a fixed height, so keep the
        // same first visible album and fractional row offset when that album survives.
        let height = px(ROW_H);
        let first = ((-offset.y).max(px(0.)) / height).floor() as usize;
        if let Some(row) = self.value.rows.get(first)
            && let Some(new_first) = incoming.iter().position(|item| item.name == row.name)
            && first != new_first
        {
            scroll.base_handle.set_offset(point(
                offset.x,
                offset.y + height * first - height * new_first,
            ));
        }
        // If the anchor was removed, leave the offset alone. GPUI clamps to the new range.
    }

    pub(crate) fn select(&mut self, ix: usize, cx: &mut Context<'_, Self>) {
        let ix = ix.min(self.value.rows.len().saturating_sub(1));
        if self.select_index(ix, cx) {
            self.table
                .update(cx, |table, cx| table.set_selected_row(ix, cx));
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        }
    }

    fn select_index(&mut self, ix: usize, cx: &mut Context<'_, Self>) -> bool {
        if ix >= self.value.rows.len() || self.selected == ix {
            return false;
        }
        self.selected = ix;
        self.close_details();
        cx.notify();
        true
    }

    pub(super) fn scroll_columns(&self, delta: Pixels, cx: &mut Context<'_, Self>) {
        let offset = self.horizontal_scroll.offset();
        let x = (offset.x + delta).clamp(-self.horizontal_scroll.max_offset().x, px(0.));
        if x != offset.x {
            self.horizontal_scroll.set_offset(point(x, offset.y));
            cx.notify();
        }
    }

    fn close_details(&mut self) {
        self.pending_details = None;
        self.detail = Detail::Closed;
    }

    pub(crate) fn dismiss_details(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.detail != Detail::Closed {
            self.close_details();
            self.table.focus_handle(cx).focus(window, cx);
            cx.notify();
        }
    }

    pub(super) fn open_row(&mut self, ix: usize, cx: &mut Context<'_, Self>) {
        if ix < self.value.rows.len() {
            self.select_index(ix, cx);
            self.open_details(cx);
        }
    }

    pub(crate) fn open_details(&mut self, cx: &mut Context<'_, Self>) {
        let Some(row) = self.value.rows.get(self.selected) else {
            return;
        };
        if self.pending_details.is_some() {
            return;
        }
        if !matches!(self.detail, Detail::Ready(_)) {
            self.detail = Detail::Loading;
        }
        cx.notify();
        let album = row.name.clone();
        let name = album.clone();
        let reader = Arc::clone(&self.reader);
        let work = cx
            .background_executor()
            .spawn(async move { reader.destination(&album) });
        self.pending_details = Some(cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |screen, cx| {
                if screen
                    .value
                    .rows
                    .get(screen.selected)
                    .is_some_and(|row| row.name == name)
                {
                    screen.pending_details = None;
                    screen.detail = match result {
                        Ok(details) => Detail::Ready(details),
                        Err(err) => Detail::Error(err),
                    };
                    cx.notify();
                }
            });
        }));
    }
}
