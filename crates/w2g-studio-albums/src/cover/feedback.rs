use crate::view::segments;
use crate::{AlbumsPane, Stage, album_read_status, button};
use gpui::prelude::*;
use gpui::{Context, Div, Role, Stateful, Window, div, px, rems};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::checkbox::Checkbox;
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _};
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::motion;
use w2g_sync::maint::set_covers::ExactCoverScope;

impl AlbumsPane {
    pub(crate) fn render_cover_feedback(
        &self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let cached_error = self.covers.focus_error.as_deref().filter(|_| {
            self.covers
                .current()
                .is_some_and(|album| !album.cells.is_empty())
        });
        let busy = self.covers.applying || self.covers.picking;
        let has_text =
            cached_error.is_some() || self.covers.notice.is_some() || self.notice.is_some();
        if !busy && !has_text {
            return div().h_0();
        }
        let body = div()
            .debug_selector(|| "cover-feedback-body".into())
            .size_full()
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .min_w_0()
                    .h_full()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .when(busy, |body| {
                        body.child(
                            album_read_status("cover-job-pending", tr("Working…"))
                                .flex_none()
                                .h_3()
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_xs()
                                .line_height(gpui::relative(1.))
                                .text_color(cx.theme().muted_foreground)
                                .child(motion::live_pulse_dot(
                                    "cover-working",
                                    busy,
                                    cx.theme().primary,
                                    cx,
                                ))
                                .child(tr("Working…")),
                        )
                    })
                    .when(has_text, |body| {
                        body.child(
                            div()
                                .debug_selector(|| "cover-feedback-viewport".into())
                                .relative()
                                .flex_1()
                                .min_h_0()
                                .min_w_0()
                                .overflow_hidden()
                                .child(self.cover_feedback_text(cached_error, cx))
                                .vertical_scrollbar(&self.covers.feedback_scroll),
                        )
                    }),
            )
            .when(cached_error.is_some(), |row| {
                row.child(
                    Button::new("retry-cover-refresh")
                        .small()
                        .label(tr("Retry"))
                        .track_focus(&self.retry_cover_focus)
                        .disabled(self.covers.loading)
                        .debug_selector(|| "retry-cover-refresh".into())
                        .on_click(cx.listener(|pane, _, window, cx| {
                            pane.load_covers(cx);
                            pane.pane_focus.focus(window, cx);
                        })),
                )
            });
        div()
            .h(rems(2.75))
            .w_full()
            .flex_none()
            .child(crate::view::notice_entrance(
                "cover-feedback-body",
                body,
                window,
                cx,
            ))
    }

    fn cover_feedback_text(&self, cached_error: Option<&str>, cx: &gpui::App) -> Stateful<Div> {
        let scroll = self.covers.feedback_scroll.clone();
        let focus_accent = cx.theme().primary;
        div()
            .id("cover-feedback")
            .debug_selector(|| "cover-feedback".into())
            // Give the scroller the resolved slot, not a percentage-sized flex child.
            .absolute()
            .inset_0()
            .min_w_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .overflow_y_scroll()
            .track_scroll(&self.covers.feedback_scroll)
            .pr_2()
            .line_height(gpui::relative(1.25))
            .tab_index(0)
            .border_1()
            .border_color(gpui::transparent_black())
            .focus_visible(move |style| style.border_color(focus_accent))
            .on_key_down(move |event, window, cx| {
                let max = scroll.max_offset().y;
                if event.keystroke.modifiers.modified() || max <= px(0.) {
                    return;
                }
                let line = window.rem_size();
                let page = (scroll.bounds().size.height - line).max(line);
                let delta = match event.keystroke.key.as_str() {
                    "up" => line,
                    "down" => -line,
                    "pageup" => page,
                    "pagedown" => -page,
                    _ => return,
                };
                let mut offset = scroll.offset();
                let y = (offset.y + delta).clamp(-max, px(0.));
                if y != offset.y {
                    offset.y = y;
                    scroll.set_offset(offset);
                    window.refresh();
                }
                cx.stop_propagation();
            })
            .when_some(self.covers.notice.as_ref(), |body, notice| {
                body.child(notice.line(cx))
            })
            .when_some(self.notice.as_ref(), |body, notice| {
                let (color, label) = crate::album_notice_label(notice, cx);
                body.child(cover_feedback_line("cover-album-notice", color, label))
            })
            .when_some(cached_error, |body, error| {
                body.child(cover_feedback_line(
                    "cover-cached-error",
                    cx.theme().danger,
                    message(
                        "Could not refresh cover candidates. Showing the last loaded set. {}",
                        &[&error],
                    ),
                ))
            })
    }

    pub(crate) fn is_current_cover_review(
        &self,
        scope: Option<&ExactCoverScope>,
        force: bool,
    ) -> bool {
        self.stage == Stage::Covers
            && self.cover_scope_ready()
            && self.covers.force == force
            && match scope {
                None => self.covers.all_albums,
                Some(ExactCoverScope::LogicalAlbum { name, album_num }) => {
                    !self.covers.all_albums
                        && self.selected.as_ref() == Some(name)
                        && self.covers.focus_name.as_ref() == Some(name)
                        && self.covers.focused.album_num == Some(*album_num)
                }
                _ => false,
            }
    }

    pub(crate) fn cover_scope_ready(&self) -> bool {
        (self.covers.all_albums
            || (self.covers.focused.album_num.is_some() && !self.covers.loading))
            && !self.creating
            && !self.covers.applying
            && !self.covers.picking
    }

    pub(crate) fn render_cover_actions(
        &self,
        compact: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Stateful<Div> {
        let scope_ready = self.cover_scope_ready();
        let narrow = window.viewport_size().width < window.rem_size() * 48.;
        let modal_inert = w2g_studio_core::input::modal_open(window, cx);
        div()
            .id("album-cover-actions")
            .debug_selector(|| "album-cover-actions".into())
            .flex_none()
            .pt_1()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .debug_selector(|| "cover-feedback-zone".into())
                    .flex()
                    .items_center()
                    .when(narrow, Styled::flex_wrap)
                    .gap_2()
                    .child(self.render_cover_scope(compact, modal_inert, cx))
                    .child(
                        // Wrap the receipt and Apply together: a settling receipt
                        // cannot add a flex line or displace a gallery row.
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .min_h(rems(2.75))
                            .items_center()
                            .gap_2()
                            .when(narrow, |band| band.flex_basis(rems(20.)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(self.render_cover_feedback(window, cx)),
                            )
                            .child(
                                button(
                                    "apply-covers",
                                    tr("Apply…"),
                                    scope_ready,
                                    false,
                                    cx,
                                    |pane, _, cx| pane.plan_cover_job(cx),
                                )
                                .primary()
                                .accessibility_label(tr("Apply to Google Photos…"))
                                .when(scope_ready, |apply| {
                                    apply.track_focus(&self.apply_cover_focus)
                                })
                                .debug_selector(|| "apply-covers".into()),
                            ),
                    ),
            )
    }

    fn render_cover_scope(
        &self,
        compact: bool,
        modal_inert: bool,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let scope = segments("cover-scope", cx)
            .compact()
            .child(
                button(
                    "cover-this-album",
                    if compact {
                        tr("Selected album")
                    } else {
                        tr("Selected album only")
                    },
                    true,
                    !self.covers.all_albums,
                    cx,
                    |pane, _, cx| {
                        pane.change_cover_scope(false, cx);
                    },
                )
                .debug_selector(|| "cover-this-album".into())
                .accessibility_label(tr("Selected album only")),
            )
            .child(
                button(
                    "cover-all-albums",
                    tr("All albums"),
                    true,
                    self.covers.all_albums,
                    cx,
                    |pane, _, cx| {
                        pane.change_cover_scope(true, cx);
                    },
                )
                .debug_selector(|| "cover-all-albums".into()),
            );
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .when(compact, |row| row.flex_col().items_start().gap_1())
            .child(scope)
            .child(self.render_force_toggle(modal_inert, cx))
    }

    fn render_force_toggle(&self, modal_inert: bool, cx: &mut Context<'_, Self>) -> Checkbox {
        Checkbox::new("cover-force")
            .label(tr("Force re-apply"))
            .checked(self.covers.force)
            .disabled(modal_inert)
            .debug_selector(|| "cover-force".into())
            .on_change(cx.listener(|pane, checked, window, cx| {
                pane.change_cover_force(*checked, cx);
                // Kit Checkbox intentionally does not take focus on pointer down;
                // Move focus off Apply so Enter or Space cannot trigger it again.
                if !window.last_input_was_keyboard() {
                    pane.pane_focus.focus(window, cx);
                }
                cx.notify();
            }))
    }

    pub(crate) fn change_cover_force(&mut self, force: bool, cx: &mut Context<'_, Self>) {
        if self.covers.force != force {
            self.covers.force = force;
            self.dismiss_review(cx);
            cx.notify();
        }
    }

    pub(crate) fn change_cover_scope(&mut self, all_albums: bool, cx: &mut Context<'_, Self>) {
        if self.covers.all_albums != all_albums {
            self.covers.all_albums = all_albums;
            self.dismiss_review(cx);
            cx.notify();
        }
    }
}

pub(super) fn cover_feedback_line(
    id: &'static str,
    color: gpui::Hsla,
    label: String,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.into())
        .role(Role::Status)
        .aria_label(label.clone())
        .flex_none()
        .min_w_0()
        .text_sm()
        .text_color(color)
        .child(label)
}
