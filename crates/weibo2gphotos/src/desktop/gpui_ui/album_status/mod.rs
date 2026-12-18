//! Album Status roster and saved destination details.

mod data;
mod table;

#[cfg(all(test, feature = "gpui-ui-test"))]
mod tests;

use super::StudioRoute;

use std::sync::Arc;

use crate::desktop::gpui_ui::theme::{Tone, card, eyebrow, paint_scope, tone};
use gpui::{
    App, Context, Div, FocusHandle, FontWeight, KeyBinding, Pixels, Render, Role, ScrollHandle,
    ScrollStrategy, Stateful, Task, UniformListScrollHandle, Window, actions, div, point,
    prelude::*, px,
};

use crate::desktop::runtime::DesktopRuntime;
use data::{AlbumStatus, SavedDestination, Snapshot, StatusReader};
use table::{ROW_H, with_tooltip};

actions!(
    studio_album_status,
    [
        Previous,
        Next,
        ScrollColumnsLeft,
        ScrollColumnsRight,
        OpenDetails,
        CloseDetails,
        Refresh
    ]
);

#[derive(Debug, Default, PartialEq, Eq)]
enum Detail {
    #[default]
    Closed,
    Loading,
    Ready(SavedDestination),
    Error(String),
}

pub(super) struct AlbumStatusPane {
    reader: Arc<dyn StatusReader>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    horizontal_scroll: ScrollHandle,
    value: Snapshot,
    loading: bool,
    error: Option<String>,
    selected: usize,
    detail: Detail,
    pending_status: Option<Task<()>>,
    pending_details: Option<Task<()>>,
}

impl AlbumStatusPane {
    pub(super) fn new(
        runtime: DesktopRuntime,
        _window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        Self::bind_keys(cx);
        let mut root = Self::with_reader(Arc::new(runtime), cx);
        root.refresh(cx);
        root
    }

    pub(super) fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    fn bind_keys(cx: &mut App) {
        cx.bind_keys([
            KeyBinding::new("up", Previous, Some("StudioAlbumStatus")),
            KeyBinding::new("down", Next, Some("StudioAlbumStatus")),
            KeyBinding::new("left", ScrollColumnsLeft, Some("StudioAlbumStatus")),
            KeyBinding::new("right", ScrollColumnsRight, Some("StudioAlbumStatus")),
            KeyBinding::new("enter", OpenDetails, Some("StudioAlbumStatus")),
            KeyBinding::new("escape", CloseDetails, Some("StudioAlbumStatus")),
            KeyBinding::new("f5", Refresh, Some("StudioAlbumStatus")),
        ]);
    }

    fn with_reader(reader: Arc<dyn StatusReader>, cx: &mut Context<'_, Self>) -> Self {
        Self {
            reader,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            horizontal_scroll: ScrollHandle::new(),
            value: Snapshot::default(),
            loading: false,
            error: None,
            selected: 0,
            detail: Detail::Closed,
            pending_status: None,
            pending_details: None,
        }
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<'_, Self>) {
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
                    Ok(next) => screen.replace_status(next),
                    Err(error) => screen.error = Some(error),
                }
                cx.notify();
            });
        }));
    }

    fn replace_status(&mut self, snapshot: Snapshot) {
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
        self.value = snapshot;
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

    fn select(&mut self, ix: usize, cx: &mut Context<'_, Self>) {
        let ix = ix.min(self.value.rows.len().saturating_sub(1));
        if self.selected != ix {
            self.selected = ix;
            self.close_details();
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn scroll_columns(&self, delta: Pixels, cx: &mut Context<'_, Self>) {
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

    fn open_details(&mut self, cx: &mut Context<'_, Self>) {
        let Some(row) = self.value.rows.get(self.selected) else {
            return;
        };
        if self.detail == Detail::Loading {
            return;
        }
        self.detail = Detail::Loading;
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

impl AlbumStatusPane {
    fn toolbar(&self, cx: &Context<'_, Self>) -> Div {
        let count = self.value.rows.len();
        let profile_count = if count == 1 {
            "1 album profile".into()
        } else {
            format!("{count} album profiles")
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_end()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(eyebrow("LOCAL LIBRARY"))
                            .child(
                                div()
                                    .id("album-status-title")
                                    .role(Role::Heading)
                                    .text_size(px(28.))
                                    .line_height(px(34.))
                                    .font_weight(FontWeight::BOLD)
                                    .child("Album Status"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("status-profile-count")
                                    .role(Role::Status)
                                    .text_sm()
                                    .text_color(tone(Tone::Muted))
                                    .child(if self.loading {
                                        "Refreshing…".into()
                                    } else {
                                        profile_count
                                    }),
                            )
                            .child(
                                quiet_button("refresh-status", "Refresh")
                                    .aria_keyshortcuts("F5")
                                    .on_click(cx.listener(|view, _, _, cx| view.refresh(cx))),
                            )
                            .when(count > 0, |controls| {
                                controls.child(
                                    quiet_button("album-details", "Saved destination")
                                        .aria_keyshortcuts("Enter")
                                        .on_click(
                                            cx.listener(|view, _, _, cx| view.open_details(cx)),
                                        ),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(tone(Tone::Muted))
                    .child("Review discovery, uploads, and saved destinations."),
            )
    }

    fn empty_panel(&self, cx: &Context<'_, Self>) -> Div {
        let (title, body) = if self.loading {
            (
                "Reading album status…",
                "Loading your local album profiles.",
            )
        } else if self.error.is_some() {
            (
                "Album status unavailable",
                "Try Refresh to read the local library again.",
            )
        } else {
            (
                "No album profiles yet",
                "Add a profile in Albums. Its sync and discovery status will appear here.",
            )
        };
        card()
            .items_start()
            .gap_2()
            .child(
                div()
                    .id("album-status-empty")
                    .role(Role::Status)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(div().text_sm().text_color(tone(Tone::Muted)).child(body))
            .when(!self.loading && self.error.is_none(), |panel| {
                panel.child(quiet_button("status-open-library", "Open Albums").on_click(
                    cx.listener(|_, _, _, cx| {
                        cx.emit(StudioRoute::Workspace(super::Workspace::Albums));
                    }),
                ))
            })
    }

    fn details_panel(&self, cx: &Context<'_, Self>) -> Option<Stateful<Div>> {
        let row = self.value.rows.get(self.selected)?;
        let message = match &self.detail {
            Detail::Closed => return None,
            Detail::Loading => "Reading the saved destination…".to_owned(),
            Detail::Ready(SavedDestination::Unbound) => {
                "No Google Photos destination is selected. Choose a destination before uploading."
                    .to_owned()
            }
            Detail::Ready(SavedDestination::Saved { shard_count: 0 }) => {
                "Destination saved locally. Access is checked before a live sync.".to_owned()
            }
            Detail::Ready(SavedDestination::Saved { shard_count }) => format!(
                "Destination saved locally. Year partitions: {shard_count}. Access is checked before a live sync."
            ),
            Detail::Error(err) => format!("Could not read the destination: {err}"),
        };
        let name = row.name.clone();
        Some(
            card()
                .id("saved-destination")
                .role(Role::Group)
                .aria_label("Saved destination")
                .gap_2()
                .min_w_0()
                .flex_none()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(
                            with_tooltip(div().id("status-destination-album"), name.clone())
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(name.clone()),
                        )
                        .child(
                            quiet_button("open-album", "Open album").on_click(cx.listener(
                                move |_, _, _, cx| {
                                    cx.emit(StudioRoute::SelectAlbum(name.clone()));
                                },
                            )),
                        )
                        .child(
                            quiet_button("close-album-details", "Close")
                                .aria_keyshortcuts("Escape")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.close_details();
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    with_tooltip(div().id("status-destination-message"), message.clone())
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .text_color(tone(Tone::Muted))
                        .child(message),
                )
                .when(!row.cursor.is_empty(), |panel| {
                    let cursor = format!("Discovery cursor: {}", row.cursor);
                    panel.child(
                        with_tooltip(div().id("status-cursor"), cursor.clone())
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .text_color(tone(Tone::Muted))
                            .child(cursor),
                    )
                }),
        )
    }
}

fn quiet_button(id: &'static str, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .focusable()
        .tab_stop(true)
        .focus_visible(|style| style.border_color(tone(Tone::Accent)))
        .cursor_pointer()
        .flex_none()
        .flex()
        .items_center()
        .px_3()
        .py_1()
        .min_h(px(34.))
        .rounded_md()
        .border_1()
        .border_color(tone(Tone::Border))
        .bg(tone(Tone::Inset))
        .hover(|style| style.bg(tone(Tone::Hover)))
        .text_sm()
        .child(label)
}

impl gpui::EventEmitter<StudioRoute> for AlbumStatusPane {}

impl Render for AlbumStatusPane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let has_rows = !self.value.rows.is_empty();
        div()
            .id("album-status")
            .key_context("StudioAlbumStatus")
            .track_focus(&self.focus)
            .size_full()
            .min_w_0()
            .min_h_0()
            .p_5()
            .gap_4()
            .flex()
            .flex_col()
            .bg(tone(Tone::Canvas))
            .text_color(tone(Tone::Text))
            .on_action(cx.listener(|view, _: &Previous, _, cx| {
                view.select(view.selected.saturating_sub(1), cx);
            }))
            .on_action(cx.listener(|view, _: &Next, _, cx| {
                view.select(view.selected.saturating_add(1), cx);
            }))
            .on_action(cx.listener(|view, _: &ScrollColumnsLeft, _, cx| {
                view.scroll_columns(px(120.), cx);
            }))
            .on_action(cx.listener(|view, _: &ScrollColumnsRight, _, cx| {
                view.scroll_columns(px(-120.), cx);
            }))
            .on_action(cx.listener(|view, _: &OpenDetails, window, cx| {
                if view.focus.is_focused(window) {
                    view.open_details(cx);
                } else {
                    // Let a focused button receive Enter rather than consuming its keydown.
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|view, _: &CloseDetails, _, cx| {
                view.close_details();
                cx.notify();
            }))
            .on_action(cx.listener(|view, _: &Refresh, _, cx| view.refresh(cx)))
            .child(self.toolbar(cx))
            .children(self.error.as_ref().map(|err| {
                div()
                    .text_sm()
                    .text_color(tone(Tone::Danger))
                    .child(format!("Could not refresh album status: {err}"))
            }))
            .children(self.value.config_warning.as_ref().map(|warning| {
                div()
                    .text_sm()
                    .text_color(tone(Tone::Warning))
                    .child(format!("Configuration: {warning}"))
            }))
            .when_else(
                has_rows,
                |page| page.child(self.render_table(cx)),
                |page| page.child(self.empty_panel(cx)),
            )
            .when(has_rows, |page| {
                page.child(
                    div()
                        .text_sm()
                        .text_color(tone(Tone::Muted))
                        .child("↑/↓ Select · Enter Details · F5 Refresh · ←/→ Scroll columns"),
                )
            })
            .children(self.details_panel(cx))
    }
}
