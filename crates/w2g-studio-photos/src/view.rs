mod gallery;
mod loupe;
mod pickers;
mod selection;

use super::{PhotosPane, STATUSES};
use gallery::{PHOTO_BOTTOM_INSET, PHOTO_GUTTER_REM, gallery_width};
use gpui::prelude::*;
use gpui::{App, Context, Div, Focusable as _, KeyDownEvent, Role, SharedString, Window, div, px};
use gpui_component::ActiveTheme as _;
use std::borrow::Cow;
use w2g_studio_core::input::content_viewport;
use w2g_studio_core::locale::tr;
use w2g_studio_core::theme::paint_scope;

pub use gallery::gallery_metrics;
pub use loupe::{
    LOUPE_COPY_SELECTORS, LOUPE_DETAILS_ACTIONS_SELECTOR, LOUPE_DETAILS_LOADING_SELECTOR,
    LOUPE_DETAILS_SELECTOR, LOUPE_IMAGE_SELECTOR, LOUPE_PREVIEW_ERROR_SELECTOR,
    LOUPE_PREVIEW_LOADING_SELECTOR, LOUPE_WELL_LOADING_SELECTOR, LOUPE_WELL_SELECTOR,
};
pub use pickers::{PhotoChoice, PhotoPickerList, PhotoPickers, Picker, PickerSnapshot};

fn row() -> Div {
    div().flex().items_center().flex_wrap().gap_2()
}

fn hint(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

fn photo_status_label(status: &str) -> Cow<'_, str> {
    if status.is_empty() {
        return Cow::Borrowed("—");
    }
    STATUSES.iter().find(|(id, _)| *id == status).map_or_else(
        || Cow::Owned(status.replace('_', " ")),
        |(_, label)| Cow::Borrowed(tr(label)),
    )
}

impl PhotosPane {
    pub fn panel_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
        if key == "escape" {
            if self.dialog_is_open() || self.pickers.contains_popup_focus(window, cx) {
                return;
            }
            if self.busy || self.selection.selected.is_empty() {
                return;
            }
            self.selection.clear();
            self.focus.focus(window, cx);
            cx.stop_propagation();
            cx.notify();
        } else if key == "f5"
            && !event.is_held
            && event.keystroke.modifiers == gpui::Modifiers::none()
            && self.retry_picker_choices(window, cx)
        {
            cx.stop_propagation();
        } else if !self.dialog_is_open() && !self.pickers.contains_popup_focus(window, cx) {
            let plain = event.keystroke.modifiers == gpui::Modifiers::none()
                && !self
                    .note
                    .read(cx)
                    .focus_handle(cx)
                    .contains_focused(window, cx);
            match key {
                "f" if ctrl => self.focus_search(window, cx),
                "pageup" | "pagedown" if plain => {
                    let height = self.gallery_scroll.bounds().size.height;
                    let delta = if key == "pageup" { height } else { -height };
                    let y = (self.gallery_scroll.offset().y + delta)
                        .clamp(-self.gallery_scroll.max_offset().y, px(0.));
                    self.gallery_scroll.set_offset(gpui::point(px(0.), y));
                    self.focus.focus(window, cx);
                    cx.notify();
                }
                "left" | "right" if plain || ctrl => {
                    let delta = if key == "left" { -1 } else { 1 };
                    self.focus.focus(window, cx);
                    self.set_page(self.filters.page.saturating_add(delta), window, cx);
                }
                _ => return,
            }
            cx.stop_propagation();
        }
    }
}

impl Render for PhotosPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let viewport = content_viewport(window);
        let width = f32::from(viewport.width);
        let rem_size = f32::from(window.rem_size());
        let (cols, rows, tile, compact) =
            gallery_metrics(width, f32::from(viewport.height), rem_size);
        let available = gallery_width(width, rem_size);
        let columns = usize::try_from(cols).unwrap_or_default();
        if self.visible_columns != columns {
            self.visible_columns = columns;
            self.prefetch_first_row(cx);
        }
        let single_batch = self.page_items().len() as i64 <= self.filters.per_page;
        if single_batch && self.filters.resize_page(cols * rows) {
            self.load(false, window, cx);
        }
        self.sync_pickers(window, cx);
        let gap = window.pixel_snap(window.rem_size() * 0.25);
        let tile_width = ((px(available) + gap) / columns as f32 - gap).floor();
        let items = self
            .page
            .as_ref()
            .map_or(&[][..], |page| page.items.as_slice());
        self.layout.fit(items, columns, tile_width, gap);
        div()
            .id("photos-pane")
            .track_focus(&self.focus)
            .role(Role::Region)
            .aria_label(tr("Photos"))
            .on_key_down(cx.listener(Self::panel_key))
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .gap_2()
            .px(gpui::rems(PHOTO_GUTTER_REM))
            .pt_1()
            .pb(px(PHOTO_BOTTOM_INSET))
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.filter_bar(compact, window, cx))
            .child(self.gallery(columns, tile, window, cx))
            .child(self.footer(compact, window, cx))
    }
}

#[cfg(test)]
mod tests;
