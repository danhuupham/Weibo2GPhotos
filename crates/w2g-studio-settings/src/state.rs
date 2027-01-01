#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
use crate::credentials::CredentialEdit;
use crate::credentials::{CredentialsForm, Service};
use crate::google_auth::LiveGoogleAuthDriver;
use crate::pickers::{AppearancePickers, saved_cleanup};
use crate::search::SectionExt;
use crate::weibo_qr::LiveWeiboQrDriver;
use crate::{SettingsPane, clear_notice};
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
use gpui::Entity;
use gpui::prelude::*;
use gpui::{App, Context, Window};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::setting::SettingsState;
use gpui_component::time_field::TimeFieldState;
use std::rc::Rc;
use std::sync::Arc;
use w2g_core::datetime::{local_now, local_time_zone};
use w2g_desktop::config_service::validate_schedule_req;
use w2g_desktop::runtime::DesktopRuntime;
use w2g_desktop::types::{
    CleanupScheduleChange, CleanupScheduleSnapshot, GeneralSettings, ScheduleDto,
    ScheduleUpdateReq, ScheduledCleanup, WatchSyncSnapshot,
};
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
use w2g_desktop::types::{CredentialsUpdateResp, GeneralUpdateReq};
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::notices::NoticeSource;
use w2g_studio_core::route::SettingsSection as Section;
use w2g_studio_core::theme::init_kit;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum TimerField {
    WatchMinutes = 0,
    SyncTimes,
    SyncHours,
    CleanupTimes,
    CleanupHours,
}

impl TimerField {
    pub(super) const ALL: [Self; 5] = [
        Self::WatchMinutes,
        Self::SyncTimes,
        Self::SyncHours,
        Self::CleanupTimes,
        Self::CleanupHours,
    ];

    pub(super) fn placeholder(self) -> &'static str {
        match self {
            Self::WatchMinutes => "Minutes",
            Self::SyncTimes => "08:30, 21:00",
            Self::CleanupTimes => "03:00",
            Self::SyncHours | Self::CleanupHours => "0 to leave unset",
        }
    }

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::WatchMinutes => "Live Feed Watch interval in minutes",
            Self::SyncTimes => "Daily sync times",
            Self::CleanupTimes => "Daily cleanup times",
            Self::SyncHours => "Sync interval in hours",
            Self::CleanupHours => "Cleanup interval in hours",
        }
    }

    pub(super) const fn input_width(self) -> f32 {
        match self {
            Self::SyncTimes | Self::CleanupTimes => 14.,
            Self::WatchMinutes | Self::SyncHours | Self::CleanupHours => 11.5,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Toggle {
    Watch,
    Sync,
    Cleanup,
    StartAtLogin,
    CloseToTray,
}

impl Toggle {
    const fn is_general(self) -> bool {
        matches!(self, Self::StartAtLogin | Self::CloseToTray)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct SettingsFlags {
    pub watch: bool,
    pub sync: bool,
    pub cleanup: bool,
    pub start_at_login: bool,
    pub close_to_tray: bool,
}

impl SettingsFlags {
    pub(super) fn from_dto(dto: &ScheduleDto) -> Self {
        Self {
            watch: dto.live_watch_enabled,
            sync: dto.auto_sync_enabled,
            cleanup: dto.auto_trash_enabled,
            start_at_login: dto.run_at_login,
            close_to_tray: dto.close_to_tray,
        }
    }

    #[must_use]
    pub fn general(self) -> GeneralSettings {
        GeneralSettings {
            run_at_login: self.start_at_login,
            close_to_tray: self.close_to_tray,
        }
    }

    pub fn bind_general(&mut self, general: GeneralSettings) {
        self.start_at_login = general.run_at_login;
        self.close_to_tray = general.close_to_tray;
    }

    fn schedule_changed(self, saved: Self) -> bool {
        (self.watch, self.sync, self.cleanup) != (saved.watch, saved.sync, saved.cleanup)
    }

    pub(super) fn selected(self, toggle: Toggle) -> bool {
        match toggle {
            Toggle::Watch => self.watch,
            Toggle::Sync => self.sync,
            Toggle::Cleanup => self.cleanup,
            Toggle::StartAtLogin => self.start_at_login,
            Toggle::CloseToTray => self.close_to_tray,
        }
    }

    pub(super) fn set(&mut self, toggle: Toggle, checked: bool) {
        let value = match toggle {
            Toggle::Watch => &mut self.watch,
            Toggle::Sync => &mut self.sync,
            Toggle::Cleanup => &mut self.cleanup,
            Toggle::StartAtLogin => &mut self.start_at_login,
            Toggle::CloseToTray => &mut self.close_to_tray,
        };
        *value = checked;
    }
}

// Kit set_value resets the caret and undo state even when the text is equal.
// An unchanged runtime snapshot must not interrupt an in-progress selection.
fn adopt_timer(input: &gpui::Entity<InputState>, value: &str, window: &mut Window, cx: &mut App) {
    if input.read(cx).value().as_ref() != value {
        input.update(cx, |input, cx| {
            input.set_value(value.to_owned(), window, cx)
        });
    }
}

fn timer_values(dto: &ScheduleDto) -> [String; 5] {
    [
        dto.live_watch_interval_minutes.to_string(),
        dto.auto_sync_times.join(", "),
        dto.auto_sync_interval_hours.to_string(),
        dto.auto_trash_times.join(", "),
        dto.auto_trash_interval_hours.to_string(),
    ]
}

#[derive(Debug)]
#[doc(hidden)]
pub enum ScheduleProblem {
    Label(&'static str),
    Invalid(String),
    Backend(String),
}

impl ScheduleProblem {
    #[must_use]
    pub fn display(&self) -> String {
        match self {
            Self::Label(key) => tr(key).to_owned(),
            Self::Invalid(cause) => {
                message("Check schedule times (HH:MM) and intervals: {}", &[cause])
            }
            Self::Backend(cause) => cause.clone(),
        }
    }
}

pub(super) fn timer_req(
    flags: SettingsFlags,
    expected: WatchSyncSnapshot,
    cleanup_change: Option<CleanupScheduleChange>,
    text: [impl AsRef<str>; 5],
    starts: [Option<String>; 2],
) -> Result<ScheduleUpdateReq, ScheduleProblem> {
    let [
        watch_minutes,
        sync_times,
        sync_hours,
        cleanup_times,
        cleanup_hours,
    ] = text;
    let number = |value: &str, error: &'static str| {
        value
            .trim()
            .parse::<u32>()
            .map_err(|_parse_error| ScheduleProblem::Label(error))
    };
    let times = |value: &str| {
        value
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let [auto_sync_interval_start, auto_trash_interval_start] = starts;
    let raw = ScheduleUpdateReq {
        expected,
        auto_sync_interval_start,
        auto_trash_interval_start,
        auto_sync_enabled: flags.sync,
        auto_sync_times: times(sync_times.as_ref()),
        auto_sync_interval_hours: number(
            sync_hours.as_ref(),
            "Sync interval must be a whole number.",
        )?,
        auto_trash_enabled: flags.cleanup,
        auto_trash_times: times(cleanup_times.as_ref()),
        auto_trash_interval_hours: number(
            cleanup_hours.as_ref(),
            "Cleanup interval must be a whole number.",
        )?,
        cleanup_change,
        live_watch_enabled: flags.watch,
        live_watch_interval_minutes: number(
            watch_minutes.as_ref(),
            "Watch interval must be a whole number.",
        )?,
        run_at_login: None,
        close_to_tray: None,
    };
    validate_schedule_req(&raw)
        .map(|(_, normalized)| normalized)
        .map_err(ScheduleProblem::Invalid)
}

#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
impl SettingsPane {
    pub fn reconcile_schedule_for_test(
        &mut self,
        dto: &ScheduleDto,
        tray_valid: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.reconcile_schedule(dto, tray_valid, window, cx);
    }

    #[must_use]
    pub fn saved_general_for_test(&self) -> Option<GeneralSettings> {
        self.saved_general()
    }

    pub fn bind_schedule_for_test(
        &mut self,
        dto: &ScheduleDto,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.bind_schedule(dto, window, cx);
    }

    pub fn refresh_dirty_for_test(&mut self, cx: &App) {
        self.refresh_dirty(cx);
    }

    #[must_use]
    pub fn general_dirty_for_test(&self) -> bool {
        self.general_dirty()
    }

    pub fn revert_general_for_test(&mut self, cx: &mut Context<'_, Self>) {
        self.revert_general(cx);
    }

    pub fn schedule_request_for_test(
        &self,
        cx: &App,
    ) -> Result<ScheduleUpdateReq, ScheduleProblem> {
        self.schedule_request(cx)
    }

    pub fn begin_settings_save_for_test(&mut self, section: Section, cx: &mut Context<'_, Self>) {
        self.begin_settings_save(section, cx);
    }

    pub fn finish_settings_save_for_test(&mut self, cx: &mut Context<'_, Self>) {
        self.finish_settings_save(cx);
    }

    #[must_use]
    pub fn general_request_for_test(&self) -> Option<GeneralUpdateReq> {
        self.general_request()
    }

    pub fn credentials_saved_for_test(
        &mut self,
        edit: CredentialEdit,
        result: Result<CredentialsUpdateResp, w2g_desktop::types::BackendError>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.credentials_saved(edit, result, window, cx);
    }

    #[must_use]
    pub fn general_flags_editable_for_test(&self) -> bool {
        self.general_flags_editable()
    }
}

impl SettingsPane {
    pub fn new(runtime: DesktopRuntime, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        init_kit(cx);
        let timers = TimerField::ALL.map(|field| {
            cx.new(|cx| {
                let mut input = InputState::new(window, cx).placeholder(tr(field.placeholder()));
                if matches!(field, TimerField::SyncHours | TimerField::CleanupHours) {
                    input = input.max(720.).step(1.).validate(|value, _| {
                        value.is_empty()
                            || (value.bytes().all(|b| b.is_ascii_digit())
                                && value.parse::<u32>().is_ok_and(|n| {
                                    n <= w2g_core::config_profiles::MAX_INTERVAL_HOURS
                                }))
                    });
                }
                input.set_disabled(true, cx);
                input
            })
        });
        let mut subscriptions = timers
            .iter()
            .map(|input| {
                cx.subscribe(input, |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.refresh_dirty(cx);
                        this.schedule_error = None;
                        clear_notice(NoticeSource::Schedule, cx);
                        cx.notify();
                    }
                })
            })
            .collect::<Vec<_>>();
        let clock_select = Self::clock_selects(window, cx, &mut subscriptions);
        let slot_picker = std::array::from_fn(|_| cx.new(|cx| TimeFieldState::new(window, cx)));
        let anchors = std::array::from_fn(|index| {
            crate::anchor::AnchorDraft::new(index, window, cx, &mut subscriptions)
        });
        let settings = cx.new(|cx| SettingsState::new(window, cx));
        settings.update(cx, |state, cx| {
            state.set_selected_index(Section::Connections.index(), cx);
        });
        let mut previous = settings.read(cx).selected_index().page_ix;
        subscriptions.push(cx.observe_in(&settings, window, move |pane, state, _, cx| {
            let next = state.read(cx).selected_index().page_ix;
            if next != previous && Section::ALL.get(next) != Some(&Section::Storage) {
                pane.updates.cancel_preparation();
            }
            // Kit notifies after drawing a search-driven selection. Only explicit
            // navigation changes the page before its header has been rendered.
            if next != previous && pane.visible_page.get() != Section::ALL.get(next).copied() {
                pane.section_epoch = pane.section_epoch.wrapping_add(1);
                pane.section_direction = if next > previous { 1 } else { -1 };
            }
            if next != previous
                && Section::ALL.get(next)
                    == Some(&Section::Library(
                        w2g_desktop::config_service::ConfigGroup::Performance,
                    ))
            {
                pane.discover_inference_devices(false, cx);
            }
            previous = next;
            cx.notify();
        }));
        let pickers = AppearancePickers::new(window, cx, &mut subscriptions);
        let library_pickers =
            crate::library::selectors::LibraryPickers::new(window, cx, &mut subscriptions);
        let (cleanup_mode_select, cleanup_mode_language) =
            Self::new_cleanup_mode_picker(window, cx, &mut subscriptions);
        let credentials = (cfg!(windows) && !runtime.is_demo()).then(|| {
            let inputs = Service::ALL.map(|svc| {
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(tr(svc.placeholder()))
                        .masked(true)
                })
            });
            subscriptions.extend(inputs.iter().map(|input| {
                cx.subscribe(input, |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.refresh_dirty(cx);
                        if let Some(cred) = this.credentials.as_mut() {
                            cred.error = None;
                            clear_notice(NoticeSource::Credentials, cx);
                        }
                        cx.notify();
                    }
                })
            }));
            CredentialsForm {
                inputs,
                dirty: false,
                saving: false,
                error: None,
            }
        });
        let schedule_status_scroll = gpui::ScrollHandle::default();
        let schedule_status_focus = cx.focus_handle().tab_stop(true);
        let watch_status_scroll = gpui::ScrollHandle::default();
        let watch_status_focus = cx.focus_handle().tab_stop(true);
        for (focus, id) in [
            (&schedule_status_focus, "schedule-actions"),
            (&watch_status_focus, "watch"),
        ] {
            subscriptions.push(cx.on_focus(focus, window, move |pane, _, cx| {
                pane.settings
                    .update(cx, |state, cx| state.reveal_item(id, cx));
            }));
        }
        let mut pane = Self {
            updates: Default::default(),
            one_click_updates: !runtime.is_demo()
                && w2g_desktop::updates::offers_in_place_updates(),
            #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
            update_fixture: None,
            #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
            manual_check_fixture: None,
            library: Vec::new(),
            devices: Default::default(),
            library_pickers,
            settings,
            pickers,
            visible_page: Rc::default(),
            section_epoch: 0,
            section_direction: 0,
            section_slide: Default::default(),
            original: None,
            runtime,
            app: None,
            timers,
            clock_select,
            slot_picker,
            anchors,
            anchored_mode: [false; 2],
            running_now: false,
            flags: SettingsFlags::default(),
            cleanup_mode_choice: ScheduledCleanup::default(),
            confirm_archive_mode: false,
            watch_sync_saved: WatchSyncSnapshot::default(),
            cleanup_saved: CleanupScheduleSnapshot::default(),
            cleanup_mode_select,
            cleanup_mode_language,
            schedule_dirty: false,
            saving_settings: None,
            general_error: None,
            last_valid_tray: None,
            schedule_error: None,
            schedule_status_scroll,
            schedule_status_focus,
            credentials,
            qr_signin: None,
            qr_trigger_focus: cx.focus_handle(),
            qr_generation: 0,
            qr_driver: Arc::new(LiveWeiboQrDriver),
            google_signin: None,
            google_trigger_focus: cx.focus_handle(),
            google_generation: 0,
            google_driver: Arc::new(LiveGoogleAuthDriver),
            #[cfg(all(test, windows, feature = "gpui-ui-test", debug_assertions))]
            google_save_gate: None,
            checking: false,
            watch_error: None,
            watch_status_scroll,
            watch_status_focus,
            refreshing: false,
            refresh_again: false,
            save_generation: 0,
            _subscriptions: subscriptions,
        };
        pane.refresh(window, cx);
        pane
    }

    /// Returning to a retained page does not fire the page selection observer.
    pub fn enter_workspace(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.refresh(window, cx);
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.refreshing
            || self.saving_settings.is_some()
            || self.credentials.as_ref().is_some_and(|c| c.saving)
        {
            self.refresh_again = true;
            return;
        }
        self.refreshing = true;
        self.refresh_again = false;
        let save_generation = self.save_generation;
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move { runtime.settings_snapshot_sync() });
        cx.spawn_in(window, async move |view, cx| {
            let (app, doc) = task.await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.refreshing = false;
                // Progress notifications request another read, not a dropped snapshot.
                // A save begun during the read can invalidate that snapshot.
                if this.save_generation == save_generation
                    && this.saving_settings.is_none()
                    && !this.credentials.as_ref().is_some_and(|c| c.saving)
                {
                    this.reconcile_schedule(&app.schedule, app.config_error.is_none(), window, cx);
                    if app.config_error.is_none()
                        || app.config_error.as_deref()
                            == Some(w2g_core::config_profiles::UNSUPPORTED_COLLECTION)
                    {
                        this.bind_library(&doc, window, cx);
                    }
                    this.app = Some(app);
                    this.refresh_dirty(cx);
                    cx.notify();
                }
                if this.refresh_again {
                    this.refresh(window, cx);
                }
            });
        })
        .detach();
    }

    fn reconcile_schedule(
        &mut self,
        dto: &ScheduleDto,
        tray_valid: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.reconcile_general(dto, tray_valid);
        if !self.schedule_dirty {
            self.bind_schedule(dto, window, cx);
            return;
        }

        // Adopt external values only for fields the user has not changed.
        if let Some(previous) = self.app.as_ref().map(|app| &app.schedule) {
            let saved = SettingsFlags::from_dto(previous);
            let next = SettingsFlags::from_dto(dto);
            for toggle in [Toggle::Watch, Toggle::Sync] {
                if self.flags.selected(toggle) == saved.selected(toggle) {
                    self.flags.set(toggle, next.selected(toggle));
                }
            }
            // The latest status can advance without changing an edited field's baseline.
            self.watch_sync_saved.live_watch_enabled = dto.live_watch_enabled;
            self.watch_sync_saved.auto_sync_enabled = dto.auto_sync_enabled;
            let previous_values = timer_values(previous);
            let next_values = timer_values(dto);
            let watch = TimerField::WatchMinutes as usize;
            let minutes = self.timers[watch].read(cx).value();
            if minutes == previous_values[watch] || minutes == next_values[watch] {
                self.watch_sync_saved.live_watch_interval_minutes = dto.live_watch_interval_minutes;
                adopt_timer(&self.timers[watch], &next_values[watch], window, cx);
            }
            let matches_clock = |values: &[String; 5], saved: &ScheduleDto| {
                [TimerField::SyncTimes, TimerField::SyncHours]
                    .iter()
                    .all(|&field| {
                        self.timers[field as usize].read(cx).value() == values[field as usize]
                    })
                    && self.anchor_matches(0, saved.auto_sync_interval_start.as_deref(), cx)
            };
            if matches_clock(&previous_values, previous) || matches_clock(&next_values, dto) {
                self.watch_sync_saved
                    .auto_sync_times
                    .clone_from(&dto.auto_sync_times);
                self.watch_sync_saved.auto_sync_interval_hours = dto.auto_sync_interval_hours;
                self.watch_sync_saved
                    .auto_sync_interval_start
                    .clone_from(&dto.auto_sync_interval_start);
                self.bind_anchor(0, dto.auto_sync_interval_start.as_deref(), window, cx);
                for field in [TimerField::SyncTimes, TimerField::SyncHours] {
                    let i = field as usize;
                    adopt_timer(&self.timers[i], &next_values[i], window, cx);
                }
            }
        }

        // Cleanup confirmation is one atomic draft, protected by its saved snapshot.
        if !self.cleanup_schedule_dirty(cx) {
            self.bind_cleanup(dto);
            self.bind_anchor(1, dto.auto_trash_interval_start.as_deref(), window, cx);
            for (field, value) in [
                (TimerField::CleanupTimes, dto.auto_trash_times.join(", ")),
                (
                    TimerField::CleanupHours,
                    dto.auto_trash_interval_hours.to_string(),
                ),
            ] {
                adopt_timer(&self.timers[field as usize], &value, window, cx);
            }
        }
    }

    pub(super) fn saved_tray(&self) -> Option<bool> {
        self.app
            .as_ref()
            .filter(|app| app.config_error.is_none())
            .map(|app| app.schedule.close_to_tray)
            .or(self.last_valid_tray)
    }

    pub(super) fn saved_general(&self) -> Option<GeneralSettings> {
        Some(GeneralSettings {
            run_at_login: self.app.as_ref()?.schedule.run_at_login,
            close_to_tray: self.saved_tray()?,
        })
    }

    pub(super) fn reconcile_general(&mut self, dto: &ScheduleDto, tray_valid: bool) {
        // Startup may already have changed even if the subsequent config write
        // fails. Its actual flag remains trustworthy; a defaulted tray value
        // from an unreadable config is not a saved preference.
        let previous_tray = self.saved_tray();
        if self
            .app
            .as_ref()
            .is_none_or(|app| self.flags.start_at_login == app.schedule.run_at_login)
        {
            self.flags.start_at_login = dto.run_at_login;
        }
        if tray_valid {
            if previous_tray.is_none_or(|saved| self.flags.close_to_tray == saved) {
                self.flags.close_to_tray = dto.close_to_tray;
            }
            self.last_valid_tray = Some(dto.close_to_tray);
        } else {
            self.last_valid_tray = previous_tray;
        }
    }

    fn bind_cleanup(&mut self, dto: &ScheduleDto) {
        self.cleanup_saved = saved_cleanup(dto);
        self.cleanup_mode_choice = self.cleanup_saved.mode.mode;
        self.confirm_archive_mode = false;
        self.flags.cleanup = dto.auto_trash_enabled;
    }

    pub(super) fn bind_schedule(
        &mut self,
        dto: &ScheduleDto,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.watch_sync_saved = WatchSyncSnapshot::from(dto);
        self.flags.watch = dto.live_watch_enabled;
        self.flags.sync = dto.auto_sync_enabled;
        self.bind_cleanup(dto);
        self.bind_anchor(0, dto.auto_sync_interval_start.as_deref(), window, cx);
        self.bind_anchor(1, dto.auto_trash_interval_start.as_deref(), window, cx);
        let saving = self.saving_settings.is_some();
        for (input, val) in self.timers.iter().zip(timer_values(dto)) {
            adopt_timer(input, &val, window, cx);
            input.update(cx, |input, cx| input.set_disabled(saving, cx));
        }
    }

    pub(super) fn refresh_dirty(&mut self, cx: &App) {
        self.schedule_dirty = self.app.as_ref().is_some_and(|app| {
            self.flags
                .schedule_changed(SettingsFlags::from_dto(&app.schedule))
                || !self.anchor_matches(0, app.schedule.auto_sync_interval_start.as_deref(), cx)
                || self.cleanup_schedule_dirty(cx)
                || self
                    .timers
                    .iter()
                    .zip(timer_values(&app.schedule))
                    .any(|(input, val)| input.read(cx).value() != val)
        });
        if let Some(cred) = self.credentials.as_mut() {
            cred.dirty = cred
                .inputs
                .iter()
                .any(|input| !input.read(cx).value().trim().is_empty());
        }
    }

    pub(super) fn general_dirty(&self) -> bool {
        self.saved_general()
            .is_some_and(|saved| self.flags.general() != saved)
    }

    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.previewing()
            || self.general_dirty()
            || self.schedule_dirty
            || self.library.iter().any(|draft| draft.dirty)
            || self.credentials.as_ref().is_some_and(|c| c.dirty)
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[must_use]
    pub fn daily_picker_for_test(&self, cleanup: bool) -> gpui::Entity<TimeFieldState> {
        self.slot_picker[usize::from(cleanup)].clone()
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[must_use]
    pub fn test_sync_times_input(&self) -> Entity<InputState> {
        self.timers[TimerField::SyncTimes as usize].clone()
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[must_use]
    pub fn test_settings_state(&self) -> Entity<SettingsState> {
        self.settings.clone()
    }

    pub fn revert(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.cancel_style(cx);
        self.revert_schedule(window, cx);
        self.revert_general(cx);
        self.revert_library(None, window, cx);
        if let Some(form) = self.credentials.as_mut()
            && !form.saving
        {
            form.error = None;
            if form.dirty {
                clear_notice(NoticeSource::Credentials, cx);
            }
            for svc in Service::ALL {
                Self::reset_secret(form, svc, window, cx);
            }
        }
        self.refresh_dirty(cx);
        cx.notify();
    }

    pub(super) fn revert_schedule(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.saving_settings == Some(Section::Schedule) {
            return;
        }
        if let Some(dto) = self.app.as_ref().map(|app| app.schedule.clone()) {
            self.bind_schedule(&dto, window, cx);
        }
        self.schedule_error = None;
        if self.schedule_dirty {
            clear_notice(NoticeSource::Schedule, cx);
        }
        self.refresh_dirty(cx);
        cx.notify();
    }

    pub(super) fn revert_general(&mut self, cx: &mut Context<'_, Self>) {
        if self.saving_settings == Some(Section::General) {
            return;
        }
        if let Some(saved) = self.saved_general() {
            if self.general_dirty() {
                clear_notice(NoticeSource::General, cx);
            }
            self.flags.bind_general(saved);
        }
        self.general_error = None;
        cx.notify();
    }

    pub(super) fn schedule_flags_editable(&self) -> bool {
        self.app.is_some() && self.saving_settings.is_none()
    }

    pub(super) fn general_flags_editable(&self) -> bool {
        self.saving_settings.is_none()
            && self
                .app
                .as_ref()
                .is_some_and(|app| app.config_error.is_none())
    }

    pub(super) fn flag_editable(&self, toggle: Toggle) -> bool {
        if toggle.is_general() {
            self.general_flags_editable()
        } else {
            self.schedule_flags_editable()
        }
    }

    pub(super) fn set_schedule_flag(
        &mut self,
        toggle: Toggle,
        checked: bool,
        cx: &mut Context<'_, Self>,
    ) {
        if self.flag_editable(toggle) && self.flags.selected(toggle) != checked {
            self.flags.set(toggle, checked);
            self.refresh_dirty(cx);
            if toggle.is_general() {
                self.general_error = None;
                clear_notice(NoticeSource::General, cx);
            } else {
                self.schedule_error = None;
                clear_notice(NoticeSource::Schedule, cx);
            }
            cx.notify();
        }
    }

    fn set_anchored_mode(
        &mut self,
        index: usize,
        anchored: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.anchored_mode[index] == anchored {
            return;
        }
        self.anchored_mode[index] = anchored;
        let hours = [TimerField::SyncHours, TimerField::CleanupHours][index];
        // NumberInput keeps its numeric mask after unmounting and clamps on
        // blur. Daily's hidden zero-hours sentinel must never clamp to one.
        self.timers[hours as usize].update(cx, |input, cx| {
            input.set_min(anchored.then_some(1.), window, cx);
        });
    }

    fn bind_anchor(
        &mut self,
        index: usize,
        value: Option<&str>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.set_anchored_mode(index, value.is_some(), window, cx);
        self.anchors[index].bind(value, window, cx);
    }

    pub(super) fn anchor_request(
        &self,
        index: usize,
        cx: &App,
    ) -> Result<Option<String>, ScheduleProblem> {
        if !self.anchored_mode[index] {
            return Ok(None);
        }
        self.anchors[index].request(cx).map(Some)
    }

    fn anchor_matches(&self, index: usize, saved: Option<&str>, cx: &App) -> bool {
        self.anchor_request(index, cx)
            .is_ok_and(|value| value.as_deref() == saved)
    }

    pub(super) fn choose_clock(
        &mut self,
        index: usize,
        times: TimerField,
        hours: TimerField,
        interval: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.schedule_flags_editable() {
            return;
        }
        if self.anchored_mode[index] == interval
            && (interval || self.timers[hours as usize].read(cx).value().as_ref() == "0")
        {
            // Reconfirming the selected row must not reset a partially typed draft.
            return;
        }
        self.set_anchored_mode(index, interval, window, cx);
        if interval {
            self.timers[times as usize].update(cx, |input, cx| input.set_value("", window, cx));
            if self.timers[hours as usize]
                .read(cx)
                .value()
                .parse::<u32>()
                .unwrap_or(0)
                == 0
            {
                self.timers[hours as usize]
                    .update(cx, |input, cx| input.set_value("1", window, cx));
            }
            if self.anchors[index].input.read(cx).value().is_empty() {
                let now = local_now().datetime();
                let minute = now.date().at(now.hour(), now.minute(), 0, 0);
                let zone = local_time_zone();
                // Skip gaps and folds rather than initializing an invalid draft.
                let start = (1..=48)
                    .map(|hours| minute + jiff::SignedDuration::from_hours(hours))
                    .find(|date_time| {
                        zone.to_ambiguous_zoned_datetime(*date_time)
                            .unambiguous()
                            .is_ok()
                    });
                self.anchors[index].set(start, window, cx);
            }
        } else {
            self.timers[hours as usize].update(cx, |input, cx| input.set_value("0", window, cx));
            self.anchors[index].set(None, window, cx);
        }
        self.schedule_error = None;
        self.refresh_dirty(cx);
        clear_notice(NoticeSource::Schedule, cx);
        cx.notify();
    }

    pub(super) fn add_daily_slot(
        &mut self,
        index: usize,
        field: TimerField,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.schedule_flags_editable() {
            return;
        }
        let raw = self.timers[field as usize].read(cx).value();
        let mut slots: Vec<String> = raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let slot = self.slot_picker[index]
            .read(cx)
            .time()
            .strftime("%H:%M")
            .to_string();
        if slots.contains(&slot) {
            return;
        }
        slots.push(slot);
        slots.sort();
        self.timers[field as usize].update(cx, |input, cx| {
            input.replace_all(slots.join(", "), window, cx)
        });
        self.schedule_error = None;
        self.refresh_dirty(cx);
        clear_notice(NoticeSource::Schedule, cx);
        cx.notify();
    }
    pub(super) fn cleanup_timing_edits(&self, cx: &App) -> (bool, bool) {
        (
            self.timers[TimerField::CleanupTimes as usize]
                .read(cx)
                .value()
                != self.cleanup_saved.times.join(", "),
            self.timers[TimerField::CleanupHours as usize]
                .read(cx)
                .value()
                != self.cleanup_saved.interval_hours.to_string()
                || !self.anchor_matches(1, self.cleanup_saved.interval_start.as_deref(), cx),
        )
    }

    pub(super) fn cleanup_schedule_dirty(&self, cx: &App) -> bool {
        if self.app.is_none() {
            return false;
        }
        let (times, interval) = self.cleanup_timing_edits(cx);
        self.flags.cleanup != self.cleanup_saved.enabled
            || self.cleanup_mode_edit().is_some()
            || times
            || interval
    }
}
