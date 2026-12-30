use crate::state::{Destination, RailFilter};
use crate::view::{button, segments};
use crate::{AlbumsPane, ROSTER_ROW_REM, ROSTER_WIDTH, album_read_status};
use gpui::prelude::*;
use gpui::{Context, Div, Stateful, Window, div, px, rems};
use gpui_component::button::ButtonGroup;
use gpui_component::list::List;
use gpui_component::skeleton::Skeleton;
use gpui_component::{ActiveTheme as _, IconName, Sizable as _};
use w2g_studio_core::input::{number, studio_input};
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::motion::HoverIconExt as _;
use w2g_studio_core::theme::{rail_surface, section_title};

impl AlbumsPane {
    pub(crate) fn render_roster(
        &self,
        visible: usize,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let initial_load = self.loading && self.albums.is_empty() && self.config_error.is_none();
        let search_input = studio_input(
            &self.search,
            "Search titles, Han or Weibo UID",
            "Search titles, Han or Weibo UID",
            false,
            window,
            cx,
        );
        let roster = self.roster.clone();
        let list = div()
            .track_focus(&self.save_focus.roster_rows)
            // Capture the actual release before Kit's row click handler.
            // Its last-input keyboard flag does not change on mouse-up.
            .capture_any_mouse_up(cx.listener(|pane, event: &gpui::MouseUpEvent, _, cx| {
                if event.button == gpui::MouseButton::Left {
                    let roster = pane.roster.downgrade();
                    pane.roster.update(cx, |state, _| {
                        state.delegate_mut().begin_pointer_release();
                    });
                    cx.defer(move |cx| {
                        let _ = roster.update(cx, |state, _| {
                            state.delegate_mut().clear_pointer_press();
                        });
                    });
                }
            }))
            .on_mouse_up_out(
                gpui::MouseButton::Left,
                cx.listener(|pane, _, _, cx| {
                    pane.roster.update(cx, |state, _| {
                        state.delegate_mut().clear_pointer_press();
                    });
                }),
            )
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .child(gpui::container_query(move |slot, window, _| {
                // Fit whole Kit rows in the remaining space above the footer.
                let row = window.pixel_snap(window.rem_size() * ROSTER_ROW_REM);
                let rows = (slot.height / row).floor().max(1.);
                div()
                    .debug_selector(|| "album-roster-list".into())
                    .w_full()
                    .h((row * rows).min(slot.height))
                    .child(List::new(&roster).size_full())
            }));
        let roster = div()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .py_2()
            .px_1p5()
            .bg(rail_surface(cx))
            .border_r_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .child(section_title(tr("Album library")).text_sm().min_w_0())
                    .child(
                        button(
                            "add-album",
                            tr("New"),
                            !self.writing,
                            false,
                            cx,
                            |pane, window, cx| {
                                pane.request_destination(Destination::New, window, cx);
                            },
                        )
                        .small()
                        .when(!self.writing, |button| {
                            button.track_focus(&self.save_focus.new_profile)
                        })
                        .debug_selector(|| "add-album".into())
                        .hover_icon(IconName::Plus),
                    ),
            )
            .child(search_input)
            .child(self.roster_filters(cx))
            .when_else(
                initial_load,
                |roster| roster.child(roster_placeholder(cx)),
                |roster| {
                    roster
                        .when(visible == 0, |roster| {
                            let message = if self.albums.is_empty() {
                                tr("No album profiles yet. Select New to add one.")
                            } else {
                                tr("No matching albums. Try a different search or filter.")
                            };
                            roster.child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(message),
                            )
                        })
                        .child(list)
                },
            )
            .child(self.roster_footer(visible, initial_load, cx));
        div()
            .debug_selector(|| "album-roster-surface".into())
            .w(px(ROSTER_WIDTH))
            .when(window.rem_size() > px(16.), |rail| rail.w(rems(14.5)))
            .h_full()
            .flex_none()
            .bg(cx.theme().background)
            .child(roster)
    }

    pub(crate) fn roster_footer(&self, visible: usize, initial_load: bool, cx: &gpui::App) -> Div {
        let footer = div()
            .debug_selector(|| "album-roster-footer".into())
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .pt_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .text_sm()
            .text_color(cx.theme().muted_foreground);
        if initial_load {
            return footer.children([68., 96.].into_iter().map(|width| {
                div().h(px(16.)).flex().items_center().child(
                    div()
                        .w(px(width))
                        .h_2()
                        .rounded_sm()
                        .bg(cx.theme().skeleton),
                )
            }));
        }
        footer
            .child(message(
                if self.albums.len() == 1 {
                    "{} of {} album"
                } else {
                    "{} of {} albums"
                },
                &[
                    &number(i64::try_from(visible).unwrap_or_default()),
                    &number(i64::try_from(self.albums.len()).unwrap_or_default()),
                ],
            ))
            .child(message(
                if self.covers.roster.total == 1 {
                    "{} of {} cover selected"
                } else {
                    "{} of {} covers selected"
                },
                &[
                    &number(i64::try_from(self.covers.roster.picked).unwrap_or_default()),
                    &number(i64::try_from(self.covers.roster.total).unwrap_or_default()),
                ],
            ))
    }

    fn roster_filters(&self, cx: &mut Context<'_, Self>) -> ButtonGroup {
        segments("album-roster-filters", cx)
            .xsmall()
            .w_full()
            .children(
                [
                    (RailFilter::All, tr("All")),
                    (RailFilter::NeedsCover, tr("Needs cover")),
                ]
                .into_iter()
                .enumerate()
                .map(|(idx, (filter, label))| {
                    button(
                        ("album-filter", idx),
                        label,
                        true,
                        self.filter == filter,
                        cx,
                        move |pane, _, cx| {
                            pane.filter = filter;
                            cx.notify();
                        },
                    )
                    .debug_selector(move || format!("album-filter-{idx}"))
                    .h_6()
                    .px_0()
                    .flex_1()
                }),
            )
    }
}

pub(crate) fn roster_monogram(name: &str, active: bool, cx: &gpui::App) -> Div {
    let monogram = name.chars().find(|ch| ch.is_alphanumeric()).map_or_else(
        || "·".to_owned(),
        |ch| ch.to_uppercase().collect::<String>(),
    );
    div()
        .size_8()
        .flex_none()
        .rounded_md()
        .flex()
        .items_center()
        .justify_center()
        .bg(cx.theme().muted)
        .text_color(cx.theme().muted_foreground)
        .when(active, |tile| {
            tile.bg(cx.theme().primary)
                .text_color(cx.theme().primary_foreground)
        })
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(monogram)
}

fn roster_placeholder(cx: &gpui::App) -> Stateful<Div> {
    let color = cx.theme().skeleton;
    album_read_status("album-roster-loading", tr("Loading albums…"))
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_hidden()
        .flex()
        .flex_col()
        .children(
            [112., 84., 100.]
                .into_iter()
                .enumerate()
                .map(|(row, width)| {
                    div()
                        .h(rems(ROSTER_ROW_REM))
                        .flex_none()
                        .px_1p5()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().size_8().rounded_md().bg(color))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .w(px(width))
                                        .h_3()
                                        .rounded_sm()
                                        .overflow_hidden()
                                        .when_else(
                                            row == 0,
                                            |line| line.child(Skeleton::new().size_full()),
                                            |line| line.bg(color),
                                        ),
                                )
                                .child(div().w(px(56.)).h_2().rounded_sm().bg(color)),
                        )
                }),
        )
}
