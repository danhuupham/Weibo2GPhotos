use crate::{PhotoDialogChanged, PhotosPane, photo_key};
use gpui::{AppContext as _, Context, ScrollHandle, Window};
use gpui_component::WindowExt as _;
use std::sync::Arc;
use w2g_core::shutdown::StopEvent;
use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio_core::locale::tr;
use w2g_studio_core::notices::{NoticeEvent, NoticeLevel, NoticeSource, NoticeText};
use w2g_sync::maint::photo_actions::{
    PhotoActionKind, PhotoActionOutcome, PhotoActionSummary, PhotoCleanupPreview,
    preview_photo_cleanup,
};

#[doc(hidden)]
pub struct CleanupReview {
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub id: u64,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(super) id: u64,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub kind: PhotoActionKind,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(super) kind: PhotoActionKind,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub hidden: usize,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(super) hidden: usize,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub result: Option<Result<PhotoCleanupPreview, String>>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(super) result: Option<Result<PhotoCleanupPreview, String>>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub scroll: ScrollHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(super) scroll: ScrollHandle,
    _host_redirect: Option<gpui::Subscription>,
}

impl std::fmt::Debug for CleanupReview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CleanupReview")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl PhotosPane {
    pub(super) fn request_action(
        &mut self,
        kind: PhotoActionKind,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.busy || self.loading || self.loupe.target.is_some() || self.cleanup_review.is_some()
        {
            return;
        }
        if matches!(kind, PhotoActionKind::Archive | PhotoActionKind::Trash) {
            self.request_cleanup_review(kind, window, cx);
            return;
        }
        let targets: Vec<_> = self.selection.targets(kind).cloned().collect();
        if targets.is_empty() {
            return;
        }
        // Focus the persistent pane at dispatch, before selection changes
        // remove the clicked action. A later completion must not take focus.
        self.focus.focus(window, cx);
        self.run_action(kind, window, cx, move |runtime, stop| {
            runtime
                .apply_photo_action_sync(kind, targets, Some(stop))
                .map_err(|err| err.message)
        });
    }

    fn request_cleanup_review(
        &mut self,
        kind: PhotoActionKind,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.results_loading(cx) {
            return;
        }
        // Kit buttons don't take focus on pointer down. Explicitly focus the
        // real trigger so Cancel/Escape returns there for either input path.
        let trigger = match kind {
            PhotoActionKind::Trash => &self.cleanup_triggers[0],
            _ => &self.cleanup_triggers[1],
        };
        if trigger.is_rendered(window) {
            trigger.focus(window, cx);
        }
        let targets: Vec<_> = self
            .page_items()
            .iter()
            .map(photo_key)
            .filter(|key| self.selection.selected.contains_key(key))
            .collect();
        let hidden = self.selection.selected.len().saturating_sub(targets.len());
        self.cleanup_id = self.cleanup_id.wrapping_add(1);
        let id = self.cleanup_id;
        let empty = targets.is_empty();
        let previous_focus = window.focused(cx);
        let pane = cx.weak_entity();
        self.cleanup_dialog_id = Some(window.open_dialog(cx, move |dialog, window, app| {
            if let Some(pane) = pane.upgrade() {
                pane.update(app, |pane, cx| pane.cleanup_dialog(dialog, id, window, cx))
            } else {
                dialog
            }
        }));
        // Kit's title-bar strip can focus the dialog host instead of a review control.
        // Return to Cancel, never Apply, so paging and Escape remain in the review.
        let host_redirect = window
            .focused(cx)
            .filter(|host| Some(host) != previous_focus.as_ref())
            .map(|host| {
                let focus = host.clone();
                cx.on_focus(&host, window, move |pane, window, cx| {
                    if focus.is_focused(window) && pane.cleanup_cancel.is_rendered(window) {
                        pane.cleanup_cancel.focus(window, cx);
                    }
                })
            });
        self.cleanup_review = Some(CleanupReview {
            id,
            kind,
            hidden,
            result: empty.then(|| Err(tr("No selected photos are on this page.").to_owned())),
            scroll: ScrollHandle::new(),
            _host_redirect: host_redirect,
        });
        self.cleanup_cancel.focus(window, cx);
        cx.emit(PhotoDialogChanged);
        cx.notify();
        if empty {
            return;
        }
        let db_path = self.runtime.db_path().to_path_buf();
        #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
        let gate = self.cleanup_preview_gate.take();
        let task = cx.background_spawn(async move {
            #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
            if let Some(gate) = gate
                && let Ok(Some(error)) = gate.recv().await
            {
                return Err(error);
            }
            preview_photo_cleanup(&db_path, kind, targets).map_err(|err| err.to_string())
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(review) = this
                    .cleanup_review
                    .as_mut()
                    .filter(|review| review.id == id)
                {
                    review.result = Some(result);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn close_review(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(review) = self.cleanup_review.take() {
            let owned_focus = self.cleanup_focus.contains_focused(window, cx);
            if let Some(id) = self.cleanup_dialog_id.take() {
                window.close_dialog_by_id(id, cx);
            }
            if owned_focus {
                let trigger = match review.kind {
                    PhotoActionKind::Trash => &self.cleanup_triggers[0],
                    _ => &self.cleanup_triggers[1],
                };
                if trigger.is_rendered(window) {
                    trigger.focus(window, cx);
                } else {
                    self.focus.focus(window, cx);
                }
            }
            cx.emit(PhotoDialogChanged);
            cx.notify();
        }
    }

    pub(super) fn confirm_cleanup(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.busy || self.results_loading(cx) || self.cleanup_review.as_ref().is_none_or(|review| {
            review.id != id
                || !matches!(&review.result, Some(Ok(preview)) if preview.actionable_count() > 0)
        }) {
            return;
        }
        let Some(CleanupReview {
            kind,
            result: Some(Ok(preview)),
            ..
        }) = self.cleanup_review.take()
        else {
            return;
        };
        // Apply can remove the reviewed action's toolbar button. Unlike
        // Cancel, return focus to the persistent pane immediately so a
        // subsequent navigation or dialog can own focus without interference.
        if let Some(id) = self.cleanup_dialog_id.take() {
            window.close_dialog_by_id(id, cx);
        }
        self.focus.focus(window, cx);
        cx.emit(PhotoDialogChanged);
        self.run_action(kind, window, cx, move |runtime, stop| {
            runtime
                .apply_photo_cleanup_sync(preview, Some(stop))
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
                    if item.outcome == PhotoActionOutcome::Applied
                        && let (Some(uid), Some(pid)) = (&item.uid, &item.pid)
                    {
                        self.selection.selected.remove(&(uid.clone(), pid.clone()));
                    }
                }
                let detail = summary.items.iter().find_map(|item| {
                    (item.outcome == PhotoActionOutcome::Failed)
                        .then_some(item.reason.as_deref())
                        .flatten()
                });
                let level = match (summary.applied, summary.has_failures(), summary.skipped) {
                    (0, true, _) => NoticeLevel::Error,
                    (_, true, _) | (_, _, 1..) => NoticeLevel::Warning,
                    _ => NoticeLevel::Success,
                };
                let receipt = NoticeText::PhotoAction {
                    kind,
                    applied: summary.applied,
                    skipped: summary.skipped,
                    failed: summary.failed,
                    detail: detail.map(str::to_owned),
                };
                (level, receipt)
            }
            Err(error) => (NoticeLevel::Error, error.into()),
        };
        cx.emit(NoticeEvent::Show(NoticeSource::Photos, level, message));
        self.load(true, window, cx);
    }
}
