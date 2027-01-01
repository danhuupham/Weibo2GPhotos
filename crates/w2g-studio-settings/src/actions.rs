use crate::search::SectionExt;
use crate::state::{ScheduleProblem, timer_req};
use crate::view::schedule::watch_can_check;
use crate::{SettingsPane, clear_notice, show_notice};
use gpui::prelude::*;
use gpui::{App, Context, Window};
use w2g_desktop::config_service::CLEANUP_SETTINGS_CHANGED;
use w2g_desktop::types::{
    BackendErrorKind, CleanupScheduleChange, GeneralUpdateReq, ScheduleUpdateReq, ScheduledCleanup,
};
use w2g_studio_core::notices::NoticeSource;
use w2g_studio_core::preferences::{Edit, Style};
use w2g_studio_core::route::SettingsSection as Section;

impl SettingsPane {
    pub fn save(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(section) = self.visible_page.get() else {
            return;
        };
        match section {
            Section::Schedule => self.save_schedule(window, cx),
            Section::General => self.save_general(window, cx),
            Section::Assistant => self.save_workflow(window, cx),
            Section::Library(group) => self.save_library(group, window, cx),
            Section::Appearance => {
                if let Some(saved) = self
                    .original
                    .as_ref()
                    .and_then(|original| section.style_changes(original, &Style::current(cx)))
                {
                    self.apply_style(saved, cx);
                }
            }
            _ => {}
        }
    }

    pub(super) fn cleanup_mode_edit(&self) -> Option<ScheduledCleanup> {
        (self.cleanup_mode_choice != self.cleanup_saved.mode.mode || self.confirm_archive_mode)
            .then_some(self.cleanup_mode_choice)
    }

    pub(super) fn schedule_request(&self, cx: &App) -> Result<ScheduleUpdateReq, ScheduleProblem> {
        let mode = self.cleanup_mode_edit();
        let enabled =
            (self.flags.cleanup != self.cleanup_saved.enabled).then_some(self.flags.cleanup);
        let (update_times, update_interval) = self.cleanup_timing_edits(cx);
        let cleanup_change =
            (mode.is_some() || enabled.is_some() || update_times || update_interval).then(|| {
                CleanupScheduleChange {
                    expected: self.cleanup_saved.clone(),
                    mode,
                    enabled,
                    update_times,
                    update_interval,
                }
            });
        timer_req(
            self.flags,
            cleanup_change,
            self.timers.each_ref().map(|input| input.read(cx).value()),
        )
    }

    pub(super) fn save_schedule(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.schedule_dirty || self.saving_settings.is_some() {
            return;
        }
        self.schedule_status_scroll
            .set_offset(gpui::Point::default());
        clear_notice(NoticeSource::Schedule, cx);
        let req = match self.schedule_request(cx) {
            Ok(req) => req,
            Err(err) => {
                self.schedule_error = Some(err);
                cx.notify();
                return;
            }
        };
        self.schedule_error = None;
        let mode = req.cleanup_change.as_ref().and_then(|edit| edit.mode);
        self.begin_settings_save(Section::Schedule, cx);
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move { runtime.update_schedule_sync(&req) });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.finish_settings_save(cx);
                match result {
                    Ok(dto) => {
                        if let Some(mode) = mode {
                            this.adopt_cleanup_mode(mode, cx);
                        }
                        this.reconcile_general(&dto, true);
                        this.bind_schedule(&dto, window, cx);
                        if let Some(app) = this.app.as_mut() {
                            app.schedule = dto;
                        }
                        show_notice(NoticeSource::Schedule, "Schedule saved.", cx);
                    }
                    Err(err) if err.kind == BackendErrorKind::Conflict
                        && err.message == CLEANUP_SETTINGS_CHANGED => {
                        this.schedule_error = Some(ScheduleProblem::Label(
                            "Saved cleanup settings changed. Revert the draft, then choose the cleanup settings again.",
                        ));
                    }
                    Err(err) => this.schedule_error = Some(ScheduleProblem::Backend(err.message)),
                }
                this.refresh_dirty(cx);
                this.refresh(window, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn begin_settings_save(&mut self, section: Section, cx: &mut Context<'_, Self>) {
        self.saving_settings = Some(section);
        self.save_generation = self.save_generation.wrapping_add(1);
        for input in &self.timers {
            input.update(cx, |input, cx| input.set_disabled(true, cx));
        }
    }

    pub(super) fn finish_settings_save(&mut self, cx: &mut Context<'_, Self>) {
        self.saving_settings = None;
        for input in &self.timers {
            input.update(cx, |input, cx| input.set_disabled(false, cx));
        }
    }

    pub(super) fn general_request(&self) -> Option<GeneralUpdateReq> {
        let saved = self.saved_general()?;
        let draft = self.flags.general();
        Some(GeneralUpdateReq {
            run_at_login: (draft.run_at_login != saved.run_at_login).then_some(draft.run_at_login),
            close_to_tray: (draft.close_to_tray != saved.close_to_tray)
                .then_some(draft.close_to_tray),
        })
    }

    pub(super) fn save_general(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !cfg!(windows) || !self.general_dirty() || !self.general_flags_editable() {
            return;
        }
        let Some(req) = self.general_request() else {
            return;
        };
        clear_notice(NoticeSource::General, cx);
        self.general_error = None;
        self.begin_settings_save(Section::General, cx);
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move { runtime.update_general_sync(req) });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.finish_settings_save(cx);
                match result {
                    Ok(saved) => {
                        this.flags.bind_general(saved);
                        this.last_valid_tray = Some(saved.close_to_tray);
                        if let Some(app) = this.app.as_mut() {
                            app.schedule.run_at_login = saved.run_at_login;
                            app.schedule.close_to_tray = saved.close_to_tray;
                        }
                        show_notice(NoticeSource::General, "General settings saved.", cx);
                    }
                    Err(err) => this.general_error = Some(err.message),
                }
                this.refresh(window, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn check_watch(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.checking || !watch_can_check(self.app.as_ref().map(|a| &a.live_watch)) {
            return;
        }
        self.checking = true;
        self.watch_error = None;
        self.watch_status_scroll.set_offset(gpui::Point::default());
        clear_notice(NoticeSource::Watch, cx);
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move { runtime.trigger_watch_check_sync() });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.checking = false;
                match result {
                    Ok(_) => {
                        show_notice(NoticeSource::Watch, "Live Feed Watch check requested.", cx);
                    }
                    Err(err) => this.watch_error = Some(err.message),
                }
                this.refresh(window, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

impl SettingsPane {
    #[must_use]
    pub const fn previewing(&self) -> bool {
        self.original.is_some()
    }

    pub fn preview(&mut self, style: Style, cx: &mut Context<'_, Self>) {
        let original = self.original.take().unwrap_or_else(|| Style::current(cx));
        self.original = (style != original).then_some(original);
        clear_notice(NoticeSource::Appearance, cx);
        cx.emit(Edit::Preview(style));
        cx.notify();
    }

    pub(super) fn apply_style(&mut self, saved: Style, cx: &mut Context<'_, Self>) {
        if self.original.is_some() {
            self.original = (saved != Style::current(cx)).then(|| saved.clone());
            cx.emit(Edit::Apply(saved));
            clear_notice(NoticeSource::Appearance, cx);
            cx.notify();
        }
    }

    pub(super) fn cancel_style(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(style) = self.original.take() {
            cx.emit(Edit::Preview(style));
            clear_notice(NoticeSource::Appearance, cx);
        }
        cx.notify();
    }
}
