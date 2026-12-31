use super::DesktopRuntime;
use crate::config_service::{SettingsEdit, validate_schedule_req};
use crate::jobs::DesktopJobError;
use crate::scheduler::next_combined_run;
use crate::types::{
    ActionRespDto, BackendError, CleanupScopeDto, GeneralSettings, GeneralUpdateReq, ScheduleDto,
    ScheduleUpdateReq,
};
use jiff::civil::DateTime;
use std::sync::Arc;
use w2g_core::config_profiles::SearchTrashConfig;
use w2g_core::datetime::local_now;
use w2g_platform::desktop_config::DesktopSettings;
use w2g_platform::startup::{is_run_at_login_enabled, set_run_at_login_with_home};

impl DesktopRuntime {
    /// Toggle the Windows Run-at-Login registry entry from the tray menu.
    pub fn toggle_run_at_login(&self) -> Result<bool, DesktopJobError> {
        self.inner
            .config
            .require_live()
            .map_err(|err| DesktopJobError::Settings(err.message))?;
        let _work = self
            .inner
            .jobs
            .begin_inline_work()
            .map_err(|err| DesktopJobError::Settings(err.message))?;
        self.with_startup_edit(|| self.inner.jobs.toggle_run_at_login())
    }

    /// Toggle `[desktop].live_watch_enabled` from the tray menu and notify the live watcher.
    pub fn toggle_live_watch(&self) -> Result<bool, DesktopJobError> {
        let _work = self
            .inner
            .jobs
            .begin_inline_work()
            .map_err(|err| DesktopJobError::Settings(err.message))?;
        let (mut doc, _) = self.inner.config.load_cached();
        doc.desktop.live_watch_enabled = !doc.desktop.live_watch_enabled;
        let next = doc.desktop.live_watch_enabled;
        self.inner
            .config
            .save_desktop_settings(&doc.desktop)
            .map_err(|e| DesktopJobError::Settings(e.message))?;
        self.inner
            .watcher
            .sync_config_snapshot(next, doc.desktop.live_watch_interval_minutes);
        (self.inner.notify_ui)();
        Ok(next)
    }

    /// Trigger an immediate Live Feed Watch check on the background watcher thread.
    pub fn trigger_watch_check_sync(&self) -> Result<ActionRespDto, BackendError> {
        self.inner.config.require_live()?;
        let _work = self.inner.jobs.begin_inline_work()?;
        self.inner.watcher.trigger_check_now(&self.inner.config)
    }

    /// Return `true` when closing the window should hide to the tray rather than quitting.
    #[must_use]
    pub fn should_close_to_tray(&self) -> bool {
        self.inner.config.should_close_to_tray()
    }

    /// Start the built-in background clock scheduler and live feed watcher threads (idempotent).
    pub fn start_scheduler(&self) {
        if self.is_demo() {
            return;
        }
        if let Err(err) = self.start_clock_scheduler(true) {
            w2g_core::logging::log_warn(
                "desktop.scheduler",
                Some("scheduler_start_failed"),
                &[],
                &format!("Failed to spawn scheduler thread: {err}"),
            );
        }
        if let Err(err) = self.start_live_watcher(None) {
            w2g_core::logging::log_warn(
                "desktop.watcher",
                Some("watcher_start_failed"),
                &[],
                &format!("Failed to spawn LiveWatchLoop thread: {err}"),
            );
        }
    }

    /// Start the clock scheduler without launching the desktop UI or Live Feed Watch.
    pub fn start_clock_scheduler(&self, allow_maintenance: bool) -> std::io::Result<()> {
        self.inner.scheduler.start(
            Arc::clone(&self.inner.config),
            Arc::clone(&self.inner.jobs),
            allow_maintenance,
        )
    }

    /// Start just the Live Feed Watcher, optionally overriding the interval for this process.
    pub fn start_live_watcher(&self, foreground_interval: Option<u32>) -> std::io::Result<()> {
        self.inner.watcher.start(
            Arc::clone(&self.inner.config),
            Arc::clone(&self.inner.auth),
            Arc::clone(&self.inner.jobs),
            Arc::clone(&self.inner.notify_ui),
            foreground_interval,
        )
    }

    /// Save schedule preferences and intentional cleanup or Windows Run-at-Login changes.
    pub fn update_schedule_sync(
        &self,
        req: &ScheduleUpdateReq,
    ) -> Result<ScheduleDto, BackendError> {
        let _work = self.inner.jobs.begin_inline_work()?;
        self.with_startup_edit(|| {
            self.update_schedule_with_startup(req, is_run_at_login_enabled(), |enabled| {
                let exe = std::env::current_exe()?;
                set_run_at_login_with_home(enabled, &exe, &self.inner.app_home)
            })
        })
    }

    pub(super) fn update_schedule_with_startup(
        &self,
        req: &ScheduleUpdateReq,
        current_startup: bool,
        set_startup: impl FnOnce(bool) -> std::io::Result<()>,
    ) -> Result<ScheduleDto, BackendError> {
        self.inner.config.require_live()?;
        let (desktop, _) = validate_schedule_req(req).map_err(BackendError::bad_request)?;
        let (desktop, run_at_login) = self.save_settings_with_startup(
            SettingsEdit::Schedule {
                desktop: &desktop,
                cleanup: req.cleanup_change.as_ref(),
                close_to_tray: req.close_to_tray,
            },
            req.run_at_login,
            current_startup,
            set_startup,
        )?;
        let now = local_now().datetime();
        self.inner.jobs.set_run_at_login_flag(run_at_login);
        let (sync_anchor, trash_anchor) = self.inner.scheduler.sync_and_anchors(&desktop, now);
        self.inner.watcher.sync_config_snapshot(
            desktop.live_watch_enabled,
            desktop.live_watch_interval_minutes,
        );
        let (doc, config_error) = self.inner.config.load_cached();
        (self.inner.notify_ui)();
        let schedule = build_schedule_dto(&desktop, run_at_login, sync_anchor, trash_anchor, now);
        Ok(with_cleanup_scope(
            schedule,
            config_error.is_none().then_some(&doc.search_trash),
            self.inner.db_path.is_file(),
        ))
    }

    /// Save only the selected device startup/window settings, never a schedule draft.
    pub fn update_general_sync(
        &self,
        req: GeneralUpdateReq,
    ) -> Result<GeneralSettings, BackendError> {
        let _work = self.inner.jobs.begin_inline_work()?;
        self.with_startup_edit(|| {
            self.update_general_with_startup(req, is_run_at_login_enabled(), |enabled| {
                let exe = std::env::current_exe()?;
                set_run_at_login_with_home(enabled, &exe, &self.inner.app_home)
            })
        })
    }

    pub(super) fn update_general_with_startup(
        &self,
        req: GeneralUpdateReq,
        current_startup: bool,
        set_startup: impl FnOnce(bool) -> std::io::Result<()>,
    ) -> Result<GeneralSettings, BackendError> {
        self.inner.config.require_live()?;
        let (desktop, run_at_login) = self.save_settings_with_startup(
            SettingsEdit::General {
                close_to_tray: req.close_to_tray,
            },
            req.run_at_login,
            current_startup,
            set_startup,
        )?;
        self.inner.jobs.set_run_at_login_flag(run_at_login);
        (self.inner.notify_ui)();
        Ok(GeneralSettings {
            run_at_login,
            close_to_tray: desktop.close_to_tray,
        })
    }

    // Tray and Settings both run off the UI thread. Hold this lock from the
    // startup read through the config write and publication of the tray flag.
    pub(super) fn with_startup_edit<T>(&self, edit: impl FnOnce() -> T) -> T {
        let _guard = w2g_core::lock_mutex(&self.inner.startup_edit);
        edit()
    }

    fn save_settings_with_startup(
        &self,
        edit: SettingsEdit<'_>,
        requested_startup: Option<bool>,
        current_startup: bool,
        set_startup: impl FnOnce(bool) -> std::io::Result<()>,
    ) -> Result<(DesktopSettings, bool), BackendError> {
        let label = match &edit {
            SettingsEdit::General { .. } => "general settings were",
            SettingsEdit::Schedule { .. } => "schedule was",
        };
        let run_at_login = requested_startup.unwrap_or(current_startup);
        let mut startup_changed = false;
        let saved = self.inner.config.save_settings(edit, || {
            if run_at_login != current_startup {
                set_startup(run_at_login).map_err(|error| {
                    w2g_core::config_profiles::ConfigError::Validation(format!(
                        "Failed to update startup registration: {error}"
                    ))
                })?;
                startup_changed = true;
            }
            Ok(())
        });
        match saved {
            Ok(desktop) => Ok((desktop, run_at_login)),
            Err(error) if startup_changed => {
                self.inner.jobs.set_run_at_login_flag(run_at_login);
                (self.inner.notify_ui)();
                Err(BackendError::internal(format!(
                    "Run at login changed, but the {label} not saved: {}",
                    error.message
                )))
            }
            Err(error) => Err(error),
        }
    }
}

#[must_use]
pub fn with_cleanup_scope(
    mut schedule: ScheduleDto,
    config: Option<&SearchTrashConfig>,
    db_exists: bool,
) -> ScheduleDto {
    schedule.cleanup_scope = config.map(|config| {
        let summary = config.search_scope_summary();
        CleanupScopeDto {
            configured_mode: config.scheduled_cleanup,
            allowed_mode: if db_exists {
                config.effective_scheduled_cleanup()
            } else {
                None
            },
            configured_search_sources: summary.configured_sources,
            active_search_sources: summary.active_sources,
            skipped_search_sources: summary.skipped_sources,
            unrestricted_search_sources: summary.unrestricted_search_sources,
            restricted_albums: summary.restricted_albums,
            archive_allowed: config.scheduled_archive_allow_all_albums,
        }
    });
    if schedule
        .cleanup_scope
        .is_none_or(|scope| scope.allowed_mode.is_none())
    {
        schedule.next_trash_at = None;
    }
    schedule
}

#[must_use]
pub fn build_schedule_dto(
    desktop: &DesktopSettings,
    run_at_login: bool,
    sync_anchor: Option<DateTime>,
    trash_anchor: Option<DateTime>,
    now: DateTime,
) -> ScheduleDto {
    let next_sync_at = if desktop.auto_sync_enabled {
        next_combined_run(
            &desktop.auto_sync_times,
            desktop.auto_sync_interval_hours,
            sync_anchor,
            now,
        )
        .map(|dt| dt.strftime("%Y-%m-%d %H:%M").to_string())
    } else {
        None
    };
    let next_trash_at = if desktop.auto_trash_enabled {
        next_combined_run(
            &desktop.auto_trash_times,
            desktop.auto_trash_interval_hours,
            trash_anchor,
            now,
        )
        .map(|dt| dt.strftime("%Y-%m-%d %H:%M").to_string())
    } else {
        None
    };
    ScheduleDto {
        auto_sync_enabled: desktop.auto_sync_enabled,
        auto_sync_times: desktop.auto_sync_times.clone(),
        auto_sync_interval_hours: desktop.auto_sync_interval_hours,
        auto_trash_enabled: desktop.auto_trash_enabled,
        auto_trash_times: desktop.auto_trash_times.clone(),
        auto_trash_interval_hours: desktop.auto_trash_interval_hours,
        live_watch_enabled: desktop.live_watch_enabled,
        live_watch_interval_minutes: desktop.live_watch_interval_minutes,
        run_at_login,
        close_to_tray: desktop.close_to_tray,
        next_sync_at,
        next_trash_at,
        cleanup_scope: None,
    }
}
