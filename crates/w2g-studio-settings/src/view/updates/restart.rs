//! Preparation never quits Studio. Only the user's second action authorizes replacement.
use super::{UpdateError, UpdateState, tr};
use crate::SettingsPane;
use gpui::{Context, Window, prelude::*};
use gpui_component::{
    Disableable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
};
use w2g_desktop::runtime::DesktopRuntime;
use w2g_desktop::updates::PreparedUpdate;
use w2g_studio_core::locale::message;

pub(crate) enum RestartState {
    Preparing,
    Ready(String, VerifiedUpdate),
    HandingOff,
}

pub(crate) enum VerifiedUpdate {
    Package(PreparedUpdate),
    #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
    Fixture(Box<dyn FnOnce() -> Result<(), UpdateError> + Send>),
}

impl VerifiedUpdate {
    fn restart(self, runtime: &DesktopRuntime) -> Result<(), UpdateError> {
        match self {
            Self::Package(prepared) => runtime.start_studio_restart(prepared),
            #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
            Self::Fixture(handoff) => handoff(),
        }
    }
}

impl RestartState {
    pub(super) fn description(&self) -> String {
        match self {
            Self::Preparing => {
                tr("Downloading and verifying the update. You can keep working.").into()
            }
            Self::Ready(tag, _) => message(
                "Version {} is verified and ready. Restart Studio to install it. If Studio does not reopen, see update-result.txt in the .w2g-update-… folder next to the EXE.",
                &[tag],
            ),
            Self::HandingOff => {
                tr("Preparing to close Studio and restart at the same location…").into()
            }
        }
    }
}

impl UpdateState {
    /// A failed in-place preparation can still offer the verified manual path.
    fn restart_offer(&self) -> Option<&super::Package> {
        match self {
            Self::Available(package) | Self::RetryDownload(package, _)
                if package.supports_restart() =>
            {
                Some(package)
            }
            _ => None,
        }
    }
}

impl SettingsPane {
    /// The shell must not switch workspaces or close normally while the explicit
    /// install is committing. The runtime owns the subsequent orderly app quit.
    #[must_use]
    pub fn update_handoff_pending(&self) -> bool {
        matches!(self.updates, UpdateState::Restart(RestartState::HandingOff))
    }

    fn restart_blocker(&self) -> Option<&'static str> {
        if self.is_dirty() {
            Some(tr(
                "Save or discard your unsaved changes before restarting Studio.",
            ))
        } else if self.saving_settings.is_some()
            || self.checking
            || self.credentials.as_ref().is_some_and(|form| form.saving)
            || self.app.as_ref().is_some_and(|app| {
                app.activity_jobs().next().is_some() || app.external_lock_holder.is_some()
            })
        {
            Some(super::error_label(UpdateError::Busy))
        } else {
            None
        }
    }

    pub(super) fn update_status(&self, demo: bool) -> String {
        if !demo
            && matches!(
                self.updates,
                UpdateState::Restart(RestartState::Ready(_, _))
            )
            && let Some(reason) = self.restart_blocker()
        {
            return reason.into();
        }
        self.updates.description(demo)
    }

    pub(super) fn restart_button(&self, disabled: bool, cx: &Context<'_, Self>) -> Option<Button> {
        if let UpdateState::Restart(RestartState::Ready(tag, _)) = &self.updates {
            let tag = tag.clone();
            return Some(
                Button::new("studio-update-restart")
                    .debug_selector(|| "studio-update-restart".into())
                    .primary()
                    .label(tr("Update & restart"))
                    .disabled(disabled || self.restart_blocker().is_some())
                    .on_click(cx.listener(move |pane, _, window, cx| {
                        pane.restart_studio(&tag, window, cx);
                    })),
            );
        }
        let package = self.updates.restart_offer()?.clone();
        Some(
            Button::new("studio-update-prepare")
                .primary()
                .label(tr("Prepare update"))
                .disabled(disabled)
                .on_click(cx.listener(move |pane, _, window, cx| {
                    if !pane.update_controls_active(window, cx)
                        || pane.updates.restart_offer() != Some(&package)
                    {
                        return;
                    }
                    pane.updates = UpdateState::Restart(RestartState::Preparing);
                    cx.notify();
                    let runtime = pane.runtime.clone();
                    let request = package.clone();
                    let tag = request.tag().to_owned();
                    let manual = package.clone();
                    let task =
                        cx.background_spawn(async move { runtime.prepare_studio_update(&request) });
                    cx.spawn_in(window, async move |pane, cx| {
                        let result = task.await;
                        let _ = pane.update_in(cx, |pane, _, cx| {
                            pane.updates = match result {
                                Ok(stage) => UpdateState::Restart(RestartState::Ready(
                                    tag,
                                    VerifiedUpdate::Package(stage),
                                )),
                                Err(
                                    UpdateError::Destination
                                    | UpdateError::AlreadyExists
                                    | UpdateError::InternetZone
                                    | UpdateError::ManualOnly,
                                ) => UpdateState::ManualFallback(manual),
                                Err(error) => UpdateState::Failed(error),
                            };
                            cx.notify();
                        });
                    })
                    .detach();
                })),
        )
    }

    pub(super) fn restart_studio(
        &mut self,
        tag: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        // Re-check the actual action, not just the rendered enabled state. The
        // runtime also acquires the authoritative job/maintenance locks.
        if !self.update_controls_active(window, cx)
            || window.has_active_prompt()
            || self.restart_blocker().is_some()
            || !matches!(&self.updates, UpdateState::Restart(RestartState::Ready(ready, _)) if ready == tag)
        {
            return;
        }
        let UpdateState::Restart(RestartState::Ready(_, prepared)) = std::mem::replace(
            &mut self.updates,
            UpdateState::Restart(RestartState::HandingOff),
        ) else {
            return;
        };
        // Keep the workspace inert while the helper obtains its reservation.
        // Otherwise a new unsaved draft could appear after the final check.
        let dialog = window.open_dialog(cx, |dialog, _, cx| {
            let _scope = w2g_studio_core::theme::paint_scope(cx);
            dialog
                .title(tr("Updating Studio"))
                .child(gpui::text!(tr(
                    "Preparing to close Studio and restart at the same location…"
                )))
                .keyboard(false)
                .overlay_closable(false)
                .close_button(false)
                .on_ok(|_, _, _| false)
                .on_cancel(|_, _, _| false)
        });
        cx.notify();
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move { prepared.restart(&runtime) });
        cx.spawn_in(window, async move |pane, cx| {
            if let Err(error) = task.await {
                let _ = pane.update_in(cx, |pane, window, cx| {
                    window.close_dialog_by_id(dialog, cx);
                    pane.updates = UpdateState::Failed(error);
                    cx.notify();
                });
            }
            // Success requested an orderly shutdown; never re-enable controls
            // or claim the replacement has launched in the old process.
        })
        .detach();
    }
}
