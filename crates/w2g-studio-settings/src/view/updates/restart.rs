//! An explicit click authorizes one verified update; background checks never restart Studio.
use super::{UpdateError, UpdateState, tr};
use crate::SettingsPane;
use gpui::{Context, Window, prelude::*};
use gpui_component::{
    Disableable as _, IconName, WindowExt as _,
    button::{Button, ButtonVariants as _},
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use w2g_desktop::runtime::DesktopRuntime;
use w2g_desktop::updates::{Package, PreparedUpdate, UpdateCheck};

#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
pub(crate) type UpdateFixture = async_channel::Receiver<Result<Outcome, UpdateError>>;

pub(crate) enum RestartState {
    Preparing(Arc<AtomicBool>),
    Cancelled,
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

pub(crate) enum Outcome {
    Current,
    NoRelease,
    Manual(Package),
    Fallback(Package),
    Verified(Package, VerifiedUpdate),
    Cancelled,
}

fn check_and_prepare(
    runtime: &DesktopRuntime,
    expected: Option<Package>,
    cancelled: &AtomicBool,
) -> Result<Outcome, UpdateError> {
    let package = if let Some(expected) = expected {
        // The displayed offer is pinned; prepare_studio_update rechecks its tag and digest.
        expected
    } else {
        match runtime.check_studio_update()? {
            UpdateCheck::Current => return Ok(Outcome::Current),
            UpdateCheck::NoRelease => return Ok(Outcome::NoRelease),
            UpdateCheck::Available(package) => package,
        }
    };
    if cancelled.load(Ordering::Acquire) {
        return Ok(Outcome::Cancelled);
    }
    if !package.supports_restart() {
        return Ok(Outcome::Manual(package));
    }
    match runtime.prepare_studio_update(&package) {
        Ok(stage) => Ok(Outcome::Verified(package, VerifiedUpdate::Package(stage))),
        Err(
            UpdateError::Destination
            | UpdateError::AlreadyExists
            | UpdateError::InternetZone
            | UpdateError::ManualOnly,
        ) => Ok(Outcome::Fallback(package)),
        Err(error) => Err(error),
    }
}

impl RestartState {
    pub(super) fn description(&self) -> String {
        match self {
            Self::Preparing(cancelled) if !cancelled.load(Ordering::Acquire) => {
                tr("Checking for an update and verifying the download before restarting…").into()
            }
            Self::Preparing(_) | Self::Cancelled => {
                tr("Update cancelled. Studio will not restart.").into()
            }
            Self::HandingOff => {
                tr("Preparing to close Studio and restart at the same location…").into()
            }
        }
    }
}

impl UpdateState {
    /// An in-flight download may finish, but leaving this workspace revokes consent to restart.
    pub(crate) fn cancel_preparation(&self) {
        if let Self::Restart(RestartState::Preparing(cancelled)) = self {
            cancelled.store(true, Ordering::Release);
        }
    }
}

impl SettingsPane {
    /// Once the helper starts committing, the workspace must not change until orderly quit.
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
        if !demo && self.one_click_updates && self.updates.show_start() {
            if let Some(reason) = self.restart_blocker() {
                return reason.into();
            }
            if matches!(self.updates, UpdateState::Idle) {
                return tr("Studio will restart only if a newer verified update is available.")
                    .into();
            }
        }
        self.updates.description(demo)
    }

    pub(super) fn restart_button(&self, disabled: bool, cx: &Context<'_, Self>) -> Button {
        Button::new("studio-update-restart")
            .debug_selector(|| "studio-update-restart".into())
            .primary()
            .label(tr("Update & restart"))
            .icon(IconName::RefreshCw)
            .disabled(disabled || self.restart_blocker().is_some())
            .on_click(cx.listener(|pane, _, window, cx| pane.start_one_click(window, cx)))
    }

    pub(super) fn cancel_button(
        &self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Option<Button> {
        let UpdateState::Restart(RestartState::Preparing(stop)) = &self.updates else {
            return None;
        };
        let ticket = stop.clone();
        Some(
            Button::new("studio-update-cancel")
                .debug_selector(|| "studio-update-cancel".into())
                .label(tr("Cancel"))
                .disabled(
                    self.runtime.is_demo()
                        || w2g_studio_core::input::modal_open(window, cx)
                        || stop.load(Ordering::Acquire),
                )
                .on_click(cx.listener(move |pane, _, window, cx| {
                    if pane.update_controls_active(window, cx) {
                        ticket.store(true, Ordering::Release);
                        cx.notify();
                    }
                })),
        )
    }

    fn start_one_click(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.one_click_updates
            || !self.updates.show_start()
            || !self.update_controls_active(window, cx)
            || window.has_active_prompt()
            || self.restart_blocker().is_some()
        {
            return;
        }
        let expected = self.updates.restart_offer().cloned();
        let cancelled = Arc::new(AtomicBool::new(false));
        self.updates = UpdateState::Restart(RestartState::Preparing(cancelled.clone()));
        cx.notify();
        let runtime = self.runtime.clone();
        #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
        let fixture = self.update_fixture.clone();
        let stop = cancelled.clone();
        let task = cx.background_spawn(async move {
            #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
            if let Some(outcomes) = fixture {
                return outcomes.recv().await.unwrap_or(Err(UpdateError::Network));
            }
            check_and_prepare(&runtime, expected, &stop)
        });
        cx.spawn_in(window, async move |pane, cx| {
            let result = task.await;
            let _ = pane.update_in(cx, |pane, window, cx| {
                pane.finish_preparation(&cancelled, result, window, cx);
            });
        })
        .detach();
    }

    fn finish_preparation(
        &mut self,
        cancelled: &Arc<AtomicBool>,
        result: Result<Outcome, UpdateError>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if !matches!(&self.updates, UpdateState::Restart(RestartState::Preparing(active)) if Arc::ptr_eq(active,cancelled))
        {
            return;
        }
        self.updates = if cancelled.load(Ordering::Acquire) {
            UpdateState::Restart(RestartState::Cancelled)
        } else {
            match result {
                Ok(Outcome::NoRelease) => UpdateState::NoRelease,
                Ok(Outcome::Current) => UpdateState::Current,
                Ok(Outcome::Manual(p)) => UpdateState::Available(p),
                Ok(Outcome::Fallback(p)) => UpdateState::ManualFallback(p),
                Ok(Outcome::Cancelled) => UpdateState::Restart(RestartState::Cancelled),
                Err(e) => UpdateState::Failed(e),
                Ok(Outcome::Verified(package, prepared)) => {
                    // Check again after background I/O: a new draft, modal, navigation or job
                    // cannot be interrupted by the earlier click. Dropping the stage cleans it.
                    if !self.update_controls_active(window, cx) || window.has_active_prompt() {
                        UpdateState::Restart(RestartState::Cancelled)
                    } else if self.restart_blocker().is_some() {
                        UpdateState::Idle
                    } else {
                        self.handoff_verified_update(package, prepared, window, cx);
                        return;
                    }
                }
            }
        };
        cx.notify();
    }

    fn handoff_verified_update(
        &mut self,
        package: Package,
        prepared: VerifiedUpdate,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.updates = UpdateState::Restart(RestartState::HandingOff);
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
                    pane.updates = if error == UpdateError::Handoff {
                        // A local failure such as a read-only executable can persist even
                        // when its release and containing folder passed preparation. Keep
                        // the exact offer and allow verified manual downloads, including
                        // after another explicit check, for this running session.
                        pane.one_click_updates = false;
                        UpdateState::RetryDownload(package, error)
                    } else {
                        UpdateState::Failed(error)
                    };
                    cx.notify();
                });
            }
            // Success requested an orderly shutdown; never re-enable controls
            // or claim the replacement has launched in the old process.
        })
        .detach();
    }
}
