use crate::{PhotosPane, photo_key};
use gpui::{AppContext as _, Context, Window};
use std::sync::Arc;
use w2g_core::shutdown::StopEvent;
use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio_core::locale::tr;
use w2g_studio_core::notices::{NoticeEvent, NoticeLevel, NoticeSource, NoticeText};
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
        if self.busy || self.loading || self.dialog_is_open() {
            return;
        }
        let page_only = matches!(kind, PhotoActionKind::Archive | PhotoActionKind::Trash);
        let targets: Vec<_> = if page_only {
            if self.results_loading(cx) {
                return;
            }
            self.page_items()
                .iter()
                .filter(|photo| photo.status == "uploaded")
                .map(photo_key)
                .filter(|key| self.selection.selected.contains_key(key))
                .collect()
        } else {
            self.selection.targets(kind).cloned().collect()
        };
        if targets.is_empty() {
            return;
        }
        // The action button can disappear on success. Never move focus on completion.
        self.focus.focus(window, cx);
        let unavailable = tr("No eligible photos on this page.");
        self.run_action(kind, window, cx, move |runtime, stop| {
            if page_only {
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
