use crate::credentials::Service;
use crate::weibo_qr::{
    DialogAction, QrDialogPhase, QrFailure, QrSignInFlow, QrStepUpdate, render_qr_dialog,
    run_qr_signin_worker,
};
use crate::{SettingsPane, clear_notice, show_notice};
use gpui::prelude::*;
use gpui::{Context, Window};
use gpui_component::WindowExt as _;
use gpui_component::dialog::DialogId;
use std::rc::Rc;
use std::sync::Arc;
use w2g_core::shutdown::StopEvent;
use w2g_desktop::types::CredentialsUpdateResp;
use w2g_studio_core::notices::NoticeSource;

impl SettingsPane {
    pub(super) fn open_qr_signin(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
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
        self.qr_trigger_focus.focus(window, cx);
        let pane = cx.weak_entity();
        let dialog_cell = Rc::new(std::cell::Cell::new(None));
        let id_cell = Rc::clone(&dialog_cell);
        let last_phase = Rc::new(std::cell::RefCell::new(QrDialogPhase::Loading));
        let dialog_id = window.open_dialog(cx, move |dialog, window, cx| {
            let current_id = id_cell.get();
            let generation = pane.upgrade().and_then(|entity| {
                entity
                    .read(cx)
                    .qr_signin
                    .as_ref()
                    .filter(|flow| current_id.is_none_or(|id| flow.dialog_id == id))
                    .map(|flow| {
                        *last_phase.borrow_mut() = flow.phase.clone();
                        flow.generation
                    })
            });
            let on_refresh: DialogAction = {
                let pane = pane.clone();
                let id_cell = Rc::clone(&id_cell);
                Rc::new(move |_, window, cx| {
                    if let Some(id) = id_cell.get() {
                        let _ = pane.update(cx, |this, cx| this.restart_qr_signin(id, window, cx));
                    }
                })
            };
            let on_cancel: DialogAction = {
                let pane = pane.clone();
                let id_cell = Rc::clone(&id_cell);
                Rc::new(move |_, window, cx| {
                    if let Some(id) = id_cell.get() {
                        let _ = pane.update(cx, |this, cx| this.close_qr_signin(id, window, cx));
                    }
                })
            };
            let on_close: DialogAction = {
                let pane = pane.clone();
                let id_cell = Rc::clone(&id_cell);
                Rc::new(move |_, window, cx| {
                    if let Some(id) = id_cell.get() {
                        let _ = pane.update(cx, |this, cx| this.dismiss_qr_signin(id, window, cx));
                    }
                })
            };
            render_qr_dialog(
                dialog,
                &last_phase.borrow(),
                generation,
                on_refresh,
                on_cancel,
                on_close,
                window,
                cx,
            )
        });
        dialog_cell.set(Some(dialog_id));
        self.start_qr_signin_flow(dialog_id, window, cx);
    }

    fn restart_qr_signin(
        &mut self,
        dialog_id: DialogId,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self
            .qr_signin
            .as_ref()
            .is_none_or(|flow| flow.dialog_id != dialog_id)
        {
            return;
        }
        self.start_qr_signin_flow(dialog_id, window, cx);
    }

    fn close_qr_signin(
        &mut self,
        dialog_id: DialogId,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(flow) = self.qr_signin.take_if(|flow| flow.dialog_id == dialog_id) {
            flow.stop_event.set();
            window.close_dialog_by_id(dialog_id, cx);
            self.qr_trigger_focus.focus(window, cx);
            cx.notify();
        }
    }

    fn dismiss_qr_signin(
        &mut self,
        dialog_id: DialogId,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(flow) = self.qr_signin.take_if(|flow| flow.dialog_id == dialog_id) {
            flow.stop_event.set();
            self.qr_trigger_focus.focus(window, cx);
            cx.notify();
        }
    }

    fn set_qr_phase(
        &mut self,
        generation: u64,
        dialog_id: DialogId,
        phase: QrDialogPhase,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        let Some(flow) = self
            .qr_signin
            .as_mut()
            .filter(|f| f.generation == generation && f.dialog_id == dialog_id)
        else {
            return false;
        };
        flow.phase = phase;
        window.refresh();
        cx.notify();
        true
    }

    fn finish_qr_save(
        &mut self,
        generation: u64,
        dialog_id: DialogId,
        saved: Result<CredentialsUpdateResp, w2g_desktop::types::BackendError>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let is_current = self
            .qr_signin
            .as_ref()
            .is_some_and(|f| f.generation == generation && f.dialog_id == dialog_id);
        if !is_current {
            return;
        }
        match saved {
            Ok(resp) => {
                if let Some(form) = self.credentials.as_mut() {
                    Self::reset_secret(form, Service::Weibo, window, cx);
                    form.error = None;
                }
                if let Some(app) = self.app.as_mut() {
                    app.auth = resp.auth;
                }
                self.save_generation = self.save_generation.wrapping_add(1);
                self.close_qr_signin(dialog_id, window, cx);
                show_notice(NoticeSource::Credentials, "Signed in to Weibo via QR.", cx);
                self.refresh_dirty(cx);
                self.refresh(window, cx);
            }
            Err(err) => {
                let _ = self.set_qr_phase(
                    generation,
                    dialog_id,
                    QrDialogPhase::Failed(QrFailure::Detail(err.message)),
                    window,
                    cx,
                );
                self.refresh(window, cx);
            }
        }
    }

    fn start_qr_signin_flow(
        &mut self,
        dialog_id: DialogId,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(prev) = self.qr_signin.take() {
            prev.stop_event.set();
        }
        self.qr_generation = self.qr_generation.wrapping_add(1);
        let generation = self.qr_generation;
        let stop_event = StopEvent::new();
        let stop_bg = stop_event.clone();
        let stop_save = stop_event.clone();
        let driver = Arc::clone(&self.qr_driver);
        let rt_start = self.runtime.clone();
        let (tx, rx) = async_channel::unbounded::<QrStepUpdate>();

        cx.background_spawn(async move {
            if stop_bg.is_set() {
                let _ = tx.send_blocking(QrStepUpdate::Aborted);
                return;
            }
            let baseline = match rt_start.snapshot_weibo_credential_baseline() {
                Ok(baseline) => baseline,
                Err(err) => {
                    let _ = tx.send_blocking(QrStepUpdate::Failed(QrFailure::Detail(err.message)));
                    return;
                }
            };
            run_qr_signin_worker(driver.as_ref(), &stop_bg, baseline, &tx);
        })
        .detach();

        let runtime = self.runtime.clone();
        let task = cx.spawn_in(window, async move |view, cx| {
            while let Ok(update) = rx.recv().await {
                match update {
                    QrStepUpdate::Waiting(img) => {
                        let _ = view.update_in(cx, |this, window, cx| {
                            let _ = this.set_qr_phase(
                                generation,
                                dialog_id,
                                QrDialogPhase::Waiting(img),
                                window,
                                cx,
                            );
                        });
                    }
                    QrStepUpdate::Scanned(img) => {
                        let _ = view.update_in(cx, |this, window, cx| {
                            let _ = this.set_qr_phase(
                                generation,
                                dialog_id,
                                QrDialogPhase::Scanned(img),
                                window,
                                cx,
                            );
                        });
                    }
                    QrStepUpdate::Expired | QrStepUpdate::Failed(_) => {
                        let terminal = match update {
                            QrStepUpdate::Failed(msg) => QrDialogPhase::Failed(msg),
                            _ => QrDialogPhase::Expired,
                        };
                        let _ = view.update_in(cx, |this, window, cx| {
                            let _ = this.set_qr_phase(generation, dialog_id, terminal, window, cx);
                        });
                        break;
                    }
                    QrStepUpdate::Aborted => break,
                    QrStepUpdate::Confirmed(result, baseline) => {
                        let active = view
                            .update_in(cx, |this, window, cx| {
                                this.set_qr_phase(
                                    generation,
                                    dialog_id,
                                    QrDialogPhase::Saving,
                                    window,
                                    cx,
                                )
                            })
                            .unwrap_or(false);
                        if !active || stop_save.is_set() {
                            break;
                        }
                        let rt = runtime.clone();
                        let stop_bg_save = stop_save.clone();
                        let saved = cx
                            .background_executor()
                            .spawn(async move {
                                rt.save_weibo_qr_session_sync(
                                    &result,
                                    &baseline,
                                    Some(&stop_bg_save),
                                )
                            })
                            .await;
                        let _ = view.update_in(cx, |this, window, cx| {
                            this.finish_qr_save(generation, dialog_id, saved, window, cx);
                        });
                        break;
                    }
                }
            }
        });

        self.qr_signin = Some(QrSignInFlow {
            dialog_id,
            generation,
            phase: QrDialogPhase::Loading,
            stop_event,
            _task: task,
        });
        window.refresh();
        cx.notify();
    }
}
