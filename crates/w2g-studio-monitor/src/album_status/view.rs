//! Rendering panels, toolbar, and table layout for `AlbumStatusPane`.

use gpui::{App, Context, Div, Focusable, FontWeight, Render, Role, Window, div, prelude::*, px};
use gpui_component::{
    ActiveTheme, IconName, Sizable, alert::Alert, button::Button, group_box::GroupBox,
    skeleton::Skeleton, table::DataTable,
};
use w2g_studio_core::{
    locale::{message, tr},
    motion::HoverIconExt as _,
    route::{StudioRoute, Workspace},
    theme::{self, shortcut_hint},
};

use super::data::SavedDestination;
use super::table::{ROW_H, StatusTable, TABLE_SIZE, with_tooltip};
use super::{
    AlbumStatusPane, CloseDetails, Detail, Next, OpenDetails, Previous, Refresh, ScrollColumnsLeft,
    ScrollColumnsRight,
};

fn loading_roster(cx: &App) -> Div {
    let color = cx.theme().skeleton;
    div()
        .debug_selector(|| "album-status-roster-loading".to_owned())
        .flex_1()
        .min_h_0()
        .min_w_0()
        .overflow_hidden()
        .child(
            div()
                .id("status-roster-loading-header")
                .flex()
                .items_center()
                .h(px(ROW_H))
                .px_3()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    Skeleton::new()
                        .w_32()
                        .h_3()
                        .rounded(cx.theme().radius_tokens().sm),
                ),
        )
        .children((0..3).map(|_| {
            div()
                .flex()
                .items_center()
                .h(px(ROW_H))
                .gap_4()
                .px_3()
                .border_b_1()
                .border_color(cx.theme().border)
                .children([164., 64., 40.].map(|width| {
                    div()
                        .w(px(width))
                        .h_2()
                        .rounded(cx.theme().radius_tokens().sm)
                        .bg(color)
                }))
        }))
}

impl AlbumStatusPane {
    fn toolbar(&self, cx: &Context<'_, Self>) -> Div {
        let count = self.value.rows.len();
        let heading = match count {
            0 => tr("Album Status").to_owned(),
            1 => tr("1 album profile").to_owned(),
            _ => message("{} album profiles", &[&count]),
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .relative()
            .min_h_8()
            .gap_3()
            .child(
                div()
                    .id("album-status-title")
                    .role(Role::Heading)
                    .debug_selector(|| "album-status-title".to_owned())
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(heading),
            )
            .child(
                div()
                    .id("album-status-progress")
                    .role(Role::Status)
                    .absolute()
                    .size(px(1.))
                    .when(self.loading, |status| {
                        status.aria_label(tr("Refreshing album profiles…"))
                    }),
            )
            .when(count > 0, |controls| {
                controls.child(
                    Button::new("album-details")
                        .label(tr("Saved destination"))
                        .accessibility_label(tr("Saved destination for the selected album"))
                        .on_click(cx.listener(|view, _, _, cx| view.open_details(cx))),
                )
            })
    }

    fn empty_panel(&self, cx: &Context<'_, Self>) -> GroupBox {
        let (title, body) = if self.error.is_some() {
            (
                tr("Album status unavailable"),
                tr("Select Refresh to read the library database again."),
            )
        } else {
            (
                tr("No album profiles yet"),
                tr("Add a profile in Albums. Its sync and discovery status will appear here."),
            )
        };
        GroupBox::new()
            .id("album-status-empty")
            .content_style(
                gpui::StyleRefinement::default()
                    .gap_0()
                    .text_color(cx.theme().foreground),
            )
            .child(theme::empty_state(
                if self.error.is_some() {
                    IconName::TriangleAlert
                } else {
                    IconName::FolderOpen
                },
                title,
                body,
                cx,
            ))
            .when(self.error.is_none(), |panel| {
                panel.child(
                    div().flex().justify_center().pb_4().child(
                        Button::new("status-open-library")
                            .label(tr("Open Albums"))
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(StudioRoute::Workspace(Workspace::Albums));
                            }))
                            .hover_icon(IconName::FolderOpen),
                    ),
                )
            })
    }

    fn details_panel(&self, cx: &Context<'_, Self>) -> Option<GroupBox> {
        let row = self.value.rows.get(self.selected)?;
        let detail_text = match &self.detail {
            Detail::Closed => return None,
            Detail::Loading => None,
            Detail::Ready(SavedDestination::Unbound) => Some(
                tr("No Google Photos destination saved in this library.").to_owned(),
            ),
            Detail::Ready(SavedDestination::YearsOnly { shard_count }) => Some(message(
                "Saved year albums: {}. Select a main Google Photos destination before syncing.",
                &[&shard_count],
            )),
            Detail::Ready(SavedDestination::Conflicting) => Some(
                tr("Conflicting Google Photos destinations in the library database. Review their IDs before syncing.").to_owned(),
            ),
            Detail::Ready(SavedDestination::Saved { shard_count: 0 }) => Some(
                tr("Main Google Photos destination saved in this library.").to_owned(),
            ),
            Detail::Ready(SavedDestination::Saved { shard_count }) => Some(message(
                "Main Google Photos destination saved in this library. Saved year albums: {}.",
                &[&shard_count],
            )),
            Detail::Error(err) => Some(message("Could not read the destination: {}", &[&err])),
        };
        // The body has the same height before and after a local destination read.
        let detail_body = div()
            .id("status-destination-body")
            .role(Role::Status)
            .h_6()
            .flex()
            .items_center()
            .min_w_0()
            .when(self.pending_details.is_some(), |body| {
                body.aria_label(tr("Reading the saved destination…"))
            })
            .when(detail_text.is_none(), |body| {
                body.child(
                    div()
                        .id("status-destination-loading")
                        .debug_selector(|| "status-destination-loading".to_owned())
                        .w_40()
                        .max_w_full()
                        .child(Skeleton::new().h_2().rounded(cx.theme().radius_tokens().sm)),
                )
            })
            .when_some(detail_text, |body, text| {
                body.child(
                    with_tooltip(div().id("status-destination-message"), text.clone())
                        .debug_selector(|| "status-destination-message".to_owned())
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .text_color(if matches!(self.detail, Detail::Error(_)) {
                            cx.theme().danger
                        } else {
                            cx.theme().muted_foreground
                        })
                        .child(text),
                )
            });
        let name = row.name.clone();
        let photos_name = row.name.clone();
        Some(
            GroupBox::new()
                .id("saved-destination")
                .border_t_1()
                .border_color(cx.theme().border)
                .pt_3()
                .content_style(
                    gpui::StyleRefinement::default()
                        .text_color(cx.theme().foreground)
                        .gap_1(),
                )
                .min_w_0()
                .flex_none()
                .child(
                    div()
                        .debug_selector(|| "status-destination-header".to_owned())
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(
                            with_tooltip(div().id("status-destination-album"), name.clone())
                                .flex_grow_1()
                                .flex_basis(gpui::rems(9.))
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(name.clone()),
                        )
                        .child(
                            Button::new("open-album-photos")
                                .label(tr("View Photos"))
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(StudioRoute::PhotosAlbum(photos_name.clone()));
                                }))
                                .hover_icon(IconName::GalleryVerticalEnd),
                        )
                        .child(Button::new("open-album").label(tr("Open album")).on_click(
                            cx.listener(move |_, _, _, cx| {
                                cx.emit(StudioRoute::SelectAlbum(name.clone()));
                            }),
                        ))
                        .child(
                            Button::new("close-album-details")
                                .label(tr("Close"))
                                .accessibility_label(tr("Close saved destination details, Escape"))
                                .track_focus(&self.close_details_focus)
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.dismiss_details(window, cx);
                                })),
                        ),
                )
                .child(detail_body)
                .when(!row.cursor.is_empty(), |panel| {
                    let cursor = message("Discovery cursor: {}", &[&row.cursor]);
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

impl Render for AlbumStatusPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = theme::paint_scope(cx);
        self.entrance.sample("album-status-row", window, cx);
        StatusTable::sync_language(&self.table, cx);
        let has_rows = !self.value.rows.is_empty();
        div()
            .id("album-status")
            .key_context("StudioAlbumStatus")
            .track_focus(&self.focus)
            .size_full()
            .min_w_0()
            .min_h_0()
            .px_5()
            .pt_4()
            .pb_5()
            .gap_4()
            .when(
                window.viewport_size().height < window.rem_size() * 36.,
                |pane| pane.py_2().gap_2(),
            )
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
                    message("Could not refresh album status: {}", &[&err]),
                )
            }))
            .children(self.value.config_warning.as_ref().map(|warning| {
                Alert::warning(
                    "album-status-warning",
                    message("Configuration: {}", &[&warning]),
                )
            }))
            .when_else(
                has_rows,
                |page| {
                    let table = self.table.clone();
                    page.child(
                        div()
                            .on_children_prepainted(move |bounds, _, cx| {
                                if let Some(grid) = bounds.first() {
                                    StatusTable::fit_columns(&table, grid.size.width, cx);
                                }
                            })
                            .id("album-status-roster")
                            .debug_selector(|| "album-status-roster".to_owned())
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .child(
                                DataTable::new(&self.table)
                                    .bordered(false)
                                    .with_size(TABLE_SIZE)
                                    .accessibility_label(tr(
                                        "Album Status: discovery, uploads, and saved destinations",
                                    )),
                            ),
                    )
                },
                |page| {
                    page.when_else(
                        self.loading,
                        |page| page.child(loading_roster(cx)),
                        |page| page.child(self.empty_panel(cx)),
                    )
                },
            )
            .when(has_rows || self.loading, |page| {
                page.child(
                    div()
                        .flex_none()
                        .min_h_6()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_x_3()
                        .gap_y_1()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .when(has_rows, |hint| {
                            hint.child(shortcut_hint("↑/↓", tr("Select")))
                                .child(shortcut_hint("Enter", tr("Details")))
                                .child(shortcut_hint("F5", tr("Refresh")))
                                .child(shortcut_hint("←/→", tr("Scroll columns")))
                        }),
                )
            })
            .children(self.details_panel(cx))
    }
}
