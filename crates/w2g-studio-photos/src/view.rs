mod gallery;
mod loupe;
mod loupe_raster;
mod pickers;
mod selection;

use super::{GalleryFullscreenRequest, PhotosPane, STATUSES};
use crate::masonry::Direction;
pub(super) use gallery::gallery_metrics_for;
use gallery::{BACK_TO_TOP_SIZE, PHOTO_BOTTOM_INSET, PHOTO_GUTTER_REM, gallery_width};
use gpui::prelude::*;
use gpui::{App, Context, Div, KeyDownEvent, Role, SharedString, Window, div, px};
use gpui_component::ActiveTheme as _;
use std::borrow::Cow;
use std::time::Duration;
use w2g_studio_core::input::{content_viewport, modal_open};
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
    /// True only when Photos should hide the normal Studio chrome. An exit
    /// request restores that chrome even while the compositor is responding.
    #[must_use]
    pub fn immersive_gallery(&self, window: &Window) -> bool {
        window.is_fullscreen() && self.fullscreen_desired(window)
    }

    #[must_use]
    pub fn waiting_to_exit_fullscreen(&self, window: &Window) -> bool {
        window.is_fullscreen()
            && self
                .fullscreen_request
                .is_some_and(|request| !request.desired)
    }

    #[must_use]
    pub fn fullscreen_change_unconfirmed(&self) -> bool {
        self.fullscreen_request
            .is_some_and(|request| request.unconfirmed)
    }

    pub(super) fn watch_fullscreen_confirmation(
        &self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        id: u64,
    ) {
        let timer = cx.background_executor().timer(Duration::from_secs(3));
        cx.spawn_in(window, async move |this, cx| {
            timer.await;
            let _ = this.update_in(cx, |pane, window, cx| {
                if let Some(request) = &mut pane.fullscreen_request
                    && request.id == id
                    && window.is_fullscreen() != request.pending
                {
                    // Time measures uncertainty for the UI only. It never
                    // authorizes another native toggle or clears the request.
                    request.unconfirmed = true;
                    window.refresh();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn exit_gallery_fullscreen(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.request_gallery_fullscreen(false, window, cx);
    }

    fn fullscreen_desired(&self, window: &Window) -> bool {
        self.fullscreen_request
            .map_or_else(|| window.is_fullscreen(), |request| request.desired)
    }

    /// GPUI exposes a native toggle, not an idempotent setter. Never retry a
    /// toggle based on a timeout; wait for the actual target state. A new user
    /// intent (including navigation) can change the desired state meanwhile.
    pub(super) fn request_gallery_fullscreen(
        &mut self,
        wanted: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(mut request) = self.fullscreen_request {
            if request.desired != wanted {
                if self.workspace_active && !self.loading {
                    self.remember_viewport();
                }
                request.desired = wanted;
                self.fullscreen_request = Some(request);
                window.refresh();
                cx.notify();
            }
            self.settle_gallery_fullscreen(window, cx);
            return;
        }
        if window.is_fullscreen() == wanted {
            return;
        }
        if self.workspace_active && !self.loading {
            self.remember_viewport();
        }
        self.fullscreen_epoch = self.fullscreen_epoch.wrapping_add(1);
        self.fullscreen_request = Some(GalleryFullscreenRequest {
            pending: wanted,
            desired: wanted,
            id: self.fullscreen_epoch,
            unconfirmed: false,
        });
        self.watch_fullscreen_confirmation(window, cx, self.fullscreen_epoch);
        window.toggle_fullscreen();
        window.refresh();
        cx.notify();
    }

    pub(super) fn settle_gallery_fullscreen(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(request) = self.fullscreen_request
            && window.is_fullscreen() == request.pending
        {
            self.fullscreen_request = None;
            // A late enter acknowledged after Escape or navigation is reversed
            // once, only after the original toggle actually settled.
            self.request_gallery_fullscreen(request.desired, window, cx);
            window.refresh();
            cx.notify();
        }
    }

    fn toggle_gallery_fullscreen(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.workspace_active
            && !self.dialog_is_open()
            && !modal_open(window, cx)
            && !self.pickers.contains_popup_focus(window, cx)
            && !self.marquee.tracking()
            && !self.waiting_to_exit_fullscreen(window)
        {
            self.request_gallery_fullscreen(!self.fullscreen_desired(window), window, cx);
        }
    }

    pub fn panel_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if w2g_studio_core::notices::Notices::has_focus(window) {
            return;
        }
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
        if key == "escape" {
            if self.dialog_is_open() || self.pickers.contains_popup_focus(window, cx) {
                return;
            }
            // A held Escape may first cancel a marquee; later repeats must
            // not turn the canceled gesture into Clear selection.
            if event.is_held {
                cx.stop_propagation();
                return;
            }
            if self.marquee.cancel() {
                self.focus.focus(window, cx);
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if self.selection.selected.is_empty() || self.busy {
                if (window.is_fullscreen() || self.fullscreen_desired(window))
                    && !modal_open(window, cx)
                {
                    self.request_gallery_fullscreen(false, window, cx);
                    cx.stop_propagation();
                }
                return;
            }
            self.selection.clear();
            self.focus.focus(window, cx);
            cx.stop_propagation();
            cx.notify();
        } else if key == "f11" && event.keystroke.modifiers == gpui::Modifiers::none() {
            if !event.is_held {
                self.toggle_gallery_fullscreen(window, cx);
            }
            cx.stop_propagation();
        } else if key == "f5"
            && !event.is_held
            && event.keystroke.modifiers == gpui::Modifiers::none()
            && self.retry_picker_choices(window, cx)
        {
            cx.stop_propagation();
        } else if !self.dialog_is_open() && !self.pickers.contains_popup_focus(window, cx) {
            let plain = event.keystroke.modifiers == gpui::Modifiers::none();
            match key {
                "f" if ctrl && !modal_open(window, cx) => self.pickers.focus_album(window, cx),
                "home" if plain && !event.is_held => self.back_to_top(window, cx),
                "pageup" | "pagedown" if plain => {
                    let height = self.gallery_scroll.bounds().size.height;
                    let delta = if key == "pageup" { height } else { -height };
                    self.scroll_intent(delta, cx);
                    let y = (self.gallery_scroll.offset().y + delta)
                        .clamp(-self.gallery_scroll.max_offset().y, px(0.));
                    self.gallery_scroll.set_offset(gpui::point(px(0.), y));
                    self.focus.focus(window, cx);
                    cx.notify();
                }
                "left" | "right" | "up" | "down" if plain => {
                    let direction = match key {
                        "left" => Direction::Left,
                        "right" => Direction::Right,
                        "up" => Direction::Up,
                        _ => Direction::Down,
                    };
                    self.pending_arrow = None;
                    if !self.move_gallery_focus(direction, window, cx) {
                        return;
                    }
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
        let fullscreen = self.immersive_gallery(window);
        let (cols, rows, tile, compact) =
            gallery_metrics_for(width, f32::from(viewport.height), rem_size, fullscreen);
        let available = gallery_width(width, rem_size, fullscreen);
        let columns = usize::try_from(cols).unwrap_or_default();
        // A cached tile also serves F11 on the same display. Size new decodes in device pixels.
        let full_column = gallery_width(width, rem_size, true) / cols as f32;
        let pixel_width = (full_column * window.scale_factor()).ceil() as u32;
        let gap = window.pixel_snap(window.rem_size() * 0.25);
        let tile_width = ((px(available) + gap) / columns as f32 - gap).floor();
        let page_size_changed = cols * rows != self.filters.per_page;
        let reflow = self.layout.geometry_changed(columns, tile_width, gap);
        if page_size_changed || reflow {
            self.marquee.cancel();
        }
        let at_origin = self.page.as_ref().is_some_and(|page| page.page == 1)
            && self.gallery_scroll.offset().y >= px(0.);
        // New decoded dimensions affect only unknown-metadata tiles. Do not
        // shift their hit-test bounds underneath an active marquee gesture.
        let adjust_aspects =
            self.thumbnail_geometry_dirty && !self.loading && !self.marquee.tracking();
        let old_top = -self.gallery_scroll.offset().y;
        let stationary_edge = self.edge_lock.filter(|(_, locked)| {
            ((*locked).clamp(px(0.), self.gallery_scroll.max_offset().y) - old_top).abs() < px(1.)
        });
        // A wider column, new aspect, or different gap can change retained
        // heights. Capture the old geometry; only a batch-size change reads SQL.
        if !self.loading
            && self.loupe.pending_offset.is_none()
            && (page_size_changed || (!at_origin && (reflow || adjust_aspects)))
        {
            self.remember_viewport();
        }
        if self.visible_columns != columns {
            self.visible_columns = columns;
            self.prefetch_first_row(cx);
        }
        if page_size_changed {
            if let Some(anchor) = &self.viewport_anchor {
                self.filters.resize_anchor = anchor.index;
                self.filters.page = anchor.page(self.filters.per_page);
            }
            if self.filters.resize_page(cols * rows) {
                self.load(false, window, cx);
            }
        }
        self.sync_pickers(window, cx);
        let items = self
            .page
            .as_ref()
            .map_or(&[][..], |page| page.items.as_slice());
        // Keep the old result and its geometry together while a resize read is
        // outstanding. New geometry is installed with its matching rows, once.
        let mut aspects_changed = false;
        if !self.loading || self.viewport_anchor.is_none() {
            self.layout.fit(
                items,
                columns,
                tile_width,
                gap,
                at_origin && self.viewport_anchor.is_none(),
                &self.thumbnail_aspects,
            );
            if adjust_aspects && !self.loading {
                aspects_changed = self.layout.resize_aspects(items, &self.thumbnail_aspects);
                self.thumbnail_geometry_dirty = false;
            }
        }
        if !self.loading {
            self.restore_viewport();
            if aspects_changed && let Some((batch, _)) = stationary_edge {
                // A stationary anchor shift is not permission to reverse the
                // last retained-window extension.
                self.edge_lock = Some((batch, -self.gallery_scroll.offset().y));
            }
        }
        self.update_thumbnail_viewport(pixel_width.clamp(1, 690), reflow || aspects_changed, cx);
        let selection = self.selection_bar(available / rem_size, window, cx);
        let floating_actions = selection.is_some() || self.show_back_to_top();
        let notice_bottom = if floating_actions {
            px(PHOTO_BOTTOM_INSET + BACK_TO_TOP_SIZE.max(2.5 * rem_size) + 4.)
        } else {
            px(0.)
        };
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
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.gallery(columns, tile, window, cx))
                    .when_some(selection, |body, bar| {
                        body.child(
                            div()
                                .absolute()
                                .left(px(12.))
                                .bottom(px(PHOTO_BOTTOM_INSET))
                                .child(bar),
                        )
                    })
                    .when_some(self.notices.as_ref(), |body, notices| {
                        body.child(
                            w2g_studio_core::notices::Notices::layer(notices, cx)
                                .bottom(notice_bottom),
                        )
                    }),
            )
    }
}

#[cfg(test)]
mod tests;
