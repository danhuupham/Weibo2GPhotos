use crate::state::{Destination, RailFilter};
use crate::view::button;
use crate::{AlbumsPane, ROSTER_WIDTH, album_read_status};
use gpui::prelude::*;
use gpui::{Context, Div, Stateful, Window, div, px};
use gpui_component::button::ButtonVariants as _;
use gpui_component::list::List;
use gpui_component::skeleton::Skeleton;
use gpui_component::{ActiveTheme as _, IconName};
use w2g_studio_core::input::{number, studio_input};
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::theme::section_title;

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
            .child(List::new(&self.roster).size_full());
        div()
            .debug_selector(|| "album-roster-surface".into())
            .w(px(ROSTER_WIDTH))
            .h_full()
            .min_h_0()
            .flex_none()
            .flex()
            .flex_col()
            .gap_2p5()
            .p_2p5()
            .bg(cx.theme().background)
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
                        .icon(IconName::Plus)
                        .when(!self.writing, |button| {
                            button.track_focus(&self.save_focus.new_profile)
                        })
                        .debug_selector(|| "add-album".into()),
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
                                tr("No albums yet. Select New to add your first local profile.")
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
            .child(self.roster_footer(visible, initial_load, cx))
    }

    pub(crate) fn roster_footer(&self, visible: usize, initial_load: bool, cx: &gpui::App) -> Div {
        let footer = div()
            .debug_selector(|| "album-roster-footer".into())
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
                    "{} of {} cover picked"
                } else {
                    "{} of {} covers picked"
                },
                &[
                    &number(i64::try_from(self.covers.roster.picked).unwrap_or_default()),
                    &number(i64::try_from(self.covers.roster.total).unwrap_or_default()),
                ],
            ))
    }

    fn roster_filters(&self, cx: &mut Context<'_, Self>) -> Div {
        div().flex().flex_wrap().gap_1().children(
            [
                (RailFilter::All, tr("All")),
                (RailFilter::NeedsCover, tr("Needs cover")),
                (RailFilter::Overrides, tr("Overrides")),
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
                .ghost()
                .px_2()
                .toggled(self.filter == filter)
            }),
        )
    }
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
                        .h(px(58.))
                        .flex_none()
                        .px_2()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().size(px(29.)).rounded_md().bg(color))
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
