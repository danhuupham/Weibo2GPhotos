//! GPUI Settings: local connection readiness and editable schedule timers.
use crate::desktop::gpui_ui::locale::{message, tr};
use crate::desktop::gpui_ui::theme::{Tone, card, paint_scope, tone};
use gpui::{
    App, ClickEvent, Context, Div, Entity, IntoElement, Render, Subscription, Window, div,
    prelude::*, px,
};
use gpui_component::{
    ActiveTheme, Disableable, Icon, IconName,
    button::{Button, ButtonVariants},
    scroll::ScrollableElement as _,
    skeleton::Skeleton,
    switch::Switch,
};
use w2g_core::config_profiles::{
    MAX_INTERVAL_HOURS, MAX_WATCH_INTERVAL_MINUTES, MIN_WATCH_INTERVAL_MINUTES,
};

use super::input::{Input, InputChanged};
use super::notices::{NoticeEvent, NoticeLevel, NoticeSource, Notices};
use super::preferences::{Edit, Language, Style, Typeface};
use super::theme::Preference;
use crate::desktop::{
    config_service::validate_schedule_req,
    runtime::DesktopRuntime,
    types::{
        AppStateDto, AuthStatusDto, ConnectionStatus, CredentialSource, CredentialsUpdateReq,
        CredentialsUpdateResp, LiveWatchState, LiveWatchStatusDto, ScheduleDto, ScheduleUpdateReq,
        ScheduledCleanup,
    },
};
use w2g_core::text::vietnamese_fold;

const READ_ONLY: &str = "Credentials are read-only on Linux. Mount owner-only credential files in a private directory, set W2G_CREDENTIALS_DIR or CREDENTIALS_DIRECTORY, and restart Studio.";
const ARCHIVE_WARNING: &str = "Archive to Trash covers all tracked uploads in Archive, including photos you archived manually. Search album exclusions don't limit it.";

#[derive(Clone, Copy)]
enum TimerField {
    WatchMinutes = 0,
    SyncTimes,
    SyncHours,
    CleanupTimes,
    CleanupHours,
}

impl TimerField {
    const ALL: [Self; 5] = [
        Self::WatchMinutes,
        Self::SyncTimes,
        Self::SyncHours,
        Self::CleanupTimes,
        Self::CleanupHours,
    ];

    fn placeholder(self) -> &'static str {
        match self {
            Self::WatchMinutes => "Minutes",
            Self::SyncTimes => "08:30, 21:00",
            Self::CleanupTimes => "03:00",
            Self::SyncHours | Self::CleanupHours => "0 to leave unset",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::WatchMinutes => "Live Feed Watch interval in minutes",
            Self::SyncTimes => "Daily sync times",
            Self::CleanupTimes => "Daily cleanup times",
            Self::SyncHours => "Sync interval in hours",
            Self::CleanupHours => "Cleanup interval in hours",
        }
    }

    const fn input_width(self) -> f32 {
        match self {
            Self::SyncTimes | Self::CleanupTimes => 226.,
            Self::WatchMinutes | Self::SyncHours | Self::CleanupHours => 108.,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Toggle {
    Watch,
    Sync,
    Cleanup,
    StartAtLogin,
    CloseToTray,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct ScheduleFlags {
    watch: bool,
    sync: bool,
    cleanup: bool,
    start_at_login: bool,
    close_to_tray: bool,
}

impl ScheduleFlags {
    fn from_dto(dto: &ScheduleDto) -> Self {
        Self {
            watch: dto.live_watch_enabled,
            sync: dto.auto_sync_enabled,
            cleanup: dto.auto_trash_enabled,
            start_at_login: dto.run_at_login,
            close_to_tray: dto.close_to_tray,
        }
    }

    fn selected(self, toggle: Toggle) -> bool {
        match toggle {
            Toggle::Watch => self.watch,
            Toggle::Sync => self.sync,
            Toggle::Cleanup => self.cleanup,
            Toggle::StartAtLogin => self.start_at_login,
            Toggle::CloseToTray => self.close_to_tray,
        }
    }

    fn set(&mut self, toggle: Toggle, checked: bool) {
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

fn timer_values(dto: &ScheduleDto) -> [String; 5] {
    [
        dto.live_watch_interval_minutes.to_string(),
        dto.auto_sync_times.join(", "),
        dto.auto_sync_interval_hours.to_string(),
        dto.auto_trash_times.join(", "),
        dto.auto_trash_interval_hours.to_string(),
    ]
}

fn timer_req(
    flags: ScheduleFlags,
    text: [impl AsRef<str>; 5],
) -> Result<ScheduleUpdateReq, String> {
    let [
        watch_minutes,
        sync_times,
        sync_hours,
        cleanup_times,
        cleanup_hours,
    ] = text;
    let number = |value: &str, name: &str| {
        value
            .trim()
            .parse::<u32>()
            .map_err(|_parse_error| format!("{name} must be a whole number."))
    };
    let times = |value: &str| {
        value
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let raw = ScheduleUpdateReq {
        auto_sync_enabled: flags.sync,
        auto_sync_times: times(sync_times.as_ref()),
        auto_sync_interval_hours: number(sync_hours.as_ref(), "Sync interval")?,
        auto_trash_enabled: flags.cleanup,
        auto_trash_times: times(cleanup_times.as_ref()),
        auto_trash_interval_hours: number(cleanup_hours.as_ref(), "Cleanup interval")?,
        live_watch_enabled: flags.watch,
        live_watch_interval_minutes: number(watch_minutes.as_ref(), "Watch interval")?,
        run_at_login: flags.start_at_login,
        close_to_tray: flags.close_to_tray,
    };
    validate_schedule_req(&raw).map(|(_, normalized)| normalized)
}

#[derive(Clone, Copy)]
enum Service {
    Weibo,
    GooglePhotos,
}

impl Service {
    const ALL: [Self; 2] = [Self::Weibo, Self::GooglePhotos];

    fn name(self) -> &'static str {
        match self {
            Self::Weibo => "Weibo",
            Self::GooglePhotos => "Google Photos",
        }
    }

    fn placeholder(self) -> &'static str {
        match self {
            Self::Weibo => "Paste a Cookie header or SUB token",
            Self::GooglePhotos => "Paste GP_AUTH_DATA",
        }
    }

    fn save_label(self) -> &'static str {
        match self {
            Self::Weibo => tr("Save Cookie"),
            Self::GooglePhotos => tr("Save Token"),
        }
    }

    fn note(self) -> &'static str {
        match self {
            Self::Weibo => {
                tr("A personal cookie is required for Live Feed Watch and weibo-follow.")
            }
            Self::GooglePhotos => tr(
                "Required for uploads and maintenance. Only supported authentication fields are retained.",
            ),
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Weibo => 0,
            Self::GooglePhotos => 1,
        }
    }

    fn state(self, auth: Option<&AuthStatusDto>) -> ConnectionView<'_> {
        let Some(auth) = auth else {
            return ConnectionView {
                status: ConnectionStatus::Checking,
                source: CredentialSource::Unset,
                detail: tr("Checking local settings…"),
                has_keyring_entry: false,
            };
        };
        match self {
            Self::Weibo => ConnectionView {
                status: auth.weibo_status,
                source: auth.weibo_source,
                detail: &auth.weibo_detail,
                has_keyring_entry: auth.weibo_keyring_configured,
            },
            Self::GooglePhotos => ConnectionView {
                status: auth.gp_auth_status,
                source: auth.gp_auth_source,
                detail: &auth.gp_auth_detail,
                has_keyring_entry: auth.gp_auth_keyring_configured,
            },
        }
    }
}

struct ConnectionView<'a> {
    status: ConnectionStatus,
    source: CredentialSource,
    detail: &'a str,
    has_keyring_entry: bool,
}

#[derive(Clone, Copy)]
enum CredentialEdit {
    Save(Service),
    Clear(Service),
    SaveAll,
}

fn credential_req(
    writable: bool,
    edit: CredentialEdit,
    auth: Option<&AuthStatusDto>,
    drafts: [&str; 2],
) -> Option<CredentialsUpdateReq> {
    if !writable {
        return None;
    }
    let draft = |service: Service| {
        let text = drafts[service.index()];
        (!text.trim().is_empty()).then(|| text.to_owned())
    };
    let update = |service, value| match service {
        Service::Weibo => CredentialsUpdateReq {
            weibo_cookie: value,
            gp_auth_data: None,
        },
        Service::GooglePhotos => CredentialsUpdateReq {
            weibo_cookie: None,
            gp_auth_data: value,
        },
    };
    match edit {
        CredentialEdit::Save(service) => Some(update(service, Some(draft(service)?))),
        CredentialEdit::Clear(service) => service
            .state(auth)
            .has_keyring_entry
            .then(|| update(service, Some(String::new()))),
        CredentialEdit::SaveAll => {
            let weibo_cookie = draft(Service::Weibo);
            let gp_auth_data = draft(Service::GooglePhotos);
            (weibo_cookie.is_some() || gp_auth_data.is_some()).then_some(CredentialsUpdateReq {
                gp_auth_data,
                weibo_cookie,
            })
        }
    }
}

struct CredentialsForm {
    inputs: [Entity<Input>; 2],
    revealed: [bool; 2],
    dirty: bool,
    saving: bool,
    error: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
struct CleanupView {
    mode: Option<&'static str>,
    state: String,
    warning: bool,
    unsaved: bool,
}

fn cleanup_label(mode: ScheduledCleanup) -> &'static str {
    match mode {
        ScheduledCleanup::SearchAndTrash => tr("Search & Trash"),
        ScheduledCleanup::ArchiveToTrash => tr("Archive to Trash"),
        ScheduledCleanup::Both => tr("Search & Trash + Archive to Trash"),
    }
}

fn cleanup_view(app: Option<&AppStateDto>, unsaved: bool) -> CleanupView {
    let Some(app) = app else {
        return CleanupView {
            mode: None,
            state: tr("Checking saved cleanup scope…").to_owned(),
            warning: false,
            unsaved,
        };
    };
    let Some(scope) = app.schedule.cleanup_scope else {
        return CleanupView {
            mode: None,
            state: if app.config_error.is_some() {
                tr("Cleanup blocked: fix the errors in config.toml.")
            } else {
                tr("Saved cleanup scope is unavailable.")
            }
            .to_owned(),
            warning: false,
            unsaved,
        };
    };
    let state = if !app.schedule.auto_trash_enabled {
        tr("Saved schedule: Off").to_owned()
    } else if !app.db_exists {
        tr("Cleanup blocked: no local library database.").to_owned()
    } else {
        match scope.allowed_mode {
            Some(allowed) if allowed != scope.configured_mode => format!(
                "Effective scope: {} only. No Search & Trash source has an allowed album scope.",
                cleanup_label(allowed)
            ),
            Some(allowed) if allowed.includes_search() =>
                tr("Search & Trash uses the sources and album scopes in config.toml.").to_owned(),
            Some(_) => tr("Saved schedule: On").to_owned(),
            None => tr("Cleanup blocked: configure a keyword or collection with an allowed album scope in config.toml.").to_owned(),
        }
    };
    CleanupView {
        mode: Some(cleanup_label(scope.configured_mode)),
        state,
        warning: scope.configured_mode.includes_archive(),
        unsaved,
    }
}

fn watch_can_check(status: Option<&LiveWatchStatusDto>) -> bool {
    status.is_some_and(|s| s.enabled && s.state != LiveWatchState::Polling)
}

/// All data access uses the current typed runtime API on a background task.
pub(crate) struct SettingsPane {
    search: Entity<Input>,
    section: Section,
    original: Option<Style>,
    appearance_error: Option<&'static str>,
    runtime: DesktopRuntime,
    app: Option<AppStateDto>,
    timers: [Entity<Input>; 5],
    flags: ScheduleFlags,
    schedule_dirty: bool,
    saving_schedule: bool,
    schedule_error: Option<String>,
    credentials: Option<CredentialsForm>,
    checking: bool,
    watch_error: Option<String>,
    notices: Option<Entity<Notices>>,
    refreshing: bool,
    refresh_again: bool,
    save_generation: u64,
    _subscriptions: Vec<Subscription>,
}

impl gpui::EventEmitter<NoticeEvent> for SettingsPane {}

impl SettingsPane {
    pub(crate) fn new(runtime: DesktopRuntime, _: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let timers = TimerField::ALL.map(|field| {
            cx.new(|cx| {
                let mut input =
                    Input::new("", field.placeholder(), false, cx).with_label(field.name());
                input.set_disabled(true, cx);
                input
            })
        });
        let mut subscriptions = timers
            .iter()
            .map(|input| {
                cx.subscribe(input, |this, _, _: &InputChanged, cx| {
                    this.refresh_dirty(cx);
                    this.schedule_error = None;
                    clear_notice(NoticeSource::Schedule, cx);
                    cx.notify();
                })
            })
            .collect::<Vec<_>>();
        let search = cx.new(|cx| Input::new("", "Search settings", false, cx));
        subscriptions.push(cx.subscribe(&search, |_, _, _: &InputChanged, cx| cx.notify()));
        let credentials = (cfg!(windows) && !runtime.is_demo()).then(|| {
            let inputs =
                Service::ALL.map(|svc| cx.new(|cx| Input::new("", svc.placeholder(), true, cx)));
            subscriptions.extend(inputs.iter().map(|input| {
                cx.subscribe(input, |this, _, _: &InputChanged, cx| {
                    this.refresh_dirty(cx);
                    if let Some(cred) = this.credentials.as_mut() {
                        cred.error = None;
                        clear_notice(NoticeSource::Credentials, cx);
                    }
                    cx.notify();
                })
            }));
            CredentialsForm {
                inputs,
                revealed: [false; 2],
                dirty: false,
                saving: false,
                error: None,
            }
        });
        let mut pane = Self {
            search,
            section: Section::Connections,
            original: None,
            appearance_error: None,
            runtime,
            app: None,
            timers,
            flags: ScheduleFlags::default(),
            schedule_dirty: false,
            saving_schedule: false,
            schedule_error: None,
            credentials,
            checking: false,
            watch_error: None,
            notices: None,
            refreshing: false,
            refresh_again: false,
            save_generation: 0,
            _subscriptions: subscriptions,
        };
        pane.refresh(cx);
        pane
    }

    pub(super) fn with_notices(mut self, notices: Entity<Notices>) -> Self {
        self.notices = Some(notices);
        self
    }

    pub(crate) fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        if self.refreshing
            || self.saving_schedule
            || self.credentials.as_ref().is_some_and(|c| c.saving)
        {
            self.refresh_again = true;
            return;
        }
        self.refreshing = true;
        self.refresh_again = false;
        let save_generation = self.save_generation;
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move { runtime.app_state_sync() });
        cx.spawn(async move |view, cx| {
            let app = task.await;
            let _ = view.update(cx, |this, cx| {
                this.refreshing = false;
                // Progress notifications request another read, not a dropped snapshot.
                // A save begun during the read can invalidate that snapshot.
                if this.save_generation == save_generation
                    && !this.saving_schedule
                    && !this.credentials.as_ref().is_some_and(|c| c.saving)
                {
                    if !this.schedule_dirty {
                        this.bind_schedule(&app.schedule, cx);
                    }
                    this.app = Some(app);
                    this.refresh_dirty(cx);
                    cx.notify();
                }
                if this.refresh_again {
                    this.refresh(cx);
                }
            });
        })
        .detach();
    }

    fn bind_schedule(&mut self, dto: &ScheduleDto, cx: &mut Context<'_, Self>) {
        self.flags = ScheduleFlags::from_dto(dto);
        for (input, val) in self.timers.iter().zip(timer_values(dto)) {
            input.update(cx, |input, cx| {
                input.set_text(&val, cx);
                input.set_disabled(false, cx);
            });
        }
    }

    fn refresh_dirty(&mut self, cx: &App) {
        self.schedule_dirty = self.app.as_ref().is_some_and(|app| {
            self.flags != ScheduleFlags::from_dto(&app.schedule)
                || self
                    .timers
                    .iter()
                    .zip(timer_values(&app.schedule))
                    .any(|(input, val)| input.read(cx).text() != val)
        });
        if let Some(cred) = self.credentials.as_mut() {
            cred.dirty = cred
                .inputs
                .iter()
                .any(|input| !input.read(cx).text().trim().is_empty());
        }
    }

    pub(crate) fn is_dirty(&self) -> bool {
        self.previewing()
            || self.schedule_dirty
            || self.credentials.as_ref().is_some_and(|c| c.dirty)
    }

    pub(crate) fn revert(&mut self, cx: &mut Context<'_, Self>) {
        self.cancel_style(cx);
        self.revert_schedule(cx);
        if let Some(form) = self.credentials.as_mut()
            && !form.saving
        {
            form.error = None;
            if form.dirty {
                clear_notice(NoticeSource::Credentials, cx);
            }
            for svc in Service::ALL {
                Self::reset_secret(form, svc, cx);
            }
        }
        self.refresh_dirty(cx);
        cx.notify();
    }

    fn revert_schedule(&mut self, cx: &mut Context<'_, Self>) {
        if self.saving_schedule {
            return;
        }
        if let Some(dto) = self.app.as_ref().map(|app| app.schedule.clone()) {
            self.bind_schedule(&dto, cx);
        }
        self.schedule_error = None;
        if self.schedule_dirty {
            clear_notice(NoticeSource::Schedule, cx);
        }
        self.refresh_dirty(cx);
        cx.notify();
    }

    pub(crate) fn save(&mut self, cx: &mut Context<'_, Self>) {
        self.apply_style(cx);
        self.save_schedule(cx);
        self.update_credentials(CredentialEdit::SaveAll, cx);
    }

    fn reset_secret(form: &mut CredentialsForm, service: Service, cx: &mut Context<'_, Self>) {
        let i = service.index();
        form.revealed[i] = false;
        form.inputs[i].update(cx, |input, cx| {
            input.set_text("", cx);
            input.set_revealed(false, cx);
        });
    }

    fn toggle_secret(&mut self, service: Service, cx: &mut Context<'_, Self>) {
        if let Some(form) = self.credentials.as_mut()
            && !form.saving
        {
            let i = service.index();
            form.revealed[i] = !form.revealed[i];
            form.inputs[i].update(cx, |input, cx| input.set_revealed(form.revealed[i], cx));
            cx.notify();
        }
    }

    fn save_schedule(&mut self, cx: &mut Context<'_, Self>) {
        if !self.schedule_dirty || self.saving_schedule {
            return;
        }
        clear_notice(NoticeSource::Schedule, cx);
        let req = match timer_req(
            self.flags,
            self.timers.each_ref().map(|input| input.read(cx).text()),
        ) {
            Ok(req) => req,
            Err(err) => {
                self.schedule_error = Some(err);
                cx.notify();
                return;
            }
        };
        self.saving_schedule = true;
        self.save_generation = self.save_generation.wrapping_add(1);
        self.schedule_error = None;
        for input in &self.timers {
            input.update(cx, |input, cx| input.set_disabled(true, cx));
        }
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move { runtime.update_schedule_sync(&req) });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |this, cx| {
                this.saving_schedule = false;
                for input in &this.timers {
                    input.update(cx, |input, cx| input.set_disabled(false, cx));
                }
                match result {
                    Ok(dto) => {
                        this.bind_schedule(&dto, cx);
                        if let Some(app) = this.app.as_mut() {
                            app.schedule = dto;
                        }
                        show_notice(NoticeSource::Schedule, "Schedule saved.", cx);
                    }
                    Err(err) => this.schedule_error = Some(err.message),
                }
                this.refresh_dirty(cx);
                this.refresh(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn update_credentials(&mut self, edit: CredentialEdit, cx: &mut Context<'_, Self>) {
        let Some(form) = self.credentials.as_mut().filter(|c| !c.saving) else {
            return;
        };
        let drafts = form.inputs.each_ref().map(|input| input.read(cx).text());
        let Some(req) = credential_req(
            cfg!(windows),
            edit,
            self.app.as_ref().map(|a| &a.auth),
            drafts,
        ) else {
            return;
        };
        // For a destructive Clear this point is reached only after the prompt confirms.
        clear_notice(NoticeSource::Credentials, cx);
        form.saving = true;
        self.save_generation = self.save_generation.wrapping_add(1);
        form.error = None;
        for input in &form.inputs {
            input.update(cx, |input, cx| input.set_disabled(true, cx));
        }
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move { runtime.update_credentials_sync(&req) });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |this, cx| this.credentials_saved(edit, result, cx));
        })
        .detach();
        cx.notify();
    }

    fn confirm_clear(&self, service: Service, window: &mut Window, cx: &mut Context<'_, Self>) {
        let question = message(
            "Clear the saved {} credential on this computer?",
            &[&service.name()],
        );
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            &question,
            Some(tr(
                "Only the local credential is removed. Reverting a draft cannot restore it.",
            )),
            &[
                gpui::PromptButton::cancel(tr("Cancel")),
                gpui::PromptButton::new(tr("Clear credential")),
            ],
            cx,
        );
        let generation = self.save_generation;
        cx.spawn(async move |this, cx| {
            if matches!(answer.await, Ok(1)) {
                let _ = this.update(cx, |pane, cx| {
                    if generation == pane.save_generation {
                        pane.update_credentials(CredentialEdit::Clear(service), cx);
                    }
                });
            }
        })
        .detach();
    }

    fn credentials_saved(
        &mut self,
        edit: CredentialEdit,
        result: Result<CredentialsUpdateResp, crate::desktop::types::BackendError>,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(form) = self.credentials.as_mut() else {
            return;
        };
        form.saving = false;
        for input in &form.inputs {
            input.update(cx, |input, cx| input.set_disabled(false, cx));
        }
        match result {
            Ok(resp) => {
                if resp.updated_weibo_cookie {
                    Self::reset_secret(form, Service::Weibo, cx);
                }
                if resp.updated_gp_auth {
                    Self::reset_secret(form, Service::GooglePhotos, cx);
                }
                if let Some(app) = self.app.as_mut() {
                    app.auth = resp.auth;
                }
                if resp.updated_weibo_cookie || resp.updated_gp_auth {
                    show_credential_success(edit, cx);
                }
            }
            Err(err) => form.error = Some(err.message),
        }
        self.refresh_dirty(cx);
        self.refresh(cx);
        cx.notify();
    }

    fn check_watch(&mut self, cx: &mut Context<'_, Self>) {
        if self.checking || !watch_can_check(self.app.as_ref().map(|a| &a.live_watch)) {
            return;
        }
        self.checking = true;
        self.watch_error = None;
        clear_notice(NoticeSource::Watch, cx);
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move { runtime.trigger_watch_check_sync() });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |this, cx| {
                this.checking = false;
                match result {
                    Ok(_) => {
                        show_notice(NoticeSource::Watch, "Live Feed Watch check requested.", cx);
                    }
                    Err(err) => this.watch_error = Some(err.message),
                }
                this.refresh(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn open_connections(&mut self, cx: &mut Context<'_, Self>) {
        self.section = Section::Connections;
        self.search.update(cx, |input, cx| input.set_text("", cx));
        cx.notify();
    }

    fn connections(&self, cx: &mut Context<'_, Self>) -> Div {
        let auth = self.app.as_ref().map(|app| &app.auth);
        let backend = auth
            .map(|a| a.keyring_backend.as_str())
            .filter(|b| !b.is_empty())
            .unwrap_or(if cfg!(windows) {
                tr("OS keyring")
            } else {
                tr("Mounted credentials")
            });
        let subtitle = if self.runtime.is_demo() {
            tr("Offline demo. Credentials and online actions are disabled.").to_owned()
        } else {
            message("{} · Credential readiness checked locally", &[&backend])
        };
        let mut content = section_card(IconName::Network, tr("Connections"), &subtitle);
        if self.credentials.is_none() && !self.runtime.is_demo() {
            content = content.child(note(tr(READ_ONLY)));
        }
        for service in Service::ALL {
            let status = service.state(auth);
            let mut section = block()
                .child(
                    row()
                        .justify_between()
                        .flex_wrap()
                        .child(title(service.name()))
                        .when(auth.is_some(), |row| {
                            row.child(
                                note(format!(
                                    "{}{}",
                                    tr(status.status.label()),
                                    if status.source == CredentialSource::Unset {
                                        String::new()
                                    } else {
                                        format!(" · {}", tr(status.source.label()))
                                    }
                                ))
                                .when(status.status == ConnectionStatus::Configured, |label| {
                                    label.text_color(tone(Tone::Success))
                                }),
                            )
                        }),
                )
                .when_else(
                    auth.is_some(),
                    |section| {
                        section.child(note(gpui::text!(
                            id = ("settings-connection-detail", service.index()),
                            tr(status.detail).to_owned()
                        )))
                    },
                    |section| {
                        let (id, announcement) = match service {
                            Service::Weibo => ("settings-weibo-pending", Some(status.detail)),
                            Service::GooglePhotos => ("settings-google-pending", None),
                        };
                        section.child(pending_line(id, 160., announcement, cx))
                    },
                );
            if let Some(form) = self.credentials.as_ref() {
                let i = service.index();
                section = section
                    .child(form.inputs[i].clone())
                    .child(note(service.note()))
                    .child(
                        row()
                            .flex_wrap()
                            .child(button(
                                ("credential-reveal", i),
                                if form.revealed[i] {
                                    tr("Hide")
                                } else {
                                    tr("Show")
                                },
                                !form.saving,
                                cx.listener(move |this, _, _, cx| this.toggle_secret(service, cx)),
                            ))
                            .child(button(
                                ("credential-save", i),
                                service.save_label(),
                                !form.saving && !form.inputs[i].read(cx).text().trim().is_empty(),
                                cx.listener(move |this, _, _, cx| {
                                    this.update_credentials(CredentialEdit::Save(service), cx);
                                }),
                            ))
                            .child(div().flex_1())
                            .child(
                                button(
                                    ("credential-clear", i),
                                    match service {
                                        Service::Weibo => tr("Clear Weibo cookie…"),
                                        Service::GooglePhotos => tr("Clear Google Photos token…"),
                                    },
                                    !form.saving && status.has_keyring_entry,
                                    cx.listener(move |this, _, window, cx| {
                                        this.confirm_clear(service, window, cx);
                                    }),
                                )
                                .debug_selector(move || format!("clear-credential-{i}"))
                                .ghost()
                                .when(status.has_keyring_entry && !form.saving, |button| {
                                    button.text_color(tone(Tone::Danger))
                                }),
                            ),
                    );
            }
            content = content.child(section);
        }
        if let Some(form) = self.credentials.as_ref() {
            if form.saving {
                content = content.child(note(tr("Saving credentials…")));
            }
            if let Some(error) = &form.error {
                content = content.child(warning(error.clone()));
            }
        }
        content
    }

    fn timer_input(&self, label: impl IntoElement, field: TimerField) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .max_w_full()
            .child(note(label))
            .child(
                div()
                    .debug_selector(move || format!("timer-{}", field as usize))
                    .w(px(field.input_width()))
                    .max_w_full()
                    .child(self.timers[field as usize].clone()),
            )
    }

    fn schedule_flags_editable(&self) -> bool {
        self.app.is_some() && !self.saving_schedule
    }

    fn set_schedule_flag(&mut self, toggle: Toggle, checked: bool, cx: &mut Context<'_, Self>) {
        if self.schedule_flags_editable() && self.flags.selected(toggle) != checked {
            self.flags.set(toggle, checked);
            self.refresh_dirty(cx);
            self.schedule_error = None;
            clear_notice(NoticeSource::Schedule, cx);
            cx.notify();
        }
    }

    fn toggle_control(
        &self,
        id: &'static str,
        label: &'static str,
        toggle: Toggle,
        cx: &mut Context<'_, Self>,
    ) -> Switch {
        let checked = self.flags.selected(toggle);
        let caption = self.app.as_ref().map_or_else(
            || label.to_owned(),
            |app| {
                let state = if checked { tr("On") } else { tr("Off") };
                let suffix = if checked == ScheduleFlags::from_dto(&app.schedule).selected(toggle) {
                    ""
                } else {
                    tr(" (draft)")
                };
                format!("{label} · {state}{suffix}")
            },
        );
        Switch::new(id)
            .label(caption)
            .accessibility_label(label)
            .checked(checked)
            .disabled(!self.schedule_flags_editable())
            .on_change(cx.listener(move |this, checked, _, cx| {
                this.set_schedule_flag(toggle, *checked, cx);
            }))
    }

    fn watch_card(&self, cx: &mut Context<'_, Self>) -> Div {
        let watch = self.app.as_ref().map(|a| &a.live_watch);
        let mut watch_card = block()
            .child(
                row()
                    .flex_wrap()
                    .justify_between()
                    .child(self.toggle_control(
                        "watch-toggle",
                        tr("Live Feed Watch"),
                        Toggle::Watch,
                        cx,
                    ))
                    .when_some(watch, |row, status| {
                        row.when(
                            status.state != LiveWatchState::Disabled || self.flags.watch,
                            |row| row.child(note(tr(status.state.display_label()))),
                        )
                    }),
            )
            .child(
                row()
                    .flex_wrap()
                    .items_end()
                    .gap_3()
                    .child(self.timer_input(
                        message(
                            "Poll minutes ({}–{})",
                            &[&MIN_WATCH_INTERVAL_MINUTES, &MAX_WATCH_INTERVAL_MINUTES],
                        ),
                        TimerField::WatchMinutes,
                    ))
                    .child(button(
                        "watch-check",
                        if self.checking {
                            tr("Checking…")
                        } else {
                            tr("Check Now")
                        },
                        !self.checking && watch_can_check(watch),
                        cx.listener(|this, _, _, cx| this.check_watch(cx)),
                    )),
            );
        if let Some(watch) = watch {
            if let Some(err) = &watch.last_error {
                watch_card = watch_card.child(warning(err.clone()));
            } else if watch.enabled {
                watch_card = watch_card.child(note(message(
                    "Last {} · Next {} · {} new posts this session",
                    &[
                        &display_stamp(watch.last_check_at.as_deref().unwrap_or("pending")),
                        &display_stamp(watch.next_check_at.as_deref().unwrap_or("—")),
                        &watch.total_new_posts,
                    ],
                )));
            }
        }
        if let Some(error) = &self.watch_error {
            watch_card = watch_card.child(warning(error.clone()));
        }
        watch_card
    }

    fn schedule_rule(&self, cleanup: bool, cx: &mut Context<'_, Self>) -> Div {
        let (id, label, toggle, times, interval) = if cleanup {
            (
                "cleanup-toggle",
                tr("Scheduled Cleanup"),
                Toggle::Cleanup,
                TimerField::CleanupTimes,
                TimerField::CleanupHours,
            )
        } else {
            (
                "sync-toggle",
                tr("Scheduled Sync"),
                Toggle::Sync,
                TimerField::SyncTimes,
                TimerField::SyncHours,
            )
        };
        let saved = self.app.as_ref().map(|a| &a.schedule);
        let next = saved.and_then(|schedule| {
            if cleanup {
                schedule.next_trash_at.as_deref()
            } else {
                schedule.next_sync_at.as_deref()
            }
        });
        let mut rule = block()
            .child(
                row()
                    .flex_wrap()
                    .justify_between()
                    .child(self.toggle_control(id, label, toggle, cx))
                    .children(next.map(|s| note(message("Next {}", &[&display_stamp(s)])))),
            )
            .child(
                row()
                    .flex_wrap()
                    .items_end()
                    .gap_3()
                    .child(self.timer_input(tr("Times (HH:MM)"), times))
                    .child(self.timer_input(
                        message("Interval hours (0–{})", &[&MAX_INTERVAL_HOURS]),
                        interval,
                    )),
            );
        if cleanup {
            let unsaved = saved.is_some_and(|dto| {
                self.flags.cleanup != dto.auto_trash_enabled
                    || self.timers[times as usize].read(cx).text()
                        != dto.auto_trash_times.join(", ")
                    || self.timers[interval as usize].read(cx).text()
                        != dto.auto_trash_interval_hours.to_string()
            });
            let view = cleanup_view(self.app.as_ref(), unsaved);
            if view.unsaved {
                rule = rule.child(warning(tr(
                    "Unsaved cleanup changes. Select Save Schedule to apply.",
                )));
            }
            if let Some(mode) = view.mode {
                rule = rule.child(note(message("Saved mode: {} (config.toml)", &[&mode])));
            }
            rule = if saved.is_some() {
                rule.child(note(gpui::text!(view.state)))
            } else {
                rule.child(pending_line(
                    "settings-cleanup-scope-pending",
                    180.,
                    Some(&view.state),
                    cx,
                ))
            };
            if view.warning {
                rule = rule.child(warning(tr(ARCHIVE_WARNING)));
            }
        }
        rule
    }

    fn schedule(&self, cx: &mut Context<'_, Self>) -> Div {
        let mut result = section_card(
            IconName::Calendar,
            tr("Schedule"),
            tr("Choose when Studio checks your feed, syncs photos and runs cleanup."),
        )
        .child(self.watch_card(cx))
        .child(self.schedule_rule(false, cx))
        .child(self.schedule_rule(true, cx));
        if cfg!(windows) {
            result = result.child(
                block()
                    .items_start()
                    .child(title(tr("Startup and window")))
                    .child(self.toggle_control(
                        "at-login",
                        tr("Start in the tray when I sign in to Windows"),
                        Toggle::StartAtLogin,
                        cx,
                    ))
                    .child(self.toggle_control(
                        "close-to-tray",
                        tr("Keep Studio in the tray when I close the window"),
                        Toggle::CloseToTray,
                        cx,
                    )),
            );
        } else {
            result = result.child(
                block().child(title(tr("Startup and window"))).child(note(
                    tr("Recurring jobs run while Studio is open. Linux Studio has no tray or login launcher and quits when you close the window."),
                )),
            );
        }
        if let Some(error) = &self.schedule_error {
            result = result.child(warning(error.clone()));
        }
        result.child(
            row()
                .flex_wrap()
                .border_t_1()
                .border_color(tone(Tone::Border))
                .pt_3()
                .child(
                    button(
                        "schedule-save",
                        if self.saving_schedule {
                            tr("Saving…")
                        } else {
                            tr("Save Schedule")
                        },
                        self.schedule_dirty && !self.saving_schedule,
                        cx.listener(|this, _, _, cx| this.save_schedule(cx)),
                    )
                    .primary(),
                )
                .child(button(
                    "schedule-revert",
                    tr("Revert Draft"),
                    self.schedule_dirty && !self.saving_schedule,
                    cx.listener(|this, _, _, cx| this.revert_schedule(cx)),
                ))
                .when(self.schedule_dirty, |row| {
                    row.child(note(tr("Unsaved preferences")))
                }),
        )
    }

    fn local_paths(&self, cx: &App) -> Div {
        let mut card = section_card(
            IconName::HardDrive,
            tr("Local files"),
            tr("Studio stores its settings and photo history on this computer."),
        );
        for (label, id, path, status) in [
            (
                tr("Configuration file"),
                "settings-config-path-pending",
                self.app.as_ref().map(|app| app.config_path.as_str()),
                Some(tr("Checking Studio status…")),
            ),
            (
                tr("Local database"),
                "settings-db-path-pending",
                self.app.as_ref().map(|app| app.db_path.as_str()),
                None,
            ),
        ] {
            let row = block().child(title(label));
            card = card.child(if let Some(path) = path {
                row.child(
                    note(gpui::text!(id = id, path.to_owned()))
                        .min_w_0()
                        .whitespace_normal(),
                )
            } else {
                row.child(pending_line(id, 180., status, cx))
            });
        }
        card
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Section {
    Connections,
    Appearance,
    Schedule,
    Advanced,
}

impl Section {
    const ALL: [Self; 4] = [
        Self::Connections,
        Self::Appearance,
        Self::Schedule,
        Self::Advanced,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Connections => tr("Connections"),
            Self::Appearance => tr("Appearance & language"),
            Self::Schedule => tr("Sync & schedules"),
            Self::Advanced => tr("Advanced"),
        }
    }

    fn matches(self, query: &str) -> bool {
        let terms = match self {
            Self::Connections => {
                "Connections Weibo Google Photos account cookie keyring credential login authentication token \
                 Kết nối tài khoản đăng nhập kho khóa hệ điều hành mã"
            }
            Self::Appearance => {
                "Appearance & language font text size theme accent high contrast density accessibility compact cards \
                 reduce motion light dark system English Vietnamese copy JSON preview clipboard reset defaults \
                 Giao diện và ngôn ngữ phông chữ cỡ chữ màu nhấn tương phản cao thu gọn thẻ giảm chuyển động \
                 sáng tối hệ thống tiếng Việt sao chép xem thử bộ nhớ tạm đặt lại mặc định"
            }
            Self::Schedule => {
                "Sync & schedules scheduled cleanup archive trash interval hours times live feed watch minutes \
                 startup and window tray sign in save schedule Đồng bộ và lịch chạy dọn dẹp định kỳ hẹn giờ \
                 khởi động cửa sổ khay theo dõi bảng tin phút lưu lịch"
            }
            Self::Advanced => {
                "Advanced storage local files paths database configuration SQLite diagnostics \
                 Nâng cao tệp cấu hình lưu trữ cơ sở dữ liệu trên máy"
            }
        };
        let haystack = vietnamese_fold(terms);
        query.split_whitespace().all(|word| haystack.contains(word))
    }
}

impl gpui::EventEmitter<Edit> for SettingsPane {}

impl SettingsPane {
    pub(super) fn previewing(&self) -> bool {
        self.original.is_some()
    }

    fn preview(&mut self, style: Style, cx: &mut Context<'_, Self>) {
        let original = self.original.unwrap_or_else(|| Style::current(cx));
        self.original = (style != original).then_some(original);
        self.appearance_error = None;
        clear_notice(NoticeSource::Appearance, cx);
        cx.emit(Edit::Preview(style));
        cx.notify();
    }

    fn apply_style(&mut self, cx: &mut Context<'_, Self>) {
        if self.original.take().is_some() {
            cx.emit(Edit::Apply);
            self.appearance_error = None;
            clear_notice(NoticeSource::Appearance, cx);
            cx.notify();
        }
    }

    fn cancel_style(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(style) = self.original.take() {
            cx.emit(Edit::Preview(style));
            clear_notice(NoticeSource::Appearance, cx);
        }
        self.appearance_error = None;
        cx.notify();
    }

    fn copy_style(&mut self, cx: &mut Context<'_, Self>) {
        if let Ok(json) = serde_json::to_string_pretty(&Style::current(cx)) {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(json));
            self.appearance_error = None;
            show_notice(NoticeSource::Appearance, "Appearance copied", cx);
            cx.notify();
        } else {
            clear_notice(NoticeSource::Appearance, cx);
        }
    }

    fn choices<T: Copy + Eq + 'static>(
        label: &'static str,
        value: T,
        options: &[(T, &'static str)],
        set: fn(&mut Style, T),
        cx: &Context<'_, Self>,
    ) -> Div {
        row()
            .flex_wrap()
            .justify_between()
            .child(tr(label))
            .child(row().flex_wrap().children(options.iter().enumerate().map(
                |(index, &(choice, text))| {
                    Button::new((label, index))
                        .when_else(
                            choice == value,
                            |b| b.primary().icon(IconName::Check),
                            Button::outline,
                        )
                        .label(tr(text))
                        .toggled(choice == value)
                        .debug_selector(move || format!("style-{label}-{index}"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let mut style = Style::current(cx);
                            set(&mut style, choice);
                            this.preview(style, cx);
                        }))
                },
            )))
    }

    fn appearance(&self, cx: &Context<'_, Self>) -> Div {
        let style = Style::current(cx);
        let toggle = |label: &'static str, checked, set: fn(&mut Style, bool)| {
            Switch::new(label)
                .label(tr(label))
                .checked(checked)
                .on_change(cx.listener(move |this, checked, _, cx| {
                    let mut style = Style::current(cx);
                    set(&mut style, *checked);
                    this.preview(style, cx);
                }))
        };
        section_card(
            IconName::Palette,
            tr("Appearance & language"),
            tr("Preview changes throughout Studio. Apply to keep them on this computer."),
        )
        .child(Self::choices(
            "Language",
            style.language,
            Language::CHOICES,
            |s, v| s.language = v,
            cx,
        ))
        .child(Self::choices(
            "Theme",
            style.theme,
            &[
                (Preference::System, tr("System")),
                (Preference::Light, tr("Light")),
                (Preference::Dark, tr("Dark")),
            ],
            |s, v| s.theme = v,
            cx,
        ))
        .child(Self::choices(
            "Font",
            style.font,
            &[
                (Typeface::System, tr("System")),
                (Typeface::Sans, "IBM Plex Sans"),
                (Typeface::Serif, "IBM Plex Serif"),
            ],
            |s, v| s.font = v,
            cx,
        ))
        .child(Self::choices(
            "Text size",
            style.size,
            &[(14, tr("Small")), (16, tr("Default")), (18, tr("Large"))],
            |s, v| s.size = v,
            cx,
        ))
        .child(Self::choices(
            "Accent",
            style.accent,
            &[
                (None, tr("Violet")),
                (Some([0x70_e7cf, 0x00_6153]), tr("Teal")),
                (Some([0x8f_caff, 0x13_519a]), tr("Blue")),
            ],
            |s, v| s.accent = v,
            cx,
        ))
        .child(
            block()
                .items_start()
                .child(toggle("High contrast", style.contrast, |s, v| {
                    s.contrast = v;
                }))
                .child(toggle("Compact cards", style.compact, |s, v| s.compact = v))
                .child(toggle("Reduce motion", style.reduce_motion, |s, v| {
                    s.reduce_motion = v;
                })),
        )
        .child(
            row()
                .flex_wrap()
                .child(
                    button(
                        "copy-style",
                        tr("Copy theme JSON"),
                        true,
                        cx.listener(|this, _, _, cx| this.copy_style(cx)),
                    )
                    .debug_selector(|| "copy-style".into()),
                )
                .child(button(
                    "paste-style",
                    tr("Preview from clipboard"),
                    true,
                    cx.listener(|this, _, _, cx| {
                        if let Some(style) = cx
                            .read_from_clipboard()
                            .and_then(|item| item.text())
                            .and_then(|text| Style::parse(text.as_bytes()))
                        {
                            this.preview(style, cx);
                        } else {
                            clear_notice(NoticeSource::Appearance, cx);
                            this.appearance_error =
                                Some("Invalid theme. Use a supported Studio theme JSON document.");
                            cx.notify();
                        }
                    }),
                ))
                .child(button(
                    "reset-style",
                    tr("Reset to defaults"),
                    true,
                    cx.listener(|this, _, _, cx| this.preview(Style::default(), cx)),
                )),
        )
        .children(self.appearance_error.map(|error| note(tr(error))))
    }

    fn settings_menu(&self, cx: &Context<'_, Self>) -> Div {
        let searching = !self.search.read(cx).text().is_empty();
        let mut menu = div().flex().flex_col().gap_3().flex_none().child(
            row()
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .debug_selector(|| "settings-search".into())
                        .child(self.search.clone()),
                )
                .when(searching, |row| {
                    row.child(button(
                        "clear-setting-search",
                        tr("Clear"),
                        true,
                        cx.listener(|this, _, _, cx| {
                            this.search.update(cx, |input, cx| input.set_text("", cx));
                            cx.notify();
                        }),
                    ))
                }),
        );
        for section in Section::ALL {
            let dirty = match section {
                Section::Connections => self.credentials.as_ref().is_some_and(|form| form.dirty),
                Section::Appearance => self.previewing(),
                Section::Schedule => self.schedule_dirty,
                Section::Advanced => false,
            };
            let label = section.label();
            let selected = !searching && self.section == section;
            menu = menu.child(
                Button::new(label)
                    .when_else(
                        selected,
                        |b| b.primary().icon(IconName::Check),
                        Button::outline,
                    )
                    .w_full()
                    .label(if dirty {
                        format!("{label} •")
                    } else {
                        label.to_owned()
                    })
                    .when(dirty, |b| {
                        b.accessibility_label(message("{} · Unsaved changes", &[&label]))
                    })
                    .toggled(selected)
                    .debug_selector(move || format!("settings-{section:?}"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.section = section;
                        this.search.update(cx, |input, cx| input.set_text("", cx));
                        cx.notify();
                    })),
            );
        }
        menu.when(self.is_dirty(), |menu| {
            menu.child(note(tr("• Unsaved changes")))
        })
    }
}

impl Render for SettingsPane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let query = vietnamese_fold(self.search.read(cx).text().trim());
        let mut body = div().w_full().min_w_0().flex().flex_col().gap_4();
        let mut found = false;
        for section in Section::ALL {
            if query.is_empty() && self.section != section
                || !query.is_empty() && !section.matches(&query)
            {
                continue;
            }
            found = true;
            body = body.child(match section {
                Section::Appearance => self.appearance(cx),
                Section::Connections => self.connections(cx),
                Section::Schedule => self.schedule(cx),
                Section::Advanced => self.local_paths(cx),
            });
        }
        if !found {
            body = body.child(card().child(tr(
                "No settings found. Try another term or clear the search.",
            )));
        }
        let content = div()
            .id("settings-scroll")
            .debug_selector(|| "settings-scroll".into())
            .size_full()
            .child(body.pb_5())
            .overflow_y_scrollbar();
        div()
            .debug_selector(|| "settings-workspace".into())
            .size_full()
            .flex()
            .gap_4()
            .px_5()
            .pt_1()
            .child(
                div()
                    .w(px(238.))
                    .flex_none()
                    .flex()
                    .flex_col()
                    .debug_selector(|| "settings-menu".into())
                    .child(self.settings_menu(cx))
                    .when_some(self.notices.clone(), |menu, notices| {
                        // The spare rail space is independent of the Settings
                        // scroll area and cannot cover the form or its actions.
                        menu.child(div().mt_3().mb_3().flex_1().min_h_0().child(notices))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .debug_selector(|| "settings-form-viewport".into())
                            .child(content),
                    )
                    .when(self.previewing(), |panel| {
                        panel.child(
                            row()
                                .flex_none()
                                .flex_wrap()
                                .py_3()
                                .child(
                                    button(
                                        "apply-style",
                                        tr("Apply appearance"),
                                        true,
                                        cx.listener(|this, _, _, cx| this.apply_style(cx)),
                                    )
                                    .primary()
                                    .debug_selector(|| "apply-style".into()),
                                )
                                .child(
                                    button(
                                        "cancel-style",
                                        tr("Cancel"),
                                        true,
                                        cx.listener(|this, _, _, cx| this.cancel_style(cx)),
                                    )
                                    .debug_selector(|| "cancel-style".into()),
                                ),
                        )
                    }),
            )
    }
}

fn display_stamp(raw: &str) -> String {
    let text = raw.replace('T', " ");
    text.get(..16).map_or_else(|| text.clone(), str::to_owned)
}

fn section_card(icon: IconName, heading: &str, subtitle: &str) -> Div {
    card().min_w_0().child(
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                row()
                    .child(Icon::new(icon).size_5().text_color(tone(Tone::Accent)))
                    .child(title(heading).text_lg()),
            )
            .child(note(subtitle.to_owned())),
    )
}

fn block() -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .border_t_1()
        .border_color(tone(Tone::Border))
        .pt_3()
}

fn row() -> Div {
    div().flex().items_center().gap_2()
}

fn title(text: &str) -> gpui::Stateful<Div> {
    div()
        .id(gpui::SharedString::from(text.to_owned()))
        .role(gpui::Role::Heading)
        .text_size(px(16.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(text.to_owned())
}

// One animation/announcement for a related group of placeholder lines.
fn pending_line(
    id: &'static str,
    width: f32,
    announcement: Option<&str>,
    cx: &App,
) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .w(px(width))
        .max_w_full()
        .h_5()
        .flex_none()
        .flex()
        .items_center()
        .when_some(announcement, |line, label| {
            line.role(gpui::Role::Status).aria_label(label.to_owned())
        })
        .when_else(
            announcement.is_some(),
            |line| line.child(Skeleton::new().h_3().rounded_sm()),
            |line| line.child(div().w_full().h_3().rounded_sm().bg(cx.theme().skeleton)),
        )
}

fn note(text: impl IntoElement) -> Div {
    div().text_sm().text_color(tone(Tone::Muted)).child(text)
}

fn warning(text: impl IntoElement) -> Div {
    note(text).text_color(tone(Tone::Warning))
}

fn clear_notice(source: NoticeSource, cx: &mut Context<'_, SettingsPane>) {
    cx.emit(NoticeEvent::Clear(source));
}

fn show_notice(source: NoticeSource, key: &'static str, cx: &mut Context<'_, SettingsPane>) {
    let _palette = paint_scope(cx);
    cx.emit(NoticeEvent::Show(
        source,
        NoticeLevel::Success,
        tr(key).to_owned(),
    ));
}

fn show_credential_success(edit: CredentialEdit, cx: &mut Context<'_, SettingsPane>) {
    let _palette = paint_scope(cx);
    // The backend's success summary can include an account email or cookie field names.
    let text = match edit {
        CredentialEdit::Save(service) => message("Saved {} credential.", &[&service.name()]),
        CredentialEdit::Clear(service) => message(
            "Cleared {} credential from this computer.",
            &[&service.name()],
        ),
        CredentialEdit::SaveAll => tr("Connection changes saved.").to_owned(),
    };
    cx.emit(NoticeEvent::Show(
        NoticeSource::Credentials,
        NoticeLevel::Success,
        text,
    ));
}

fn button(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    Button::new(id)
        .label(label)
        .outline()
        .disabled(!enabled)
        .on_click(on_click)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::types::CleanupScopeDto;

    #[test]
    fn search_finds_group_titles_and_controls_in_either_language() {
        for (section, terms) in [
            (Section::Connections, &["Connections", "ket noi"][..]),
            (
                Section::Appearance,
                &[
                    "Appearance & language",
                    "Giao diện và ngôn ngữ",
                    "Accent",
                    "mau nhan",
                    "Compact cards",
                    "Thu gọn thẻ",
                    "Reduce motion",
                    "Giảm chuyển động",
                ],
            ),
            (
                Section::Schedule,
                &[
                    "Sync & schedules",
                    "Đồng bộ và lịch chạy",
                    "theo doi bang tin",
                ],
            ),
            (
                Section::Advanced,
                &["Advanced", "Nâng cao", "Dữ liệu trên máy"],
            ),
        ] {
            for query in terms {
                assert!(section.matches(&vietnamese_fold(query)), "{query}");
            }
            assert!(!section.matches("unknown fixture"));
        }
    }

    #[test]
    fn both_mode_is_saved_even_with_a_pending_timer_edit() {
        let mut app = fixture();
        app.schedule.cleanup_scope = Some(CleanupScopeDto {
            configured_mode: ScheduledCleanup::Both,
            allowed_mode: Some(ScheduledCleanup::ArchiveToTrash),
        });
        let off = cleanup_view(Some(&app), true);
        assert_eq!(off.mode, Some("Search & Trash + Archive to Trash"));
        assert_eq!(off.state, "Saved schedule: Off");
        assert!(off.warning && off.unsaved);
        app.schedule.auto_trash_enabled = true;
        assert!(
            cleanup_view(Some(&app), false)
                .state
                .contains("Archive to Trash only")
        );
        app.db_exists = false;
        assert!(
            cleanup_view(Some(&app), false)
                .state
                .contains("no local library")
        );
    }

    #[test]
    fn schedule_validation_and_hidden_tray_values_are_preserved() {
        let flags = ScheduleFlags {
            cleanup: true,
            close_to_tray: true,
            ..Default::default()
        };
        let req = timer_req(flags, ["5", "", "0", "03:00, 03:00", "6"])
            .expect("validate the fixture schedule");
        assert_eq!(req.auto_trash_times, ["03:00"]);
        assert!(req.close_to_tray);
        assert!(timer_req(flags, ["five", "", "0", "03:00", "6"]).is_err());
        assert!(timer_req(flags, ["5", "", "0", "25:00", "6"]).is_err());
    }

    #[test]
    fn read_only_auth_never_produces_writes_and_clear_targets_only_one_key() {
        let auth = AuthStatusDto {
            weibo_keyring_configured: true,
            gp_auth_keyring_configured: true,
            ..Default::default()
        };
        let drafts = ["fixture-weibo", "fixture-gp"];
        for edit in [
            CredentialEdit::Save(Service::Weibo),
            CredentialEdit::Clear(Service::GooglePhotos),
            CredentialEdit::SaveAll,
        ] {
            assert!(credential_req(false, edit, Some(&auth), drafts).is_none());
        }
        assert_eq!(
            credential_req(
                true,
                CredentialEdit::Clear(Service::GooglePhotos),
                Some(&auth),
                drafts
            ),
            Some(CredentialsUpdateReq {
                gp_auth_data: Some(String::new()),
                weibo_cookie: None,
            })
        );
        assert!(
            credential_req(
                true,
                CredentialEdit::Clear(Service::GooglePhotos),
                None,
                drafts
            )
            .is_none()
        );
        let req =
            credential_req(true, CredentialEdit::SaveAll, Some(&auth), drafts).unwrap_or_default();
        assert!(!format!("{req:?}").contains("fixture"));
    }

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    #[gpui::test]
    fn pending_local_settings_only_replace_unknown_values(cx: &mut gpui::TestAppContext) {
        use std::sync::Arc;
        use w2g_core::credentials::MemoryCredentialStore;

        let tmp = tempfile::tempdir().expect("create a disposable Settings home");
        let runtime = DesktopRuntime::with_credential_store(
            tmp.path().to_owned(),
            tmp.path().join("config.toml"),
            tmp.path().join("state.sqlite3"),
            Arc::new(MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        cx.update(gpui_component::init);
        let (settings, cx) = cx.add_window_view(|window, cx| {
            let mut style = Style::current(cx);
            style.language = Language::En;
            style.reduce_motion = true;
            super::super::theme::update(cx, style, window.appearance());
            SettingsPane::new(runtime, window, cx)
        });
        // Keep the advanced Schedule controls in view as well.
        cx.simulate_resize(gpui::size(px(960.), px(840.)));
        cx.simulate_accessibility_activation();
        cx.run_until_parked();

        for (section, id, status, loaded) in [
            (
                Section::Connections,
                "settings-weibo-pending",
                "Checking local settings…",
                "Fixture Weibo connection error",
            ),
            (
                Section::Schedule,
                "settings-cleanup-scope-pending",
                "Checking saved cleanup scope…",
                "Saved cleanup scope is unavailable.",
            ),
            (
                Section::Advanced,
                "settings-config-path-pending",
                "Checking Studio status…",
                "fixture/config.toml",
            ),
        ] {
            settings.update(cx, |pane, cx| {
                pane.section = section;
                pane.app = None;
                pane.refreshing = true;
                cx.notify();
            });
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
            assert!(cx.debug_bounds(id).is_some(), "missing {id}");
            let before = cx
                .update(|window, _| window.debug_a11y_tree_json())
                .expect("collect the pending Settings tree");
            assert!(before.contains(status));
            assert!(!before.contains(loaded));

            settings.update(cx, |pane, cx| {
                let mut snapshot = fixture();
                snapshot.auth.weibo_status = ConnectionStatus::ReadError;
                snapshot.auth.weibo_detail = "Fixture Weibo connection error".to_owned();
                pane.app = Some(snapshot);
                // A refresh does not hide a previously loaded value or error.
                cx.notify();
            });
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
            assert!(cx.debug_bounds(id).is_none(), "stale {id}");
            let after = cx
                .update(|window, _| window.debug_a11y_tree_json())
                .expect("collect the refreshed Settings tree");
            assert!(after.contains(loaded), "missing {loaded} after {id}");
            assert!(!after.contains(status));
        }
    }

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    mod schedule_focus {
        use std::{cell::Cell, rc::Rc, sync::Arc};

        use gpui::{KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, VisualTestContext, point};
        use w2g_core::credentials::MemoryCredentialStore;

        use super::*;

        struct ScheduleControl {
            pane: Entity<SettingsPane>,
            saves: Rc<Cell<usize>>,
        }

        impl Render for ScheduleControl {
            fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
                let saves = Rc::clone(&self.saves);
                self.pane.update(cx, |pane, cx| {
                    div()
                        .id("schedule-fixture")
                        .tab_group()
                        .p_4()
                        .flex()
                        .flex_col()
                        .items_start()
                        .child(
                            div()
                                .debug_selector(|| "watch-switch-fixture".to_owned())
                                .child(pane.toggle_control(
                                    "watch-toggle",
                                    "Live Feed Watch",
                                    Toggle::Watch,
                                    cx,
                                )),
                        )
                        .child(button(
                            "schedule-save",
                            "Save Schedule",
                            pane.schedule_dirty && !pane.saving_schedule,
                            move |_, _, _| saves.set(saves.get() + 1),
                        ))
                })
            }
        }

        fn redraw(cx: &mut VisualTestContext) {
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
        }

        fn click_watch(cx: &mut VisualTestContext) -> Option<()> {
            redraw(cx);
            let bounds = cx.debug_bounds("watch-switch-fixture")?;
            cx.simulate_click(
                point(bounds.left() + px(10.), bounds.center().y),
                Modifiers::default(),
            );
            cx.run_until_parked();
            Some(())
        }

        fn press(cx: &mut VisualTestContext, key: &str) -> Option<()> {
            redraw(cx);
            let keystroke = cx
                .update(|_, cx| Keystroke::parse_with_os(key, cx.platform_info().os))
                .ok()?;
            cx.simulate_event(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            cx.simulate_event(KeyUpEvent { keystroke });
            cx.run_until_parked();
            Some(())
        }

        #[gpui::test]
        fn schedule_input_names_stay_distinct_when_values_change(cx: &mut gpui::TestAppContext) {
            let tmp = tempfile::tempdir().expect("create a disposable Settings home");
            let config = tmp.path().join("config.toml");
            let database = tmp.path().join("state.sqlite3");
            let runtime = DesktopRuntime::with_credential_store(
                tmp.path().to_owned(),
                config.clone(),
                database.clone(),
                Arc::new(MemoryCredentialStore::default()),
                Arc::new(|| {}),
                Arc::new(|| {}),
            );
            cx.update(gpui_component::init);
            let (pane, cx) = cx.add_window_view(|window, cx| {
                let mut style = Style::current(cx);
                style.language = Language::En;
                crate::desktop::gpui_ui::theme::update(cx, style, window.appearance());
                SettingsPane::new(runtime, window, cx)
            });
            cx.simulate_resize(gpui::size(px(1440.), px(900.)));
            cx.simulate_accessibility_activation();
            cx.run_until_parked();
            pane.update(cx, |pane, cx| {
                pane.section = Section::Schedule;
                cx.notify();
            });

            let names = [
                "Live Feed Watch interval in minutes",
                "Daily sync times",
                "Sync interval in hours",
                "Daily cleanup times",
                "Cleanup interval in hours",
            ];
            for values in [[""; 5], ["45", "09:15, 20:45", "6", "04:20", "12"]] {
                pane.update(cx, |pane, cx| {
                    for (input, value) in pane.timers.iter().zip(values) {
                        input.update(cx, |input, cx| input.set_text(value, cx));
                    }
                    cx.notify();
                });
                cx.run_until_parked();
                redraw(cx);
                let tree = cx
                    .update(|window, _| window.debug_a11y_tree_json())
                    .expect("capture the rendered schedule accessibility tree");
                let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
                let nodes = tree["nodes"].as_object().expect("find AccessKit nodes");
                for (name, expected) in names.into_iter().zip(values) {
                    let present: Vec<_> = nodes
                        .values()
                        .filter_map(|node| node.get("aria"))
                        .filter(|aria| {
                            aria["role"].as_str() == Some("TextInput")
                                && aria["label"].as_str() == Some(name)
                        })
                        .map(|aria| aria["value"].as_str().unwrap_or_default())
                        .collect();
                    assert_eq!(present, [expected], "{name}");
                }
            }
            assert!(!config.exists() && !database.exists());
        }

        #[gpui::test]
        fn schedule_switch_keeps_keyboard_edits_in_the_draft(cx: &mut gpui::TestAppContext) {
            let tmp = tempfile::tempdir().expect("create a disposable Settings home");
            let config = tmp.path().join("config.toml");
            let runtime = DesktopRuntime::with_credential_store(
                tmp.path().to_owned(),
                config.clone(),
                tmp.path().join("state.sqlite3"),
                Arc::new(MemoryCredentialStore::default()),
                Arc::new(|| {}),
                Arc::new(|| {}),
            );
            cx.update(gpui_component::init);
            let saves = Rc::new(Cell::new(0));
            let observed_saves = Rc::clone(&saves);
            let (control, cx) = cx.add_window_view(move |window, cx| ScheduleControl {
                pane: cx.new(|cx| SettingsPane::new(runtime, window, cx)),
                saves: observed_saves,
            });
            let pane = control.read_with(cx, |control, _| control.pane.clone());
            cx.run_until_parked();
            pane.update(cx, |pane, cx| {
                let app = fixture();
                pane.bind_schedule(&app.schedule, cx);
                pane.app = Some(app);
                // Keep Save enabled while both keyboard activations change Watch.
                pane.set_schedule_flag(Toggle::Sync, true, cx);
            });

            redraw(cx);
            let watch_focus = cx.update(|window, cx| {
                window.focus_next(cx);
                window
                    .focused(cx)
                    .expect("tab to the Live Feed Watch switch")
            });
            cx.update(|window, cx| {
                window.focus_next(cx);
                assert!(!watch_focus.is_focused(window), "tab from Watch to Save");
            });
            assert_eq!(press(cx, "space"), Some(()));
            assert_eq!(
                saves.replace(0),
                1,
                "the previously focused Save button is keyboard-active"
            );

            assert_eq!(click_watch(cx), Some(()));
            cx.update(|window, _| assert!(watch_focus.is_focused(window)));
            pane.read_with(cx, |pane, _| assert!(pane.flags.watch));
            for (key, checked) in [("space", false), ("enter", true)] {
                assert_eq!(press(cx, key), Some(()));
                cx.update(|window, _| assert!(watch_focus.is_focused(window)));
                pane.read_with(cx, |pane, _| {
                    assert_eq!((pane.flags.watch, pane.schedule_dirty), (checked, true));
                    assert_eq!(
                        pane.app.as_ref().map(|app| app.schedule.live_watch_enabled),
                        Some(false)
                    );
                });
                assert_eq!(saves.get(), 0, "{key} must not activate Save");
            }

            pane.update(cx, |pane, cx| {
                pane.set_schedule_flag(Toggle::Watch, true, cx);
                assert!(
                    pane.flags.watch,
                    "a repeat of the same value does not invert it"
                );
                pane.saving_schedule = true;
            });
            assert_eq!(click_watch(cx), Some(()));
            assert_eq!(press(cx, "space"), Some(()));
            pane.update(cx, |pane, cx| {
                pane.set_schedule_flag(Toggle::Watch, false, cx);
                assert!(
                    pane.flags.watch,
                    "a callback arriving during Save is ignored"
                );
                pane.saving_schedule = false;
                pane.revert_schedule(cx);
                assert_eq!((pane.flags.watch, pane.schedule_dirty), (false, false));
                pane.app = None;
            });
            assert_eq!(click_watch(cx), Some(()));
            pane.update(cx, |pane, cx| {
                pane.set_schedule_flag(Toggle::Watch, true, cx);
                assert_eq!((pane.flags.watch, pane.schedule_dirty), (false, false));
            });
            assert_eq!(saves.get(), 0);
            assert!(
                !config.exists(),
                "editing, rejecting, and reverting never saves"
            );
        }
    }

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    #[gpui::test]
    fn settings_spans_the_workspace_with_a_fixed_sidebar_at_wide_and_compact_sizes(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::super::{
            COMPACT_RAIL_BREAKPOINT, STUDIO_RAIL_WIDTH, StudioRoot, content_viewport,
        };
        use std::sync::Arc;
        use w2g_core::credentials::MemoryCredentialStore;

        let tmp = tempfile::tempdir().expect("create a disposable Settings home");
        let runtime = DesktopRuntime::with_credential_store(
            tmp.path().to_path_buf(),
            tmp.path().join("config.toml"),
            tmp.path().join("state.sqlite3"),
            Arc::new(MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        let studio = root
            .read_with(cx, |kit, _| StudioRoot::entity(kit))
            .expect("mount Studio");
        cx.run_until_parked();
        cx.simulate_keystrokes("5");
        cx.run_until_parked();
        let search = cx
            .debug_bounds("settings-search")
            .expect("find Settings search");
        cx.simulate_click(search.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        let focus = studio
            .read_with(cx, |studio, cx| {
                studio
                    .settings
                    .as_ref()
                    .map(|pane| gpui::Focusable::focus_handle(pane.read(cx).search.read(cx), cx))
            })
            .expect("read the Settings search focus handle");
        cx.update(|window, _| assert!(focus.is_focused(window)));

        for (width, height, size) in [(1602., 932., 14), (960., 560., 18), (1602., 932., 18)] {
            cx.simulate_resize(gpui::size(px(width), px(height)));
            cx.update(|window, app| {
                studio.update(app, |studio, cx| {
                    let mut style = Style::current(cx);
                    style.size = size;
                    style.reduce_motion = true;
                    studio.change_style(style, window, cx);
                });
            });
            cx.run_until_parked();
            let (workspace_left, workspace_width, gutter) = cx.update(|window, app| {
                window.refresh();
                window.draw(app).clear(app);
                assert!(focus.is_focused(window));
                let viewport = content_viewport(window);
                let rail = if viewport.width < px(COMPACT_RAIL_BREAKPOINT) {
                    gpui_component::sidebar::COLLAPSED_WIDTH
                } else {
                    px(STUDIO_RAIL_WIDTH)
                };
                let left_inset = match window.window_decorations() {
                    gpui::Decorations::Client { tiling } => {
                        let border = if tiling.left { px(0.) } else { px(1.) };
                        gpui_component::window_paddings(window).left + border
                    }
                    gpui::Decorations::Server => px(0.),
                };
                // The Settings/Dashboard px_5 gutter is 1.25rem at the current font scale.
                (
                    left_inset + rail,
                    viewport.width - rail,
                    window.rem_size() * 1.25,
                )
            });
            let layout = cx
                .debug_bounds("settings-workspace")
                .expect("measure Settings");
            let menu = cx
                .debug_bounds("settings-menu")
                .expect("measure Settings menu");
            let scroll = cx
                .debug_bounds("settings-scroll")
                .expect("measure Settings scroll");
            assert!(
                f32::from(layout.size.width - workspace_width).abs() <= 2.,
                "{width}px Settings should span {workspace_width:?}, got {:?}",
                layout.size.width
            );
            assert_eq!(menu.size.width, px(238.));
            assert!(
                f32::from(menu.left() - (workspace_left + gutter)).abs() <= 2.,
                "Search settings starts one gutter from the main navigation rail"
            );
            assert!(
                f32::from(scroll.right() - (workspace_left + workspace_width - gutter)).abs() <= 2.,
                "Settings content ends one gutter from the usable right edge"
            );
            assert!(menu.right() < scroll.left() && scroll.size.width > px(200.));
        }
    }

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    mod notice_tests {
        use std::sync::Arc;

        use gpui::{Modifiers, Pixels, Point, TestAppContext, VisualTestContext, point, size};
        use w2g_core::credentials::MemoryCredentialStore;

        use super::*;
        use crate::desktop::gpui_ui::StudioRoot;

        const SCHEDULE: (&str, &str) = ("studio-notice-schedule", "dismiss-studio-notice-schedule");
        const CREDENTIALS: (&str, &str) = (
            "studio-notice-credentials",
            "dismiss-studio-notice-credentials",
        );
        const WATCH: (&str, &str) = ("studio-notice-watch", "dismiss-studio-notice-watch");
        const APPEARANCE: (&str, &str) = (
            "studio-notice-appearance",
            "dismiss-studio-notice-appearance",
        );
        const SYNC: (&str, &str) = ("studio-notice-sync", "dismiss-studio-notice-sync");

        #[gpui::test]
        fn settings_notices_park_and_redact_a_late_credential_completion(cx: &mut TestAppContext) {
            assert!(
                check_routes(cx).is_some(),
                "use the actual Settings route and notice controls"
            );
        }

        #[gpui::test]
        fn settings_notice_overflow_does_not_move_or_block_the_form(cx: &mut TestAppContext) {
            assert!(
                check_overflow(cx).is_some(),
                "scroll and dismiss five notices without blocking Copy"
            );
        }

        #[gpui::test]
        fn rejected_schedule_save_clears_only_that_success(cx: &mut TestAppContext) {
            assert!(
                check_rejected_schedule(cx).is_some(),
                "use the real Settings save shortcut"
            );
        }

        fn compact_settings(
            cx: &mut TestAppContext,
            language: Language,
        ) -> Option<(
            Entity<StudioRoot>,
            &mut VisualTestContext,
            tempfile::TempDir,
        )> {
            let temp = tempfile::tempdir().ok()?;
            let runtime = DesktopRuntime::with_credential_store(
                temp.path().to_path_buf(),
                temp.path().join("config.toml"),
                temp.path().join("state.sqlite3"),
                Arc::new(MemoryCredentialStore::default()),
                Arc::new(|| {}),
                Arc::new(|| {}),
            );
            let (root, cx) =
                cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
            cx.simulate_resize(size(px(960.), px(560.)));
            cx.simulate_accessibility_activation();
            cx.run_until_parked();
            let studio = root.read_with(cx, |kit, _| StudioRoot::entity(kit))?;
            cx.update(|window, app| {
                studio.update(app, |studio, cx| {
                    let mut style = Style::current(cx);
                    style.language = language;
                    style.size = 18;
                    style.reduce_motion = true;
                    studio.change_style(style, window, cx);
                });
            });
            cx.simulate_keystrokes("5");
            redraw(cx);
            Some((studio, cx, temp))
        }

        fn check_routes(cx: &mut TestAppContext) -> Option<()> {
            const EARLY: &str = "Schedule completion fixture";
            const SAVED: &str = "Saved Google Photos credential.";
            const CANARY: &str = "fixture-private@example.invalid";
            let (studio, cx, _temp) = compact_settings(cx, Language::En)?;
            let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
            pane.update(cx, |_, cx| show_notice(NoticeSource::Schedule, EARLY, cx));
            assert_notice(cx, SCHEDULE.0, EARLY, true)?;

            cx.simulate_keystrokes("ctrl-j");
            assert_notice(cx, SCHEDULE.0, EARLY, false)?;
            cx.simulate_keystrokes("ctrl-j");
            assert_notice(cx, SCHEDULE.0, EARLY, true)?;

            cx.simulate_keystrokes("1");
            assert_notice(cx, SCHEDULE.0, EARLY, false)?;
            pane.update(cx, |pane, cx| {
                // Deliver a synthetic response at the real completion boundary:
                // no credential request, keyring write, or provider call.
                pane.credentials = Some(CredentialsForm {
                    inputs: Service::ALL.map(|svc| {
                        let draft = if matches!(svc, Service::GooglePhotos) {
                            "fixture"
                        } else {
                            ""
                        };
                        cx.new(|cx| Input::new(draft, svc.placeholder(), true, cx))
                    }),
                    revealed: [false; 2],
                    dirty: true,
                    saving: true,
                    error: None,
                });
                pane.credentials_saved(
                    CredentialEdit::Save(Service::GooglePhotos),
                    Ok(CredentialsUpdateResp {
                        summary: format!("Saved Google Photos auth data for {CANARY}."),
                        auth: AuthStatusDto::default(),
                        updated_gp_auth: true,
                        updated_weibo_cookie: false,
                    }),
                    cx,
                );
            });
            assert_notice(cx, CREDENTIALS.0, SAVED, false)?;

            cx.simulate_keystrokes("5");
            assert_notice(cx, SCHEDULE.0, EARLY, true)?;
            assert_notice(cx, CREDENTIALS.0, SAVED, true)?;
            assert!(!tree(cx)?.contains(CANARY));
            dismiss(cx, SCHEDULE)?;
            assert_notice(cx, CREDENTIALS.0, SAVED, true)?;

            cx.simulate_keystrokes("1");
            assert_notice(cx, CREDENTIALS.0, SAVED, false)?;
            cx.simulate_keystrokes("5");
            assert_notice(cx, SCHEDULE.0, EARLY, false)?;
            assert_notice(cx, CREDENTIALS.0, SAVED, true)
        }

        fn check_rejected_schedule(cx: &mut TestAppContext) -> Option<()> {
            const SAVED: &str = "Schedule saved.";
            const WATCH_SENT: &str = "Live Feed Watch check requested.";
            let (studio, cx, temp) = compact_settings(cx, Language::En)?;
            click(cx, "settings-Schedule")?;
            let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
            pane.update(cx, |pane, cx| {
                let app = fixture();
                pane.bind_schedule(&app.schedule, cx);
                pane.app = Some(app);
                pane.refresh_dirty(cx);
                show_notice(NoticeSource::Schedule, SAVED, cx);
                show_notice(NoticeSource::Watch, WATCH_SENT, cx);
            });

            let save = if cfg!(target_os = "macos") {
                "cmd-s"
            } else {
                "ctrl-s"
            };
            cx.simulate_keystrokes(save);
            assert_notice(cx, SCHEDULE.0, SAVED, true)?;
            assert_notice(cx, WATCH.0, WATCH_SENT, true)?;
            pane.update(cx, |pane, cx| {
                // Set a snapshot directly to isolate the Save path from InputChanged.
                pane.timers[TimerField::WatchMinutes as usize]
                    .update(cx, |input, cx| input.set_text("invalid fixture", cx));
                pane.refresh_dirty(cx);
            });
            assert!(pane.read_with(cx, |pane, _| pane.schedule_dirty));
            cx.simulate_keystrokes(save);
            assert_notice(cx, SCHEDULE.0, SAVED, false)?;
            assert_notice(cx, WATCH.0, WATCH_SENT, true)?;
            assert!(pane.read_with(cx, |pane, _| {
                pane.schedule_error
                    .as_deref()
                    .is_some_and(|error| error.contains("must be a whole number"))
            }));
            assert!(!temp.path().join("config.toml").exists());
            Some(())
        }

        fn check_overflow(cx: &mut TestAppContext) -> Option<()> {
            const SYNC_ERROR: &str = "The sync job could not be cancelled because the current request timed out. Wait for the job to stop before trying again.";
            let (studio, cx, _temp) = compact_settings(cx, Language::Vi)?;
            click(cx, "settings-Appearance")?;
            let form = cx.debug_bounds("settings-form-viewport")?;
            scroll_at(cx, form.center(), -1_500.);
            let copy = cx.debug_bounds("copy-style")?;
            assert!(form.contains(&copy.center()));

            let notices = studio.read_with(cx, |studio, _| studio.notices.clone());
            notices.update(cx, |notices, cx| {
                // Make the global failure older than all four Settings successes.
                notices.update(&NoticeEvent::Show(
                    NoticeSource::Sync,
                    NoticeLevel::Error,
                    SYNC_ERROR.into(),
                ));
                for (source, label) in [
                    (NoticeSource::Schedule, "Schedule completion fixture"),
                    (NoticeSource::Credentials, "Credentials completion fixture"),
                    (NoticeSource::Watch, "Watch completion fixture"),
                    (NoticeSource::Appearance, "Appearance completion fixture"),
                ] {
                    notices.update(&NoticeEvent::Show(
                        source,
                        NoticeLevel::Success,
                        label.into(),
                    ));
                }
                cx.notify();
            });
            redraw(cx);

            let host = cx.debug_bounds("studio-notices")?;
            let menu = cx.debug_bounds("settings-Advanced")?;
            assert!(host.right() < form.left() && host.top() >= menu.bottom());
            let scroll = notices.read_with(cx, |notices, _| notices.test_scroll_handle());
            check_priority_text(cx, &scroll, SYNC_ERROR)?;

            assert_eq!(cx.debug_bounds("copy-style"), Some(copy));
            click(cx, "copy-style")?;
            // The long priority error can occupy the first viewport. Reveal the next
            // card before checking the announcement, without moving the form.
            let priority = cx.debug_bounds(SYNC.0)?;
            scroll_at(cx, host.center(), -f32::from(priority.size.height));
            let copied_notice = cx.debug_bounds("studio-notice-message-appearance")?;
            assert!(scroll.bounds().contains(&copied_notice.center()));
            assert_notice(cx, APPEARANCE.0, "Đã sao chép giao diện", true)?;
            assert!(!tree(cx)?.contains("Appearance completion fixture"));
            let copied = cx.update(|_, app| {
                app.read_from_clipboard()
                    .and_then(|item| item.text())
                    .and_then(|text| Style::parse(text.as_bytes()))
                    == Some(Style::current(app))
            });
            assert!(
                copied,
                "the Settings button remains operable with five notices"
            );

            scroll_at(cx, host.center(), 1_500.);
            assert!(
                !cx.debug_bounds(SCHEDULE.1)
                    .is_some_and(|oldest| scroll.bounds().contains(&oldest.center()))
            );
            reach_oldest_by_keyboard(cx, &scroll)?;
            for _ in 0..5 {
                if scroll.offset().y == px(0.) {
                    break;
                }
                cx.simulate_keystrokes("pageup");
                redraw(cx);
            }
            assert_eq!(scroll.offset().y, px(0.));
            scroll_at(cx, host.center(), -1_500.);
            assert!(scroll.offset().y < px(0.));
            assert_eq!(cx.debug_bounds("copy-style"), Some(copy));
            dismiss_oldest_by_keyboard(cx)?;
            for ids in [SYNC, APPEARANCE, WATCH, CREDENTIALS] {
                let host = cx.debug_bounds("studio-notices")?;
                scroll_at(cx, host.center(), 1_500.);
                dismiss(cx, ids)?;
            }
            assert!(cx.debug_bounds("studio-notices").is_none());
            assert_eq!(cx.debug_bounds("copy-style"), Some(copy));
            Some(())
        }

        fn check_priority_text(
            cx: &mut VisualTestContext,
            scroll: &gpui::ScrollHandle,
            label: &str,
        ) -> Option<()> {
            let viewport = scroll.bounds();
            let error = cx.debug_bounds(SYNC.0)?;
            let dismiss = cx.debug_bounds(SYNC.1)?;
            let text = cx.debug_bounds("studio-notice-message-sync")?;
            assert!(
                f32::from(error.top() - viewport.top()).abs() <= 2.,
                "priority error must start at the viewport head: {error:?}, {viewport:?}"
            );
            assert!(
                viewport.contains(&dismiss.center()),
                "priority Dismiss must be immediately reachable: {dismiss:?}, {viewport:?}"
            );
            assert!(
                error.left() >= viewport.left()
                    && error.right() <= viewport.right()
                    && text.left() >= error.left()
                    && text.right() <= error.right(),
                "no horizontal overflow: card={error:?}, text={text:?}, viewport={viewport:?}"
            );
            assert!(
                text.top() >= viewport.top()
                    && text.top() < viewport.bottom()
                    && text.size.height > dismiss.size.height,
                "the wrapped error must start visibly: text={text:?}, button={dismiss:?}, viewport={viewport:?}"
            );
            assert!(tree(cx)?.contains(label));

            // Clipping the tail is expected when a long error exceeds the spare rail.
            let overflow = text.bottom() - viewport.bottom();
            if overflow > px(0.) {
                scroll_at(cx, viewport.center(), -f32::from(overflow + px(2.)));
                let tail = cx.debug_bounds("studio-notice-message-sync")?;
                assert!(scroll.offset().y < px(0.));
                assert!(
                    tail.bottom() > viewport.top() && tail.bottom() <= viewport.bottom(),
                    "the same error's final line must be reachable: {tail:?}, {viewport:?}"
                );
                scroll_at(cx, viewport.center(), 1_500.);
            }
            assert_eq!(scroll.offset().y, px(0.));
            Some(())
        }

        fn reach_oldest_by_keyboard(
            cx: &mut VisualTestContext,
            scroll: &gpui::ScrollHandle,
        ) -> Option<()> {
            click(cx, "settings-search")?;
            // Search -> the four Settings sections -> the notice viewport.
            for _ in 0..5 {
                cx.simulate_keystrokes("tab");
                redraw(cx);
            }
            assert_eq!(scroll.offset().y, px(0.));
            cx.simulate_keystrokes("pagedown");
            redraw(cx);
            assert!(tree(cx)?.contains("Thông báo cài đặt"));
            assert!(
                scroll.offset().y < px(0.),
                "Page Down must scroll the focused notice viewport: bounds={:?}, max={:?}",
                scroll.bounds(),
                scroll.max_offset()
            );
            for _ in 0..5 {
                if cx
                    .debug_bounds(SCHEDULE.1)
                    .is_some_and(|oldest| scroll.bounds().contains(&oldest.center()))
                {
                    return Some(());
                }
                cx.simulate_keystrokes("pagedown");
                redraw(cx);
            }
            assert!(
                cx.debug_bounds(SCHEDULE.1)
                    .is_some_and(|oldest| scroll.bounds().contains(&oldest.center())),
                "keyboard scrolling must reveal Dismiss even when the stack spans several pages"
            );
            Some(())
        }

        fn dismiss_oldest_by_keyboard(cx: &mut VisualTestContext) -> Option<()> {
            // From the viewport, Tab through the five independent Dismiss buttons.
            for _ in 0..5 {
                cx.simulate_keystrokes("tab");
                redraw(cx);
            }
            let focused = cx.update(|window, app| window.focused(app))?;
            let enter = gpui::Keystroke::parse("enter").ok()?;
            cx.simulate_event(gpui::KeyDownEvent {
                keystroke: enter.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            cx.simulate_event(gpui::KeyUpEvent { keystroke: enter });
            redraw(cx);
            assert!(cx.debug_bounds(SCHEDULE.0).is_none());
            assert!(
                cx.update(
                    |window, app| window.focused(app).is_some() && !focused.is_focused(window)
                )
            );
            Some(())
        }

        fn assert_notice(
            cx: &mut VisualTestContext,
            id: &'static str,
            label: &str,
            visible: bool,
        ) -> Option<()> {
            assert_eq!(tree(cx)?.contains(label), visible);
            assert_eq!(cx.debug_bounds(id).is_some(), visible);
            Some(())
        }

        fn dismiss(
            cx: &mut VisualTestContext,
            (id, button): (&'static str, &'static str),
        ) -> Option<()> {
            let host = cx.debug_bounds("studio-notices")?;
            let control = cx.debug_bounds(button)?;
            assert!(
                host.contains(&control.center()),
                "{button} must be reachable"
            );
            click(cx, button)?;
            assert!(cx.debug_bounds(id).is_none(), "{id} remains after Dismiss");
            Some(())
        }

        fn click(cx: &mut VisualTestContext, selector: &'static str) -> Option<()> {
            let bounds = cx.debug_bounds(selector)?;
            cx.simulate_click(bounds.center(), Modifiers::default());
            redraw(cx);
            Some(())
        }

        fn scroll_at(cx: &mut VisualTestContext, position: Point<Pixels>, delta_y: f32) {
            cx.simulate_event(gpui::ScrollEvent {
                position,
                delta: gpui::ScrollDelta::Pixels(point(px(0.), px(delta_y))),
                modifiers: Modifiers::default(),
                touch_phase: gpui::TouchPhase::Moved,
                source: gpui::ScrollSource::Pointer,
            });
            redraw(cx);
        }

        fn redraw(cx: &mut VisualTestContext) {
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
        }

        fn tree(cx: &mut VisualTestContext) -> Option<String> {
            redraw(cx);
            cx.update(|window, _| window.debug_a11y_tree_json())
        }
    }

    fn fixture() -> AppStateDto {
        AppStateDto {
            active_job: None,
            maintenance_job: None,
            last_outcome: None,
            external_lock_holder: None,
            db_exists: true,
            db_path: "fixture/state.sqlite3".to_owned(),
            config_path: "fixture/config.toml".to_owned(),
            config_error: None,
            auth: AuthStatusDto::default(),
            schedule: ScheduleDto::default(),
            live_watch: LiveWatchStatusDto::default(),
            album_count: 0,
            rev: 0,
            db_version: String::new(),
        }
    }
}
