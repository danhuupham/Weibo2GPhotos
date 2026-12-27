use super::events::refresh_in;
use super::{CloseReview, ReturnFocus, StudioRoot};
use gpui::prelude::*;
use gpui::{App, Context, Entity, FocusHandle, Role, Window, px};
use gpui_component::button::Button;
use gpui_component::dialog::{DialogEntrance, DialogId};
use gpui_component::{Selectable as _, WindowExt, h_flex, v_flex};
use std::cell::{Cell, OnceCell};
use std::rc::Rc;
use w2g_studio_albums::AlbumsPane;
use w2g_studio_core::locale::tr;
use w2g_studio_core::route::{FocusNext, Workspace};
use w2g_studio_core::theme::paint_scope;
use w2g_studio_settings::SettingsPane;

impl StudioRoot {
    #[doc(hidden)]
    pub fn install_close_guard(
        studio: &Entity<Self>,
        window: &Window,
        cx: &App,
        hide_window: impl Fn(&Window) -> bool + 'static,
    ) {
        let studio = studio.downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            let observed_size = studio.upgrade().and_then(|studio| {
                studio
                    .read(cx)
                    .window_size_observation
                    .as_ref()
                    .map(Rc::clone)
            });
            let hidden = if let Some(observed_size) = observed_size {
                observed_size.capture_before_hide(window, &hide_window)
            } else {
                hide_window(window)
            };
            if hidden {
                return false;
            }
            studio
                .update(cx, |root, cx| root.request_window_close(window, cx))
                .unwrap_or(true)
        });
    }

    #[doc(hidden)]
    pub fn request_window_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        if self.close_review.is_some() {
            return false;
        }
        if self.albums.as_ref().is_some_and(|albums| {
            albums.update(cx, |pane, cx| pane.cancel_review_for_close(window, cx))
        }) && (window.has_active_dialog(cx) || window.has_active_sheet(cx))
        {
            // The Albums review is gone; an unrelated owned overlay must
            // not be covered by a competing window-close confirmation.
            return false;
        }
        if !self.has_unsaved_form(cx) {
            self.capture_pending_window_size(window);
            return true;
        }
        if self.pending_route.is_some() || window.has_active_prompt() {
            return false;
        }
        // Carry the already validated caller across synchronous overlay
        // closure; its workspace control may not have painted again yet.
        let closing_overlay = self.launcher.is_some() || self.activity_open;
        let overlay_caller = self.return_focus.clone();
        if self.launcher.is_some() {
            self.close_launcher(window, cx);
        }
        if self.activity_open {
            self.close_activity(window, cx);
        }
        if window.has_active_dialog(cx) {
            return false;
        }
        self.close_review = Some(CloseReview {
            previous_focus: if closing_overlay {
                overlay_caller
            } else {
                self.capture_return_focus(window, cx)
            },
        });
        self.open_discard(window, cx);
        cx.notify();
        false
    }

    pub(crate) fn capture_return_focus(&self, window: &Window, cx: &App) -> Option<ReturnFocus> {
        self.notices
            .read(cx)
            .focused_control(window)
            .map(ReturnFocus::Notice)
            .or_else(|| {
                let focus = window.focused(cx)?;
                // Only the actual Studio subtree owns retained element focus.
                // Kit's outer per-anchor ToastStack is a separate focusable
                // node and may disappear during suspension, even if the
                // same receipts are projected again later.
                if focus != self.focus && !self.focus.contains(&focus, window) {
                    return None;
                }
                let draft_target = window
                    .context_stack()
                    .iter()
                    .any(|context| context.contains("Input"));
                Some(ReturnFocus::Element {
                    focus,
                    draft_target,
                })
            })
    }

    pub(crate) fn restore_return_focus(
        &self,
        previous: Option<ReturnFocus>,
        window: &mut Window,
        cx: &mut App,
    ) {
        // Shell overlays suspend receipts. The old toast's focus handle is
        // retired immediately, so reproject first and resolve its source.
        self.project_notices(window, cx);
        let focus = match previous {
            Some(ReturnFocus::Element { focus, .. }) => Some(focus),
            Some(ReturnFocus::Notice(target)) => self.notices.read(cx).focus_for(target),
            None => None,
        };
        focus
            .unwrap_or_else(|| self.focus.clone())
            .focus(window, cx);
    }

    #[doc(hidden)]
    #[must_use]
    pub fn has_unsaved_form(&self, cx: &App) -> bool {
        match self.page {
            Workspace::Albums => self
                .albums
                .as_ref()
                .is_some_and(|view| view.read(cx).is_dirty()),
            Workspace::Settings => self
                .settings
                .as_ref()
                .is_some_and(|view| view.read(cx).is_dirty()),
            _ => false,
        }
    }

    #[doc(hidden)]
    pub fn open_discard(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.invalidate_workspace_actions(cx);
        let owner = cx.weak_entity();
        let keep = self.discard_keep_focus.clone();
        let discard = self.discard_action_focus.clone();
        let first_focus = Cell::new(true);
        let host = Rc::new(OnceCell::<FocusHandle>::new());
        let actual_host = Rc::clone(&host);
        let identity = Rc::new(OnceCell::<DialogId>::new());
        let actual_id = Rc::clone(&identity);
        let closing = self.close_review.is_some();
        let id = window.open_dialog(cx, move |dialog, window, cx| {
            let _locale = paint_scope(cx);
            let dialog = dialog
                .title(tr("Discard unsaved changes?"))
                .centered()
                .w(px(540.))
                .entrance(DialogEntrance::None)
                .overlay_closable(false)
                .close_button(false)
                // The host's unclaimed Enter cannot authorize a destructive
                // action. Only an explicit, focused footer button can act.
                .on_ok(|_, _, _| false)
                .on_cancel(|_, _, _| false);
            // Until Kit provides this exact dialog's identity, no decision
            // can be made. Fail closed without mounting either footer action.
            let Some(id) = actual_id.get().copied() else {
                return dialog;
            };
            if first_focus.replace(false)
                || actual_host
                    .get()
                    .is_some_and(|focus| focus.is_focused(window))
            {
                keep.focus(window, cx);
            }
            let footer = owner
                .update(cx, |root, cx| {
                    discard_footer(
                        id,
                        closing,
                        &root.discard_keep_focus,
                        &root.discard_action_focus,
                        window,
                        cx,
                    )
                    .into_any_element()
                })
                .unwrap_or_else(|_| gpui::Empty.into_any_element());
            let cancel_owner = owner.clone();
            let keep_action = keep.clone();
            let discard_action = discard.clone();
            dialog
                .on_cancel(move |_, window, cx| {
                    let _ = cancel_owner
                        .update(cx, |root, cx| root.resolve_discard(id, false, window, cx));
                    false
                })
                .child(
                    v_flex()
                        .id("discard-confirmation-content")
                        .debug_selector(|| "discard-confirmation-content".into())
                        .role(Role::Group)
                        .aria_label(tr("Your edits in this work area have not been saved."))
                        .key_context("StudioDiscard")
                        .on_action(move |_: &FocusNext, window, cx| {
                            if keep_action.is_focused(window) {
                                discard_action.focus(window, cx);
                            } else {
                                keep_action.focus(window, cx);
                            }
                        })
                        .w_full()
                        .gap_3()
                        .child(tr("Your edits in this work area have not been saved."))
                        .child(footer),
                )
        });
        self.discard_dialog = Some(id);
        let _ = identity.set(id);
        // Remember only this dialog's host. A backdrop/titlebar press may
        // temporarily focus it; repair that focus without stealing focus
        // from either legitimate button or another layer.
        if let Some(focus) = window.focused(cx) {
            let _ = host.set(focus);
        }
        self.project_notices(window, cx);
    }

    fn close_discard(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(id) = self.discard_dialog.take() {
            window.close_dialog_by_id(id, cx);
            self.invalidate_workspace_actions(cx);
        }
    }

    #[doc(hidden)]
    pub fn resolve_discard(
        &mut self,
        id: DialogId,
        discard: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        // A pending mouse release can dispatch against the previous rendered
        // frame. Neither choice can authorize a different, newer review.
        if self.discard_dialog != Some(id) {
            return;
        }
        if discard {
            self.discard_and_continue(window, cx);
        } else {
            self.keep_editing(window, cx);
        }
    }

    fn keep_editing(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.close_discard(window, cx);
        let previous_focus = if let Some(review) = self.close_review.take() {
            review.previous_focus
        } else {
            self.pending_route = None;
            self.return_focus.take()
        };
        self.restore_return_focus(previous_focus, window, cx);
        cx.notify();
    }

    fn discard_and_continue(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.close_discard(window, cx);
        if self.close_review.take().is_some() {
            self.capture_pending_window_size(window);
            window.remove_window();
            return;
        }
        self.return_focus = None;
        let Some(route) = self.pending_route.take() else {
            return;
        };
        match self.page {
            Workspace::Albums => refresh_in(self.albums.as_ref(), window, cx, AlbumsPane::revert),
            Workspace::Settings => {
                refresh_in(self.settings.as_ref(), window, cx, SettingsPane::revert);
            }
            _ => {}
        }
        self.apply_route(route, window, cx);
    }
}

fn discard_footer(
    dialog: DialogId,
    closing: bool,
    keep_focus: &FocusHandle,
    discard_focus: &FocusHandle,
    window: &Window,
    cx: &Context<'_, StudioRoot>,
) -> impl IntoElement {
    let discard_label = if closing {
        tr("Discard changes and close")
    } else {
        tr("Discard changes")
    };
    h_flex()
        .flex_wrap()
        .justify_end()
        .gap_3()
        .child(discard_button(
            "keep-editing",
            tr("Keep editing"),
            keep_focus,
            window,
            cx,
            move |root, window, cx| root.resolve_discard(dialog, false, window, cx),
        ))
        .child(discard_button(
            "discard",
            discard_label,
            discard_focus,
            window,
            cx,
            move |root, window, cx| root.resolve_discard(dialog, true, window, cx),
        ))
}

fn discard_button(
    id: &'static str,
    label: &'static str,
    focus: &FocusHandle,
    window: &Window,
    cx: &Context<'_, StudioRoot>,
    action: impl Fn(&mut StudioRoot, &mut Window, &mut Context<'_, StudioRoot>) + 'static,
) -> Button {
    let focused = focus.is_focused(window);
    Button::new(id)
        .label(label)
        .track_focus(focus)
        // A window Close or pointer navigation also hands Keep editing
        // initial focus, so show it regardless of the last input device.
        // Kit's selected state also preserves the focused surface on hover.
        .selected(focused)
        .debug_selector(move || id.to_owned())
        // Do not let a held-only repeat of Enter/Space arm GPUI's key-up click.
        .capture_key_down(|event, window, cx| {
            if event.is_held && matches!(event.keystroke.key.as_str(), "enter" | "space") {
                window.prevent_default();
                cx.stop_propagation();
            }
        })
        .on_click(cx.listener(move |root, _, window, cx| action(root, window, cx)))
}
