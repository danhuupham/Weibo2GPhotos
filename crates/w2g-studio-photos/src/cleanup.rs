use crate::{PhotoDialogChanged, PhotoKey, PhotosPane};
use gpui::{AppContext as _, Context, Window, prelude::*};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::dialog::{DialogEntrance, DialogFooter};
use gpui_component::{Disableable as _, WindowExt as _, h_flex};
use std::cell::{Cell, OnceCell};
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use w2g_core::shutdown::StopEvent;
use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio_core::input::modal_open;
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::notices::{NoticeEvent, NoticeLevel, NoticeSource, NoticeText};
use w2g_studio_core::theme::paint_scope;
use w2g_sync::maint::photo_actions::{
    PhotoActionKind, PhotoActionOutcome, PhotoActionSummary, PhotoCleanupPreview,
    preview_photo_cleanup,
};

/// UI intent is separate from the database identity checked under the maintenance locks.
struct ReviewContext {
    generation: u64,
    query: u64,
    search: u64,
    selected: BTreeMap<PhotoKey, String>,
    visible: HashSet<PhotoKey>,
}

impl ReviewContext {
    fn current(&self, pane: &PhotosPane, cx: &Context<'_, PhotosPane>) -> bool {
        pane.workspace_active
            && pane.workspace_generation == self.generation
            && pane.query_id == self.query
            && pane.search_id == self.search
            && pane.selection_action_ready(cx)
            && pane.selection.selected == self.selected
            && pane.visible_photos() == self.visible
    }
}

fn checked_preview(
    runtime: &DesktopRuntime,
    kind: PhotoActionKind,
    targets: Vec<PhotoKey>,
) -> Result<PhotoCleanupPreview, String> {
    let preview =
        preview_photo_cleanup(runtime.db_path(), kind, targets).map_err(|err| err.to_string())?;
    if preview.actionable_count() == 0 {
        return Err(preview
            .items()
            .iter()
            .find_map(|item| item.reason.clone())
            .unwrap_or_else(|| tr("No eligible photos selected.").to_owned()));
    }
    Ok(preview)
}

impl PhotosPane {
    pub(super) fn selection_action_ready(&self, cx: &Context<'_, Self>) -> bool {
        self.page.is_some()
            && self.error.is_none()
            && !self.busy
            && !self.marquee.tracking()
            && !self.results_loading(cx)
    }

    pub(super) fn request_action(
        &mut self,
        kind: PhotoActionKind,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.workspace_active
            || !self.selection_action_ready(cx)
            || self.dialog_is_open()
            || modal_open(window, cx)
        {
            return;
        }
        let targets: Vec<_> = self.selection.targets(kind).cloned().collect();
        if targets.is_empty() {
            return;
        }
        let visible = self.visible_photos();
        if targets.iter().all(|key| visible.contains(key)) {
            self.focus.focus(window, cx);
            self.run_action(kind, window, cx, move |runtime, stop| {
                let preview = checked_preview(&runtime, kind, targets)?;
                runtime
                    .apply_photo_cleanup_sync(preview, Some(stop))
                    .map_err(|err| err.message)
            });
            return;
        }

        // Read on a worker, before presenting the question. Resolving the keys from
        // scratch on Confirm would silently approve a different destination or owner.
        self.invalidate_workspace_actions(cx);
        let context = ReviewContext {
            generation: self.workspace_generation,
            query: self.query_id,
            search: self.search_id,
            selected: self.selection.selected.clone(),
            visible,
        };
        self.busy = true;
        let runtime = self.runtime.clone();
        let read = cx.background_spawn(async move { checked_preview(&runtime, kind, targets) });
        cx.spawn_in(window, async move |this, cx| {
            let result = read.await;
            let _ = this.update_in(cx, |pane, window, cx| {
                pane.busy = false;
                cx.notify();
                if !context.current(pane, cx) || pane.dialog_is_open() || modal_open(window, cx) {
                    return;
                }
                match result {
                    Ok(preview) => pane.review_selection(kind, context, preview, window, cx),
                    Err(err) => {
                        pane.focus.focus(window, cx);
                        cx.emit(NoticeEvent::Show(
                            NoticeSource::Photos,
                            NoticeLevel::Error,
                            err.into(),
                        ));
                    }
                }
            });
        })
        .detach();
    }

    fn review_selection(
        &mut self,
        kind: PhotoActionKind,
        context: ReviewContext,
        preview: PhotoCleanupPreview,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let (mut eligible, mut outside) = (0, 0);
        for row in preview
            .items()
            .iter()
            .filter(|row| row.outcome == PhotoActionOutcome::DryRunEligible)
        {
            if let (Some(uid), Some(pid)) = (&row.uid, &row.pid) {
                eligible += 1;
                outside += usize::from(!context.visible.contains(&(uid.clone(), pid.clone())));
            }
        }
        let approved = Cell::new(Some(preview));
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
            let apply = *accepted && context.current(pane, cx);
            pane.dismiss_cleanup(window, cx);
            pane.focus.focus(window, cx);
            if apply && let Some(preview) = approved.take() {
                pane.run_action(kind, window, cx, move |runtime, stop| {
                    runtime
                        .apply_photo_cleanup_sync(preview, Some(stop))
                        .map_err(|err| err.message)
                });
            }
        }));
        let focus = cx.focus_handle().tab_stop(true);
        let initial_focus = Cell::new(true);
        let builder_id = Rc::clone(&identity);
        let id = window.open_alert_dialog(cx, move |dialog, window, cx| {
            let _palette = paint_scope(cx);
            let active = builder_id.get().is_some_and(|id| window.active_dialog(cx) == Some(*id));
            if active && initial_focus.replace(false) {
                focus.focus(window, cx);
            }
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
                // Focused buttons claim Enter/Space; unclaimed Enter at the
                // dialog host must never approve. Host-level Escape still
                // cancels if a click on title or padding moved focus away.
                .on_ok(|_, _, _| false)
                .on_cancel(move |_, window, cx| {
                    escape(&false, window, cx);
                    false // The identity-checked listener closes this dialog itself.
                })
                .footer(
                    DialogFooter::new().child(h_flex().id("photos-review-actions").gap_2()
                        .child(
                            Button::new("photos-cleanup-cancel")
                                .debug_selector(|| "photos-cleanup-cancel".into())
                                .label(tr("Cancel"))
                                .disabled(!active)
                                .when(active, |button| button.track_focus(&focus))
                                .on_click(move |_, window, cx| cancel(&false, window, cx)),
                        )
                        .child(
                            Button::new("photos-cleanup-confirm")
                                .debug_selector(|| "photos-cleanup-confirm".into())
                                .disabled(!active)
                                .when_else(
                                    kind == PhotoActionKind::Trash,
                                    |button| button.danger().label(tr("Move to Trash")),
                                    |button| button.primary().label(tr(kind.display_label())),
                                )
                                .on_click(move |_, window, cx| confirm(&true, window, cx)),
                        )),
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
        self.reload_current(window, cx);
    }
}
