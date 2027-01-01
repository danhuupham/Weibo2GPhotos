use super::{
    ALL_ALBUMS_SYNC_LABEL, DashboardPane, EXTERNAL_LIBRARY_LOCK_REASON, ForceReview, ForceTrigger,
};
use gpui::prelude::*;
use gpui::{
    App, Context, Div, ElementId, Entity, KeyDownEvent, ParentElement, Role, SharedString, Styled,
    Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::dialog::{DialogEntrance, DialogFooter, DialogId};
use gpui_component::{ActiveTheme, Disableable, WindowExt as _, h_flex};
use std::rc::Rc;
use w2g_desktop::types::{ActiveJobDto, AppStateDto, JobKind, SyncStartReq, SyncStopReq};
use w2g_studio_core::icons;
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::motion::{self, HoverIconExt as _};
use w2g_studio_core::notices::{NoticeEvent, NoticeLevel, NoticeSource, NoticeText, SyncAck};
use w2g_studio_core::route::LauncherJob;

impl DashboardPane {
    pub fn controls(entity: &Entity<Self>, compact: bool, cx: &App) -> Div {
        let pane = entity.read(cx);
        let mut controls = div().min_w_0().flex().flex_col().gap_2();
        if let Some(app) = &pane.app {
            let disabled = pane.action_task.is_some() || pane.force_review.is_some();
            let (sync, maintenance) = active_jobs(app);
            // Activity retains the full phase for each job when the caption is crowded.
            let compact = compact || maintenance.is_some();
            let mut buttons = div().flex().flex_wrap().gap_2();
            if let Some(job) = maintenance {
                buttons = buttons.child(stop_control(
                    entity,
                    job,
                    disabled,
                    pane.force_trigger.as_ref(),
                    compact,
                    cx,
                ));
            }
            if let Some(job) = sync {
                buttons = buttons.child(stop_control(
                    entity,
                    job,
                    disabled,
                    pane.force_trigger.as_ref(),
                    compact,
                    cx,
                ));
            } else {
                buttons = buttons.child(
                    job_button(
                        entity,
                        "studio-sync",
                        tr(ALL_ALBUMS_SYNC_LABEL),
                        disabled || !can_start(app),
                        JobAction::Start,
                    )
                    .primary()
                    .when(compact, Styled::px_1p5)
                    .when(app.external_lock_holder.is_some(), |button| {
                        button.icon_tooltip(tr(EXTERNAL_LIBRARY_LOCK_REASON))
                    })
                    .debug_selector(|| ALL_ALBUMS_SYNC_LABEL.to_owned())
                    .map(|button| {
                        if compact {
                            button.into_any_element()
                        } else {
                            button.hover_icon(icons::START_SYNC)
                        }
                    }),
                );
            }
            controls = controls.child(buttons);
        } else {
            // The toolbar can be shown alongside another loader. Keep its block static.
            controls = controls.child(
                div()
                    .id("studio-controls-loading")
                    .debug_selector(|| "studio-controls-loading".to_owned())
                    .role(Role::Status)
                    .aria_label(tr("Checking Studio status…"))
                    .w(px(136.))
                    .max_w_full()
                    .h(px(32.))
                    .rounded_md()
                    .bg(cx.theme().skeleton),
            );
        }
        controls
    }

    #[must_use]
    pub fn launcher_job(&self) -> Option<LauncherJob> {
        let app = self.app.as_ref()?;
        if self.action_task.is_some() || self.force_review.is_some() {
            return None;
        }
        if let Some(sync) = active_jobs(app).0 {
            return (!sync.stop_requested).then_some(LauncherJob::StopSync { job_id: sync.id });
        }
        can_start(app).then_some(LauncherJob::FullSync)
    }

    pub fn run_launcher_job(&mut self, action: LauncherJob, cx: &mut Context<'_, Self>) {
        if self.launcher_job() != Some(action) {
            return;
        }
        let job_action = match action {
            LauncherJob::FullSync => JobAction::Start,
            LauncherJob::StopSync { job_id } => JobAction::Stop(job_id, JobKind::Sync),
        };
        self.handle_job_action(job_action, cx);
    }

    pub(super) fn handle_job_action(&mut self, action: JobAction, cx: &mut Context<'_, Self>) {
        if self.action_task.is_some() || self.force_review.is_some() {
            return;
        }
        match action {
            JobAction::Start => {
                if self.app.as_ref().is_some_and(can_start) {
                    self.run_job(None, SyncAck::Started, cx);
                }
            }
            JobAction::Stop(id, kind) => {
                let ack = if kind == JobKind::Sync {
                    SyncAck::FinishingBatch
                } else {
                    SyncAck::StoppingMaintenance
                };
                self.run_job(Some(stop_request(id, false)), ack, cx);
            }
        }
        cx.notify();
    }

    fn open_force_review(&mut self, job_id: u64, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(trigger) = self
            .force_trigger
            .as_ref()
            .filter(|trigger| trigger.job_id == job_id)
        else {
            return;
        };
        if self.action_task.is_some()
            || self.force_review.is_some()
            || !self.app.as_ref().is_some_and(|app| can_force(app, job_id))
            || window.has_active_dialog(cx)
        {
            return;
        }
        // Kit buttons don't take focus on pointer down. Explicitly focus the
        // real trigger so the modal can return there for either input path.
        trigger.focus.focus(window, cx);
        let pane = cx.weak_entity();
        // The builder and button handlers outlive this event. Use the identity
        // returned by Kit, not just the job ID, to reject a replaced review.
        let dialog = Rc::new(std::cell::Cell::new(None));
        let id = Rc::clone(&dialog);
        let handle = window.open_alert_dialog(cx, move |alert, _, _| {
            let cancel = {
                let pane = pane.clone();
                let id = Rc::clone(&id);
                move |window: &mut Window, cx: &mut App| {
                    if let Some(dialog) = id.get() {
                        let _ = pane.update(cx, |pane, cx| {
                            let _ = pane.close_force_review(dialog, window, cx);
                        });
                    }
                }
            };
            let escape = cancel.clone();
            let confirm_pane = pane.clone();
            let confirm_dialog = Rc::clone(&id);
            alert
                .entrance(DialogEntrance::FadeSlide)
                .title(tr("Force stop this sync job?"))
                .description(tr(
                    "The in-flight batch is aborted and stays unuploaded. Use Stop to finish it safely.",
                ))
                // Kit binds any bare Enter in its Dialog context to Confirm.
                // Here the focused button owns Enter/Space and checks both
                // key edges; Cancel is the first focus stop. Escape is local.
                .keyboard(false)
                .footer(DialogFooter::new().child(
                    h_flex()
                        .id("force-stop-actions")
                        .gap_2()
                        .on_key_down(move |event: &KeyDownEvent, window, cx| {
                            if event.is_held
                                || event.keystroke.modifiers.modified()
                                || event.keystroke.key != "escape"
                            {
                                return;
                            }
                            cx.stop_propagation();
                            escape(window, cx);
                        })
                        .child(
                            Button::new("cancel-force-stop")
                                .label(tr("Cancel"))
                                .on_click(move |_, window, cx| cancel(window, cx)),
                        )
                        .child(
                            Button::new("confirm-force-stop")
                                .danger()
                                .label(tr("Force Stop"))
                                .on_click(move |_, window, cx| {
                                    if let Some(dialog) = confirm_dialog.get() {
                                        let _ = confirm_pane.update(cx, |pane, cx| {
                                            pane.confirm_force_stop(dialog, window, cx);
                                        });
                                    }
                                }),
                        ),
                ))
        });
        dialog.set(Some(handle));
        self.force_review = Some(ForceReview {
            job_id,
            dialog: handle,
            window: window.window_handle(),
            scope: window.focused(cx).filter(|focus| *focus != trigger.focus),
        });
        cx.notify();
    }

    fn close_force_review(
        &mut self,
        dialog: DialogId,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Option<u64> {
        let review = self
            .force_review
            .take_if(|review| review.dialog == dialog)?;
        window.close_dialog_by_id(dialog, cx);
        cx.notify();
        Some(review.job_id)
    }

    pub(super) fn confirm_force_stop(
        &mut self,
        dialog: DialogId,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(id) = self.close_force_review(dialog, window, cx) else {
            return;
        };
        if self.action_task.is_none() && self.app.as_ref().is_some_and(|app| can_force(app, id)) {
            self.run_job(Some(stop_request(id, true)), SyncAck::ForceRequested, cx);
        }
    }

    fn run_job(&mut self, stop: Option<SyncStopReq>, ack: SyncAck, cx: &mut Context<'_, Self>) {
        #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
        if let (Some(stop), Some(recorded)) = (&stop, &self.recorded_stops) {
            recorded.borrow_mut().push(stop.clone());
            return;
        }
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move {
            let response = match stop {
                Some(req) => runtime.stop_sync_sync(&req),
                None => runtime.start_sync_sync(&SyncStartReq::default()),
            };
            response.map(|_| ()).map_err(|error| error.message)
        });
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |pane, cx| {
                cx.emit(match result {
                    Ok(()) => NoticeEvent::Show(
                        NoticeSource::Sync,
                        NoticeLevel::Success,
                        NoticeText::SyncAccepted(ack),
                    ),
                    Err(detail) => {
                        NoticeEvent::Show(NoticeSource::Sync, NoticeLevel::Error, detail.into())
                    }
                });
                pane.action_task = None;
                pane.refresh(cx);
                cx.notify();
            });
        }));
    }
}

#[derive(Clone, Copy)]
pub(super) enum JobAction {
    Start,
    Stop(u64, JobKind),
}

#[must_use]
pub fn job_phase(job: &ActiveJobDto) -> String {
    if job.stop_requested {
        tr("stopping").to_owned()
    } else {
        tr(&job.progress.phase.as_str().replace('_', " ")).to_owned()
    }
}

#[must_use]
pub fn active_jobs(app: &AppStateDto) -> (Option<&ActiveJobDto>, Option<&ActiveJobDto>) {
    let active = app.active_job.as_ref();
    (
        active.filter(|job| job.kind == JobKind::Sync),
        app.maintenance_job
            .as_ref()
            .or_else(|| active.filter(|job| job.kind != JobKind::Sync)),
    )
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[must_use]
pub fn can_start(app: &AppStateDto) -> bool {
    app.external_lock_holder.is_none()
        && !app.activity_jobs().any(|job| {
            matches!(job.kind, JobKind::Sync | JobKind::Vacuum)
                || job.kind.requires_guarded_run_lock(job.dry_run)
        })
}

#[cfg(not(all(debug_assertions, feature = "gpui-ui-test")))]
pub(super) fn can_start(app: &AppStateDto) -> bool {
    app.external_lock_holder.is_none()
        && !app.activity_jobs().any(|job| {
            matches!(job.kind, JobKind::Sync | JobKind::Vacuum)
                || job.kind.requires_guarded_run_lock(job.dry_run)
        })
}

pub(super) fn can_force(app: &AppStateDto, id: u64) -> bool {
    active_jobs(app)
        .0
        .is_some_and(|job| job.id == id && job.stop_requested)
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[must_use]
pub const fn stop_request(id: u64, force: bool) -> SyncStopReq {
    SyncStopReq {
        force,
        job_id: Some(id),
    }
}

#[cfg(not(all(debug_assertions, feature = "gpui-ui-test")))]
pub(super) const fn stop_request(id: u64, force: bool) -> SyncStopReq {
    SyncStopReq {
        force,
        job_id: Some(id),
    }
}

fn job_button(
    entity: &Entity<DashboardPane>,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    disabled: bool,
    action: JobAction,
) -> Button {
    let entity = entity.clone();
    Button::new(id)
        .label(label)
        .disabled(disabled)
        .on_click(move |_, _, cx| {
            entity.update(cx, |pane, cx| pane.handle_job_action(action, cx));
        })
}

fn stop_control(
    entity: &Entity<DashboardPane>,
    job: &ActiveJobDto,
    disabled: bool,
    force_trigger: Option<&ForceTrigger>,
    compact: bool,
    cx: &App,
) -> Div {
    let label = tr(job.kind.display_label());
    let id = ("studio-job", job.id);
    let button = if job.stop_requested && job.kind == JobKind::Sync {
        let pane = entity.downgrade();
        let job_id = job.id;
        Button::new(id)
            .label(format!("{}…", tr("Force Stop")))
            .danger()
            .outline()
            .when_some(
                force_trigger.filter(|trigger| trigger.job_id == job_id),
                |button, trigger| button.track_focus(&trigger.focus),
            )
            .disabled(disabled)
            .debug_selector(|| "force-stop-trigger".to_owned())
            .on_click(move |_, window, cx| {
                let _ = pane.update(cx, |pane, cx| pane.open_force_review(job_id, window, cx));
            })
    } else {
        let text = if job.stop_requested {
            message("Stopping {}…", &[&label])
        } else {
            message("Stop {}", &[&label])
        };
        job_button(
            entity,
            id,
            text,
            disabled || job.stop_requested,
            JobAction::Stop(job.id, job.kind),
        )
    };
    h_flex()
        .gap_2()
        .when(!compact, |row| {
            row.child(motion::LiveIndicator::Working.dot("dashboard-job-pulse", cx))
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("{}: {}", label, job_phase(job))),
                )
        })
        .child(button)
}
