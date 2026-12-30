use crate::{PhotoDialogChanged, PhotoKey, PhotosPane};
use gpui::{AppContext as _, Context, Window, prelude::*};
use gpui_component::WindowExt as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::dialog::{DialogEntrance, DialogFooter};
use std::cell::OnceCell;
use std::rc::Rc;
use std::sync::Arc;
use w2g_core::shutdown::StopEvent;
use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio_core::input::modal_open;
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::notices::{NoticeEvent, NoticeLevel, NoticeSource, NoticeText};
use w2g_studio_core::theme::paint_scope;
use w2g_sync::maint::photo_actions::{
    PhotoActionKind, PhotoActionOutcome, PhotoActionSummary, preview_photo_cleanup,
};

impl PhotosPane {
    pub(super) fn request_action(
        &mut self,
        kind: PhotoActionKind,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.workspace_active
            || self.busy
            || self.results_loading(cx)
            || self.dialog_is_open()
            || modal_open(window, cx)
        {
            return;
        }
        let targets: Vec<_> = self.selection.targets(kind).cloned().collect();
        let eligible = targets.len();
        if eligible == 0 {
            return;
        }
        let visible = self.visible_photos();
        let outside = targets.iter().filter(|key| !visible.contains(*key)).count();
        if outside == 0 {
            self.apply_selection(kind, targets, window, cx);
            return;
        }

        self.invalidate_workspace_actions(cx);
        let generation = self.workspace_generation;
        let query = self.query_id;
        let search = self.search_id;
        let selected = self.selection.selected.clone();
        let identity = Rc::new(OnceCell::new());
        let review = Rc::clone(&identity);
        let answer = Rc::new(cx.listener(move |pane, accepted: &bool, window, cx| {
            let Some(&id) = review.get() else { return };
            // A release from an exiting dialog cannot answer a replacement.
            if pane.cleanup_dialog != Some(id)
                || window.active_dialog(cx) != Some(id)
                || window.has_active_sheet(cx)
            {
                return;
            }
            let apply = *accepted
                && pane.workspace_active
                && pane.workspace_generation == generation
                && pane.query_id == query
                && pane.search_id == search
                && !pane.busy
                && !pane.results_loading(cx)
                && pane.selection.selected == selected
                && pane.visible_photos() == visible;
            pane.dismiss_cleanup(window, cx);
            if apply {
                pane.apply_selection(kind, targets.clone(), window, cx);
            }
        }));
        let id = window.open_alert_dialog(cx, move |dialog, _, cx| {
            let _palette = paint_scope(cx);
            let cancel = Rc::clone(&answer);
            let escape = Rc::clone(&answer);
            let confirm = Rc::clone(&answer);
            let title = match kind {
                PhotoActionKind::Archive => tr("Archive selected photos?"),
                PhotoActionKind::Trash => tr("Move selected photos to Trash?"),
                PhotoActionKind::Unarchive => tr("Unarchive selected photos?"),
                PhotoActionKind::Restore => tr("Restore selected photos?"),
            };
            dialog
                .entrance(DialogEntrance::FadeSlide)
                .centered()
                .title(title)
                .description(message(
                    "This affects {} of the selected photos, including {} outside the current view.",
                    &[&eligible, &outside],
                ))
                // Cancel is the first tab stop. Only the explicit action can approve.
                .on_ok(|_, _, _| false)
                .on_cancel(move |_, window, cx| {
                    escape(&false, window, cx);
                    false
                })
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("photos-cleanup-cancel")
                                .debug_selector(|| "photos-cleanup-cancel".into())
                                .label(tr("Cancel"))
                                .on_click(move |_, window, cx| cancel(&false, window, cx)),
                        )
                        .child(
                            Button::new("photos-cleanup-confirm")
                                .debug_selector(|| "photos-cleanup-confirm".into())
                                .when_else(
                                    kind == PhotoActionKind::Trash,
                                    |button| button.danger().label(tr("Move to Trash")),
                                    |button| button.label(tr(kind.display_label())),
                                )
                                .on_click(move |_, window, cx| confirm(&true, window, cx)),
                        ),
                )
        });
        let _ = identity.set(id);
        self.cleanup_dialog = Some(id);
        cx.emit(PhotoDialogChanged);
    }

    pub(super) fn dismiss_cleanup(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(id) = self.cleanup_dialog.take() {
            window.close_dialog_by_id(id, cx);
            self.invalidate_workspace_actions(cx);
            cx.emit(PhotoDialogChanged);
        }
    }

    fn apply_selection(
        &mut self,
        kind: PhotoActionKind,
        targets: Vec<PhotoKey>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        // The action button can disappear on success. Never move focus on completion.
        self.focus.focus(window, cx);
        let unavailable = tr("No eligible photos selected.");
        self.run_action(kind, window, cx, move |runtime, stop| {
            if matches!(kind, PhotoActionKind::Archive | PhotoActionKind::Trash) {
                // Keep the owner and destination checks, including the locked recheck.
                let preview = preview_photo_cleanup(runtime.db_path(), kind, targets)
                    .map_err(|err| err.to_string())?;
                if preview.actionable_count() == 0 {
                    return Err(preview
                        .items()
                        .iter()
                        .find_map(|item| item.reason.clone())
                        .unwrap_or_else(|| unavailable.to_owned()));
                }
                runtime.apply_photo_cleanup_sync(preview, Some(stop))
            } else {
                runtime.apply_photo_action_sync(kind, targets, Some(stop))
            }
            .map_err(|err| err.message)
        });
    }

    pub(super) fn run_action(
        &mut self,
        kind: PhotoActionKind,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        work: impl FnOnce(DesktopRuntime, &StopEvent) -> Result<PhotoActionSummary, String>
        + Send
        + 'static,
    ) {
        self.busy = true;
        cx.emit(NoticeEvent::Clear(NoticeSource::Photos));
        let runtime = self.runtime.clone();
        let stop = Arc::clone(&self.stop);
        #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
        let gate = self.action_gate.take();
        let task = cx.background_spawn(async move {
            #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
            if let Some(gate) = gate
                && gate.recv().await.is_err()
            {
                return Err("Fixture action gate closed".to_owned());
            }
            work(runtime, &stop)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.action_done(kind, result, window, cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn action_done(
        &mut self,
        kind: PhotoActionKind,
        result: Result<PhotoActionSummary, String>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.busy = false;
        let (level, message) = match result {
            Ok(summary) => {
                for item in &summary.items {
                    if matches!(
                        item.outcome,
                        PhotoActionOutcome::Applied | PhotoActionOutcome::AcknowledgedUnrecorded
                    ) && let (Some(uid), Some(pid)) = (&item.uid, &item.pid)
                    {
                        self.selection.selected.remove(&(uid.clone(), pid.clone()));
                    }
                }
                let detail = [
                    PhotoActionOutcome::AcknowledgedUnrecorded,
                    PhotoActionOutcome::Failed,
                    PhotoActionOutcome::Skipped,
                ]
                .into_iter()
                .find_map(|outcome| {
                    summary
                        .items
                        .iter()
                        .find(|item| item.outcome == outcome)?
                        .reason
                        .as_deref()
                });
                let level = match (summary.applied, summary.has_failures(), summary.skipped) {
                    (0, true, _) => NoticeLevel::Error,
                    (_, true, _) | (_, _, 1..) => NoticeLevel::Warning,
                    _ => NoticeLevel::Success,
                };
                let unrecorded = summary.acknowledged_unrecorded();
                let receipt = if unrecorded > 0 {
                    NoticeText::PhotoCheckpointFailure {
                        recorded: summary.applied,
                        unrecorded,
                        failed_other: summary.failed - unrecorded,
                        detail: detail.map(str::to_owned),
                        skipped: summary.skipped,
                    }
                } else {
                    NoticeText::PhotoAction {
                        kind,
                        applied: summary.applied,
                        skipped: summary.skipped,
                        failed: summary.failed,
                        detail: detail.map(str::to_owned),
                    }
                };
                (level, receipt)
            }
            Err(error) => (NoticeLevel::Error, error.into()),
        };
        cx.emit(NoticeEvent::Show(NoticeSource::Photos, level, message));
        self.load(true, window, cx);
    }
}
