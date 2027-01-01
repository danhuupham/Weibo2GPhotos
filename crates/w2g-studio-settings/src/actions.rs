use crate::search::SectionExt;
use crate::state::{ScheduleProblem, timer_req};
use crate::view::schedule::watch_can_check;
use crate::{ARCHIVE_WARNING, SettingsPane, clear_notice, show_notice};
use gpui::prelude::*;
use gpui::{App, Context, Window};
use gpui_component::{WindowExt as _, button::ButtonVariant};
use w2g_core::config_profiles::SearchTrashConfig;
use w2g_desktop::config_service::{
    CLEANUP_SETTINGS_CHANGED, SYNC_CLOCK_CHANGED, WATCH_INTERVAL_CHANGED,
};
use w2g_desktop::runtime::{CLEANUP_SCOPE_CHANGED, CLEANUP_SCOPE_UNAUTHORIZED, with_cleanup_scope};
use w2g_desktop::types::SyncStartReq;
use w2g_desktop::types::{
    BackendErrorKind, CleanupScheduleChange, CleanupScopeDto, GeneralUpdateReq, ScheduleDto,
    ScheduleUpdateReq, ScheduledCleanup, interpolate_message,
};
use w2g_studio_core::locale::tr;
use w2g_studio_core::notices::NoticeSource;
use w2g_studio_core::preferences::{Edit, Language, Style};
use w2g_studio_core::route::SettingsSection as Section;
use w2g_studio_core::theme::{language, paint_scope};

/// Confirm the status summary and saved rules describe the same authorized operation.
pub(super) fn cleanup_confirmation_mode(
    displayed: Option<CleanupScopeDto>,
    expected: &SearchTrashConfig,
) -> Option<ScheduledCleanup> {
    with_cleanup_scope(ScheduleDto::default(), Some(expected), true)
        .cleanup_scope
        .filter(|scope| Some(*scope) == displayed)
        .and_then(|scope| scope.allowed_mode)
}

/// Describe the verified, effective operation, regardless of whether its clock is enabled.
pub(super) fn cleanup_confirmation_description(
    mode: ScheduledCleanup,
    scope: CleanupScopeDto,
    language: Language,
) -> String {
    let label = match mode {
        ScheduledCleanup::SearchAndTrash => "Search & Trash",
        ScheduledCleanup::ArchiveToTrash => "Archive to Trash",
        ScheduledCleanup::Both => "Search & Trash + Archive to Trash",
    };
    let mut description = interpolate_message(
        language
            .translate("This runs {} using the saved cleanup rules and may move photos to Trash."),
        [language.translate(label)],
    );
    if mode.includes_search() {
        description.push_str("\n\n");
        description.push_str(&crate::view::schedule::search_reach(
            scope.active_search_sources,
            scope.configured_search_sources,
            scope.unrestricted_search_sources,
            language,
        ));
    }
    if mode.includes_archive() {
        description.push_str("\n\n");
        description.push_str(language.translate(ARCHIVE_WARNING));
    }
    description
}

impl SettingsPane {
    pub(super) fn can_run_now(&self, cleanup: bool, cx: &App) -> bool {
        !self.running_now
            && self.saving_settings.is_none()
            && !self.runtime.is_demo()
            && self.app.as_ref().is_some_and(|app| {
                app.config_error.is_none()
                    && app.can_start_sync()
                    && (!cleanup
                        || (app.activity_jobs().next().is_none()
                            && app.db_exists
                            && !self.cleanup_schedule_dirty(cx)
                            && self.saved_cleanup_rules().is_some_and(|rules| {
                                cleanup_confirmation_mode(app.schedule.cleanup_scope, rules)
                                    .is_some()
                            })))
            })
    }

    pub(super) fn request_run_now(
        &mut self,
        cleanup: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.can_run_now(cleanup, cx) {
            return;
        }
        if !cleanup {
            self.run_now(None, window, cx);
            return;
        }
        let Some(expected) = self.saved_cleanup_rules().cloned() else {
            return;
        };
        let Some(displayed) = self.app.as_ref().and_then(|app| app.schedule.cleanup_scope) else {
            return;
        };
        let Some(mode) = cleanup_confirmation_mode(Some(displayed), &expected) else {
            return;
        };
        let owner = cx.weak_entity();
        window.open_alert_dialog(cx, move |dialog, _, cx| {
            let _palette = paint_scope(cx);
            let owner = owner.clone();
            let expected = expected.clone();
            dialog
                .confirm()
                .title(tr("Run saved cleanup now?"))
                .description(cleanup_confirmation_description(
                    mode,
                    displayed,
                    language(),
                ))
                .ok_text(tr("Cleanup now"))
                .cancel_text(tr("Cancel"))
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, window, cx| {
                    let _ = owner.update(cx, |pane, cx| {
                        if pane.can_run_now(true, cx)
                            && pane.saved_cleanup_rules() == Some(&expected)
                        {
                            pane.run_now(Some(expected.clone()), window, cx);
                        } else {
                            pane.schedule_error = Some(ScheduleProblem::Label("Cleanup is no longer ready. Check the saved rules and active jobs."));
                            cx.notify();
                        }
                    });
                    true
                })
        });
    }

    fn run_now(
        &mut self,
        cleanup: Option<SearchTrashConfig>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.can_run_now(cleanup.is_some(), cx) {
            return;
        }
        let is_cleanup = cleanup.is_some();
        self.running_now = true;
        self.schedule_error = None;
        clear_notice(NoticeSource::Schedule, cx);
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move {
            match cleanup {
                Some(expected) => runtime.start_scheduled_cleanup_sync(expected),
                None => runtime.start_sync_sync(&SyncStartReq::default()),
            }
        });
        cx.spawn_in(window, async move |pane, cx| {
            let result = task.await;
            let _ = pane.update_in(cx, |pane, window, cx| {
                pane.running_now = false;
                match result {
                    Ok(_) => show_notice(
                        NoticeSource::Schedule,
                        if is_cleanup {
                            "Cleanup started."
                        } else {
                            "Sync started."
                        },
                        cx,
                    ),
                    Err(error) => {
                        pane.schedule_error = Some(match (error.kind, error.message.as_str()) {
                            (BackendErrorKind::Conflict, CLEANUP_SCOPE_CHANGED) => {
                                ScheduleProblem::Label(CLEANUP_SCOPE_CHANGED)
                            }
                            (BackendErrorKind::BadRequest, CLEANUP_SCOPE_UNAUTHORIZED) => {
                                ScheduleProblem::Label(CLEANUP_SCOPE_UNAUTHORIZED)
                            }
                            _ => ScheduleProblem::Backend(error.message),
                        });
                    }
                }
                pane.refresh(window, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn save(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(section) = self.visible_page.get() else {
            return;
        };
        match section {
            Section::Schedule => self.save_schedule(window, cx),
            Section::General => self.save_general(window, cx),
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
            self.watch_sync_saved.clone(),
            cleanup_change,
            self.timers.each_ref().map(|input| input.read(cx).value()),
            [self.anchor_request(0, cx)?, self.anchor_request(1, cx)?],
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
        let mode = req
            .cleanup_change
            .as_ref()
            .and_then(|edit| edit.mode.map(|mode| (mode, edit.expected.mode)));
        self.begin_settings_save(Section::Schedule, cx);
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move { runtime.update_schedule_sync(&req) });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.finish_settings_save(cx);
                match result {
                    Ok(dto) => {
                        if let Some((mode, expected)) = mode {
                            this.adopt_cleanup_mode(mode, expected, cx);
                        }
                        this.reconcile_general(&dto, true);
                        this.bind_schedule(&dto, window, cx);
                        if let Some(app) = this.app.as_mut() {
                            app.schedule = dto;
                        }
                        show_notice(NoticeSource::Schedule, "Schedule saved.", cx);
                    }
                    Err(err) if err.kind == BackendErrorKind::Conflict => {
                        this.schedule_error = Some(match err.message.as_str() {
                            CLEANUP_SETTINGS_CHANGED => ScheduleProblem::Label(
                                "Saved cleanup settings changed. Revert the draft, then choose the cleanup settings again.",
                            ),
                            SYNC_CLOCK_CHANGED => ScheduleProblem::Label(
                                "Sync timing changed elsewhere. Revert the draft to review the saved schedule.",
                            ),
                            WATCH_INTERVAL_CHANGED => ScheduleProblem::Label(
                                "The Live Feed Watch interval changed elsewhere. Revert the draft to review the saved interval.",
                            ),
                            _ => ScheduleProblem::Backend(err.message),
                        });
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
        for input in self
            .timers
            .iter()
            .chain(self.anchors.iter().map(|anchor| &anchor.input))
        {
            input.update(cx, |input, cx| input.set_disabled(true, cx));
        }
    }

    pub(super) fn finish_settings_save(&mut self, cx: &mut Context<'_, Self>) {
        self.saving_settings = None;
        for input in self
            .timers
            .iter()
            .chain(self.anchors.iter().map(|anchor| &anchor.input))
        {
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
