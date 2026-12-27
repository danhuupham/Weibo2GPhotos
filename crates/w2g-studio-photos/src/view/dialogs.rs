use crate::{CleanupReview, PhotosPane};
use gpui::prelude::*;
use gpui::{ClickEvent, Context, Div, KeyDownEvent, Role, Window, div, px};
use gpui_component::Disableable as _;
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::dialog::{Dialog, DialogEntrance, DialogFooter};
use gpui_component::scroll::ScrollableElement as _;
use w2g_studio_core::input::content_viewport;
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::theme::paint_scope;
use w2g_sync::maint::photo_actions::{PhotoActionKind, PhotoActionOutcome};

impl PhotosPane {
    pub(crate) fn cleanup_dialog(
        &self,
        dialog: Dialog,
        id: u64,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) -> Dialog {
        let _palette = paint_scope(cx);
        let Some(review) = self
            .cleanup_review
            .as_ref()
            .filter(|review| review.id == id)
        else {
            return dialog;
        };
        let name = tr(review.kind.display_label());
        let height = (content_viewport(window).height - px(120.)).clamp(px(160.), px(360.));
        let can_apply = !self.results_loading(cx)
            && review
                .result
                .as_ref()
                .and_then(|result| result.as_ref().ok())
                .is_some_and(|preview| preview.actionable_count() > 0);
        dialog
            .title(message("Review {} for this page", &[&name]))
            .w(px(680.))
            .centered()
            .entrance(DialogEntrance::None)
            .close_button(false)
            .overlay_closable(false)
            // Kit owns the Escape action. Our callback closes only this owned dialog.
            .on_ok(|_, _, _| false)
            .on_cancel({
                let cancel = cx.listener(move |this, _: &ClickEvent, window, cx| {
                    if this
                        .cleanup_review
                        .as_ref()
                        .is_some_and(|review| review.id == id)
                    {
                        this.close_review(window, cx);
                    }
                });
                move |event, window, cx| {
                    cancel(event, window, cx);
                    false
                }
            })
            .child(
                div()
                    .id("photos-cleanup-confirm")
                    .track_focus(&self.cleanup_focus)
                    .key_context("StudioPhotoDialog")
                    .on_key_down(cx.listener(Self::page_cleanup_review))
                    .debug_selector(|| "cleanup-modal-card".into())
                    .flex()
                    .flex_col()
                    .gap_2()
                    // Fixed geometry keeps the footer stable when review data settles.
                    .h(height)
                    .w_full()
                    .min_w_0()
                    .child(div().flex_none().child(gpui::text!(
                        id = "cleanup-library-warning",
                        tr("This changes the Google Photos library item, not just its album.")
                    )))
                    .child(div().flex_none().child(gpui::text!(
                        id = "cleanup-preview-scope",
                        tr("The preview shows albums tracked by this app.")
                    )))
                    .when(review.hidden > 0, |el| {
                        el.child(div().flex_none().child(gpui::text!(
                            id = "cleanup-excluded-count",
                            message(
                                "Excluded by filters or on other pages · {}",
                                &[&review.hidden]
                            )
                        )))
                    })
                    .child(
                        div()
                            .debug_selector(|| "cleanup-content-viewport".into())
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .child(
                                div()
                                    .id(("cleanup-content", id))
                                    .size_full()
                                    .overflow_x_hidden()
                                    .overflow_y_scroll()
                                    .track_scroll(&review.scroll)
                                    .pr_3()
                                    .child(cleanup_preview_content(review)),
                            )
                            .vertical_scrollbar(&review.scroll),
                    )
                    .child(self.cleanup_footer(review, can_apply, cx)),
            )
    }

    fn cleanup_footer(
        &self,
        review: &CleanupReview,
        can_apply: bool,
        cx: &mut Context<'_, Self>,
    ) -> DialogFooter {
        let id = review.id;
        let action_label = if review.kind == PhotoActionKind::Trash {
            tr("Move to Trash")
        } else {
            tr("Archive photos")
        };
        DialogFooter::new()
            .flex_none()
            .flex_wrap()
            .child(
                Button::new("photos-cleanup-cancel")
                    .label(tr("Cancel"))
                    .track_focus(&self.cleanup_cancel)
                    .debug_selector(|| "cleanup-cancel".into())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_review(window, cx);
                    })),
            )
            .child(
                Button::new("photos-cleanup-apply")
                    .label(action_label)
                    .disabled(!can_apply)
                    .debug_selector(|| "cleanup-apply".into())
                    .when(
                        review.kind == PhotoActionKind::Trash,
                        ButtonVariants::danger,
                    )
                    .when(can_apply, |el| {
                        el.on_click(cx.listener(move |this, _, window, cx| {
                            this.confirm_cleanup(id, window, cx);
                        }))
                    }),
            )
    }

    fn page_cleanup_review(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(review) = &self.cleanup_review else {
            return;
        };
        if event.keystroke.modifiers != gpui::Modifiers::none() {
            return;
        }
        let page = review.scroll.bounds().size.height;
        let delta = match event.keystroke.key.as_str() {
            "pageup" => page,
            "pagedown" => -page,
            _ => return,
        };
        let offset = review.scroll.offset();
        let y = (offset.y + delta).clamp(-review.scroll.max_offset().y, px(0.));
        if y != offset.y {
            review.scroll.set_offset(gpui::point(offset.x, y));
            window.refresh();
        }
        cx.stop_propagation();
    }
}

fn cleanup_preview_content(review: &CleanupReview) -> Div {
    match &review.result {
        None => div().child(gpui::text!(
            id = "cleanup-preview-pending",
            tr("Reading selected photos locally…")
        )),
        Some(Err(message)) => div().w_full().min_w_0().child(
            div()
                .id("cleanup-preview-error")
                .role(Role::Alert)
                .aria_label(message.clone())
                .debug_selector(|| "cleanup-preview-end".into())
                .w_full()
                .min_w_0()
                .whitespace_normal()
                .child(gpui::text!(
                    id = "cleanup-preview-error-label",
                    message.clone()
                )),
        ),
        Some(Ok(preview)) => div()
            .w_full()
            .min_w_0()
            .child(gpui::text!(
                id = "cleanup-preview-summary",
                message(
                    if preview.actionable_count() == 1 {
                        "{} distinct Google Photos item can be changed."
                    } else {
                        "{} distinct Google Photos items can be changed."
                    },
                    &[&preview.actionable_count()]
                )
            ))
            .child(div().id("cleanup-photo-list").w_full().min_w_0().children(
                preview.items().iter().enumerate().map(|(index, item)| {
                    let album = item.album.as_deref().unwrap_or(tr("Unknown album"));
                    let uid = item.uid.as_deref().unwrap_or("?");
                    let pid = item.pid.as_deref().unwrap_or("?");
                    let label = if item.outcome == PhotoActionOutcome::DryRunEligible {
                        tr("Ready")
                    } else {
                        item.reason.as_deref().unwrap_or(tr("Blocked"))
                    };
                    div()
                        .w_full()
                        .min_w_0()
                        .py_1()
                        .text_sm()
                        .whitespace_normal()
                        .when(index + 1 == preview.items().len(), |row| {
                            row.debug_selector(|| "cleanup-preview-end".into())
                        })
                        .child(gpui::text!(
                            id = ("cleanup-preview-row", index),
                            format!("{album} · {uid}:{pid} · {label}")
                        ))
                }),
            )),
    }
}
