use crate::state::{Confirmation, Stage};
use crate::{AlbumReviewDialog, AlbumsPane, ReviewReturnFocus};
use gpui::prelude::*;
use gpui::{Context, Div, Stateful, Window, div, px};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::dialog::{DialogEntrance, DialogFooter, DialogId};
use gpui_component::label::Label;
use gpui_component::{Disableable as _, WindowExt as _};
use std::cell::{Cell, OnceCell};
use std::rc::Rc;
use w2g_desktop::runtime::AlbumPreview;
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::route::{
    AlbumsTab, DashboardTab, HistoryTab, IssuesTab, PhotosTab, SettingsTab, StudioRoute, Workspace,
    bind_workspace_keys,
};
use w2g_studio_core::theme::paint_scope;

impl AlbumsPane {
    pub fn dismiss_review(&mut self, cx: &mut Context<'_, Self>) {
        if self.confirmation.take().is_none() {
            return;
        }
        self.invalidate_workspace_actions(cx);
        // Route/refresh notifications can arrive without an active Window
        // borrow. Invalidate the domain review now, then remove only its
        // owned Kit dialog, without reclaiming focus from a new route.
        if let Some(review) = &self.review_dialog {
            let dialog_id = review.dialog_id;
            let owner = review.window;
            let pane = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = owner.update(cx, |_, window, cx| {
                    let _ = pane.update(cx, |pane, cx| {
                        if pane.confirmation.is_some() {
                            return;
                        }
                        let Some(review) = pane
                            .review_dialog
                            .take_if(|review| review.dialog_id == dialog_id)
                        else {
                            return;
                        };
                        let previous = window.focused(cx);
                        let owned_focus = review.scope.as_ref().is_some_and(|scope| {
                            scope.is_focused(window) || scope.contains_focused(window, cx)
                        });
                        window.close_dialog_by_id(dialog_id, cx);
                        if owned_focus
                            && !window.has_active_dialog(cx)
                            && !window.has_active_sheet(cx)
                            && pane.pane_focus.is_rendered(window)
                        {
                            pane.pane_focus.focus(window, cx);
                        } else if !owned_focus
                            && let Some(focus) = previous.filter(|focus| focus.is_rendered(window))
                        {
                            focus.focus(window, cx);
                        }
                    });
                });
            });
        }
        cx.notify();
    }

    pub(crate) fn cancel_return_focus(&self) -> ReviewReturnFocus {
        match self.confirmation {
            Some(Confirmation::Bind { .. }) => ReviewReturnFocus::BindDestination,
            Some(Confirmation::Remove { .. }) => ReviewReturnFocus::RemoveProfile,
            Some(Confirmation::ApplyCovers { .. }) => ReviewReturnFocus::ApplyCovers,
            _ => ReviewReturnFocus::Pane,
        }
    }

    pub(crate) fn restore_review_focus(
        &self,
        target: ReviewReturnFocus,
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        let focus = match target {
            ReviewReturnFocus::BindDestination if self.can_review_binding(cx) => &self.bind_focus,
            ReviewReturnFocus::RemoveProfile if self.can_remove_profile() => &self.remove_focus,
            ReviewReturnFocus::ApplyCovers
                if self.stage == Stage::Covers && self.cover_scope_ready() =>
            {
                &self.apply_cover_focus
            }
            _ => &self.pane_focus,
        };
        focus.focus(window, cx);
    }

    fn owns_rendered_review(
        &self,
        review_id: u64,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> bool {
        self.workspace_active
            && self.confirmation.as_ref().map(Confirmation::review_id) == Some(review_id)
            && self.review_dialog.as_ref().is_some_and(|review| {
                review.review_id == review_id
                    && window.active_dialog(cx) == Some(review.dialog_id)
                    && review.scope.as_ref().is_some_and(|scope| {
                        scope.is_focused(window) || scope.contains_focused(window, cx)
                    })
            })
    }

    pub(crate) fn answer_rendered(
        &mut self,
        review_id: u64,
        accepted: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        // An unchanged domain review can be buried beneath a newer modal.
        // Only the topmost review that also owns focus may answer.
        if self.owns_rendered_review(review_id, window, cx) {
            self.answer(accepted, window, cx);
        }
    }

    pub fn cancel_review_for_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        if self.review_dialog.is_none() {
            return false;
        }
        self.answer(false, window, cx);
        true
    }

    pub(crate) fn review_detail(&self, confirmation: &Confirmation) -> String {
        match confirmation {
            Confirmation::Bind {
                name, destination, ..
            } => message(
                "Check access to Google Photos album “{}” and save it as the primary destination for “{}”? This will not upload photos.",
                &[&destination, &name],
            ),
            Confirmation::Discard { .. } => tr("Discard unsaved profile changes?").to_owned(),
            Confirmation::Remove { name, .. } => message(
                "Remove album profile “{}”? Upload history and photos on Google Photos will be kept.",
                &[&name],
            ),
            Confirmation::ApplyCovers { scope, force, .. } => {
                let destination = scope.as_ref().map_or_else(
                    || tr("across all albums with saved Google Photos destinations").to_owned(),
                    |scope| message("to saved Google Photos destinations for “{}”, including its year collections", &[&scope.name()]),
                );
                let force_note = if *force {
                    tr(" This includes covers already applied.")
                } else {
                    ""
                };
                message(
                    "Apply saved cover choices {}?{}",
                    &[&destination, &force_note],
                )
            }
        }
    }

    pub(crate) fn present_confirmation(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let _palette = paint_scope(cx);
        let Some(confirmation) = self.confirmation.clone() else {
            return;
        };
        let review_id = confirmation.review_id();
        if self
            .review_dialog
            .as_ref()
            .is_some_and(|review| review.review_id == review_id)
        {
            return;
        }
        self.invalidate_workspace_actions(cx);
        if let Some(old) = self.review_dialog.take() {
            window.close_dialog_by_id(old.dialog_id, cx);
        }
        if window.has_active_dialog(cx) || window.has_active_sheet(cx) {
            self.confirmation = None;
            cx.notify();
            return;
        }
        let opener = match self.cancel_return_focus() {
            ReviewReturnFocus::BindDestination => &self.bind_focus,
            ReviewReturnFocus::RemoveProfile => &self.remove_focus,
            ReviewReturnFocus::ApplyCovers => &self.apply_cover_focus,
            ReviewReturnFocus::Pane => &self.pane_focus,
        };
        opener.focus(window, cx);
        let commit_label = match &confirmation {
            Confirmation::ApplyCovers { .. } => tr("Apply to Google Photos"),
            Confirmation::Remove { .. } => tr("Remove album profile"),
            _ => tr("Confirm"),
        };
        let title = match confirmation {
            Confirmation::Bind { .. } => tr("Review destination…"),
            Confirmation::Discard { .. } => tr("Discard unsaved changes?"),
            Confirmation::Remove { .. } => tr("Remove album profile"),
            Confirmation::ApplyCovers { .. } => tr("Apply to Google Photos…"),
        };
        let detail = self.review_detail(&confirmation);
        let destructive = matches!(
            confirmation,
            Confirmation::Remove { .. } | Confirmation::Discard { .. }
        );
        // Kit keeps the previous review mounted while its FadeSlide exits.
        self.cancel_focus = cx.focus_handle().tab_stop(true);
        self.save_focus.review = cx.focus_handle();
        let initial_focus = Cell::new(true);
        let cancel_focus = self.cancel_focus.clone();
        let review_scope = self.save_focus.review.clone();
        let identity = Rc::new(OnceCell::<DialogId>::new());
        let builder_id = Rc::clone(&identity);
        let pane = cx.weak_entity();
        let dialog_id = window.open_dialog(cx, move |dialog, window, cx| {
            let _palette = paint_scope(cx);
            let active = builder_id
                .get()
                .is_some_and(|id| window.active_dialog(cx) == Some(*id));
            // Kit first focuses the modal shell. Choose Cancel on this
            // opening only; repainting must never steal Tab focus.
            if active && initial_focus.replace(false) {
                cancel_focus.focus(window, cx);
            }
            let action = |accepted| {
                let pane = pane.clone();
                move |window: &mut Window, cx: &mut gpui::App| {
                    let _ = pane.update(cx, |pane, cx| {
                        pane.answer_rendered(review_id, accepted, window, cx);
                    });
                }
            };
            let cancel = action(false);
            let dismiss = cancel.clone();
            let confirm = action(true);
            dialog
                .title(title)
                // Kit only scrolls the body, not its header. Long source
                // lists must not hide the reviewed destination or operation.
                .child(
                    div()
                        .w_full()
                        .flex_none()
                        .debug_selector(|| "album-review-detail".into())
                        .child(Label::new(detail.clone()).id("album-review-detail")),
                )
                .centered()
                .width(px(520.))
                .close_button(false)
                .overlay_closable(true)
                .entrance(DialogEntrance::FadeSlide)
                // A bare Enter on the dialog shell is not an approval.
                .on_ok(|_, _, _| false)
                .on_cancel(move |_, window, cx| {
                    if active {
                        dismiss(window, cx);
                    }
                    false
                })
                .footer(
                    DialogFooter::new().child(
                        review_routes(&pane, review_id)
                            .when(active, |row| row.track_focus(&review_scope))
                            .flex()
                            .gap_2()
                            .child(
                                Button::new(("album-confirm-cancel", review_id))
                                    .label(tr("Cancel"))
                                    .disabled(!active)
                                    .debug_selector(|| "album-confirm-cancel".into())
                                    .when(active, |button| {
                                        button
                                            .track_focus(&cancel_focus)
                                            .on_click(move |_, window, cx| cancel(window, cx))
                                    }),
                            )
                            .child(
                                Button::new(("album-confirm", review_id))
                                    .label(commit_label)
                                    .when_else(
                                        destructive,
                                        ButtonVariants::danger,
                                        ButtonVariants::primary,
                                    )
                                    .disabled(!active)
                                    .debug_selector(|| "album-confirm".into())
                                    .when(active, |button| {
                                        button.on_click(move |_, window, cx| confirm(window, cx))
                                    }),
                            ),
                    ),
                )
        });
        let _ = identity.set(dialog_id);
        self.review_dialog = Some(AlbumReviewDialog {
            review_id,
            dialog_id,
            window: window.window_handle(),
            scope: window.focused(cx),
        });
        cx.notify();
    }
}

pub(crate) fn album_action_handler(
    return_focus: ReviewReturnFocus,
    action: impl Fn(&mut AlbumsPane, &mut Window, &mut Context<'_, AlbumsPane>) + 'static,
) -> impl Fn(&mut AlbumsPane, &gpui::ClickEvent, &mut Window, &mut Context<'_, AlbumsPane>) + 'static
{
    move |pane, _, window, cx| {
        let reviewing = pane.confirmation.is_some();
        let writing = pane.writing;
        let sync_starting = pane.sync_starting;
        let checking = pane.preview_cancel.is_some();
        action(pane, window, cx);
        if pane.confirmation.is_some() {
            pane.present_confirmation(window, cx);
        } else if reviewing && pane.confirmation.is_none() {
            pane.restore_review_focus(return_focus, window, cx);
        } else if (!writing && pane.writing)
            || (!sync_starting && pane.sync_starting)
            || checking != pane.preview_cancel.is_some()
        {
            // The dispatched control becomes disabled while the request is
            // pending. Keep a mounted keyboard scope before its focus is
            // lost, rather than reclaiming focus when the worker completes.
            pane.pane_focus.focus(window, cx);
        }
    }
}

// Existing Studio navigation commands remain available while a review owns
// focus. Bind them only in this dialog's context so Kit owns Tab and Escape.
pub(crate) fn register_review_routes(cx: &mut gpui::App) {
    let context = Some("StudioAlbumReview");
    bind_workspace_keys(cx, context, context);
}

fn review_routes(pane: &gpui::WeakEntity<AlbumsPane>, review_id: u64) -> Stateful<Div> {
    let route = |workspace| {
        let pane = pane.clone();
        move |window: &mut Window, cx: &mut gpui::App| {
            let _ = pane.update(cx, |pane, cx| {
                if pane.owns_rendered_review(review_id, window, cx) {
                    pane.answer(false, window, cx);
                    cx.emit(StudioRoute::Workspace(workspace));
                }
            });
        }
    };
    let dashboard = route(Workspace::Dashboard);
    let issues = route(Workspace::Issues);
    let history = route(Workspace::History);
    let photos = route(Workspace::Photos);
    let albums = route(Workspace::Albums);
    let settings = route(Workspace::Settings);
    div()
        .id("album-review-actions")
        .key_context("StudioAlbumReview")
        .on_action(move |_: &DashboardTab, window, cx| dashboard(window, cx))
        .on_action(move |_: &IssuesTab, window, cx| issues(window, cx))
        .on_action(move |_: &HistoryTab, window, cx| history(window, cx))
        .on_action(move |_: &PhotosTab, window, cx| photos(window, cx))
        .on_action(move |_: &AlbumsTab, window, cx| albums(window, cx))
        .on_action(move |_: &SettingsTab, window, cx| settings(window, cx))
}

pub(crate) fn preview_summary(name: &str, report: AlbumPreview) -> String {
    if report == AlbumPreview::default() {
        return message(
            "“{}” · No readable entries on the first wall page for any saved source.",
            &[&name],
        );
    }
    message(
        "“{}” · Untracked: {} · Tracked for this source: {} · Tracked for another source: {} · Entries without a photo ID: {}. Counts are per source, before screening.",
        &[
            &name,
            &report.new_ids,
            &report.tracked_here,
            &report.tracked_elsewhere,
            &report.unknown,
        ],
    )
}
