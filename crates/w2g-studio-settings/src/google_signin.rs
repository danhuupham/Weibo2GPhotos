use crate::credentials::Service;
use crate::google_auth::{
    GoogleAuthDialogPhase, GoogleDialogActions, GoogleSignInFlow, render_google_auth_dialog,
};
use crate::{SettingsPane, clear_notice, show_notice};
use gpui::prelude::*;
use gpui::{App, ClickEvent, Context, Window};
use gpui_component::WindowExt as _;
use gpui_component::dialog::DialogId;
use gpui_component::input::{InputEvent, InputState};
use std::rc::Rc;
use std::sync::Arc;
use w2g_core::shutdown::StopEvent;
use w2g_desktop::types::CredentialsUpdateResp;
use w2g_studio_core::locale::tr;
use w2g_studio_core::notices::NoticeSource;

impl SettingsPane {
    pub(super) fn open_google_signin(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(form) = self.credentials.as_ref() else {
            return;
        };
        if form.saving
            || self.qr_signin.is_some()
            || self.google_signin.is_some()
            || window.has_active_dialog(cx)
        {
            return;
        }
        clear_notice(NoticeSource::Credentials, cx);
        self.google_trigger_focus.focus(window, cx);
        let token_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("Paste oauth_token cookie value"))
                .masked(true)
        });
        let input_sub = cx.subscribe_in(
            &token_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if !matches!(event, InputEvent::Change) {
                    return;
                }
                if let Some(flow) = this.google_signin.as_mut()
                    && let GoogleAuthDialogPhase::Input { error } = &mut flow.phase
                {
                    *error = None;
                }
                window.refresh();
                cx.notify();
            },
        );
        let pane = cx.weak_entity();
        let dialog_cell = Rc::new(std::cell::Cell::new(None));
        let id_cell = Rc::clone(&dialog_cell);
        let render_input = token_input.clone();
        let last_phase = Rc::new(std::cell::RefCell::new(GoogleAuthDialogPhase::Input {
            error: None,
        }));
        let dialog_id = window.open_dialog(cx, move |dialog, window, cx| {
            let current_id = id_cell.get();
            let generation = pane.upgrade().and_then(|entity| {
                entity
                    .read(cx)
                    .google_signin
                    .as_ref()
                    .filter(|flow| current_id.is_none_or(|id| flow.dialog_id == id))
                    .map(|flow| {
                        *last_phase.borrow_mut() = flow.phase.clone();
                        flow.generation
                    })
            });
            let make_action = |f: fn(&mut Self, DialogId, &mut Window, &mut Context<'_, Self>)| {
                let pane = pane.clone();
                let id_cell = Rc::clone(&id_cell);
                Rc::new(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    if let Some(id) = id_cell.get() {
                        let _ = pane.update(cx, |this, cx| f(this, id, window, cx));
                    }
                })
            };
            let actions = GoogleDialogActions {
                verify: make_action(Self::start_google_verify),
                back: make_action(Self::reset_google_signin_to_input),
                confirm: make_action(Self::confirm_google_signin_save),
                cancel: make_action(Self::close_google_signin),
                close: make_action(Self::dismiss_google_signin),
            };
            render_google_auth_dialog(
                dialog,
                &last_phase.borrow(),
                generation,
                &render_input,
                actions,
                window,
                cx,
            )
        });
        dialog_cell.set(Some(dialog_id));
        self.google_generation = self.google_generation.wrapping_add(1);
        self.google_signin = Some(GoogleSignInFlow {
            dialog_id,
            generation: self.google_generation,
            token_input,
            phase: GoogleAuthDialogPhase::Input { error: None },
            stop_event: StopEvent::new(),
            task: None,
            _input_sub: input_sub,
        });
        window.refresh();
        cx.notify();
    }

    fn reset_google_signin_to_input(
        &mut self,
        dialog_id: DialogId,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(flow) = self
            .google_signin
            .as_mut()
            .filter(|flow| flow.dialog_id == dialog_id)
        else {
            return;
        };
        if matches!(flow.phase, GoogleAuthDialogPhase::Saving) {
            return;
        }
        flow.stop_event.set();
        flow.stop_event = StopEvent::new();
        flow.task = None;
        self.google_generation = self.google_generation.wrapping_add(1);
        flow.generation = self.google_generation;
        flow.token_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.set_masked(true, window, cx);
            input.set_disabled(false, cx);
        });
        flow.phase = GoogleAuthDialogPhase::Input { error: None };
        window.refresh();
        cx.notify();
    }

    fn close_google_signin(
        &mut self,
        dialog_id: DialogId,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.google_signin.as_ref().is_some_and(|flow| {
            flow.dialog_id == dialog_id && matches!(flow.phase, GoogleAuthDialogPhase::Saving)
        }) {
            return;
        }
        self.finish_close_google_signin(dialog_id, window, cx);
    }

    fn finish_close_google_signin(
        &mut self,
        dialog_id: DialogId,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(flow) = self
            .google_signin
            .take_if(|flow| flow.dialog_id == dialog_id)
        {
            flow.stop_event.set();
            flow.token_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.set_masked(true, window, cx);
            });
            window.close_dialog_by_id(dialog_id, cx);
            self.google_trigger_focus.focus(window, cx);
            cx.notify();
        }
    }

    fn dismiss_google_signin(
        &mut self,
        dialog_id: DialogId,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.google_signin.as_ref().is_some_and(|flow| {
            flow.dialog_id == dialog_id && matches!(flow.phase, GoogleAuthDialogPhase::Saving)
        }) {
            return;
        }
        if let Some(flow) = self
            .google_signin
            .take_if(|flow| flow.dialog_id == dialog_id)
        {
            flow.stop_event.set();
            flow.token_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.set_masked(true, window, cx);
            });
            self.google_trigger_focus.focus(window, cx);
            cx.notify();
        }
    }

    fn start_google_verify(
        &mut self,
        dialog_id: DialogId,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(flow) = self
            .google_signin
            .as_mut()
            .filter(|flow| flow.dialog_id == dialog_id)
        else {
            return;
        };
        if !matches!(flow.phase, GoogleAuthDialogPhase::Input { .. }) {
            return;
        }
        let raw_token = flow.token_input.read(cx).value();
        let normalized_token = match w2g_gphotos::embedded_auth::normalize_oauth_token(&raw_token) {
            Ok(token) => token,
            Err(err) => {
                flow.phase = GoogleAuthDialogPhase::Input {
                    error: Some(err.to_string()),
                };
                window.refresh();
                cx.notify();
                return;
            }
        };

        flow.stop_event.set();
        let stop_event = StopEvent::new();
        let stop_bg = stop_event.clone();
        self.google_generation = self.google_generation.wrapping_add(1);
        let generation = self.google_generation;
        flow.generation = generation;
        flow.stop_event = stop_event;
        flow.phase = GoogleAuthDialogPhase::Verifying;
        flow.token_input
            .update(cx, |input, cx| input.set_disabled(true, cx));

        let runtime = self.runtime.clone();
        let driver = Arc::clone(&self.google_driver);
        let task = cx.spawn_in(window, async move |view, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    if stop_bg.is_set() {
                        return Err(w2g_gphotos::error::RpcError::Aborted(
                            "Google Photos connection canceled.".to_owned(),
                        ));
                    }
                    let baseline = runtime
                        .snapshot_google_photos_baseline()
                        .map_err(|err| w2g_gphotos::error::RpcError::Other(err.message))?;
                    let verified = driver.connect(&normalized_token, &stop_bg)?;
                    let decision =
                        runtime.evaluate_google_photos_connection(&baseline, verified.email());
                    Ok((verified, decision, baseline))
                })
                .await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.finish_google_verify(generation, dialog_id, outcome, window, cx);
            });
        });
        if let Some(flow) = self
            .google_signin
            .as_mut()
            .filter(|flow| flow.generation == generation && flow.dialog_id == dialog_id)
        {
            flow.task = Some(task);
        }
        window.refresh();
        cx.notify();
    }

    fn finish_google_verify(
        &mut self,
        generation: u64,
        dialog_id: DialogId,
        outcome: Result<
            (
                w2g_gphotos::embedded_auth::VerifiedGooglePhotosAuth,
                w2g_desktop::runtime::GoogleAccountDecision,
                w2g_core::credentials::CredentialBaseline,
            ),
            w2g_gphotos::error::RpcError,
        >,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(flow) = self
            .google_signin
            .as_mut()
            .filter(|flow| flow.generation == generation && flow.dialog_id == dialog_id)
        else {
            return;
        };
        flow.task = None;
        match outcome {
            Ok((verified, decision, baseline)) => {
                flow.token_input.update(cx, |input, cx| {
                    input.set_value("", window, cx);
                    input.set_masked(true, window, cx);
                    input.set_disabled(false, cx);
                });
                flow.phase = GoogleAuthDialogPhase::Confirming {
                    verified,
                    decision,
                    baseline,
                };
            }
            Err(w2g_gphotos::error::RpcError::Aborted(_)) => return,
            Err(err) => {
                flow.token_input
                    .update(cx, |input, cx| input.set_disabled(false, cx));
                flow.phase = GoogleAuthDialogPhase::Input {
                    error: Some(err.to_string()),
                };
            }
        }
        window.refresh();
        cx.notify();
    }

    fn confirm_google_signin_save(
        &mut self,
        dialog_id: DialogId,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(flow) = self
            .google_signin
            .as_mut()
            .filter(|flow| flow.dialog_id == dialog_id)
        else {
            return;
        };
        let GoogleAuthDialogPhase::Confirming {
            verified,
            decision,
            baseline,
        } = flow.phase.clone()
        else {
            return;
        };
        if matches!(
            decision,
            w2g_desktop::runtime::GoogleAccountDecision::Blocked(_)
        ) {
            return;
        }
        let generation = flow.generation;
        flow.phase = GoogleAuthDialogPhase::Saving;

        let runtime = self.runtime.clone();
        #[cfg(all(test, windows, feature = "gpui-ui-test", debug_assertions))]
        let save_gate = self.google_save_gate.take();
        // Once the user commits the keyring write, run it to an authoritative completion rather
        // than letting a mid-save dismiss mask whether the OS keyring actually updated.
        let task = cx.spawn_in(window, async move |view, cx| {
            #[cfg(all(test, windows, feature = "gpui-ui-test", debug_assertions))]
            if let Some(gate) = save_gate {
                let _ = gate.recv().await;
            }
            let saved = cx
                .background_executor()
                .spawn(async move {
                    runtime.save_google_photos_connection_sync(&verified, &baseline, None)
                })
                .await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.finish_google_save(generation, dialog_id, saved, window, cx);
            });
        });
        if let Some(flow) = self
            .google_signin
            .as_mut()
            .filter(|flow| flow.generation == generation && flow.dialog_id == dialog_id)
        {
            flow.task = Some(task);
        }
        window.refresh();
        cx.notify();
    }

    fn finish_google_save(
        &mut self,
        generation: u64,
        dialog_id: DialogId,
        saved: Result<CredentialsUpdateResp, w2g_desktop::types::BackendError>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let is_current = self
            .google_signin
            .as_ref()
            .is_some_and(|f| f.generation == generation && f.dialog_id == dialog_id);
        if !is_current {
            return;
        }
        match saved {
            Ok(resp) => {
                if let Some(form) = self.credentials.as_mut() {
                    Self::reset_secret(form, Service::GooglePhotos, window, cx);
                    form.error = None;
                }
                if let Some(app) = self.app.as_mut() {
                    app.auth = resp.auth;
                }
                self.save_generation = self.save_generation.wrapping_add(1);
                self.finish_close_google_signin(dialog_id, window, cx);
                show_notice(NoticeSource::Credentials, "Connected Google Photos.", cx);
                self.refresh_dirty(cx);
                self.refresh(window, cx);
            }
            Err(err) => {
                if let Some(flow) = self
                    .google_signin
                    .as_mut()
                    .filter(|f| f.generation == generation && f.dialog_id == dialog_id)
                {
                    flow.task = None;
                    flow.token_input
                        .update(cx, |input, cx| input.set_disabled(false, cx));
                    flow.phase = GoogleAuthDialogPhase::Input {
                        error: Some(err.message),
                    };
                }
                window.refresh();
                self.refresh(window, cx);
                cx.notify();
            }
        }
    }
}
