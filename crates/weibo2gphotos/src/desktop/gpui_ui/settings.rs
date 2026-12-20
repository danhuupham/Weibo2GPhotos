//! GPUI Settings: local connection readiness and editable schedule timers.
use crate::desktop::gpui_ui::theme::{Tone, card, paint_scope, tone};
use gpui::{
    App, ClickEvent, Context, Div, Entity, IntoElement, Render, Subscription, Window, div,
    prelude::*, px,
};
use gpui_component::{
    Disableable, Icon, IconName,
    button::{Button, ButtonVariants},
    scroll::ScrollableElement as _,
    switch::Switch,
};
use w2g_core::config_profiles::{
    MAX_INTERVAL_HOURS, MAX_WATCH_INTERVAL_MINUTES, MIN_WATCH_INTERVAL_MINUTES,
};

use super::input::{Input, InputChanged};
use crate::desktop::{
    config_service::validate_schedule_req,
    runtime::DesktopRuntime,
    types::{
        AppStateDto, AuthStatusDto, ConnectionStatus, CredentialSource, CredentialsUpdateReq,
        CredentialsUpdateResp, LiveWatchState, LiveWatchStatusDto, ScheduleDto, ScheduleUpdateReq,
        ScheduledCleanup,
    },
};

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
            Self::Weibo => "Save Cookie",
            Self::GooglePhotos => "Save Token",
        }
    }

    fn note(self) -> &'static str {
        match self {
            Self::Weibo => "A personal cookie is required for Live Feed Watch and weibo-follow.",
            Self::GooglePhotos => {
                "Required for uploads and maintenance. Only supported authentication fields are retained."
            }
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
                detail: "Checking local settings…",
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
    result: Option<(bool, String)>,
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
        ScheduledCleanup::SearchAndTrash => "Search & Trash",
        ScheduledCleanup::ArchiveToTrash => "Archive to Trash",
        ScheduledCleanup::Both => "Search & Trash + Archive to Trash",
    }
}

fn cleanup_view(app: Option<&AppStateDto>, unsaved: bool) -> CleanupView {
    let Some(app) = app else {
        return CleanupView {
            mode: None,
            state: "Checking saved cleanup scope…".to_owned(),
            warning: false,
            unsaved,
        };
    };
    let Some(scope) = app.schedule.cleanup_scope else {
        return CleanupView {
            mode: None,
            state: if app.config_error.is_some() {
                "Cleanup blocked: fix the errors in config.toml."
            } else {
                "Saved cleanup scope is unavailable."
            }
            .to_owned(),
            warning: false,
            unsaved,
        };
    };
    let state = if !app.schedule.auto_trash_enabled {
        "Saved schedule: Off".to_owned()
    } else if !app.db_exists {
        "Cleanup blocked: no local library database.".to_owned()
    } else {
        match scope.allowed_mode {
            Some(allowed) if allowed != scope.configured_mode => format!(
                "Effective scope: {} only. No Search & Trash source has an allowed album scope.",
                cleanup_label(allowed)
            ),
            Some(allowed) if allowed.includes_search() =>
                "Search & Trash uses the sources and album scopes in config.toml.".to_owned(),
            Some(_) => "Saved schedule: On".to_owned(),
            None => "Cleanup blocked: configure a keyword or collection with an allowed album scope in config.toml.".to_owned(),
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
    runtime: DesktopRuntime,
    app: Option<AppStateDto>,
    timers: [Entity<Input>; 5],
    flags: ScheduleFlags,
    schedule_dirty: bool,
    saving_schedule: bool,
    schedule_result: Option<(bool, String)>,
    credentials: Option<CredentialsForm>,
    checking: bool,
    watch_result: Option<(bool, String)>,
    refreshing: bool,
    refresh_again: bool,
    save_generation: u64,
    _subscriptions: Vec<Subscription>,
}

impl SettingsPane {
    pub(crate) fn new(runtime: DesktopRuntime, _: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let timers = TimerField::ALL.map(|field| {
            cx.new(|cx| {
                let mut input = Input::new("", field.placeholder(), false, cx);
                input.set_disabled(true, cx);
                input
            })
        });
        let mut subscriptions = timers
            .iter()
            .map(|input| {
                cx.subscribe(input, |this, _, _: &InputChanged, cx| {
                    this.refresh_dirty(cx);
                    this.schedule_result = None;
                    cx.notify();
                })
            })
            .collect::<Vec<_>>();
        let credentials = cfg!(windows).then(|| {
            let inputs =
                Service::ALL.map(|svc| cx.new(|cx| Input::new("", svc.placeholder(), true, cx)));
            subscriptions.extend(inputs.iter().map(|input| {
                cx.subscribe(input, |this, _, _: &InputChanged, cx| {
                    this.refresh_dirty(cx);
                    if let Some(cred) = this.credentials.as_mut() {
                        cred.result = None;
                    }
                    cx.notify();
                })
            }));
            CredentialsForm {
                inputs,
                revealed: [false; 2],
                dirty: false,
                saving: false,
                result: None,
            }
        });
        let mut pane = Self {
            runtime,
            app: None,
            timers,
            flags: ScheduleFlags::default(),
            schedule_dirty: false,
            saving_schedule: false,
            schedule_result: None,
            credentials,
            checking: false,
            watch_result: None,
            refreshing: false,
            refresh_again: false,
            save_generation: 0,
            _subscriptions: subscriptions,
        };
        pane.refresh(cx);
        pane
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
        self.schedule_dirty || self.credentials.as_ref().is_some_and(|c| c.dirty)
    }

    pub(crate) fn revert(&mut self, cx: &mut Context<'_, Self>) {
        self.revert_schedule(cx);
        if let Some(form) = self.credentials.as_mut()
            && !form.saving
        {
            form.result = None;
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
        self.schedule_result = None;
        self.refresh_dirty(cx);
        cx.notify();
    }

    pub(crate) fn save(&mut self, cx: &mut Context<'_, Self>) {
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
        let req = match timer_req(
            self.flags,
            self.timers.each_ref().map(|input| input.read(cx).text()),
        ) {
            Ok(req) => req,
            Err(err) => {
                self.schedule_result = Some((false, err));
                cx.notify();
                return;
            }
        };
        self.saving_schedule = true;
        self.save_generation = self.save_generation.wrapping_add(1);
        self.schedule_result = None;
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
                        this.schedule_result = Some((true, "Schedule saved.".to_owned()));
                    }
                    Err(err) => this.schedule_result = Some((false, err.message)),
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
        form.saving = true;
        self.save_generation = self.save_generation.wrapping_add(1);
        form.result = None;
        for input in &form.inputs {
            input.update(cx, |input, cx| input.set_disabled(true, cx));
        }
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move { runtime.update_credentials_sync(&req) });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |this, cx| this.credentials_saved(result, cx));
        })
        .detach();
        cx.notify();
    }

    fn credentials_saved(
        &mut self,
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
                form.result = Some((true, resp.summary));
            }
            Err(err) => form.result = Some((false, err.message)),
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
        self.watch_result = None;
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move { runtime.trigger_watch_check_sync() });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |this, cx| {
                this.checking = false;
                this.watch_result = Some(match result {
                    Ok(action) => (true, action.message),
                    Err(err) => (false, err.message),
                });
                this.refresh(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn connections(&self, cx: &mut Context<'_, Self>) -> Div {
        let auth = self.app.as_ref().map(|app| &app.auth);
        let backend = auth
            .map(|a| a.keyring_backend.as_str())
            .filter(|b| !b.is_empty())
            .unwrap_or(if cfg!(windows) {
                "OS keyring"
            } else {
                "Mounted credentials"
            });
        let mut content = section_card(
            IconName::Network,
            "Connections",
            &format!("{backend} · Credential readiness checked locally"),
        );
        if self.credentials.is_none() {
            content = content.child(note(READ_ONLY));
        }
        for service in Service::ALL {
            let status = service.state(auth);
            let mut section = block()
                .child(
                    row()
                        .justify_between()
                        .flex_wrap()
                        .child(title(service.name()))
                        .child(
                            note(format!(
                                "{}{}",
                                status.status.label(),
                                if status.source == CredentialSource::Unset {
                                    String::new()
                                } else {
                                    format!(" · {}", status.source.label())
                                }
                            ))
                            .when(status.status == ConnectionStatus::Configured, |label| {
                                label.text_color(tone(Tone::Success))
                            }),
                        ),
                )
                .child(note(status.detail.to_owned()));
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
                                if form.revealed[i] { "Hide" } else { "Show" },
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
                                    "Clear Saved Credential",
                                    !form.saving && status.has_keyring_entry,
                                    cx.listener(move |this, _, _, cx| {
                                        this.update_credentials(CredentialEdit::Clear(service), cx);
                                    }),
                                )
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
                content = content.child(note("Saving credentials…"));
            }
            if let Some(result) = &form.result {
                content = content.child(feedback(result));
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
                    .w(px(field.input_width()))
                    .max_w_full()
                    .child(self.timers[field as usize].clone()),
            )
    }

    fn schedule_flags_editable(&self) -> bool {
        self.app.is_some() && !self.saving_schedule
    }

    fn set_schedule_flag(&mut self, toggle: Toggle, checked: bool, cx: &mut Context<'_, Self>) {
        if self.schedule_flags_editable() {
            self.flags.set(toggle, checked);
            self.refresh_dirty(cx);
            self.schedule_result = None;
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
                let state = if checked { "On" } else { "Off" };
                let suffix = if checked == ScheduleFlags::from_dto(&app.schedule).selected(toggle) {
                    ""
                } else {
                    " (draft)"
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
            .child(row().flex_wrap().justify_between()
                .child(self.toggle_control("watch-toggle", "Live Feed Watch", Toggle::Watch, cx))
                .when_some(watch, |row, status| row.when(
                    status.state != LiveWatchState::Disabled || self.flags.watch,
                    |row| row.child(note(status.state.display_label())),
                )))
            .child(row().flex_wrap().items_end().gap_3()
                .child(self.timer_input(
                    format!("Poll minutes ({MIN_WATCH_INTERVAL_MINUTES}–{MAX_WATCH_INTERVAL_MINUTES})"),
                    TimerField::WatchMinutes,
                ))
                .child(button("watch-check", if self.checking { "Checking…" } else { "Check Now" },
                    !self.checking && watch_can_check(watch),
                    cx.listener(|this, _, _, cx| this.check_watch(cx)))));
        if let Some(watch) = watch {
            if let Some(err) = &watch.last_error {
                watch_card = watch_card.child(feedback(&(false, err.clone())));
            } else if watch.enabled {
                watch_card = watch_card.child(note(format!(
                    "Last {} · Next {} · {} new posts this session",
                    display_stamp(watch.last_check_at.as_deref().unwrap_or("pending")),
                    display_stamp(watch.next_check_at.as_deref().unwrap_or("—")),
                    watch.total_new_posts,
                )));
            }
        }
        if let Some(result) = &self.watch_result {
            watch_card = watch_card.child(feedback(result));
        }
        watch_card
    }

    fn schedule_rule(&self, cleanup: bool, cx: &mut Context<'_, Self>) -> Div {
        let (id, label, toggle, times, interval) = if cleanup {
            (
                "cleanup-toggle",
                "Scheduled Cleanup",
                Toggle::Cleanup,
                TimerField::CleanupTimes,
                TimerField::CleanupHours,
            )
        } else {
            (
                "sync-toggle",
                "Scheduled Sync",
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
        let mut rule =
            block()
                .child(
                    row()
                        .flex_wrap()
                        .justify_between()
                        .child(self.toggle_control(id, label, toggle, cx))
                        .children(next.map(|s| note(format!("Next {}", display_stamp(s))))),
                )
                .child(
                    row()
                        .flex_wrap()
                        .items_end()
                        .gap_3()
                        .child(self.timer_input("Times (HH:MM)", times))
                        .child(self.timer_input(
                            format!("Interval hours (0–{MAX_INTERVAL_HOURS})"),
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
                rule = rule.child(feedback(&(
                    false,
                    "Unsaved cleanup changes. Select Save Schedule to apply.".to_owned(),
                )));
            }
            if let Some(mode) = view.mode {
                rule = rule.child(note(format!("Saved mode: {mode} (config.toml)")));
            }
            rule = rule.child(note(view.state));
            if view.warning {
                rule = rule.child(feedback(&(false, ARCHIVE_WARNING.to_owned())));
            }
        }
        rule
    }

    fn schedule(&self, cx: &mut Context<'_, Self>) -> Div {
        let mut result = section_card(
            IconName::Calendar,
            "Schedule",
            "Choose when Studio checks your feed, syncs photos and runs cleanup.",
        )
        .child(self.watch_card(cx))
        .child(self.schedule_rule(false, cx))
        .child(self.schedule_rule(true, cx));
        if cfg!(windows) {
            result = result.child(
                block()
                    .items_start()
                    .child(title("Startup and window"))
                    .child(self.toggle_control(
                        "at-login",
                        "Start in the tray when I sign in to Windows",
                        Toggle::StartAtLogin,
                        cx,
                    ))
                    .child(self.toggle_control(
                        "close-to-tray",
                        "Keep Studio in the tray when I close the window",
                        Toggle::CloseToTray,
                        cx,
                    )),
            );
        } else {
            result = result.child(
                block().child(title("Startup and window")).child(note(
                    "Recurring jobs run while Studio is open. Linux Studio has no tray or login launcher and quits when you close the window.",
                )),
            );
        }
        if let Some(status) = &self.schedule_result {
            result = result.child(feedback(status));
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
                            "Saving…"
                        } else {
                            "Save Schedule"
                        },
                        self.schedule_dirty && !self.saving_schedule,
                        cx.listener(|this, _, _, cx| this.save_schedule(cx)),
                    )
                    .primary(),
                )
                .child(button(
                    "schedule-revert",
                    "Revert Draft",
                    self.schedule_dirty && !self.saving_schedule,
                    cx.listener(|this, _, _, cx| this.revert_schedule(cx)),
                ))
                .when(self.schedule_dirty, |row| {
                    row.child(note("Unsaved preferences"))
                }),
        )
    }

    fn local_paths(app: &AppStateDto) -> Div {
        section_card(
            IconName::HardDrive,
            "Local files",
            "Studio stores its settings and photo history on this computer.",
        )
        .child(
            block()
                .child(title("Configuration file"))
                .child(note(app.config_path.clone()).min_w_0().whitespace_normal()),
        )
        .child(
            block()
                .child(title("Local database"))
                .child(note(app.db_path.clone()).min_w_0().whitespace_normal()),
        )
    }
}

impl Render for SettingsPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let schedule = self.schedule(cx);
        let connections = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(self.connections(cx))
            .children(self.app.as_ref().map(Self::local_paths));
        let sections = if super::content_viewport(window).width >= px(1080.) {
            div()
                .flex()
                .items_start()
                .gap_4()
                .child(schedule.flex_1().min_w_0())
                .child(connections.flex_1().min_w_0())
        } else {
            div()
                .flex()
                .flex_col()
                .gap_4()
                .child(schedule)
                .child(connections)
        };
        div()
            .id("settings-scroll")
            .size_full()
            .bg(tone(Tone::Canvas))
            .text_color(tone(Tone::Text))
            .child(
                div()
                    .w_full()
                    .max_w(px(1320.))
                    .mx_auto()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .p_5()
                    .pt_1()
                    .child(sections),
            )
            .overflow_y_scrollbar()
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

fn note(text: impl IntoElement) -> Div {
    div().text_sm().text_color(tone(Tone::Muted)).child(text)
}

fn feedback((ok, text): &(bool, String)) -> Div {
    note(text.clone()).text_color(tone(if *ok { Tone::Success } else { Tone::Warning }))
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
