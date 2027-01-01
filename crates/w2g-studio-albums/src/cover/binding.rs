use crate::{AlbumsPane, Confirmation, album_read_status, button};
use gpui::prelude::*;
use gpui::{ClipboardItem, Context, Div, Role, Stateful, Window, div, px};
use gpui_component::ActiveTheme as _;
use w2g_studio_core::icons;
use w2g_studio_core::input::studio_input;
use w2g_studio_core::locale::tr;
use w2g_studio_core::motion::HoverIconExt as _;
use w2g_studio_core::notices::{NoticeEvent, NoticeLevel, NoticeSource, NoticeText};
use w2g_studio_core::theme::eyebrow;

impl AlbumsPane {
    pub(crate) fn unbound_binding_target(&self) -> Option<u32> {
        self.covers.focused.album_num.filter(|_| {
            self.covers.focus_error.is_none()
                && self.covers.focused.primary_id.is_none()
                && self.selected == self.covers.focus_name
        })
    }

    pub(crate) fn can_review_binding(&self, cx: &gpui::App) -> bool {
        self.unbound_binding_target().is_some()
            && !self.loading
            && !self.covers.loading
            && !self.writing
            && !self.is_dirty()
            && !self.destination.read(cx).value().trim().is_empty()
    }

    pub(crate) fn render_binding(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> Div {
        let (label, status_color) = if self.covers.focus_error.is_some() {
            (tr("Saved destination unavailable."), cx.theme().warning)
        } else if let Some(status) = self.probe_status() {
            (status, cx.theme().muted_foreground)
        } else if self.covers.focused.primary_id.is_some() {
            (
                tr("Main destination saved · access not checked"),
                cx.theme().success,
            )
        } else {
            (tr("No main destination saved."), cx.theme().warning)
        };
        let target = self.unbound_binding_target();
        let refreshing = self.loading || self.covers.loading;
        let destination_input = target.map(|_| {
            studio_input(
                &self.destination,
                "Google Photos album ID",
                "Google Photos album ID",
                self.writing,
                window,
                cx,
            )
        });
        let destination_nonempty = !self.destination.read(cx).value().trim().is_empty();
        let recheck = self.probe_button(cx);
        div()
            .relative()
            .flex()
            .flex_col()
            .gap_2()
            .text_sm()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        w2g_studio_core::theme::section_title(tr("Google Photos destination"))
                            .text_base(),
                    )
                    .when_some(self.selected.clone(), |row, name| {
                        row.child(
                            button(
                                "copy-cover-album-name",
                                tr("Copy exact saved title"),
                                true,
                                false,
                                cx,
                                move |pane, window, cx| {
                                    if !pane.workspace_active
                                        || pane.selected.as_ref() != Some(&name)
                                        || w2g_studio_core::input::modal_open(window, cx)
                                    {
                                        return;
                                    }
                                    cx.write_to_clipboard(ClipboardItem::new_string(name.clone()));
                                    cx.emit(NoticeEvent::Show(
                                        NoticeSource::Albums,
                                        NoticeLevel::Success,
                                        NoticeText::Label("Copied"),
                                    ));
                                },
                            )
                            .debug_selector(|| "copy-cover-album-name".into())
                            .hover_icon(icons::COPY),
                        )
                    }),
            )
            .when_else(
                self.reading_first_binding(),
                |panel| {
                    panel.child(binding_placeholder(
                        "album-binding-loading",
                        tr("Reading saved destination…"),
                        cx,
                    ))
                },
                |panel| {
                    panel.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(div().size_2().rounded_full().flex_none().bg(status_color))
                            .child(div().font_weight(gpui::FontWeight::MEDIUM).child(label))
                            .when_some(recheck, ParentElement::child)
                            .when_some(
                                (self.covers.focus_error.is_none()
                                    && self.covers.focus_name == self.selected)
                                    .then_some(self.covers.focused.primary_id.as_ref())
                                    .flatten(),
                                |row, id| {
                                    row.child(
                                        div()
                                            .min_w_0()
                                            .max_w_full()
                                            .truncate()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(id.clone()),
                                    )
                                },
                            ),
                    )
                },
            )
            .when(
                refreshing && self.covers.focused.album_num.is_some(),
                |panel| {
                    panel.child(
                        album_read_status(
                            "album-binding-refresh",
                            tr("Reading saved destination…"),
                        )
                        .absolute()
                        .size_1(),
                    )
                },
            )
            .when_some(target.zip(destination_input), |this, (album_num, input)| {
                this.child(self.render_binding_input(
                    album_num,
                    input,
                    refreshing,
                    destination_nonempty,
                    cx,
                ))
            })
            .child(Self::render_binding_help(cx))
    }

    fn render_binding_input(
        &self,
        album_num: u32,
        input: impl IntoElement,
        refreshing: bool,
        destination_nonempty: bool,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(if self.is_dirty() {
                        tr("Save your profile first. Then enter a Google Photos album ID to check access and save the destination.")
                    } else {
                        tr("Enter a Google Photos album ID to check access and save the destination.")
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w(gpui::rems(14.)).max_w_full().child(input))
                    .child(
                        button(
                            "review-binding",
                            tr("Review destination…"),
                            !refreshing
                                && !self.writing
                                && !self.is_dirty()
                                && destination_nonempty,
                            false,
                            cx,
                            move |pane, _, cx| {
                                let Some(name) = pane.selected.clone() else {
                                    return;
                                };
                                if pane.confirmation.is_some()
                                    || !pane.can_review_binding(cx)
                                    || pane.unbound_binding_target() != Some(album_num)
                                {
                                    return;
                                }
                                let destination =
                                    pane.destination.read(cx).value().trim().to_owned();
                                if destination.is_empty() {
                                    return;
                                }
                                pane.review_id = pane.review_id.wrapping_add(1);
                                pane.confirmation = Some(Confirmation::Bind {
                                    id: pane.review_id,
                                    name,
                                    album_num,
                                    destination,
                                });
                                cx.notify();
                            },
                        )
                        .when(self.can_review_binding(cx), |button| {
                            button.track_focus(&self.bind_focus)
                        }),
                    ),
            )
    }

    fn render_binding_help(cx: &gpui::App) -> Div {
        div()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(tr(
                "Editing this profile never changes Google Photos destinations. Run weibo2gphotos album bind in the CLI to create or replace a binding.",
            ))
    }

    pub(super) fn reading_first_binding(&self) -> bool {
        self.covers.loading && self.covers.focused.album_num.is_none()
    }

    pub(crate) fn render_cover_binding_badge(&self, cx: &mut Context<'_, Self>) -> Div {
        let label = self.cover_binding_label();
        div()
            .debug_selector(|| "cover-binding".into())
            .flex_1()
            .min_w(gpui::rems(20.))
            .max_w_full()
            .min_h(gpui::rems(1.5))
            .flex()
            .items_center()
            .child(if self.reading_first_binding() {
                binding_placeholder(
                    "cover-binding-loading",
                    tr("Reading saved destination…"),
                    cx,
                )
                .into_any_element()
            } else {
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        eyebrow(label, cx)
                            .id("cover-binding")
                            .role(Role::Status)
                            .aria_label(label)
                            .min_w_0()
                            .whitespace_normal(),
                    )
                    .when_some(self.probe_button(cx), ParentElement::child)
                    .into_any_element()
            })
    }

    pub(crate) fn cover_binding_label(&self) -> &'static str {
        if self.covers.focus_error.is_some() || self.selected.is_none() {
            tr("Destination not available")
        } else if let Some(status) = self.probe_status() {
            status
        } else if self.covers.target.is_some_and(|year| year != i32::MIN) {
            tr("No Google Photos destination checked for this year slot")
        } else if self.covers.focused.primary_id.is_some() {
            tr("Main destination saved · access not checked")
        } else {
            tr("No main destination · year slots are separate")
        }
    }
}

fn binding_placeholder(id: &'static str, label: &'static str, cx: &gpui::App) -> Stateful<Div> {
    album_read_status(id, label)
        .h(px(18.))
        .w(px(128.))
        .max_w_full()
        .flex()
        .items_center()
        .child(div().w_full().h_2().rounded_sm().bg(cx.theme().skeleton))
}
