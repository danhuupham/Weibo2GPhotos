//! Album Status roster and saved destination details.

mod data;
mod table;

#[cfg(all(test, feature = "gpui-ui-test"))]
mod tests;

use super::StudioRoute;

use std::sync::Arc;

use gpui::{
    App, Context, Div, Entity, FocusHandle, Focusable, FontWeight, KeyBinding, Pixels, Render,
    Role, ScrollStrategy, Subscription, Task, UniformListScrollHandle, Window, actions, div, point,
    prelude::*, px,
};
use gpui_component::{
    ActiveTheme, Sizable, Size, VirtualListScrollHandle,
    alert::Alert,
    button::Button,
    empty::{Empty, EmptyDescription, EmptyHeader, EmptyTitle},
    group_box::{GroupBox, GroupBoxVariants},
    table::{DataTable, TableEvent, TableState},
};

use crate::desktop::runtime::DesktopRuntime;
use data::{AlbumStatus, SavedDestination, Snapshot, StatusReader};
use table::{ROW_H, StatusTable, with_tooltip};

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
    close_details_focus: FocusHandle,
    scroll: UniformListScrollHandle,
    horizontal_scroll: VirtualListScrollHandle,
    table: Entity<TableState<StatusTable>>,
    _table_events: Subscription,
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
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        Self::bind_keys(cx);
        let mut root = Self::with_reader(Arc::new(runtime), window, cx);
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
            // Keep Escape about destination details and keep horizontal panning
            // available with focus inside the read-only Kit grid.
            KeyBinding::new(
                "escape",
                CloseDetails,
                Some("StudioAlbumStatus > DataTable"),
            ),
            KeyBinding::new(
                "left",
                ScrollColumnsLeft,
                Some("StudioAlbumStatus > DataTable"),
            ),
            KeyBinding::new(
                "right",
                ScrollColumnsRight,
                Some("StudioAlbumStatus > DataTable"),
            ),
        ]);
    }

    fn with_reader(
        reader: Arc<dyn StatusReader>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let pane = cx.weak_entity();
        let table = cx.new(|cx| {
            TableState::new(StatusTable::new(pane), window, cx)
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
        self.value = snapshot;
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

    fn select(&mut self, ix: usize, cx: &mut Context<'_, Self>) {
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

    fn dismiss_details(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.detail != Detail::Closed {
            self.close_details();
            self.table.focus_handle(cx).focus(window, cx);
            cx.notify();
        }
    }

    fn open_row(&mut self, ix: usize, cx: &mut Context<'_, Self>) {
        if ix < self.value.rows.len() {
            self.select_index(ix, cx);
            self.open_details(cx);
        }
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
                        div().flex().flex_col().gap_1().child(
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
                                    .text_color(cx.theme().muted_foreground)
                                    .child(if self.loading {
                                        "Refreshing…".into()
                                    } else {
                                        profile_count
                                    }),
                            )
                            .child(
                                Button::new("refresh-status")
                                    .outline()
                                    .label("Refresh")
                                    .accessibility_label("Refresh album status, F5")
                                    .on_click(cx.listener(|view, _, _, cx| view.refresh(cx))),
                            )
                            .when(count > 0, |controls| {
                                controls.child(
                                    Button::new("album-details")
                                        .outline()
                                        .label("Saved destination")
                                        .accessibility_label(
                                            "Saved destination for the selected album",
                                        )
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
                    .text_color(cx.theme().muted_foreground)
                    .child("Review discovery, uploads, and saved destinations."),
            )
    }

    fn empty_panel(&self, cx: &Context<'_, Self>) -> GroupBox {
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
        GroupBox::new()
            .outline()
            .id("album-status-empty")
            .child(
                Empty::new().header(
                    EmptyHeader::new()
                        .title(EmptyTitle::new().child(title))
                        .description(EmptyDescription::new().child(body)),
                ),
            )
            .when(!self.loading && self.error.is_none(), |panel| {
                panel.child(
                    Button::new("status-open-library")
                        .outline()
                        .label("Open Albums")
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.emit(StudioRoute::Workspace(super::Workspace::Albums));
                        })),
                )
            })
    }

    fn details_panel(&self, cx: &Context<'_, Self>) -> Option<GroupBox> {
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
            GroupBox::new()
                .outline()
                .id("saved-destination")
                .title("Saved destination")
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
                            Button::new("open-album")
                                .outline()
                                .label("Open album")
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(StudioRoute::SelectAlbum(name.clone()));
                                })),
                        )
                        .child(
                            Button::new("close-album-details")
                                .outline()
                                .label("Close")
                                .accessibility_label("Close saved destination details, Escape")
                                .track_focus(&self.close_details_focus)
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.dismiss_details(window, cx);
                                })),
                        ),
                )
                .child(
                    with_tooltip(div().id("status-destination-message"), message.clone())
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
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
                            .text_color(cx.theme().muted_foreground)
                            .child(cursor),
                    )
                }),
        )
    }
}

impl gpui::EventEmitter<StudioRoute> for AlbumStatusPane {}

impl Render for AlbumStatusPane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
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
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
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
                if view.focus.is_focused(window) || view.table.focus_handle(cx).is_focused(window) {
                    view.open_details(cx);
                } else {
                    // Let a focused button receive Enter rather than consuming its keydown.
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|view, _: &CloseDetails, window, cx| {
                view.dismiss_details(window, cx);
            }))
            .on_action(cx.listener(|view, _: &Refresh, _, cx| view.refresh(cx)))
            .child(self.toolbar(cx))
            .children(self.error.as_ref().map(|err| {
                Alert::error(
                    "album-status-error",
                    format!("Could not refresh album status: {err}"),
                )
            }))
            .children(self.value.config_warning.as_ref().map(|warning| {
                Alert::warning("album-status-warning", format!("Configuration: {warning}"))
            }))
            .when_else(
                has_rows,
                |page| {
                    page.child(
                        div()
                            .id("album-status-roster")
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .child(
                                DataTable::new(&self.table)
                                    .with_size(Size::Size(px(ROW_H)))
                                    .stripe(true)
                                    .accessibility_label(
                                        "Album Status: discovery, uploads, and saved destinations",
                                    ),
                            ),
                    )
                },
                |page| page.child(self.empty_panel(cx)),
            )
            .when(has_rows, |page| {
                page.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child("↑/↓ Select · Enter Details · F5 Refresh · ←/→ Scroll columns"),
                )
            })
            .children(self.details_panel(cx))
    }
}
