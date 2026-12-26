//! GPUI Settings: local accounts, preferences, schedules and diagnostics.
use std::rc::Rc;
use std::sync::Arc;

use crate::desktop::gpui_ui::locale::{message, tr};
use crate::desktop::gpui_ui::theme::{FontRole, card, paint_scope, with_role_font};
use gpui::{
    App, ClickEvent, Context, Div, Entity, IntoElement, Render, Subscription, Window, div,
    prelude::*, px,
};
use gpui_component::{
    ActiveTheme, Disableable, Icon, IconName, InteractiveElementExt as _, WindowExt as _,
    button::{Button, ButtonVariants},
    collapsible::Collapsible,
    dialog::DialogId,
    empty::{Empty, EmptyDescription, EmptyHeader},
    input::{InputEvent, InputState},
    scroll::{ScrollableElement as _, ScrollableMask},
    select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState},
    skeleton::Skeleton,
    switch::Switch,
};
use w2g_core::config_profiles::{
    MAX_INTERVAL_HOURS, MAX_WATCH_INTERVAL_MINUTES, MIN_WATCH_INTERVAL_MINUTES,
};
use w2g_core::shutdown::StopEvent;

use super::activity::{DIAGNOSTICS_DISCLOSURE, diagnostics_clipboard};
use super::appearance::Choice;
use super::google_auth::{
    GoogleAuthDialogPhase, GoogleAuthDriver, GoogleDialogActions, GoogleSignInFlow,
    LiveGoogleAuthDriver, render_google_auth_dialog,
};
use super::notices::{NoticeEvent, NoticeLevel, NoticeSource, NoticeText, Notices};
use super::preferences::{Edit, FontCatalog, Language, Style, Typeface};
use super::theme::Preference;
use super::weibo_qr::{
    DialogAction, LiveWeiboQrDriver, QrDialogPhase, QrFailure, QrSignInDriver, QrSignInFlow,
    QrStepUpdate, render_qr_dialog, run_qr_signin_worker,
};
use super::{secret_input, studio_input};
use crate::desktop::{
    config_service::{CLEANUP_SETTINGS_CHANGED, validate_schedule_req},
    runtime::DesktopRuntime,
    types::{
        AppStateDto, AuthStatusDto, BackendErrorKind, CleanupScheduleChange,
        CleanupScheduleSnapshot, CleanupScopeDto, ConnectionStatus, CredentialSource,
        CredentialsUpdateReq, CredentialsUpdateResp, GeneralSettings, GeneralUpdateReq,
        LiveWatchState, LiveWatchStatusDto, ScheduleDto, ScheduleUpdateReq, ScheduledCleanup,
    },
};
use crate::platform::desktop_config::CleanupModeSettings;
use w2g_core::text::vietnamese_fold;

const READ_ONLY: &str = "Credentials are read-only on Linux. Mount owner-only credential files in a private directory, set W2G_CREDENTIALS_DIR or CREDENTIALS_DIRECTORY, and restart Studio.";
const ARCHIVE_WARNING: &str = "Archive to Trash covers all tracked uploads in Archive, including photos you archived manually. Search album exclusions don't limit it.";

const WATCH_CHECK_LABEL: &str = "Check Now";
const CLEANUP_MODE_LABEL: &str = "Cleanup mode";
const COPY_THEME_LABEL: &str = "Copy theme JSON";
const PREVIEW_THEME_LABEL: &str = "Preview from clipboard";
const RESET_STYLE_LABEL: &str = "Reset to defaults";
const DEFAULT_FONT_LABEL: &str = "Default font";
const FONT_AREAS_LABEL: &str = "Fonts by area";
const INHERIT_FONT_LABEL: &str = "Use default font";
const TEXT_SIZES: [(u8, &str); 3] = [(14, "Small"), (16, "Default"), (18, "Large")];
#[derive(Clone)]
struct PickerItem<T> {
    value: T,
    label: &'static str,
}

impl<T: Copy + PartialEq> SelectItem for PickerItem<T> {
    type Value = T;

    fn title(&self) -> gpui::SharedString {
        self.label.into()
    }

    fn value(&self) -> &T {
        &self.value
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let label = self.label;
        div()
            .debug_selector(move || format!("style-option-{label}"))
            .child(label)
    }
}

type ThemeList = SearchableVec<PickerItem<Choice>>;
type SchemeList = Vec<PickerItem<Preference>>;
type AppearanceList<T> = SearchableVec<PickerItem<T>>;
type FontList = SearchableVec<FontItem>;
type CleanupModeList = Vec<CleanupModeItem>;

#[derive(Clone)]
struct CleanupModeItem {
    value: ScheduledCleanup,
    label: &'static str,
}

impl SelectItem for CleanupModeItem {
    type Value = ScheduledCleanup;

    fn title(&self) -> gpui::SharedString {
        self.label.into()
    }

    fn value(&self) -> &ScheduledCleanup {
        &self.value
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let value = self.value;
        div()
            .debug_selector(move || format!("cleanup-mode-option-{}", value.as_str()))
            .child(self.label)
    }
}

fn cleanup_mode_items(language: Language) -> CleanupModeList {
    [
        (ScheduledCleanup::SearchAndTrash, "Search & Trash"),
        (ScheduledCleanup::ArchiveToTrash, "Archive to Trash"),
        (ScheduledCleanup::Both, "Search & Trash + Archive to Trash"),
    ]
    .map(|(value, label)| CleanupModeItem {
        value,
        label: language.translate(label),
    })
    .to_vec()
}

fn saved_cleanup(dto: &ScheduleDto) -> CleanupScheduleSnapshot {
    CleanupScheduleSnapshot {
        mode: dto
            .cleanup_scope
            .map_or_else(CleanupModeSettings::default, |scope| CleanupModeSettings {
                mode: scope.configured_mode,
                archive_allowed: scope.archive_allowed,
            }),
        enabled: dto.auto_trash_enabled,
        times: dto.auto_trash_times.clone(),
        interval_hours: dto.auto_trash_interval_hours,
    }
}

#[derive(Clone)]
struct FontItem {
    value: Option<Typeface>,
    label: gpui::SharedString,
    unavailable: bool,
}

impl SelectItem for FontItem {
    type Value = Option<Typeface>;

    fn title(&self) -> gpui::SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Option<Typeface> {
        &self.value
    }

    fn disabled(&self) -> bool {
        self.unavailable
    }
}

struct AppearancePickers {
    theme: Entity<SelectState<ThemeList>>,
    scheme: Entity<SelectState<SchemeList>>,
    interface_language: Entity<SelectState<AppearanceList<Language>>>,
    text_size: Entity<SelectState<AppearanceList<u8>>>,
    font: FontPicker,
    role_fonts: [FontPicker; 4],
    language: Language,
}

struct FontPicker {
    state: Entity<SelectState<FontList>>,
    missing: Option<Typeface>,
}

impl FontPicker {
    fn new(
        style: &Style,
        role: Option<FontRole>,
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
    ) -> Self {
        let current = font_choice(style, role);
        let catalog = FontCatalog::get(cx);
        let missing = missing_font(catalog, current);
        let items = font_items(style.language.resolved(), catalog, role, missing.as_ref());
        let state = cx.new(|cx| {
            let mut state = SelectState::new(items, None, window, cx).searchable(true);
            state.set_selected_value(&current.cloned(), window, cx);
            state
        });
        Self { state, missing }
    }

    fn sync(
        &mut self,
        style: &Style,
        role: Option<FontRole>,
        language_changed: bool,
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
    ) {
        let current = font_choice(style, role);
        let catalog = FontCatalog::get(cx);
        let missing = missing_font(catalog, current);
        if language_changed || self.missing != missing {
            let items = font_items(style.language.resolved(), catalog, role, missing.as_ref());
            self.missing = missing;
            self.state
                .update(cx, |state, cx| state.set_items(items, window, cx));
        }
        // Kit clears the search query on programmatic selection, so leave it alone unless changed.
        if self.state.read(cx).selected_value().map(Option::as_ref) != Some(current) {
            self.state.update(cx, |state, cx| {
                state.set_selected_value(&current.cloned(), window, cx);
            });
        }
    }

    fn row(&self, label: &'static str, id: &'static str) -> Div {
        picker_row(
            label,
            id,
            Select::new(&self.state)
                .id(id)
                .w_full()
                .accessibility_label(tr(label))
                .search_placeholder(tr("Search fonts")),
        )
    }
}

fn font_choice(style: &Style, role: Option<FontRole>) -> Option<&Typeface> {
    role.map_or(Some(&style.font), |role| style.font_override(role))
}

fn missing_font(catalog: &FontCatalog, value: Option<&Typeface>) -> Option<Typeface> {
    value.filter(|font| font.unavailable(catalog)).cloned()
}

fn font_items(
    language: Language,
    catalog: &FontCatalog,
    role: Option<FontRole>,
    missing: Option<&Typeface>,
) -> FontList {
    let inherit = role.map(|_| FontItem {
        value: None,
        label: language.translate(INHERIT_FONT_LABEL).into(),
        unavailable: false,
    });
    let installed = catalog.choices().map(|value| {
        let label = match &value {
            Typeface::System => language.translate("System").into(),
            _ => value.family(),
        };
        FontItem {
            value: Some(value),
            label,
            unavailable: false,
        }
    });
    let missing = missing.map(|font| FontItem {
        value: Some(font.clone()),
        label: language
            .translate(if role.is_some() {
                "Missing font: {} (using default)"
            } else {
                "Missing font: {} (using System)"
            })
            .replacen("{}", font.family().as_str(), 1)
            .into(),
        unavailable: true,
    });
    SearchableVec::new(
        inherit
            .into_iter()
            .chain(installed)
            .chain(missing)
            .collect::<Vec<_>>(),
    )
}

fn role_label(role: FontRole) -> (&'static str, &'static str) {
    match role {
        FontRole::Headings => ("Headings", "style-font-headings"),
        FontRole::Navigation => ("Navigation", "style-font-navigation"),
        FontRole::Body => ("Body and forms", "style-font-body"),
        FontRole::Data => ("Tables and logs", "style-font-data"),
    }
}

fn font_search_labels() -> impl Iterator<Item = &'static str> {
    [DEFAULT_FONT_LABEL, FONT_AREAS_LABEL, INHERIT_FONT_LABEL]
        .into_iter()
        .chain(FontRole::ALL.into_iter().map(|role| role_label(role).0))
}

fn scheme_items(language: Language) -> SchemeList {
    [
        (Preference::System, "System"),
        (Preference::Light, "Light"),
        (Preference::Dark, "Dark"),
    ]
    .map(|(value, label)| PickerItem {
        value,
        label: language.translate(label),
    })
    .to_vec()
}

fn theme_items(language: Language) -> ThemeList {
    let classic = PickerItem {
        value: Choice::Classic,
        label: language.translate("Classic"),
    };
    let items = std::iter::once(classic)
        .chain(Choice::variants().map(|variant| PickerItem {
            value: variant.id,
            label: variant.name,
        }))
        .collect::<Vec<_>>();
    SearchableVec::new(items)
}

fn appearance_items<T: Copy + PartialEq>(
    options: &[(T, &'static str)],
    language: Language,
) -> AppearanceList<T> {
    SearchableVec::new(
        options
            .iter()
            .map(|&(value, label)| PickerItem {
                value,
                label: language.translate(label),
            })
            .collect::<Vec<_>>(),
    )
}

fn new_appearance_picker<T: Copy + PartialEq + 'static>(
    items: AppearanceList<T>,
    selected: T,
    field: fn(&mut Style) -> &mut T,
    window: &mut Window,
    cx: &mut Context<'_, SettingsPane>,
    subscriptions: &mut Vec<Subscription>,
) -> Entity<SelectState<AppearanceList<T>>> {
    let picker = cx.new(|cx| {
        let mut state = SelectState::new(items, None, window, cx).searchable(true);
        state.set_selected_value(&selected, window, cx);
        state
    });
    subscriptions.push(cx.subscribe(
        &picker,
        move |pane, _, event: &SelectEvent<AppearanceList<T>>, cx| {
            if let SelectEvent::Confirm(Some(next)) = event {
                let mut style = Style::current(cx);
                let selected = field(&mut style);
                if *selected != *next {
                    *selected = *next;
                    pane.preview(style, cx);
                }
            }
        },
    ));
    picker
}

fn sync_appearance_picker<T: Copy + PartialEq + 'static>(
    picker: &Entity<SelectState<AppearanceList<T>>>,
    value: T,
    translated: Option<AppearanceList<T>>,
    window: &mut Window,
    cx: &mut Context<'_, SettingsPane>,
) {
    if translated.is_some() || picker.read(cx).selected_value() != Some(&value) {
        picker.update(cx, |state, cx| {
            if let Some(items) = translated {
                state.set_items(items, window, cx);
            }
            if state.selected_value() != Some(&value) {
                state.set_selected_value(&value, window, cx);
            }
        });
    }
}

impl AppearancePickers {
    fn new(
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
        subscriptions: &mut Vec<Subscription>,
    ) -> Self {
        let style = Style::current(cx);
        let language = style.language.resolved();
        let scheme = cx.new(|cx| {
            let mut state = SelectState::new(scheme_items(language), None, window, cx);
            state.set_selected_value(&style.theme, window, cx);
            state
        });
        let theme = cx.new(|cx| {
            let mut state =
                SelectState::new(theme_items(language), None, window, cx).searchable(true);
            state.set_selected_value(&style.palette, window, cx);
            state
        });
        let interface_language = new_appearance_picker(
            appearance_items(Language::CHOICES, language),
            style.language,
            |style| &mut style.language,
            window,
            cx,
            subscriptions,
        );
        let text_size = new_appearance_picker(
            appearance_items(&TEXT_SIZES, language),
            style.size,
            |style| &mut style.size,
            window,
            cx,
            subscriptions,
        );
        let font = FontPicker::new(&style, None, window, cx);
        let role_fonts = FontRole::ALL.map(|role| {
            let picker = FontPicker::new(&style, Some(role), window, cx);
            subscriptions.push(cx.subscribe(
                &picker.state,
                move |pane, _, event: &SelectEvent<FontList>, cx| {
                    if let SelectEvent::Confirm(Some(next)) = event {
                        let mut style = Style::current(cx);
                        if style.font_override(role) != next.as_ref() {
                            style.set_font_override(role, next.clone());
                            pane.preview(style, cx);
                        }
                    }
                },
            ));
            picker
        });
        subscriptions.push(cx.subscribe(
            &scheme,
            |pane, _, event: &SelectEvent<SchemeList>, cx| {
                if let SelectEvent::Confirm(Some(next)) = event {
                    let mut style = Style::current(cx);
                    if style.theme != *next {
                        style.theme = *next;
                        pane.preview(style, cx);
                    }
                }
            },
        ));
        subscriptions.push(
            cx.subscribe(&theme, |pane, _, event: &SelectEvent<ThemeList>, cx| {
                if let SelectEvent::Confirm(Some(next)) = event {
                    let mut style = Style::current(cx);
                    if style.palette != *next {
                        style.palette = *next;
                        pane.preview(style, cx);
                    }
                }
            }),
        );
        subscriptions.push(cx.subscribe(
            &font.state,
            |pane, _, event: &SelectEvent<FontList>, cx| {
                if let SelectEvent::Confirm(Some(Some(next))) = event {
                    let mut style = Style::current(cx);
                    if style.font != *next {
                        style.font = next.clone();
                        pane.preview(style, cx);
                    }
                }
            },
        ));
        Self {
            theme,
            scheme,
            interface_language,
            text_size,
            font,
            role_fonts,
            language,
        }
    }

    fn sync(&mut self, style: &Style, window: &mut Window, cx: &mut Context<'_, SettingsPane>) {
        let language = style.language.resolved();
        let language_changed = self.language != language;
        if language_changed {
            self.language = language;
            self.scheme.update(cx, |state, cx| {
                state.set_items(scheme_items(language), window, cx);
            });
            self.theme.update(cx, |state, cx| {
                state.set_items(theme_items(language), window, cx);
            });
        }
        // set_selected_value clears a Kit search. Do not call it on passive renders.
        if self.theme.read(cx).selected_value() != Some(&style.palette) {
            self.theme.update(cx, |state, cx| {
                state.set_selected_value(&style.palette, window, cx);
            });
        }
        if self.scheme.read(cx).selected_value() != Some(&style.theme) {
            self.scheme.update(cx, |state, cx| {
                state.set_selected_value(&style.theme, window, cx);
            });
        }
        sync_appearance_picker(
            &self.interface_language,
            style.language,
            language_changed.then(|| appearance_items(Language::CHOICES, language)),
            window,
            cx,
        );
        sync_appearance_picker(
            &self.text_size,
            style.size,
            language_changed.then(|| appearance_items(&TEXT_SIZES, language)),
            window,
            cx,
        );
        self.font.sync(style, None, language_changed, window, cx);
        for role in FontRole::ALL {
            self.role_fonts[role.index()].sync(style, Some(role), language_changed, window, cx);
        }
    }
}

fn picker_row(label: &'static str, id: &'static str, select: impl IntoElement) -> Div {
    row()
        .w_full()
        .justify_between()
        .flex_wrap()
        .child(tr(label))
        .child(
            div()
                .w_48()
                .max_w_full()
                .debug_selector(move || id.to_owned())
                .child(select),
        )
}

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

impl Toggle {
    const fn is_general(self) -> bool {
        matches!(self, Self::StartAtLogin | Self::CloseToTray)
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct SettingsFlags {
    watch: bool,
    sync: bool,
    cleanup: bool,
    start_at_login: bool,
    close_to_tray: bool,
}

impl SettingsFlags {
    fn from_dto(dto: &ScheduleDto) -> Self {
        Self {
            watch: dto.live_watch_enabled,
            sync: dto.auto_sync_enabled,
            cleanup: dto.auto_trash_enabled,
            start_at_login: dto.run_at_login,
            close_to_tray: dto.close_to_tray,
        }
    }

    fn general(self) -> GeneralSettings {
        GeneralSettings {
            run_at_login: self.start_at_login,
            close_to_tray: self.close_to_tray,
        }
    }

    fn bind_general(&mut self, general: GeneralSettings) {
        self.start_at_login = general.run_at_login;
        self.close_to_tray = general.close_to_tray;
    }

    fn schedule_changed(self, saved: Self) -> bool {
        (self.watch, self.sync, self.cleanup) != (saved.watch, saved.sync, saved.cleanup)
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

#[derive(Debug)]
enum ScheduleProblem {
    Label(&'static str),
    Invalid(String),
    Backend(String),
}

impl ScheduleProblem {
    fn display(&self) -> String {
        match self {
            Self::Label(key) => tr(key).to_owned(),
            Self::Invalid(cause) => {
                message("Check schedule times (HH:MM) and intervals: {}", &[cause])
            }
            Self::Backend(cause) => cause.clone(),
        }
    }
}

fn timer_req(
    flags: SettingsFlags,
    cleanup_change: Option<CleanupScheduleChange>,
    text: [impl AsRef<str>; 5],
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
    let raw = ScheduleUpdateReq {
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
            Self::Weibo => tr(
                "A personal cookie is required for Live Feed Watch and weibo-follow. Use Sign in with QR for an isolated session, or paste a Cookie header.",
            ),
            Self::GooglePhotos => tr(
                "Required for uploads and maintenance. Use Connect Google Photos to sign in with an Embedded Setup token, or paste GP_AUTH_DATA manually.",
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
    }
}

struct CredentialsForm {
    inputs: [Entity<InputState>; 2],
    revealed: [bool; 2],
    dirty: bool,
    saving: bool,
    error: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
struct CleanupView {
    state: String,
    state_warning: bool,
    archive_warning: bool,
    unsaved: bool,
}

fn cleanup_view(
    app: Option<&AppStateDto>,
    selected_mode: ScheduledCleanup,
    draft_enabled: bool,
    unsaved: bool,
    draft_authorizes_archive: bool,
) -> CleanupView {
    let Some(app) = app else {
        return CleanupView {
            state: tr("Checking saved cleanup scope…").to_owned(),
            state_warning: false,
            archive_warning: false,
            unsaved,
        };
    };
    let Some(scope) = app.schedule.cleanup_scope else {
        return CleanupView {
            state: if app.config_error.is_some() {
                tr("Cleanup blocked: fix the errors in config.toml.")
            } else {
                tr("Saved cleanup scope is unavailable.")
            }
            .to_owned(),
            state_warning: true,
            archive_warning: selected_mode.includes_archive(),
            unsaved,
        };
    };
    let archive_warning = selected_mode.includes_archive();
    let archive_allowed = archive_warning && (scope.archive_allowed || draft_authorizes_archive);
    let archive_blocked = archive_warning && !archive_allowed;
    let (mut state, state_warning) = if !app.schedule.auto_trash_enabled && !draft_enabled {
        (tr("Saved schedule: Off").to_owned(), false)
    } else if !app.db_exists {
        (
            tr("Cleanup blocked: no local library database.").to_owned(),
            true,
        )
    } else if selected_mode.includes_search() {
        cleanup_search_state(&scope, archive_allowed)
    } else if archive_allowed {
        (
            tr("Sweeps tracked uploads currently in Google Photos Archive.").to_owned(),
            false,
        )
    } else {
        (String::new(), false)
    };
    if archive_blocked {
        if !state.is_empty() {
            state.push(' ');
        }
        state.push_str(tr(
            "Archive to Trash is blocked. Select an Archive mode and save to allow it.",
        ));
    }
    CleanupView {
        state,
        state_warning: state_warning || archive_blocked,
        archive_warning,
        unsaved,
    }
}

fn cleanup_search_state(scope: &CleanupScopeDto, archive_allowed: bool) -> (String, bool) {
    if scope.configured_search_sources == 0 {
        let text = if archive_allowed {
            tr(
                "Effective scope: Archive to Trash only. No search keywords or collections configured in config.toml.",
            )
        } else {
            tr("Cleanup blocked: add search keywords or collections in config.toml.")
        };
        (text.to_owned(), true)
    } else if scope.active_search_sources == 0 {
        let text = if archive_allowed {
            tr(
                "Effective scope: Archive to Trash only. No search source is allowed by the scheduled search rules in config.toml.",
            )
        } else {
            tr("Cleanup blocked: scheduled search rules in config.toml do not allow any source.")
        };
        (text.to_owned(), true)
    } else if scope.restricted_albums && scope.unrestricted_search_sources > 0 {
        let text = if scope.unrestricted_search_sources == 1 {
            message(
                "{} of {} search sources active; 1 spans all tracked albums and the other active sources are filtered.",
                &[
                    &scope.active_search_sources,
                    &scope.configured_search_sources,
                ],
            )
        } else {
            message(
                "{} of {} search sources active; {} span all tracked albums and the other active sources are filtered.",
                &[
                    &scope.active_search_sources,
                    &scope.configured_search_sources,
                    &scope.unrestricted_search_sources,
                ],
            )
        };
        (text, true)
    } else if scope.skipped_search_sources > 0 {
        (
            message(
                "{} of {} search sources active ({} skipped by scheduled search rules in config.toml).",
                &[
                    &scope.active_search_sources,
                    &scope.configured_search_sources,
                    &scope.skipped_search_sources,
                ],
            ),
            true,
        )
    } else {
        let text = match (scope.active_search_sources, scope.restricted_albums) {
            (1, true) => {
                tr("1 search source active (filtered by album rules in config.toml).").to_owned()
            }
            (1, false) => tr("1 search source active across all tracked albums.").to_owned(),
            (count, true) => message(
                "{} search sources active (filtered by album rules in config.toml).",
                &[&count],
            ),
            (count, false) => message(
                "{} search sources active across all tracked albums.",
                &[&count],
            ),
        };
        (text, false)
    }
}

fn watch_check_summary(status: &LiveWatchStatusDto) -> String {
    let last = status
        .last_check_at
        .as_deref()
        .map_or_else(|| tr("Pending").to_owned(), display_stamp);
    let next = status
        .next_check_at
        .as_deref()
        .map_or_else(|| "—".to_owned(), display_stamp);
    if status.total_new_posts == 1 {
        message(
            "Last {} · Next {} · 1 new post this session",
            &[&last, &next],
        )
    } else {
        message(
            "Last {} · Next {} · {} new posts this session",
            &[&last, &next, &status.total_new_posts],
        )
    }
}

fn watch_can_check(status: Option<&LiveWatchStatusDto>) -> bool {
    status.is_some_and(|s| s.enabled && s.state != LiveWatchState::Polling)
}

fn schedule_status_slot(
    id: &'static str,
    text: String,
    color: gpui::Hsla,
    scroll: &gpui::ScrollHandle,
    focus: &gpui::FocusHandle,
    cx: &App,
) -> Div {
    let keyboard = scroll.clone();
    let focus_accent = cx.theme().primary;
    div()
        .relative()
        .h(gpui::rems(3.))
        .min_w_0()
        .child(
            div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .role(gpui::Role::Status)
                .aria_label(text.clone())
                .track_focus(focus)
                .size_full()
                .min_w_0()
                .border_1()
                .border_color(gpui::transparent_black())
                .focus_visible(move |style| style.border_color(focus_accent))
                .pr_3()
                .text_sm()
                .text_color(color)
                .overflow_x_hidden()
                .overflow_y_scroll()
                .track_scroll(scroll)
                .on_key_down(move |event: &gpui::KeyDownEvent, window, cx| {
                    if event.keystroke.modifiers != gpui::Modifiers::default() {
                        return;
                    }
                    let page = keyboard.bounds().size.height;
                    let step = match event.keystroke.key.as_str() {
                        "pageup" => page,
                        "pagedown" => -page,
                        _ => return,
                    };
                    let offset = keyboard.offset();
                    let y = (offset.y + step).clamp(-keyboard.max_offset().y, px(0.));
                    if y != offset.y {
                        keyboard.set_offset(gpui::point(offset.x, y));
                        window.refresh();
                    }
                    cx.stop_propagation();
                })
                .child(text),
        )
        // Own a wheel step only when this nested status can actually move.
        // The Kit capture mask bubbles at either edge and for short content.
        .child(ScrollableMask::new(gpui::Axis::Vertical, scroll).id(id))
        .vertical_scrollbar(scroll)
}

/// All data access uses the current typed runtime API on a background task.
pub(crate) struct SettingsPane {
    search: Entity<InputState>,
    pickers: AppearancePickers,
    show_role_fonts: bool,
    section: Section,
    last_visible_sections: Vec<Section>,
    section_focus: [gpui::FocusHandle; Section::ALL.len()],
    original: Option<Style>,
    appearance_error: Option<&'static str>,
    runtime: DesktopRuntime,
    app: Option<AppStateDto>,
    timers: [Entity<InputState>; 5],
    flags: SettingsFlags,
    cleanup_mode_choice: ScheduledCleanup,
    confirm_archive_mode: bool,
    cleanup_saved: CleanupScheduleSnapshot,
    cleanup_mode_select: Entity<SelectState<CleanupModeList>>,
    cleanup_mode_language: Language,
    schedule_dirty: bool,
    saving_settings: Option<Section>,
    general_error: Option<String>,
    last_valid_tray: Option<bool>,
    schedule_error: Option<ScheduleProblem>,
    form_scroll: gpui::ScrollHandle,
    schedule_status_scroll: gpui::ScrollHandle,
    schedule_status_focus: gpui::FocusHandle,
    credentials: Option<CredentialsForm>,
    qr_signin: Option<QrSignInFlow>,
    qr_trigger_focus: gpui::FocusHandle,
    qr_generation: u64,
    qr_driver: Arc<dyn QrSignInDriver>,
    google_signin: Option<GoogleSignInFlow>,
    google_trigger_focus: gpui::FocusHandle,
    google_generation: u64,
    google_driver: Arc<dyn GoogleAuthDriver>,
    #[cfg(all(test, feature = "gpui-ui-test"))]
    google_save_gate: Option<async_channel::Receiver<()>>,
    checking: bool,
    watch_error: Option<String>,
    watch_status_scroll: gpui::ScrollHandle,
    watch_status_focus: gpui::FocusHandle,
    notices: Option<Entity<Notices>>,
    refreshing: bool,
    refresh_again: bool,
    save_generation: u64,
    _subscriptions: Vec<Subscription>,
}

impl gpui::EventEmitter<NoticeEvent> for SettingsPane {}

impl SettingsPane {
    pub(crate) fn new(
        runtime: DesktopRuntime,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        super::StudioRoot::init_kit(cx);
        let timers = TimerField::ALL.map(|field| {
            cx.new(|cx| {
                let mut input = InputState::new(window, cx).placeholder(tr(field.placeholder()));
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
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Search settings")));
        subscriptions.push(cx.subscribe(&search, |pane, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                pane.search_changed(cx);
            }
        }));
        let pickers = AppearancePickers::new(window, cx, &mut subscriptions);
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
                revealed: [false; 2],
                dirty: false,
                saving: false,
                error: None,
            }
        });
        let schedule_status_scroll = gpui::ScrollHandle::default();
        let schedule_status_focus = cx.focus_handle().tab_stop(true);
        let watch_status_scroll = gpui::ScrollHandle::default();
        let watch_status_focus = cx.focus_handle().tab_stop(true);
        for (focus, scroll) in [
            (&schedule_status_focus, &schedule_status_scroll),
            (&watch_status_focus, &watch_status_scroll),
        ] {
            let scroll = scroll.clone();
            subscriptions.push(cx.on_focus(focus, window, move |pane, window, cx| {
                pane.reveal_schedule_status(&scroll, window, cx);
            }));
        }
        let mut pane = Self {
            search,
            pickers,
            show_role_fonts: false,
            section: Section::Connections,
            last_visible_sections: vec![Section::Connections],
            section_focus: std::array::from_fn(|_| cx.focus_handle()),
            original: None,
            appearance_error: None,
            runtime,
            app: None,
            timers,
            flags: SettingsFlags::default(),
            cleanup_mode_choice: ScheduledCleanup::default(),
            confirm_archive_mode: false,
            cleanup_saved: CleanupScheduleSnapshot::default(),
            cleanup_mode_select,
            cleanup_mode_language,
            schedule_dirty: false,
            saving_settings: None,
            general_error: None,
            last_valid_tray: None,
            schedule_error: None,
            form_scroll: gpui::ScrollHandle::default(),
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
            #[cfg(all(test, feature = "gpui-ui-test"))]
            google_save_gate: None,
            checking: false,
            watch_error: None,
            watch_status_scroll,
            watch_status_focus,
            notices: None,
            refreshing: false,
            refresh_again: false,
            save_generation: 0,
            _subscriptions: subscriptions,
        };
        pane.refresh(window, cx);
        pane
    }

    fn new_cleanup_mode_picker(
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        subscriptions: &mut Vec<Subscription>,
    ) -> (Entity<SelectState<CleanupModeList>>, Language) {
        let cleanup_mode_language = Style::current(cx).language.resolved();
        let cleanup_mode_choice = ScheduledCleanup::default();
        let cleanup_mode_select = cx.new(|cx| {
            let mut state =
                SelectState::new(cleanup_mode_items(cleanup_mode_language), None, window, cx);
            state.set_selected_value(&cleanup_mode_choice, window, cx);
            state
        });
        subscriptions.push(cx.subscribe(
            &cleanup_mode_select,
            |pane, _, event: &SelectEvent<CleanupModeList>, cx| {
                if let SelectEvent::Confirm(Some(next)) = event {
                    if pane.schedule_flags_editable() {
                        let confirm_archive = *next == pane.cleanup_saved.mode.mode
                            && next.includes_archive()
                            && !pane.cleanup_saved.mode.archive_allowed;
                        if pane.cleanup_mode_choice != *next
                            || pane.confirm_archive_mode != confirm_archive
                        {
                            pane.cleanup_mode_choice = *next;
                            pane.confirm_archive_mode = confirm_archive;
                            pane.refresh_dirty(cx);
                            pane.schedule_error = None;
                            clear_notice(NoticeSource::Schedule, cx);
                            cx.notify();
                        }
                    } else {
                        // Snap the Select widget back to the accepted draft mode on the next render.
                        cx.notify();
                    }
                }
            },
        ));
        (cleanup_mode_select, cleanup_mode_language)
    }

    fn reveal_schedule_status(
        &self,
        status: &gpui::ScrollHandle,
        window: &Window,
        cx: &Context<'_, Self>,
    ) {
        let viewport = self.form_scroll.bounds();
        let target = status.bounds();
        if viewport.size.height <= px(0.) || target.size.height <= px(0.) {
            return;
        }
        let dy = if target.top() < viewport.top() || target.size.height > viewport.size.height {
            viewport.top() - target.top()
        } else {
            (viewport.bottom() - target.bottom()).min(px(0.))
        };
        let previous = self.form_scroll.offset();
        let y = (previous.y + dy).clamp(-self.form_scroll.max_offset().y, px(0.));
        if y != previous.y {
            self.form_scroll.set_offset(gpui::point(previous.x, y));
            // Focus listeners run after prepaint. Display the adjusted form
            // on the next frame, even when there is no further keyboard input.
            let pane = cx.entity_id();
            window.on_next_frame(move |_, app| app.notify(pane));
        }
    }

    pub(super) fn with_notices(mut self, notices: Entity<Notices>) -> Self {
        self.notices = Some(notices);
        self
    }

    pub(crate) fn refresh(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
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
        let task = cx.background_spawn(async move { runtime.app_state_sync() });
        cx.spawn_in(window, async move |view, cx| {
            let app = task.await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.refreshing = false;
                // Progress notifications request another read, not a dropped snapshot.
                // A save begun during the read can invalidate that snapshot.
                if this.save_generation == save_generation
                    && this.saving_settings.is_none()
                    && !this.credentials.as_ref().is_some_and(|c| c.saving)
                {
                    this.reconcile_schedule(&app.schedule, app.config_error.is_none(), window, cx);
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
            let previous = timer_values(previous);
            let next = timer_values(dto);
            for field in [
                TimerField::WatchMinutes,
                TimerField::SyncTimes,
                TimerField::SyncHours,
            ] {
                let index = field as usize;
                if self.timers[index].read(cx).value() == previous[index] {
                    self.timers[index].update(cx, |input, cx| {
                        input.set_value(next[index].clone(), window, cx);
                    });
                }
            }
        }

        // Cleanup confirmation is one atomic draft, protected by its saved snapshot.
        if !self.cleanup_schedule_dirty(cx) {
            self.bind_cleanup(dto);
            for (field, value) in [
                (TimerField::CleanupTimes, dto.auto_trash_times.join(", ")),
                (
                    TimerField::CleanupHours,
                    dto.auto_trash_interval_hours.to_string(),
                ),
            ] {
                self.timers[field as usize]
                    .update(cx, |input, cx| input.set_value(value, window, cx));
            }
        }
    }

    fn saved_tray(&self) -> Option<bool> {
        self.app
            .as_ref()
            .filter(|app| app.config_error.is_none())
            .map(|app| app.schedule.close_to_tray)
            .or(self.last_valid_tray)
    }

    fn saved_general(&self) -> Option<GeneralSettings> {
        Some(GeneralSettings {
            run_at_login: self.app.as_ref()?.schedule.run_at_login,
            close_to_tray: self.saved_tray()?,
        })
    }

    fn reconcile_general(&mut self, dto: &ScheduleDto, tray_valid: bool) {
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

    fn bind_schedule(
        &mut self,
        dto: &ScheduleDto,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.flags.watch = dto.live_watch_enabled;
        self.flags.sync = dto.auto_sync_enabled;
        self.bind_cleanup(dto);
        let saving = self.saving_settings.is_some();
        for (input, val) in self.timers.iter().zip(timer_values(dto)) {
            input.update(cx, |input, cx| {
                input.set_value(val, window, cx);
                input.set_disabled(saving, cx);
            });
        }
    }

    fn sync_cleanup_mode_picker(
        &mut self,
        style: &Style,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let language = style.language.resolved();
        if self.cleanup_mode_language != language {
            self.cleanup_mode_language = language;
            self.cleanup_mode_select.update(cx, |state, cx| {
                state.set_items(cleanup_mode_items(language), window, cx);
            });
        }
        if self.cleanup_mode_select.read(cx).selected_value() != Some(&self.cleanup_mode_choice) {
            let selected = self.cleanup_mode_choice;
            self.cleanup_mode_select.update(cx, |state, cx| {
                state.set_selected_value(&selected, window, cx);
            });
        }
    }

    fn refresh_dirty(&mut self, cx: &App) {
        self.schedule_dirty = self.app.as_ref().is_some_and(|app| {
            self.flags
                .schedule_changed(SettingsFlags::from_dto(&app.schedule))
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

    fn general_dirty(&self) -> bool {
        self.saved_general()
            .is_some_and(|saved| self.flags.general() != saved)
    }

    pub(crate) fn is_dirty(&self) -> bool {
        self.previewing()
            || self.general_dirty()
            || self.schedule_dirty
            || self.credentials.as_ref().is_some_and(|c| c.dirty)
    }

    pub(crate) fn revert(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.cancel_style(cx);
        self.revert_schedule(window, cx);
        self.revert_general(cx);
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

    fn revert_schedule(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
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

    fn revert_general(&mut self, cx: &mut Context<'_, Self>) {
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

    pub(crate) fn save(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let mut sections = self.visible_sections(cx);
        // The shortcut only submits an unambiguous visible form. Accounts
        // always uses its explicit per-service Save buttons.
        match (sections.next(), sections.next()) {
            (Some(Section::Schedule), None) => self.save_schedule(window, cx),
            (Some(Section::General), None) => self.save_general(window, cx),
            (Some(section), None) => {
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

    fn visible_sections(&self, cx: &App) -> impl Iterator<Item = Section> + use<> {
        let query = vietnamese_fold(self.search.read(cx).value().trim());
        query
            .is_empty()
            .then_some(self.section)
            .into_iter()
            .chain(search_sections(&query))
    }

    fn search_changed(&mut self, cx: &mut Context<'_, Self>) {
        let sections = self.visible_sections(cx).collect::<Vec<_>>();
        // A different result set has a different form. Do not carry its prior
        // scroll offset into the new content, or disturb scrolling within an
        // unchanged set when a query is refined.
        if sections != self.last_visible_sections {
            self.form_scroll.set_offset(gpui::Point::default());
            self.last_visible_sections = sections;
        }
        cx.notify();
    }

    fn reset_search(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        // Programmatic set_value does not emit InputEvent::Change.
        self.search
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.last_visible_sections.clear();
        self.last_visible_sections.push(self.section);
        self.form_scroll.set_offset(gpui::Point::default());
    }

    fn reset_secret(
        form: &mut CredentialsForm,
        service: Service,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let i = service.index();
        form.revealed[i] = false;
        form.inputs[i].update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.set_masked(true, window, cx);
        });
    }

    fn toggle_secret(&mut self, service: Service, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(form) = self.credentials.as_mut()
            && !form.saving
        {
            let i = service.index();
            form.revealed[i] = !form.revealed[i];
            form.inputs[i].update(cx, |input, cx| {
                input.set_masked(!form.revealed[i], window, cx);
            });
            cx.notify();
        }
    }

    fn cleanup_mode_edit(&self) -> Option<ScheduledCleanup> {
        (self.cleanup_mode_choice != self.cleanup_saved.mode.mode || self.confirm_archive_mode)
            .then_some(self.cleanup_mode_choice)
    }

    fn schedule_request(&self, cx: &App) -> Result<ScheduleUpdateReq, ScheduleProblem> {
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

    fn save_schedule(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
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
        self.begin_settings_save(Section::Schedule, cx);
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move { runtime.update_schedule_sync(&req) });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.finish_settings_save(cx);
                match result {
                    Ok(dto) => {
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

    fn begin_settings_save(&mut self, section: Section, cx: &mut Context<'_, Self>) {
        self.saving_settings = Some(section);
        self.save_generation = self.save_generation.wrapping_add(1);
        for input in &self.timers {
            input.update(cx, |input, cx| input.set_disabled(true, cx));
        }
    }

    fn finish_settings_save(&mut self, cx: &mut Context<'_, Self>) {
        self.saving_settings = None;
        for input in &self.timers {
            input.update(cx, |input, cx| input.set_disabled(false, cx));
        }
    }

    fn general_request(&self) -> Option<GeneralUpdateReq> {
        let saved = self.saved_general()?;
        let draft = self.flags.general();
        Some(GeneralUpdateReq {
            run_at_login: (draft.run_at_login != saved.run_at_login).then_some(draft.run_at_login),
            close_to_tray: (draft.close_to_tray != saved.close_to_tray)
                .then_some(draft.close_to_tray),
        })
    }

    fn save_general(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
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

    fn update_credentials(
        &mut self,
        edit: CredentialEdit,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(form) = self.credentials.as_mut().filter(|c| !c.saving) else {
            return;
        };
        let draft_values = form.inputs.each_ref().map(|input| input.read(cx).value());
        let drafts = draft_values.each_ref().map(AsRef::as_ref);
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
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.credentials_saved(edit, result, window, cx);
            });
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
        cx.spawn_in(window, async move |this, cx| {
            if matches!(answer.await, Ok(1)) {
                let _ = this.update_in(cx, |pane, window, cx| {
                    if generation == pane.save_generation {
                        pane.update_credentials(CredentialEdit::Clear(service), window, cx);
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
        window: &mut Window,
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
                    Self::reset_secret(form, Service::Weibo, window, cx);
                }
                if resp.updated_gp_auth {
                    Self::reset_secret(form, Service::GooglePhotos, window, cx);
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
        self.refresh(window, cx);
        cx.notify();
    }

    fn open_qr_signin(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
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
        let dialog_id = window.open_dialog(cx, move |dialog, _, cx| {
            let current_id = id_cell.get();
            if let Some(live_phase) = pane.upgrade().and_then(|entity| {
                entity
                    .read(cx)
                    .qr_signin
                    .as_ref()
                    .filter(|flow| current_id.is_none_or(|id| flow.dialog_id == id))
                    .map(|flow| flow.phase.clone())
            }) {
                *last_phase.borrow_mut() = live_phase;
            }
            let rendered_phase = last_phase.borrow().clone();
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
                Some(&rendered_phase),
                on_refresh,
                on_cancel,
                on_close,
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
        saved: Result<CredentialsUpdateResp, crate::desktop::types::BackendError>,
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

    fn open_google_signin(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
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
        let last_state = Rc::new(std::cell::RefCell::new((
            GoogleAuthDialogPhase::Input { error: None },
            false,
        )));
        let dialog_id = window.open_dialog(cx, move |dialog, window, cx| {
            let current_id = id_cell.get();
            if let Some((live_phase, live_revealed)) = pane.upgrade().and_then(|entity| {
                entity
                    .read(cx)
                    .google_signin
                    .as_ref()
                    .filter(|flow| current_id.is_none_or(|id| flow.dialog_id == id))
                    .map(|flow| (flow.phase.clone(), flow.revealed))
            }) {
                *last_state.borrow_mut() = (live_phase, live_revealed);
            }
            let (rendered_phase, rendered_revealed) = last_state.borrow().clone();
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
                toggle_reveal: make_action(Self::toggle_google_token_reveal),
                verify: make_action(Self::start_google_verify),
                back: make_action(Self::reset_google_signin_to_input),
                confirm: make_action(Self::confirm_google_signin_save),
                cancel: make_action(Self::close_google_signin),
                close: make_action(Self::dismiss_google_signin),
            };
            render_google_auth_dialog(
                dialog,
                &rendered_phase,
                &render_input,
                rendered_revealed,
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
            revealed: false,
            phase: GoogleAuthDialogPhase::Input { error: None },
            stop_event: StopEvent::new(),
            task: None,
            _input_sub: input_sub,
        });
        window.refresh();
        cx.notify();
    }

    fn toggle_google_token_reveal(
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
        flow.revealed = !flow.revealed;
        let revealed = flow.revealed;
        flow.token_input
            .update(cx, |input, cx| input.set_masked(!revealed, window, cx));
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
        flow.revealed = false;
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
                crate::desktop::runtime::GoogleAccountDecision,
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
                flow.revealed = false;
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
            crate::desktop::runtime::GoogleAccountDecision::Blocked(_)
        ) {
            return;
        }
        let generation = flow.generation;
        flow.phase = GoogleAuthDialogPhase::Saving;

        let runtime = self.runtime.clone();
        #[cfg(all(test, feature = "gpui-ui-test"))]
        let save_gate = self.google_save_gate.take();
        // Once the user commits the keyring write, run it to an authoritative completion rather
        // than letting a mid-save dismiss mask whether the OS keyring actually updated.
        let task = cx.spawn_in(window, async move |view, cx| {
            #[cfg(all(test, feature = "gpui-ui-test"))]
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
        saved: Result<CredentialsUpdateResp, crate::desktop::types::BackendError>,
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

    fn check_watch(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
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

    pub(super) fn open_section(
        &mut self,
        section: Section,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.section = section;
        self.reset_search(window, cx);
        cx.notify();
    }

    fn connections(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> Div {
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
        let mut content = section_card(
            IconName::Network,
            Section::Connections.label(),
            &subtitle,
            cx,
        )
        .debug_selector(|| "settings-connections-content".to_owned());
        if self.credentials.is_none() && !self.runtime.is_demo() {
            content = content.child(note(tr(READ_ONLY), cx));
        }
        for service in Service::ALL {
            content = content.child(self.service_connection_block(service, auth, window, cx));
        }
        if let Some(form) = self.credentials.as_ref() {
            if form.saving {
                content = content.child(note(tr("Saving credentials…"), cx));
            }
            if let Some(error) = &form.error {
                content = content.child(warning(error.clone(), cx));
            }
        }
        content
    }

    fn service_connection_block(
        &self,
        service: Service,
        auth: Option<&AuthStatusDto>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let status = service.state(auth);
        let mut section = block(cx)
            .child(
                row()
                    .justify_between()
                    .flex_wrap()
                    .child(title(service.name()))
                    .when(auth.is_some(), |row| {
                        row.child(
                            note(
                                format!(
                                    "{}{}",
                                    tr(status.status.label()),
                                    if status.source == CredentialSource::Unset {
                                        String::new()
                                    } else {
                                        format!(" · {}", tr(status.source.label()))
                                    }
                                ),
                                cx,
                            )
                            .when(status.status == ConnectionStatus::Configured, |label| {
                                label.text_color(cx.theme().success)
                            }),
                        )
                    }),
            )
            .when_else(
                auth.is_some(),
                |section| {
                    section.child(note(
                        gpui::text!(
                            id = ("settings-connection-detail", service.index()),
                            tr(status.detail).to_owned()
                        ),
                        cx,
                    ))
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
            let input = secret_input(
                &form.inputs[i],
                service.name(),
                service.placeholder(),
                form.saving,
                window,
                cx,
            );
            section = section
                .child(input)
                .child(note(service.note(), cx))
                .child(self.credential_actions(service, status.has_keyring_entry, form, cx));
        }
        section
    }

    fn credential_actions(
        &self,
        service: Service,
        has_keyring_entry: bool,
        form: &CredentialsForm,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let i = service.index();
        row()
            .flex_wrap()
            .when(matches!(service, Service::Weibo), |row| {
                row.child(
                    button(
                        "weibo-qr-signin",
                        tr("Sign in with QR…"),
                        !form.saving && self.qr_signin.is_none() && self.google_signin.is_none(),
                        cx.listener(|this, _, window, cx| {
                            this.open_qr_signin(window, cx);
                        }),
                    )
                    .track_focus(&self.qr_trigger_focus)
                    .debug_selector(|| "weibo-qr-signin".to_owned()),
                )
            })
            .when(matches!(service, Service::GooglePhotos), |row| {
                row.child(
                    button(
                        "google-photos-signin",
                        tr("Connect Google Photos…"),
                        !form.saving && self.qr_signin.is_none() && self.google_signin.is_none(),
                        cx.listener(|this, _, window, cx| {
                            this.open_google_signin(window, cx);
                        }),
                    )
                    .track_focus(&self.google_trigger_focus)
                    .debug_selector(|| "google-photos-signin".to_owned()),
                )
            })
            .child(button(
                ("credential-reveal", i),
                if form.revealed[i] {
                    tr("Hide")
                } else {
                    tr("Show")
                },
                !form.saving,
                cx.listener(move |this, _, window, cx| {
                    this.toggle_secret(service, window, cx);
                }),
            ))
            .child(button(
                ("credential-save", i),
                service.save_label(),
                !form.saving && !form.inputs[i].read(cx).value().trim().is_empty(),
                cx.listener(move |this, _, window, cx| {
                    this.update_credentials(CredentialEdit::Save(service), window, cx);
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
                    !form.saving && has_keyring_entry,
                    cx.listener(move |this, _, window, cx| {
                        this.confirm_clear(service, window, cx);
                    }),
                )
                .debug_selector(move || format!("clear-credential-{i}"))
                .ghost()
                .when(has_keyring_entry && !form.saving, |button| {
                    button.text_color(cx.theme().danger)
                }),
            )
    }

    fn timer_input(
        &self,
        label: impl IntoElement,
        field: TimerField,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let input = studio_input(
            &self.timers[field as usize],
            field.name(),
            field.placeholder(),
            !self.schedule_flags_editable(),
            window,
            cx,
        );
        div()
            .flex()
            .flex_col()
            .gap_1()
            .max_w_full()
            .child(note(label, cx))
            .child(
                div()
                    .debug_selector(move || format!("timer-{}", field as usize))
                    .w(px(field.input_width()))
                    .max_w_full()
                    .child(input),
            )
    }

    fn schedule_flags_editable(&self) -> bool {
        self.app.is_some() && self.saving_settings.is_none()
    }

    fn general_flags_editable(&self) -> bool {
        self.saving_settings.is_none()
            && self
                .app
                .as_ref()
                .is_some_and(|app| app.config_error.is_none())
    }

    fn flag_editable(&self, toggle: Toggle) -> bool {
        if toggle.is_general() {
            self.general_flags_editable()
        } else {
            self.schedule_flags_editable()
        }
    }

    fn set_schedule_flag(&mut self, toggle: Toggle, checked: bool, cx: &mut Context<'_, Self>) {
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

    fn toggle_control(
        &self,
        id: &'static str,
        label: &'static str,
        toggle: Toggle,
        cx: &mut Context<'_, Self>,
    ) -> Switch {
        let checked = self.flags.selected(toggle);
        let saved = if toggle == Toggle::CloseToTray {
            self.saved_tray()
        } else {
            self.app
                .as_ref()
                .map(|app| SettingsFlags::from_dto(&app.schedule).selected(toggle))
        };
        let caption = saved.map_or_else(
            || label.to_owned(),
            |saved| {
                let state = if checked { tr("On") } else { tr("Off") };
                let suffix = if checked == saved { "" } else { tr(" (draft)") };
                format!("{label} · {state}{suffix}")
            },
        );
        Switch::new(id)
            .label(caption)
            .accessibility_label(label)
            .checked(checked)
            .disabled(!self.flag_editable(toggle))
            .on_change(cx.listener(move |this, checked, _, cx| {
                this.set_schedule_flag(toggle, *checked, cx);
            }))
    }

    fn watch_status(&self, watch: Option<&LiveWatchStatusDto>, cx: &App) -> (String, gpui::Hsla) {
        let mut lines = Vec::new();
        if let Some(error) = &self.watch_error {
            lines.push(error.clone());
        }
        if let Some(error) = watch.and_then(|watch| watch.last_error.as_ref())
            && self.watch_error.as_ref() != Some(error)
        {
            lines.push(error.clone());
        }
        let color = if lines.is_empty() {
            cx.theme().muted_foreground
        } else {
            cx.theme().warning
        };
        if self.checking {
            lines.push(tr("Checking…").to_owned());
        }
        match watch {
            None => lines.push(tr("Checking Studio status…").to_owned()),
            Some(status) if status.enabled || self.flags.watch => {
                lines.push(tr(status.state.display_label()).to_owned());
                if status.enabled && status.last_error.is_none() {
                    lines.push(watch_check_summary(status));
                }
            }
            Some(_) => lines.push(tr("Live Feed Watch · Off").to_owned()),
        }
        (lines.join("\n"), color)
    }

    fn watch_card(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> Div {
        let watch = self.app.as_ref().map(|a| &a.live_watch);
        let (status, color) = self.watch_status(watch, cx);
        block(cx)
            .child(
                div()
                    .debug_selector(|| "settings-watch-switch".into())
                    .child(self.toggle_control(
                        "watch-toggle",
                        tr("Live Feed Watch"),
                        Toggle::Watch,
                        cx,
                    )),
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
                        window,
                        cx,
                    ))
                    .child(
                        button(
                            "watch-check",
                            tr(WATCH_CHECK_LABEL),
                            !self.checking && watch_can_check(watch),
                            cx.listener(|this, _, window, cx| this.check_watch(window, cx)),
                        )
                        .debug_selector(|| "watch-check".into()),
                    ),
            )
            .child(schedule_status_slot(
                "settings-watch-status",
                status,
                color,
                &self.watch_status_scroll,
                &self.watch_status_focus,
                cx,
            ))
    }

    fn cleanup_timing_edits(&self, cx: &App) -> (bool, bool) {
        (
            self.timers[TimerField::CleanupTimes as usize]
                .read(cx)
                .value()
                != self.cleanup_saved.times.join(", "),
            self.timers[TimerField::CleanupHours as usize]
                .read(cx)
                .value()
                != self.cleanup_saved.interval_hours.to_string(),
        )
    }

    fn cleanup_schedule_dirty(&self, cx: &App) -> bool {
        if self.app.is_none() {
            return false;
        }
        let (times, interval) = self.cleanup_timing_edits(cx);
        self.flags.cleanup != self.cleanup_saved.enabled
            || self.cleanup_mode_edit().is_some()
            || times
            || interval
    }

    fn schedule_rule(
        &self,
        cleanup: Option<CleanupView>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let (id, label, toggle, times, interval) = if cleanup.is_some() {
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
            if cleanup.is_some() {
                schedule.next_trash_at.as_deref()
            } else {
                schedule.next_sync_at.as_deref()
            }
        });
        let mut rule = block(cx)
            .child(
                row()
                    .flex_wrap()
                    .justify_between()
                    .child(self.toggle_control(id, label, toggle, cx))
                    .children(next.map(|s| note(message("Next {}", &[&display_stamp(s)]), cx))),
            )
            .child(
                row()
                    .flex_wrap()
                    .items_end()
                    .gap_3()
                    .child(self.timer_input(tr("Times (HH:MM)"), times, window, cx))
                    .child(self.timer_input(
                        message("Interval hours (0–{})", &[&MAX_INTERVAL_HOURS]),
                        interval,
                        window,
                        cx,
                    )),
            );
        if let Some(view) = cleanup {
            rule = rule.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .max_w_full()
                    .child(note(tr(CLEANUP_MODE_LABEL), cx))
                    .child(
                        div()
                            .debug_selector(|| "settings-cleanup-mode".into())
                            .w(px(346.))
                            .max_w_full()
                            .child(
                                Select::new(&self.cleanup_mode_select)
                                    .id("settings-cleanup-mode-select")
                                    .w_full()
                                    .disabled(!self.schedule_flags_editable())
                                    .accessibility_label(tr(CLEANUP_MODE_LABEL)),
                            ),
                    ),
            );
            rule = if saved.is_some() {
                let status = if view.state_warning {
                    warning(gpui::text!(view.state), cx)
                } else {
                    note(gpui::text!(view.state), cx)
                };
                rule.child(status.debug_selector(|| "settings-cleanup-effective-scope".into()))
            } else {
                rule.child(pending_line(
                    "settings-cleanup-scope-pending",
                    180.,
                    Some(&view.state),
                    cx,
                ))
            };
            if view.archive_warning {
                rule = rule.child(
                    warning(gpui::text!(tr(ARCHIVE_WARNING)), cx)
                        .debug_selector(|| "settings-cleanup-archive-warning".into()),
                );
            }
        }
        rule
    }

    fn schedule(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> Div {
        let cleanup = cleanup_view(
            self.app.as_ref(),
            self.cleanup_mode_choice,
            self.flags.cleanup,
            self.cleanup_schedule_dirty(cx),
            self.cleanup_mode_edit()
                .is_some_and(ScheduledCleanup::includes_archive),
        );
        let cleanup_unsaved = cleanup.unsaved;
        section_card(
            IconName::Calendar,
            tr("Schedule"),
            tr("Choose when Studio checks your feed, syncs photos and runs cleanup."),
            cx,
        )
        .child(self.watch_card(window, cx))
        .child(self.schedule_rule(None, window, cx))
        .child(self.schedule_rule(Some(cleanup), window, cx))
        .child(self.schedule_actions(cleanup_unsaved, cx))
    }

    fn general(&self, cx: &mut Context<'_, Self>) -> Div {
        let result = section_card(
            IconName::Settings,
            tr("General"),
            tr("Choose how Studio starts and behaves when its window closes."),
            cx,
        );
        if cfg!(windows) {
            let unavailable = self
                .app
                .as_ref()
                .is_some_and(|app| app.config_error.is_some());
            let (status, color) = if let Some(error) = &self.general_error {
                (error.clone(), cx.theme().warning)
            } else if self.saving_settings == Some(Section::General) {
                (tr("Saving…").to_owned(), cx.theme().muted_foreground)
            } else if unavailable {
                (
                    tr("Configuration unavailable. Refresh Studio after fixing config.toml.")
                        .to_owned(),
                    cx.theme().warning,
                )
            } else if self.general_dirty() {
                (
                    tr("Unsaved preferences").to_owned(),
                    cx.theme().muted_foreground,
                )
            } else if self.app.is_none() {
                (
                    tr("Checking Studio status…").to_owned(),
                    cx.theme().muted_foreground,
                )
            } else {
                (tr("Ready").to_owned(), cx.theme().muted_foreground)
            };
            let can_save = self.general_dirty() && self.general_flags_editable();
            let can_revert = (self.general_dirty() || self.general_error.is_some())
                && self.saving_settings.is_none();
            result
                .child(
                    block(cx)
                        .items_start()
                        .child(title(tr("Startup and window")))
                        .child(div().debug_selector(|| "settings-at-login".into()).child(
                            self.toggle_control(
                                "at-login",
                                tr("Start in the tray when I sign in to Windows"),
                                Toggle::StartAtLogin,
                                cx,
                            ),
                        ))
                        .child(
                            div()
                                .debug_selector(|| "settings-close-to-tray".into())
                                .child(self.toggle_control(
                                    "close-to-tray",
                                    tr("Keep Studio in the tray when I close the window"),
                                    Toggle::CloseToTray,
                                    cx,
                                )),
                        ),
                )
                .child(
                    row()
                        .flex_wrap()
                        .child(
                            button(
                                "save-general",
                                tr("Save General"),
                                can_save,
                                cx.listener(|this, _, window, cx| this.save_general(window, cx)),
                            )
                            .primary()
                            .debug_selector(|| "settings-save-general".into()),
                        )
                        .child(
                            button(
                                "revert-general",
                                tr("Revert Draft"),
                                can_revert,
                                cx.listener(|this, _, _, cx| this.revert_general(cx)),
                            )
                            .debug_selector(|| "settings-revert-general".into()),
                        ),
                )
                .child(
                    note(gpui::text!(id = "settings-general-status", status), cx).text_color(color),
                )
                .when(unavailable && self.general_error.is_some(), |card| {
                    card.child(warning(
                        gpui::text!(
                            id = "settings-general-config-unavailable",
                            tr("Configuration unavailable. Refresh Studio after fixing config.toml.")
                        ),
                        cx,
                    ))
                })
        } else {
            result.child(note(
                gpui::text!(
                    id = "settings-general-platform",
                    tr("Recurring jobs run while Studio is open. Linux Studio has no tray or login launcher and quits when you close the window.")
                ),
                cx,
            ))
        }
    }

    fn schedule_actions(&self, cleanup_unsaved: bool, cx: &Context<'_, Self>) -> Div {
        let (status, color) = if let Some(error) = &self.schedule_error {
            (error.display(), cx.theme().warning)
        } else if self.saving_settings == Some(Section::Schedule) {
            (tr("Saving…").to_owned(), cx.theme().muted_foreground)
        } else if cleanup_unsaved {
            (
                tr("Unsaved cleanup changes. Select Save Schedule to apply.").to_owned(),
                cx.theme().warning,
            )
        } else if self.schedule_dirty {
            (
                tr("Unsaved preferences").to_owned(),
                cx.theme().muted_foreground,
            )
        } else {
            (
                tr(if self.app.is_some() {
                    "Ready"
                } else {
                    "Checking Studio status…"
                })
                .to_owned(),
                cx.theme().muted_foreground,
            )
        };
        row()
            .flex_wrap()
            .border_t_1()
            .border_color(cx.theme().border)
            .pt_3()
            .child(
                button(
                    "schedule-save",
                    tr("Save Schedule"),
                    self.schedule_dirty && self.saving_settings.is_none(),
                    cx.listener(|this, _, window, cx| this.save_schedule(window, cx)),
                )
                .primary()
                .debug_selector(|| "settings-save-schedule".into()),
            )
            .child(
                button(
                    "schedule-revert",
                    tr("Revert Draft"),
                    self.schedule_dirty && self.saving_settings.is_none(),
                    cx.listener(|this, _, window, cx| this.revert_schedule(window, cx)),
                )
                .debug_selector(|| "settings-revert-schedule".into()),
            )
            .child(
                schedule_status_slot(
                    "settings-schedule-status",
                    status,
                    color,
                    &self.schedule_status_scroll,
                    &self.schedule_status_focus,
                    cx,
                )
                .flex_1()
                .min_w(px(148.)),
            )
    }

    fn storage_diagnostics(&self, cx: &Context<'_, Self>) -> Div {
        section_card_with_subtitle(
            IconName::HardDrive,
            Section::Storage.label(),
            gpui::text!(
                id = "settings-storage-description",
                tr("Local database for photo history and album profiles.")
            ),
            cx,
        )
        .debug_selector(|| "settings-storage-content".to_owned())
        .child(local_path(
            tr("Local database"),
            "settings-db-path-pending",
            self.app.as_ref().map(|app| app.db_path.as_str()),
            cx,
        ))
        .child(
            block(cx)
                .child(title(tr("Diagnostics")))
                .child(note(
                    gpui::text!(
                        id = "settings-diagnostics-disclosure",
                        tr(DIAGNOSTICS_DISCLOSURE)
                    ),
                    cx,
                ))
                .child(
                    row().child(
                        button(
                            "settings-copy-diagnostics",
                            tr("Copy diagnostics"),
                            self.app.is_some(),
                            cx.listener(|this, _, _, cx| {
                                if let Some(app) = &this.app {
                                    cx.write_to_clipboard(diagnostics_clipboard(app));
                                    show_notice(
                                        NoticeSource::Diagnostics,
                                        "Diagnostics copied.",
                                        cx,
                                    );
                                }
                            }),
                        )
                        .debug_selector(|| "settings-copy-diagnostics".to_owned()),
                    ),
                ),
        )
    }

    fn advanced(&self, cx: &App) -> Div {
        section_card_with_subtitle(
            IconName::FileText,
            Section::Advanced.label(),
            gpui::text!(
                id = "settings-advanced-description",
                tr("Configuration file used by Studio. Quit Studio before editing it.")
            ),
            cx,
        )
        .debug_selector(|| "settings-advanced-content".to_owned())
        .child(local_path(
            tr("Configuration file"),
            "settings-config-path-pending",
            self.app.as_ref().map(|app| app.config_path.as_str()),
            cx,
        ))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Section {
    General,
    Appearance,
    Language,
    Connections,
    Schedule,
    Storage,
    Advanced,
}

impl Section {
    const ALL: [Self; 7] = [
        Self::General,
        Self::Appearance,
        Self::Language,
        Self::Connections,
        Self::Schedule,
        Self::Storage,
        Self::Advanced,
    ];

    fn label_key(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Connections => "Accounts",
            Self::Appearance => "Appearance & accessibility",
            Self::Language => "Language",
            Self::Schedule => "Sync & schedules",
            Self::Storage => "Storage & diagnostics",
            Self::Advanced => "Advanced",
        }
    }

    pub(super) fn label(self) -> &'static str {
        tr(self.label_key())
    }

    // Make the saved baseline advance only for fields owned by the visible group.
    // The UI keeps previewing both groups until the remaining edits are resolved.
    fn style_changes(self, original: &Style, preview: &Style) -> Option<Style> {
        let saved = match self {
            Self::Appearance => preview.clone().with_language(original.language),
            Self::Language => original.clone().with_language(preview.language),
            _ => return None,
        };
        (saved != *original).then_some(saved)
    }

    fn search_score(self, query: &str) -> Option<(bool, usize, usize)> {
        let mut words = search_words(query).peekable();
        words.peek()?;
        // A complete multi-word destination title is more specific than
        // matching the same words separately in another group's controls.
        // Single words still retain the existing broad/partial-match behavior.
        let exact_title = search_words(query).nth(1).is_some()
            && Language::CHOICES.iter().any(|&(language, _)| {
                let label = vietnamese_fold(language.translate(self.label_key()));
                search_words(&label).eq(search_words(query))
            });
        let terms = match self {
            Self::General => {
                "General startup window tray sign in close Windows login launch khởi động cửa sổ khay chung"
            }
            Self::Connections => {
                "Accounts Connections Weibo Google Photos account cookie keyring credential login authentication token QR scan Embedded Setup oauth_token \
                 Kết nối tài khoản đăng nhập kho khóa hệ điều hành mã quét QR"
            }
            Self::Appearance => {
                "Appearance & accessibility font text size theme color scheme high contrast density accessibility compact cards \
                 reduce motion light dark system copy JSON preview clipboard reset defaults \
                 Giao diện và trợ năng phông chữ cỡ chữ chủ đề chế độ màu tương phản cao thu gọn thẻ giảm chuyển động \
                 sáng tối hệ thống sao chép xem thử bộ nhớ tạm đặt lại mặc định"
            }
            Self::Language => "Language locale Vietnamese ngôn ngữ tiếng Anh",
            Self::Schedule => {
                "Sync & schedules scheduled cleanup archive trash interval hours times live feed watch minutes \
                 save schedule Đồng bộ và lịch chạy dọn dẹp định kỳ hẹn giờ \
                 theo dõi bảng tin phút lưu lịch"
            }
            Self::Storage => {
                "Storage local files paths database SQLite diagnostics photo history \
                 Lưu trữ cơ sở dữ liệu trên máy chẩn đoán"
            }
            Self::Advanced => {
                "Advanced configuration file config.toml local files paths Nâng cao tệp cấu hình"
            }
        };
        let commands: &[&str] = match self {
            Self::General => &[
                "Startup and window",
                "Start in the tray when I sign in to Windows",
                "Keep Studio in the tray when I close the window",
                "Save General",
            ],
            Self::Appearance => &[COPY_THEME_LABEL, PREVIEW_THEME_LABEL, RESET_STYLE_LABEL],
            Self::Schedule => &[
                WATCH_CHECK_LABEL,
                CLEANUP_MODE_LABEL,
                "Search & Trash",
                "Archive to Trash",
            ],
            Self::Storage => &["Local database", "Diagnostics", "Copy diagnostics"],
            Self::Advanced => &["Configuration file"],
            _ => &[],
        };
        let keys = commands
            .iter()
            .copied()
            .chain(
                Language::CHOICES
                    .iter()
                    .filter(|_| self == Self::Language)
                    .map(|&(_, label)| label),
            )
            .chain((self == Self::Appearance).then_some("Color scheme"))
            .chain((self == Self::Appearance).then_some("Classic"))
            .chain(font_search_labels().filter(|_| self == Self::Appearance))
            .chain(
                Choice::variants()
                    .filter(|_| self == Self::Appearance)
                    .map(|variant| variant.name),
            );
        let mut titles = String::new();
        push_search_key(&mut titles, self.label_key());
        let mut terms = terms.to_owned();
        terms.push_str(&titles);
        for key in keys {
            push_search_key(&mut terms, key);
        }
        let terms = vietnamese_fold(&terms);
        let titles = vietnamese_fold(&titles);
        let (exact_hits, title_hits) =
            words.try_fold((0, 0), |(exact_hits, title_hits), query| {
                // Keep one- and two-letter prefixes broad. Longer whole words
                // outrank partial matches; only break partial ties with titles.
                let long_word = query.chars().nth(2).is_some();
                let exact = search_words(&terms)
                    .filter(|word| word.starts_with(query))
                    .map(|word| long_word && word == query)
                    .max()?;
                let title_prefix = long_word
                    && !exact
                    && search_words(&titles).any(|word| word.starts_with(query));
                Some((
                    exact_hits + usize::from(exact),
                    title_hits + usize::from(title_prefix),
                ))
            })?;
        Some((exact_title, exact_hits, title_hits))
    }
}

fn push_search_key(terms: &mut String, key: &str) {
    terms.push(' ');
    terms.push_str(key);
    for &(language, _) in Language::CHOICES {
        let translated = language.translate(key);
        if translated != key {
            terms.push(' ');
            terms.push_str(translated);
        }
    }
}

pub(super) fn search_sections(query: &str) -> impl Iterator<Item = Section> + use<> {
    let scores = Section::ALL.map(|section| section.search_score(query));
    let best = scores.iter().copied().flatten().max();
    Section::ALL
        .into_iter()
        .zip(scores)
        .filter_map(move |(section, score)| (score.is_some() && score == best).then_some(section))
}

fn search_words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
}

impl gpui::EventEmitter<Edit> for SettingsPane {}

impl SettingsPane {
    pub(super) fn previewing(&self) -> bool {
        self.original.is_some()
    }

    pub(super) fn preview(&mut self, style: Style, cx: &mut Context<'_, Self>) {
        let original = self.original.take().unwrap_or_else(|| Style::current(cx));
        self.original = (style != original).then_some(original);
        self.appearance_error = None;
        clear_notice(NoticeSource::Appearance, cx);
        cx.emit(Edit::Preview(style));
        cx.notify();
    }

    fn apply_style(&mut self, saved: Style, cx: &mut Context<'_, Self>) {
        if self.original.is_some() {
            self.original = (saved != Style::current(cx)).then(|| saved.clone());
            cx.emit(Edit::Apply(saved));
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

    fn language(&self, cx: &App) -> Div {
        section_card(
            IconName::Globe,
            tr("Language"),
            tr("Preview changes throughout Studio. Apply to keep them on this computer."),
            cx,
        )
        .child(picker_row(
            "Language",
            "style-language-picker",
            Select::new(&self.pickers.interface_language)
                .id("language-picker")
                .w_full()
                .accessibility_label(tr("Language"))
                .search_placeholder(tr("Search options")),
        ))
    }

    fn appearance(&self, cx: &Context<'_, Self>) -> Div {
        let style = Style::current(cx);
        let search_options = tr("Search options");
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
            tr("Appearance & accessibility"),
            tr("Preview changes throughout Studio. Apply to keep them on this computer."),
            cx,
        )
        .child(picker_row(
            "Color scheme",
            "style-color-scheme",
            Select::new(&self.pickers.scheme)
                .id("scheme-picker")
                .w_full()
                .accessibility_label(tr("Color scheme")),
        ))
        .child(picker_row(
            "Theme",
            "style-theme-picker",
            Select::new(&self.pickers.theme)
                .id("theme-picker")
                .w_full()
                .accessibility_label(tr("Theme"))
                .search_placeholder(tr("Search themes")),
        ))
        .child(
            note(
                gpui::text!(
                    id = "active-palette-text",
                    message("Active palette: {}", &[&super::theme::active_palette(cx)])
                ),
                cx,
            )
            .min_w_0()
            .truncate(),
        )
        .child(
            self.pickers
                .font
                .row(DEFAULT_FONT_LABEL, "style-font-picker"),
        )
        .child(picker_row(
            "Text size",
            "style-text-size-picker",
            Select::new(&self.pickers.text_size)
                .id("text-size-picker")
                .w_full()
                .accessibility_label(tr("Text size"))
                .search_placeholder(search_options),
        ))
        .child(
            block(cx)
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
                        tr(COPY_THEME_LABEL),
                        true,
                        cx.listener(|this, _, _, cx| this.copy_style(cx)),
                    )
                    .debug_selector(|| "copy-style".into()),
                )
                .child(button(
                    "paste-style",
                    tr(PREVIEW_THEME_LABEL),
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
                .child(
                    button(
                        "reset-style",
                        tr(RESET_STYLE_LABEL),
                        true,
                        cx.listener(|this, _, _, cx| {
                            this.preview(
                                Style::default().with_language(Style::current(cx).language),
                                cx,
                            );
                        }),
                    )
                    .debug_selector(|| "reset-style".into()),
                ),
        )
        .child(self.role_font_controls(cx))
        .children(self.appearance_error.map(|error| note(tr(error), cx)))
    }

    fn role_font_controls(&self, cx: &Context<'_, Self>) -> Collapsible {
        Collapsible::new()
            .w_full()
            .open(self.show_role_fonts)
            .child(
                Button::new("style-font-areas")
                    .ghost()
                    .aria_expanded(self.show_role_fonts)
                    .label(tr(FONT_AREAS_LABEL))
                    .debug_selector(|| "style-font-areas".into())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_role_fonts = !this.show_role_fonts;
                        cx.notify();
                    })),
            )
            .content(block(cx).children(FontRole::ALL.map(|role| {
                let (label, id) = role_label(role);
                self.pickers.role_fonts[role.index()].row(label, id)
            })))
    }

    fn settings_menu(&self, style: &Style, window: &mut Window, cx: &mut Context<'_, Self>) -> Div {
        let searching = !self.search.read(cx).value().is_empty();
        let search_input = studio_input(
            &self.search,
            "Search settings",
            "Search settings",
            false,
            window,
            cx,
        );
        let mut menu = div().flex().flex_col().gap_1().flex_none().child(
            row()
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .debug_selector(|| "settings-search".into())
                        .child(search_input),
                )
                .when(searching, |row| {
                    row.child(
                        button(
                            "clear-setting-search",
                            tr("Clear"),
                            true,
                            cx.listener(|this, _, window, cx| {
                                this.reset_search(window, cx);
                                gpui::Focusable::focus_handle(this.search.read(cx), cx)
                                    .focus(window, cx);
                                cx.notify();
                            }),
                        )
                        .debug_selector(|| "clear-setting-search".into()),
                    )
                }),
        );
        for (index, section) in Section::ALL.into_iter().enumerate() {
            let dirty = match section {
                Section::General => self.general_dirty(),
                Section::Connections => self.credentials.as_ref().is_some_and(|form| form.dirty),
                Section::Appearance | Section::Language => self
                    .original
                    .as_ref()
                    .is_some_and(|original| section.style_changes(original, style).is_some()),
                Section::Schedule => self.schedule_dirty,
                Section::Storage | Section::Advanced => false,
            };
            let label = section.label();
            let selected = !searching && self.section == section;
            menu = menu.child(
                with_role_font(Button::new(label), FontRole::Navigation)
                    .track_focus(&self.section_focus[index])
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
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_section(section, window, cx);
                        // Kit Buttons intentionally do not focus on mouse down.
                        // The former form control may have just been unmounted.
                        this.section_focus[index].focus(window, cx);
                    })),
            );
        }
        menu.when(self.is_dirty(), |menu| {
            menu.child(note(tr("• Unsaved changes"), cx))
        })
    }
}

impl Render for SettingsPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let style = Style::current(cx);
        self.pickers.sync(&style, window, cx);
        self.sync_cleanup_mode_picker(&style, window, cx);
        let mut body = div().w_full().min_w_0().flex().flex_col().gap_4();
        let mut found = false;
        for section in self.visible_sections(cx) {
            found = true;
            body = body.child(match section {
                Section::General => self.general(cx),
                Section::Appearance => self.appearance(cx),
                Section::Language => self.language(cx),
                Section::Connections => self.connections(window, cx),
                Section::Schedule => self.schedule(window, cx),
                Section::Storage => self.storage_diagnostics(cx),
                Section::Advanced => self.advanced(cx),
            });
        }
        if !found {
            body = body.child(
                Empty::new().flex_none().header(
                    EmptyHeader::new().description(
                        EmptyDescription::new().child(
                            div()
                                .id("settings-search-empty")
                                .debug_selector(|| "settings-search-empty".into())
                                .child(gpui::text!(
                                    id = "settings-search-empty-message",
                                    tr("No settings found. Try another term or clear the search.")
                                )),
                        ),
                    ),
                ),
            );
        }
        // Own the form handle so the raw status regions can reveal themselves
        // on focus. The Kit scrollbar still handles stock controls' reveals.
        let content = div()
            .relative()
            .size_full()
            .overflow_y_hidden()
            .child(
                div()
                    .id("settings-scroll")
                    .debug_selector(|| "settings-scroll".into())
                    .size_full()
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .lock_scroll_axis()
                    .track_scroll(&self.form_scroll)
                    .child(body.min_h_full().flex_none().pb_5()),
            )
            .vertical_scrollbar(&self.form_scroll);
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
                    .child(self.settings_menu(&style, window, cx))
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
                                        tr("Apply appearance and language"),
                                        true,
                                        cx.listener(|this, _, _, cx| {
                                            this.apply_style(Style::current(cx), cx);
                                        }),
                                    )
                                    .primary()
                                    .debug_selector(|| "apply-style".into()),
                                )
                                .child(
                                    button(
                                        "cancel-style",
                                        tr("Cancel preview"),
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

fn section_card(icon: IconName, heading: &str, subtitle: &str, cx: &App) -> Div {
    section_card_with_subtitle(icon, heading, subtitle.to_owned(), cx)
}

fn section_card_with_subtitle(
    icon: IconName,
    heading: &str,
    subtitle: impl IntoElement,
    cx: &App,
) -> Div {
    let heading_element = with_role_font(title(heading).text_lg(), FontRole::Headings);
    #[cfg(all(test, debug_assertions, feature = "gpui-ui-test"))]
    let heading_element = if heading == tr("Appearance & accessibility") {
        heading_element.debug_selector(|| "settings-appearance-heading".to_owned())
    } else {
        heading_element
    };
    card(cx).min_w_0().child(
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                row()
                    .child(Icon::new(icon).size_5().text_color(cx.theme().primary))
                    .child(heading_element),
            )
            .child(note(subtitle, cx)),
    )
}

fn block(cx: &App) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .border_t_1()
        .border_color(cx.theme().border)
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

fn local_path(label: &str, id: &'static str, path: Option<&str>, cx: &App) -> Div {
    let row = block(cx).child(title(label));
    if let Some(path) = path {
        row.child(
            note(gpui::text!(id = id, path.to_owned()), cx)
                .min_w_0()
                .whitespace_normal(),
        )
    } else {
        row.child(pending_line(
            id,
            180.,
            Some(tr("Checking Studio status…")),
            cx,
        ))
    }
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

fn note(text: impl IntoElement, cx: &App) -> Div {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text)
}

fn warning(text: impl IntoElement, cx: &App) -> Div {
    note(text, cx).text_color(cx.theme().warning)
}

fn clear_notice(source: NoticeSource, cx: &mut Context<'_, SettingsPane>) {
    cx.emit(NoticeEvent::Clear(source));
}

fn show_notice(source: NoticeSource, key: &'static str, cx: &mut Context<'_, SettingsPane>) {
    cx.emit(NoticeEvent::Show(
        source,
        NoticeLevel::Success,
        NoticeText::Label(key),
    ));
}

fn show_credential_success(edit: CredentialEdit, cx: &mut Context<'_, SettingsPane>) {
    // Never keep a provider's credential payload or identifying account details in a receipt.
    let receipt = match edit {
        CredentialEdit::Save(service) => NoticeText::CredentialSaved(service.name()),
        CredentialEdit::Clear(service) => NoticeText::CredentialCleared(service.name()),
    };
    cx.emit(NoticeEvent::Show(
        NoticeSource::Credentials,
        NoticeLevel::Success,
        receipt,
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
            (
                Section::Connections,
                &["Accounts", "tai khoan", "Connections", "ket noi"][..],
            ),
            (
                Section::General,
                &[
                    "General",
                    "Chung",
                    "Startup and window",
                    "khoi dong",
                    "close to tray",
                ],
            ),
            (
                Section::Language,
                &[
                    "Language",
                    "English",
                    "Vietnamese",
                    "ngon ngu",
                    "Tiếng Việt",
                    "tieng Anh",
                ],
            ),
            (
                Section::Appearance,
                &[
                    "Appearance & accessibility",
                    "Giao diện và trợ năng",
                    "Color scheme",
                    "che do mau",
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
                Section::Storage,
                &["Storage & diagnostics", "Dữ liệu trên máy", "chan doan"],
            ),
            (
                Section::Advanced,
                &["Advanced", "Nâng cao", "Configuration file"],
            ),
        ] {
            for query in terms {
                assert!(
                    search_sections(&vietnamese_fold(query)).any(|hit| hit == section),
                    "{query}"
                );
            }
        }
        assert!(search_sections("unknown fixture").next().is_none());
    }

    #[test]
    fn storage_advanced_and_accounts_search_are_distinct() {
        for (query, expected) in [
            ("storage & diagnostics", "Storage & diagnostics"),
            ("local database", "Storage & diagnostics"),
            ("SQLite", "Storage & diagnostics"),
            ("chan doan", "Storage & diagnostics"),
            ("Dữ liệu trên máy", "Storage & diagnostics"),
            ("Lưu trữ và chẩn đoán", "Storage & diagnostics"),
            ("Copy diagnostics", "Storage & diagnostics"),
            ("configuration file", "Advanced"),
            ("config.toml", "Advanced"),
            ("tệp cấu hình", "Advanced"),
            ("nang cao", "Advanced"),
            ("Nâng cao", "Advanced"),
            ("giao dien va tro nang", "Appearance & accessibility"),
            ("Accounts", "Accounts"),
            ("Tài khoản", "Accounts"),
            ("Connections", "Accounts"),
            ("ket noi", "Accounts"),
        ] {
            assert!(
                search_sections(&vietnamese_fold(query))
                    .map(Section::label_key)
                    .eq([expected]),
                "{query} must open only {expected}"
            );
        }
    }

    #[test]
    fn search_matches_rendered_labels_in_both_languages_without_substring_noise() {
        for (section, label) in [
            (Section::Schedule, WATCH_CHECK_LABEL),
            (Section::Appearance, PREVIEW_THEME_LABEL),
        ]
        .into_iter()
        .chain(Choice::variants().map(|variant| (Section::Appearance, variant.name)))
        .chain(font_search_labels().map(|label| (Section::Appearance, label)))
        {
            for language in [Language::En, Language::Vi] {
                let label = language.translate(label);
                let query = vietnamese_fold(label);
                assert!(search_sections(&query).eq([section]), "{label}");
            }
        }
        assert!(search_sections("…").next().is_none());
    }

    #[test]
    fn search_continues_to_match_partial_words_within_the_same_section() {
        for (query, expected) in [
            ("syn", Section::Schedule),
            ("sch", Section::Schedule),
            ("goo", Section::Connections),
            ("eng", Section::Language),
            ("sched clean", Section::Schedule),
            ("syn hou", Section::Schedule),
            ("goo tok", Section::Connections),
            ("viet lan", Section::Language),
        ] {
            assert!(search_sections(query).eq([expected]), "{query}");
        }
        assert!(search_sections("syn goo").next().is_none());
        assert!(search_sections("eng fon").next().is_none());
        for (query, other) in [("s", Section::Appearance), ("ti", Section::Language)] {
            let short = search_sections(query).collect::<Vec<_>>();
            assert!(
                short.contains(&Section::Schedule) && short.contains(&other),
                "{query}"
            );
        }
    }

    #[test]
    fn search_distinguishes_schedule_prefixes_from_color_scheme() {
        for (query, expected) in [
            ("schedu", Section::Schedule),
            ("lịc", Section::Schedule),
            ("scheme", Section::Appearance),
            ("color sch", Section::Appearance),
            ("chế độ màu", Section::Appearance),
            ("che do mau", Section::Appearance),
        ] {
            let query = vietnamese_fold(query);
            assert!(search_sections(&query).eq([expected]), "{query}");
        }
        // "Cao" is a whole word in both "Tương phản cao" and "Nâng cao".
        assert!(search_sections("cao").eq([Section::Appearance, Section::Advanced]));
    }

    #[test]
    fn cleanup_view_reports_mode_sources_and_blockers() {
        let mut app = fixture();
        app.schedule.cleanup_scope = Some(CleanupScopeDto {
            configured_mode: ScheduledCleanup::Both,
            allowed_mode: Some(ScheduledCleanup::ArchiveToTrash),
            configured_search_sources: 2,
            active_search_sources: 0,
            skipped_search_sources: 2,
            unrestricted_search_sources: 0,
            restricted_albums: false,
            archive_allowed: true,
        });
        let off = cleanup_view(Some(&app), ScheduledCleanup::Both, false, true, false);
        assert_eq!(off.state, "Saved schedule: Off");
        assert!(!off.state_warning && off.archive_warning && off.unsaved);

        app.schedule.auto_trash_enabled = true;
        let all_excluded = cleanup_view(Some(&app), ScheduledCleanup::Both, true, false, false);
        assert!(all_excluded.state.contains("Archive to Trash only"));
        assert!(all_excluded.state_warning && all_excluded.archive_warning);

        app.schedule.cleanup_scope = Some(CleanupScopeDto {
            configured_mode: ScheduledCleanup::SearchAndTrash,
            allowed_mode: Some(ScheduledCleanup::SearchAndTrash),
            configured_search_sources: 17,
            active_search_sources: 16,
            skipped_search_sources: 1,
            unrestricted_search_sources: 0,
            restricted_albums: true,
            archive_allowed: false,
        });
        let partial = cleanup_view(
            Some(&app),
            ScheduledCleanup::SearchAndTrash,
            true,
            false,
            false,
        );
        assert!(partial.state.contains("16 of 17 search sources active"));
        assert!(partial.state_warning && !partial.archive_warning);

        app.schedule.cleanup_scope = Some(CleanupScopeDto {
            configured_mode: ScheduledCleanup::SearchAndTrash,
            allowed_mode: Some(ScheduledCleanup::SearchAndTrash),
            configured_search_sources: 17,
            active_search_sources: 17,
            skipped_search_sources: 0,
            unrestricted_search_sources: 17,
            restricted_albums: false,
            archive_allowed: false,
        });
        let all_active = cleanup_view(
            Some(&app),
            ScheduledCleanup::SearchAndTrash,
            true,
            false,
            false,
        );
        assert_eq!(
            all_active.state,
            "17 search sources active across all tracked albums."
        );
        assert!(!all_active.state_warning && !all_active.archive_warning);

        if let Some(scope) = &mut app.schedule.cleanup_scope {
            scope.restricted_albums = true;
            scope.unrestricted_search_sources = 5;
        }
        let mixed = cleanup_view(
            Some(&app),
            ScheduledCleanup::SearchAndTrash,
            true,
            false,
            false,
        );
        assert!(mixed.state.contains("5 span all tracked albums"));
        assert!(mixed.state_warning);
        let scope = app.schedule.cleanup_scope.as_mut().unwrap();
        scope.unrestricted_search_sources = 1;
        let (one, warning) = cleanup_search_state(scope, false);
        assert!(one.contains("1 spans all tracked albums") && warning);

        if let Some(scope) = &mut app.schedule.cleanup_scope {
            scope.configured_mode = ScheduledCleanup::ArchiveToTrash;
            scope.archive_allowed = false;
            scope.allowed_mode = None;
        }
        let blocked = cleanup_view(
            Some(&app),
            ScheduledCleanup::ArchiveToTrash,
            true,
            false,
            false,
        );
        assert!(blocked.state.contains("Archive to Trash is blocked."));
        assert!(!blocked.state.contains("Sweeps"));
        assert!(blocked.state_warning);
        let preview = cleanup_view(
            Some(&app),
            ScheduledCleanup::ArchiveToTrash,
            true,
            true,
            true,
        );
        assert!(preview.state.contains("Sweeps"));
        assert!(!preview.state.contains("blocked"));

        app.db_exists = false;
        assert!(
            cleanup_view(Some(&app), ScheduledCleanup::Both, true, false, false)
                .state
                .contains("no local library")
        );
    }

    #[test]
    fn watch_summary_distinguishes_one_new_post_and_never_truncates_a_label_as_a_timestamp() {
        let mut watch = fixture().live_watch;
        watch.last_check_at = None;
        for (count, expected) in [
            (0, "0 new posts"),
            (1, "1 new post this"),
            (2, "2 new posts"),
        ] {
            watch.total_new_posts = count;
            let text = watch_check_summary(&watch);
            assert!(
                text.contains(expected) && text.contains("Pending"),
                "{text}"
            );
        }
    }

    #[test]
    fn schedule_validation_and_hidden_tray_values_are_preserved() {
        let flags = SettingsFlags {
            cleanup: true,
            ..Default::default()
        };
        let req = timer_req(flags, None, ["5", "", "0", "03:00, 03:00", "6"])
            .expect("validate the fixture schedule");
        assert_eq!(req.auto_trash_times, ["03:00"]);
        assert_eq!(req.cleanup_change, None);
        assert_eq!(req.close_to_tray, None);
        assert_eq!(req.run_at_login, None);
        for (field, label) in [
            (0, "Watch interval"),
            (2, "Sync interval"),
            (4, "Cleanup interval"),
        ] {
            let mut draft = ["5", "", "0", "03:00", "6"];
            draft[field] = "not an integer";
            assert_eq!(
                timer_req(flags, None, draft).unwrap_err().display(),
                format!("{label} must be a whole number.")
            );
        }
        let invalid = timer_req(flags, None, ["5", "", "0", "25:00", "6"])
            .unwrap_err()
            .display();
        assert!(invalid.contains("HH:MM") && invalid.contains("25:00"));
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
            CredentialEdit::Save(Service::GooglePhotos),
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
        for (service, weibo_cookie, gp_auth_data) in [
            (Service::Weibo, Some("fixture-weibo".to_owned()), None),
            (Service::GooglePhotos, None, Some("fixture-gp".to_owned())),
        ] {
            let req = credential_req(true, CredentialEdit::Save(service), Some(&auth), drafts)
                .expect("save exactly one credential");
            assert_eq!(
                req,
                CredentialsUpdateReq {
                    gp_auth_data,
                    weibo_cookie,
                }
            );
            assert!(!format!("{req:?}").contains("fixture"));
        }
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
                Section::Storage,
                "settings-db-path-pending",
                "Checking Studio status…",
                "fixture/state.sqlite3",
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
                            pane.schedule_dirty && pane.saving_settings.is_none(),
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
                pane.update_in(cx, |pane, window, cx| {
                    for (input, value) in pane.timers.iter().zip(values) {
                        input.update(cx, |input, cx| input.set_value(value, window, cx));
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
            pane.update_in(cx, |pane, window, cx| {
                let app = fixture();
                pane.bind_schedule(&app.schedule, window, cx);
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
                pane.saving_settings = Some(Section::Schedule);
            });
            assert_eq!(click_watch(cx), Some(()));
            assert_eq!(press(cx, "space"), Some(()));
            pane.update_in(cx, |pane, window, cx| {
                pane.set_schedule_flag(Toggle::Watch, false, cx);
                assert!(
                    pane.flags.watch,
                    "a callback arriving during Save is ignored"
                );
                pane.saving_settings = None;
                pane.revert_schedule(window, cx);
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
        cx.simulate_keystrokes("6");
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
        fn settings_search_scroll_resets_only_when_visible_groups_change(cx: &mut TestAppContext) {
            for scale in [1.25, 1.5] {
                assert_eq!(check_search_scroll(cx, scale), Some(()));
            }
        }

        fn check_search_scroll(cx: &mut TestAppContext, scale: f32) -> Option<()> {
            const CONFIG: &str = "[desktop]\nlive_watch_interval_minutes = 60\n";
            let (studio, cx, temp) = scaled_compact_settings(cx, Language::En, scale)?;
            let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
            let config = temp.path().join("config.toml");
            std::fs::write(&config, CONFIG).ok()?;
            pane.update_in(cx, |pane, window, cx| {
                let mut app = fixture();
                app.schedule.live_watch_interval_minutes = 60;
                pane.flags
                    .bind_general(GeneralSettings::from(&app.schedule));
                pane.bind_schedule(&app.schedule, window, cx);
                pane.app = Some(app);
                pane.timers[TimerField::WatchMinutes as usize]
                    .update(cx, |input, cx| input.set_value("73", window, cx));
                pane.refresh_dirty(cx);
                cx.notify();
            });
            redraw(cx);
            click(cx, "settings-Schedule")?;
            let scroll = pane.read_with(cx, |pane, _| pane.form_scroll.clone());
            let focus = pane.read_with(cx, |pane, app| {
                gpui::Focusable::focus_handle(pane.search.read(app), app)
            });
            // A small genuine wheel step can clip just the top of the next heading.
            scroll_settings_form(cx, &scroll, -24.)?;
            click(cx, "settings-search")?;
            cx.simulate_input("appearance accessibility");
            redraw(cx);
            assert!(pane.read_with(cx, |pane, app| {
                pane.visible_sections(app).eq([Section::Appearance])
            }));
            assert_appearance_heading_at_top(cx, &scroll, "new Search result")?;
            assert!(cx.update(|window, _| focus.is_focused(window)));
            check_same_result_scroll(&pane, cx, &scroll, &focus)?;
            assert!(pane.read_with(cx, |pane, app| {
                pane.schedule_dirty
                    && pane.timers[TimerField::WatchMinutes as usize]
                        .read(app)
                        .value()
                        == "73"
            }));
            assert_eq!(std::fs::read(&config).ok()?.as_slice(), CONFIG.as_bytes());
            assert!(!temp.path().join("studio-preferences.json").exists());
            Some(())
        }

        fn check_same_result_scroll(
            pane: &Entity<SettingsPane>,
            cx: &mut VisualTestContext,
            scroll: &gpui::ScrollHandle,
            focus: &gpui::FocusHandle,
        ) -> Option<()> {
            scroll_settings_form(cx, scroll, -80.)?;
            let previous = scroll.offset().y;
            cx.update(|_, app| {
                app.write_to_clipboard(gpui::ClipboardItem::new_string("theme".into()));
            });
            // Replace the query in one input edit: the matched group is unchanged.
            cx.simulate_keystrokes("ctrl-a ctrl-v");
            redraw(cx);
            assert!(pane.read_with(cx, |pane, app| {
                pane.visible_sections(app).eq([Section::Appearance])
            }));
            assert_eq!(
                scroll.offset().y,
                previous,
                "refining to the same group must not reset intentional scrolling"
            );
            assert!(cx.update(|window, _| focus.is_focused(window)));

            cx.simulate_keystrokes(if cfg!(target_os = "macos") {
                "cmd-r"
            } else {
                "ctrl-r"
            });
            redraw(cx);
            assert_eq!(
                scroll.offset().y,
                previous,
                "passive status refresh must not reset scrolling"
            );
            pane.update(cx, |pane, cx| {
                let mut style = Style::current(cx);
                style.contrast = !style.contrast;
                pane.preview(style, cx);
            });
            redraw(cx);
            assert_eq!(
                scroll.offset().y,
                previous,
                "style preview must not reset scrolling"
            );
            assert!(pane.read_with(cx, |pane, _| pane.previewing()));
            assert!(cx.update(|window, _| focus.is_focused(window)));
            Some(())
        }

        #[gpui::test]
        fn settings_clear_scroll_reveals_original_group_heading(cx: &mut TestAppContext) {
            for scale in [1.25, 1.5] {
                assert_eq!(check_clear_scroll(cx, scale), Some(()));
            }
        }

        fn check_clear_scroll(cx: &mut TestAppContext, scale: f32) -> Option<()> {
            let (studio, cx, temp) = scaled_compact_settings(cx, Language::Vi, scale)?;
            let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
            let scroll = pane.read_with(cx, |pane, _| pane.form_scroll.clone());
            let focus = pane.read_with(cx, |pane, app| {
                gpui::Focusable::focus_handle(pane.search.read(app), app)
            });
            click(cx, "settings-Appearance")?;
            pane.update(cx, |pane, cx| {
                let mut style = Style::current(cx);
                style.contrast = !style.contrast;
                pane.preview(style, cx);
            });
            redraw(cx);
            let preview = cx.update(|_, app| Style::current(app));
            click(cx, "settings-search")?;
            cx.simulate_input("theo doi bang tin");
            redraw(cx);
            assert!(pane.read_with(cx, |pane, app| {
                pane.visible_sections(app).eq([Section::Schedule])
            }));
            scroll_settings_form(cx, &scroll, -24.)?;
            click(cx, "clear-setting-search")?;
            assert!(pane.read_with(cx, |pane, app| {
                pane.visible_sections(app).eq([Section::Appearance])
            }));
            assert_appearance_heading_at_top(cx, &scroll, "Clear from scrolled Watch result")?;
            assert!(cx.update(|window, _| focus.is_focused(window)));

            // Explicit Clear is an intentional return to the top even if search
            // results already show the underlying group.
            cx.simulate_input("giao dien va tro nang");
            redraw(cx);
            assert!(pane.read_with(cx, |pane, app| {
                pane.visible_sections(app).eq([Section::Appearance])
            }));
            scroll_settings_form(cx, &scroll, -80.)?;
            click(cx, "clear-setting-search")?;
            assert_appearance_heading_at_top(cx, &scroll, "Clear with same group")?;
            assert!(cx.update(|window, _| focus.is_focused(window)));
            scroll_settings_form(cx, &scroll, -80.)?;
            click(cx, "settings-Schedule")?;
            click(cx, "settings-Appearance")?;
            assert_appearance_heading_at_top(cx, &scroll, "direct section navigation")?;
            assert!(pane.read_with(cx, |pane, _| pane.previewing()));
            assert_eq!(cx.update(|_, app| Style::current(app)), preview);
            assert!(!temp.path().join("studio-preferences.json").exists());
            assert!(!temp.path().join("config.toml").exists());
            Some(())
        }

        fn scaled_compact_settings(
            cx: &mut TestAppContext,
            language: Language,
            scale: f32,
        ) -> Option<(
            Entity<StudioRoot>,
            &mut VisualTestContext,
            tempfile::TempDir,
        )> {
            let (studio, cx, temp) = compact_settings(cx, language)?;
            cx.simulate_scale_factor_change(scale);
            redraw(cx);
            let (viewport, actual_scale) =
                cx.update(|window, _| (window.viewport_size(), window.scale_factor()));
            assert_eq!(viewport, size(px(960.), px(560.)));
            assert_eq!(actual_scale, scale);
            assert_eq!(cx.update(|_, app| Style::current(app).size), 18);
            Some((studio, cx, temp))
        }

        fn scroll_settings_form(
            cx: &mut VisualTestContext,
            scroll: &gpui::ScrollHandle,
            amount: f32,
        ) -> Option<()> {
            let form = cx.debug_bounds("settings-form-viewport")?;
            scroll_at(cx, form.center(), amount);
            assert!(scroll.offset().y < px(0.));
            Some(())
        }

        fn assert_appearance_heading_at_top(
            cx: &mut VisualTestContext,
            scroll: &gpui::ScrollHandle,
            scenario: &str,
        ) -> Option<()> {
            let form = cx.debug_bounds("settings-form-viewport")?;
            let viewport = scroll.bounds();
            let heading = cx.debug_bounds("settings-appearance-heading")?;
            assert_eq!(form, viewport);
            assert!(
                heading.top() >= viewport.top() && heading.bottom() <= viewport.bottom(),
                "{scenario}: Appearance heading outside viewport: heading={heading:?}, viewport={viewport:?}, offset={:?}",
                scroll.offset()
            );
            assert_eq!(
                scroll.offset().y,
                px(0.),
                "{scenario}: expected new result at top"
            );
            Some(())
        }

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

        #[gpui::test]
        fn storage_diagnostics_waits_for_status_and_uses_the_activity_report(
            cx: &mut TestAppContext,
        ) {
            assert_eq!(check_storage_diagnostics(cx), Some(()));
        }

        const DIAGNOSTICS_SENTINEL: &str = "clipboard before diagnostics";
        const DIAGNOSTICS_DB: &str = "fixture-private-db/state.sqlite3";
        const DIAGNOSTICS_CONFIG: &str = "fixture-private-config/config.toml";

        fn check_storage_diagnostics(cx: &mut TestAppContext) -> Option<()> {
            let (studio, cx, _temp) = compact_settings(cx, Language::En)?;
            let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
            check_storage_menu(cx)?;
            check_pending_storage_diagnostics(&pane, cx)?;
            let mut app = diagnostics_snapshot();
            app.db_path = DIAGNOSTICS_DB.into();
            app.config_path = DIAGNOSTICS_CONFIG.into();
            pane.update(cx, |pane, cx| {
                pane.app = Some(app.clone());
                // Preserve a usable loaded snapshot during an ongoing refresh.
                cx.notify();
            });
            redraw(cx);
            let storage = tree(cx)?;
            assert!(storage.contains(DIAGNOSTICS_DB) && !storage.contains(DIAGNOSTICS_CONFIG));
            assert!(storage.contains("Excludes names, paths, IDs and raw errors."));
            assert!(cx.debug_bounds("settings-db-path-pending").is_none());
            click(cx, "settings-copy-diagnostics")?;
            let report = cx.update(|_, app| app.read_from_clipboard()?.text())?;
            assert!(report.contains(
                "Sync · uploading · preview=false · stopping=false · rejected=2 · failed=1"
            ));
            assert!(!report.contains("fixture-private") && !report.contains("987654321"));
            assert_notice(cx, "studio-notice-diagnostics", "Diagnostics copied.", true)?;
            assert!(!studio.read_with(cx, |studio, _| studio.copied_activity));

            click(cx, "settings-Advanced")?;
            let advanced = tree(cx)?;
            assert!(advanced.contains(DIAGNOSTICS_CONFIG) && !advanced.contains(DIAGNOSTICS_DB));
            assert!(advanced.contains("Quit Studio before editing it."));
            assert!(cx.debug_bounds("settings-copy-diagnostics").is_none());
            assert!(cx.debug_bounds("settings-save-schedule").is_none());
            assert!(cx.debug_bounds("settings-save-general").is_none());
            check_activity_copy_parity(&studio, cx, app, report)
        }

        fn check_storage_menu(cx: &mut VisualTestContext) -> Option<()> {
            assert!(
                cx.debug_bounds("settings-Storage").is_some(),
                "Storage & diagnostics needs a distinct destination"
            );
            let menu = cx.debug_bounds("settings-menu")?;
            let mut previous = None;
            for id in [
                "settings-General",
                "settings-Appearance",
                "settings-Language",
                "settings-Connections",
                "settings-Schedule",
                "settings-Storage",
                "settings-Advanced",
            ] {
                let bounds = cx.debug_bounds(id)?;
                assert!(menu.contains(&bounds.center()));
                assert!(
                    previous.is_none_or(|bottom| bounds.top() >= bottom),
                    "{id} is out of order"
                );
                previous = Some(bounds.bottom());
            }
            Some(())
        }

        fn check_pending_storage_diagnostics(
            pane: &Entity<SettingsPane>,
            cx: &mut VisualTestContext,
        ) -> Option<()> {
            pane.update(cx, |pane, cx| {
                pane.app = None;
                pane.refreshing = true;
                cx.notify();
            });
            redraw(cx);
            click(cx, "settings-Storage")?;
            assert!(cx.debug_bounds("settings-db-path-pending").is_some());
            assert!(cx.debug_bounds("settings-config-path-pending").is_none());
            let pending = tree(cx)?;
            assert!(pending.contains("Checking Studio status…"));
            assert!(!pending.contains(DIAGNOSTICS_DB) && !pending.contains(DIAGNOSTICS_CONFIG));
            cx.update(|_, app| {
                app.write_to_clipboard(gpui::ClipboardItem::new_string(
                    DIAGNOSTICS_SENTINEL.into(),
                ));
            });
            click(cx, "settings-copy-diagnostics")?;
            assert_eq!(
                cx.update(|_, app| app.read_from_clipboard()?.text())
                    .as_deref(),
                Some(DIAGNOSTICS_SENTINEL)
            );
            assert!(cx.debug_bounds("studio-notice-diagnostics").is_none());

            Some(())
        }

        fn check_activity_copy_parity(
            studio: &Entity<StudioRoot>,
            cx: &mut VisualTestContext,
            app: AppStateDto,
            report: String,
        ) -> Option<()> {
            let dashboard = studio.read_with(cx, |studio, _| studio.dashboard.clone());
            cx.simulate_keystrokes("ctrl-j");
            redraw(cx);
            dashboard.update(cx, |pane, cx| {
                pane.app = Some(app);
                cx.notify();
            });
            redraw(cx);
            let active_viewport = cx.debug_bounds("scrollbar-overlay")?;
            scroll_at(cx, active_viewport.center(), -1_500.);
            cx.update(|_, app| {
                app.write_to_clipboard(gpui::ClipboardItem::new_string(
                    DIAGNOSTICS_SENTINEL.into(),
                ));
            });
            click(cx, "copy-diagnostics")?;
            assert_eq!(
                cx.update(|_, app| app.read_from_clipboard()?.text()),
                Some(report)
            );
            assert!(studio.read_with(cx, |studio, _| studio.copied_activity));
            assert!(cx.debug_bounds("studio-notice-diagnostics").is_none());
            assert!(cx.debug_bounds("activity-copy-notice").is_some());
            assert!(tree(cx)?.contains("Diagnostics copied."));
            cx.simulate_keystrokes("ctrl-j");
            redraw(cx);
            assert!(!studio.read_with(cx, |studio, _| studio.copied_activity));
            assert!(cx.debug_bounds("activity-copy-notice").is_none());
            assert_notice(cx, "studio-notice-diagnostics", "Diagnostics copied.", true)?;
            Some(())
        }

        fn diagnostics_snapshot() -> AppStateDto {
            use crate::desktop::types::{ActiveJobDto, JobKind, JobPhase, JobProgressDto};
            let mut app = fixture();
            app.auth.gp_auth_detail = "fixture-private-token".into();
            app.auth.weibo_detail = "fixture-private-cookie".into();
            app.active_jobs.push(ActiveJobDto {
                id: 987_654_321,
                kind: JobKind::Sync,
                started_at: "fixture-private-time".into(),
                stop_requested: false,
                dry_run: false,
                scope: Some("fixture-private-scope".into()),
                progress: JobProgressDto {
                    phase: JobPhase::Uploading,
                    message: "fixture-private-error".into(),
                    album: Some("Album Mẫu fixture-private".into()),
                    uid: Some("fixture-private-uid".into()),
                    photos_rejected: 2,
                    photos_failed: 1,
                    ..JobProgressDto::default()
                },
            });
            app.active_job = app.active_jobs.first().cloned();
            app
        }

        #[gpui::test]
        fn readonly_settings_routes_preserve_hidden_drafts_and_save_scope(cx: &mut TestAppContext) {
            assert_eq!(check_readonly_routes(cx), Some(()));
        }

        fn check_readonly_routes(cx: &mut TestAppContext) -> Option<()> {
            let (studio, cx, temp) = compact_settings(cx, Language::Vi)?;
            let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
            let config = temp.path().join("config.toml");
            let original = "[desktop]\nlive_watch_interval_minutes = 60\nclose_to_tray = false\n";
            std::fs::write(&config, original).ok()?;
            pane.update_in(cx, |pane, window, cx| {
                let mut app = fixture();
                app.schedule.live_watch_interval_minutes = 60;
                app.schedule.close_to_tray = false;
                pane.flags
                    .bind_general(GeneralSettings::from(&app.schedule));
                pane.bind_schedule(&app.schedule, window, cx);
                pane.app = Some(app);
                pane.flags.close_to_tray = true;
                pane.timers[TimerField::WatchMinutes as usize]
                    .update(cx, |input, cx| input.set_value("73", window, cx));
                pane.refresh_dirty(cx);
                let mut style = Style::current(cx);
                style.theme = if style.theme == Preference::Light {
                    Preference::Dark
                } else {
                    Preference::Light
                };
                pane.preview(style, cx);
                assert!(pane.general_dirty() && pane.schedule_dirty && pane.previewing());
            });
            redraw(cx);
            let preview = cx.update(|_, app| Style::current(app));
            click(cx, "settings-search")?;
            cx.simulate_input("chan doan");
            redraw(cx);
            assert!(cx.debug_bounds("settings-storage-content").is_some());
            assert!(cx.debug_bounds("settings-advanced-content").is_none());
            let save = if cfg!(target_os = "macos") {
                "cmd-s"
            } else {
                "ctrl-s"
            };
            cx.simulate_keystrokes(save);
            redraw(cx);
            assert_eq!(std::fs::read(&config).ok()?.as_slice(), original.as_bytes());
            let launcher = if cfg!(target_os = "macos") {
                "cmd-k"
            } else {
                "ctrl-k"
            };
            for (query, label, visible, hidden) in [
                (
                    "tep cau hinh",
                    "Cài đặt · Nâng cao",
                    "settings-advanced-content",
                    "settings-storage-content",
                ),
                (
                    "local database",
                    "Cài đặt · Lưu trữ và chẩn đoán",
                    "settings-storage-content",
                    "settings-advanced-content",
                ),
                (
                    "ket noi",
                    "Cài đặt · Tài khoản",
                    "settings-connections-content",
                    "settings-storage-content",
                ),
            ] {
                cx.simulate_keystrokes(launcher);
                redraw(cx);
                cx.simulate_input(query);
                assert!(tree(cx)?.contains(label), "Launcher must find {query}");
                cx.simulate_keystrokes("enter");
                redraw(cx);
                assert!(cx.debug_bounds(visible).is_some() && cx.debug_bounds(hidden).is_none());
                cx.simulate_keystrokes(save);
                redraw(cx);
                assert_eq!(std::fs::read(&config).ok()?.as_slice(), original.as_bytes());
                assert!(pane.read_with(cx, |pane, app| {
                    pane.general_dirty()
                        && pane.schedule_dirty
                        && pane.previewing()
                        && pane.search.read(app).value().is_empty()
                        && pane.timers[TimerField::WatchMinutes as usize]
                            .read(app)
                            .value()
                            == "73"
                }));
                assert_eq!(cx.update(|_, app| Style::current(app)), preview);
            }
            Some(())
        }

        #[gpui::test]
        fn clearing_settings_search_restores_focus_from_a_removed_switch(cx: &mut TestAppContext) {
            assert_eq!(check_clear_result_focus(cx), Some(()));
        }

        fn check_clear_result_focus(cx: &mut TestAppContext) -> Option<()> {
            let (studio, cx, _temp) = compact_settings(cx, Language::En)?;
            let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
            let focus = pane.read_with(cx, |pane, app| {
                gpui::Focusable::focus_handle(pane.search.read(app), app)
            });
            click(cx, "settings-General")?;
            click(cx, "settings-search")?;
            cx.simulate_input("watch");
            redraw(cx);
            click(cx, "settings-watch-switch")?;
            click(cx, "settings-watch-switch")?;
            assert!(!cx.update(|window, _| focus.is_focused(window)));
            click(cx, "clear-setting-search")?;
            assert!(cx.debug_bounds("settings-watch-switch").is_none());
            assert!(
                cx.update(|window, _| focus.is_focused(window)),
                "clearing search must focus the persistent search input"
            );
            Some(())
        }

        #[gpui::test]
        fn section_navigation_replaces_unmounted_switch_focus_for_the_save_shortcut(
            cx: &mut TestAppContext,
        ) {
            assert_eq!(check_section_switch_focus(cx), Some(()));
        }

        fn check_section_switch_focus(cx: &mut TestAppContext) -> Option<()> {
            let (studio, cx, temp) = compact_settings(cx, Language::En)?;
            let config = temp.path().join("config.toml");
            std::fs::write(
                &config,
                "[desktop]\nlive_watch_enabled = false\nlive_watch_interval_minutes = 60\n",
            )
            .ok()?;
            let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
            click(cx, "settings-Schedule")?;
            pane.update_in(cx, |pane, window, cx| {
                let mut app = fixture();
                app.schedule.live_watch_enabled = false;
                app.schedule.live_watch_interval_minutes = 60;
                pane.flags
                    .bind_general(GeneralSettings::from(&app.schedule));
                pane.bind_schedule(&app.schedule, window, cx);
                pane.app = Some(app);
                pane.timers[TimerField::WatchMinutes as usize]
                    .update(cx, |input, cx| input.set_value("73", window, cx));
                pane.refresh_dirty(cx);
                cx.notify();
            });
            redraw(cx);
            click(cx, "settings-watch-switch")?;
            assert!(pane.read_with(cx, |pane, _| pane.flags.watch));
            click(cx, "settings-watch-switch")?;
            assert!(!pane.read_with(cx, |pane, _| pane.flags.watch));
            let switch = cx.update(|window, app| window.focused(app))?;
            click(cx, "settings-General")?;
            assert!(
                cx.update(|window, app| window.focused(app).is_some() && !switch.is_focused(window)),
                "section navigation must replace the unmounted switch focus"
            );
            click(cx, "settings-Schedule")?;
            cx.simulate_keystrokes(if cfg!(target_os = "macos") {
                "cmd-s"
            } else {
                "ctrl-s"
            });
            redraw(cx);
            let saved = w2g_core::config::load_config_doc(&config).ok()?.desktop;
            assert_eq!(saved.live_watch_interval_minutes, 73);
            assert!(!saved.live_watch_enabled);
            Some(())
        }

        #[gpui::test]
        fn general_partial_save_does_not_accept_an_unreadable_config_fallback(
            cx: &mut TestAppContext,
        ) {
            let Some((studio, cx, _temp)) = compact_settings(cx, Language::En) else {
                panic!("mount actual Settings");
            };
            let pane = studio
                .read_with(cx, |studio, _| studio.settings.clone())
                .unwrap();
            pane.update_in(cx, |pane, window, cx| {
                let mut initial = fixture();
                initial.schedule.run_at_login = false;
                initial.schedule.close_to_tray = false;
                pane.flags.bind_general(GeneralSettings::from(&initial.schedule));
                pane.bind_schedule(&initial.schedule, window, cx);
                pane.app = Some(initial.clone());
                pane.flags.start_at_login = true;
                pane.flags.close_to_tray = true;
                assert!(pane.general_dirty());
                pane.general_error = Some("Run at login changed, but the general settings were not saved: fixture failure".to_owned());

                // Registry now reflects the actual successful startup change,
                // but the unreadable config reports the default tray value.
                let mut invalid = initial.clone();
                invalid.schedule.run_at_login = true;
                invalid.schedule.close_to_tray = true;
                invalid.config_error = Some("fixture config unreadable".to_owned());
                pane.reconcile_schedule(&invalid.schedule, false, window, cx);
                pane.app = Some(invalid);
                pane.refresh_dirty(cx);
                assert!(pane.general_dirty(), "unsaved tray must not look saved after a partial write");
                assert!(!pane.general_flags_editable());
                assert_eq!(pane.general_request(), Some(GeneralUpdateReq { run_at_login: None, close_to_tray: Some(true) }));

                let mut restored = initial;
                restored.schedule.run_at_login = true;
                pane.reconcile_schedule(&restored.schedule, true, window, cx);
                pane.app = Some(restored);
                pane.refresh_dirty(cx);
                assert!(pane.general_dirty() && pane.general_flags_editable());
                assert_eq!(pane.general_request(), Some(GeneralUpdateReq { run_at_login: None, close_to_tray: Some(true) }));
                pane.revert_general(cx);
                assert!(!pane.general_dirty());
                assert!(pane.flags.start_at_login);
                assert!(!pane.flags.close_to_tray);
                assert!(pane.general_error.is_none());

                // A first snapshot from an unreadable config is not an editable baseline.
                pane.app = None;
                pane.last_valid_tray = None;
                let mut unreadable = fixture();
                unreadable.schedule.close_to_tray = true;
                unreadable.config_error = Some("fixture initial unreadable config".to_owned());
                pane.reconcile_schedule(&unreadable.schedule, false, window, cx);
                pane.app = Some(unreadable);
                assert!(pane.saved_general().is_none());
                assert!(!pane.general_flags_editable());
                assert!(!pane.general_dirty());
            });
        }

        #[gpui::test]
        fn discarding_settings_reverts_the_unsent_group_during_another_save(
            cx: &mut TestAppContext,
        ) {
            let Some((studio, cx, _temp)) = compact_settings(cx, Language::En) else {
                panic!("mount actual Settings");
            };
            let pane = studio
                .read_with(cx, |studio, _| studio.settings.clone())
                .unwrap();
            for saving in [Section::Schedule, Section::General] {
                pane.update_in(cx, |pane, window, cx| {
                    let mut app = fixture();
                    app.schedule.close_to_tray = false;
                    pane.flags
                        .bind_general(GeneralSettings::from(&app.schedule));
                    pane.bind_schedule(&app.schedule, window, cx);
                    pane.app = Some(app);
                    pane.flags.close_to_tray = true;
                    pane.timers[TimerField::WatchMinutes as usize]
                        .update(cx, |input, cx| input.set_value("73", window, cx));
                    pane.refresh_dirty(cx);
                    assert!(pane.general_dirty() && pane.schedule_dirty);
                    pane.begin_settings_save(saving, cx);
                    // The Studio discard confirmation calls this same handler.
                    pane.revert(window, cx);
                    assert_eq!(pane.saving_settings, Some(saving));
                    assert_eq!(pane.general_dirty(), saving == Section::General);
                    assert_eq!(pane.schedule_dirty, saving == Section::Schedule);
                    pane.finish_settings_save(cx);
                });
            }
        }

        #[gpui::test]
        fn general_settings_is_separate_from_the_schedule_draft(cx: &mut TestAppContext) {
            assert_eq!(check_general_settings(cx), Some(()));
        }

        fn check_general_settings(cx: &mut TestAppContext) -> Option<()> {
            let (studio, cx, temp) = compact_settings(cx, Language::En)?;
            let config = temp.path().join("config.toml");
            let original = "[desktop]\nlive_watch_enabled = false\nlive_watch_interval_minutes = 60\nclose_to_tray = false\n";
            std::fs::write(&config, original).ok()?;
            let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
            click(cx, "settings-Schedule")?;
            pane.update_in(cx, |pane, window, cx| {
                let mut app = fixture();
                app.schedule.live_watch_enabled = false;
                app.schedule.live_watch_interval_minutes = 60;
                app.schedule.close_to_tray = false;
                pane.flags
                    .bind_general(GeneralSettings::from(&app.schedule));
                pane.bind_schedule(&app.schedule, window, cx);
                pane.app = Some(app);
                pane.timers[TimerField::WatchMinutes as usize]
                    .update(cx, |input, cx| input.set_value("73", window, cx));
                pane.refresh_dirty(cx);
                cx.notify();
            });
            redraw(cx);
            assert!(pane.read_with(cx, |pane, _| pane.schedule_dirty));
            assert!(cx.debug_bounds("settings-close-to-tray").is_none());
            assert!(
                cx.debug_bounds("settings-General").is_some(),
                "General destination missing"
            );
            click(cx, "settings-General")?;
            assert!(cx.debug_bounds("timer-0").is_none());
            let save = if cfg!(target_os = "macos") {
                "cmd-s"
            } else {
                "ctrl-s"
            };
            cx.simulate_keystrokes(save);
            redraw(cx);
            assert_eq!(std::fs::read_to_string(&config).ok()?, original);
            click(cx, "settings-Schedule")?;
            assert!(pane.read_with(cx, |pane, app| {
                pane.schedule_dirty
                    && pane.timers[TimerField::WatchMinutes as usize]
                        .read(app)
                        .value()
                        == "73"
            }));
            // Dirty General and Schedule must each survive saving the other.
            // Only Windows exposes the real startup/window form; never alter
            // a real startup registration during the test.
            click(cx, "settings-General")?;
            if cfg!(windows) {
                check_windows_general_draft(cx, &pane, &config, save)?;
            } else {
                assert!(cx.debug_bounds("settings-save-general").is_none());
                assert!(tree(cx)?.contains("Linux Studio has no tray"));
                // An external General preference may change while this
                // platform's hidden setting remains unavailable.
                let updated = original.replace("close_to_tray = false", "close_to_tray = true");
                std::fs::write(&config, updated).ok()?;
                click(cx, "settings-Schedule")?;
                cx.simulate_keystrokes(save);
                redraw(cx);
                let saved = w2g_core::config::load_config_doc(&config).ok()?.desktop;
                assert!(saved.close_to_tray);
                assert_eq!(saved.live_watch_interval_minutes, 73);
            }

            // Search in unaccented Vietnamese opens the General group.
            cx.simulate_keystrokes(if cfg!(target_os = "macos") {
                "cmd-k"
            } else {
                "ctrl-k"
            });
            redraw(cx);
            cx.simulate_input("khoi dong");
            assert!(tree(cx)?.contains("Settings · General"));
            cx.simulate_keystrokes("enter");
            redraw(cx);
            assert!(cx.debug_bounds("timer-0").is_none());
            Some(())
        }

        fn check_windows_general_draft(
            cx: &mut VisualTestContext,
            pane: &Entity<SettingsPane>,
            config: &std::path::Path,
            save: &str,
        ) -> Option<()> {
            click(cx, "settings-close-to-tray")?;
            assert!(pane.read_with(cx, |pane, _| pane.general_dirty()));
            click(cx, "settings-Schedule")?;
            assert!(
                pane.read_with(cx, |pane, app| {
                    pane.section == Section::Schedule
                        && pane.schedule_dirty
                        && pane
                            .schedule_request(app)
                            .is_ok_and(|req| req.live_watch_interval_minutes == 73)
                }),
                "the visible Schedule draft must still be ready"
            );
            let focus = pane.read_with(cx, |pane, _| {
                pane.section_focus[Section::ALL
                    .iter()
                    .position(|section| *section == Section::Schedule)
                    .unwrap()]
                .clone()
            });
            assert!(
                cx.update(|window, _| focus.is_focused(window)),
                "the Schedule navigation button must own focus"
            );
            cx.simulate_keystrokes(save);
            redraw(cx);
            assert!(
                pane.read_with(cx, |pane, _| pane.schedule_error.is_none()
                    && !pane.schedule_dirty),
                "the actual Schedule save must complete"
            );
            let saved = w2g_core::config::load_config_doc(config).ok()?.desktop;
            assert_eq!(saved.live_watch_interval_minutes, 73);
            assert!(!saved.close_to_tray);
            assert!(pane.read_with(cx, |pane, _| pane.general_dirty()));

            // A malformed hidden Schedule draft must not block a General save.
            pane.update_in(cx, |pane, window, cx| {
                pane.timers[TimerField::WatchMinutes as usize]
                    .update(cx, |input, cx| input.set_value("bad draft", window, cx));
                pane.refresh_dirty(cx);
                cx.notify();
            });
            click(cx, "settings-General")?;
            cx.simulate_keystrokes(save);
            redraw(cx);
            let saved = w2g_core::config::load_config_doc(config).ok()?.desktop;
            assert!(saved.close_to_tray);
            assert_eq!(saved.live_watch_interval_minutes, 73);
            assert!(pane.read_with(cx, |pane, app| {
                !pane.general_dirty()
                    && pane.schedule_dirty
                    && pane.timers[TimerField::WatchMinutes as usize]
                        .read(app)
                        .value()
                        == "bad draft"
            }));
            click(cx, "settings-close-to-tray")?;
            click(cx, "settings-revert-general")?;
            assert!(!pane.read_with(cx, |pane, _| pane.general_dirty()));
            assert!(pane.read_with(cx, |pane, _| pane.schedule_dirty));
            assert!(
                w2g_core::config::load_config_doc(config)
                    .ok()?
                    .desktop
                    .close_to_tray
            );
            Some(())
        }

        #[gpui::test]
        fn settings_save_shortcut_leaves_a_hidden_schedule_draft_untouched(
            cx: &mut TestAppContext,
        ) {
            assert_eq!(check_save_visible_settings(cx), Some(()));
        }

        fn check_save_visible_settings(cx: &mut TestAppContext) -> Option<()> {
            const ORIGINAL: &str =
                "[desktop]\nlive_watch_enabled = false\nlive_watch_interval_minutes = 60\n";
            let (studio, cx, temp) = compact_settings(cx, Language::En)?;
            let path = temp.path().join("config.toml");
            std::fs::write(&path, ORIGINAL).ok()?;
            click(cx, "settings-Schedule")?;
            let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
            pane.update_in(cx, |pane, window, cx| {
                let mut app = fixture();
                app.schedule.live_watch_enabled = false;
                app.schedule.live_watch_interval_minutes = 60;
                pane.bind_schedule(&app.schedule, window, cx);
                pane.app = Some(app);
                pane.timers[TimerField::WatchMinutes as usize]
                    .update(cx, |input, cx| input.set_value("73", window, cx));
                pane.refresh_dirty(cx);
                cx.notify();
            });
            redraw(cx);
            assert!(pane.read_with(cx, |pane, _| pane.schedule_dirty));

            let save = if cfg!(target_os = "macos") {
                "cmd-s"
            } else {
                "ctrl-s"
            };
            click(cx, "settings-Appearance")?;
            assert!(cx.debug_bounds("style-color-scheme").is_some());
            assert!(cx.debug_bounds("timer-0").is_none());
            cx.simulate_keystrokes(save);
            redraw(cx);
            assert_eq!(std::fs::read(&path).ok()?.as_slice(), ORIGINAL.as_bytes());
            assert!(pane.read_with(cx, |pane, app| {
                pane.schedule_dirty
                    && pane.timers[TimerField::WatchMinutes as usize]
                        .read(app)
                        .value()
                        == "73"
            }));

            // A unique visible result, not the underlying Appearance tab,
            // determines the handler while Settings search is active.
            click(cx, "settings-search")?;
            cx.simulate_input("watch");
            redraw(cx);
            assert!(cx.debug_bounds("timer-0").is_some());
            assert!(cx.debug_bounds("style-color-scheme").is_none());
            cx.simulate_keystrokes(save);
            redraw(cx);
            let saved = w2g_core::config::load_config_doc(&path).ok()?.desktop;
            assert_eq!(saved.live_watch_interval_minutes, 73);
            assert!(!saved.live_watch_enabled);
            assert!(!pane.read_with(cx, |pane, _| pane.schedule_dirty));
            Some(())
        }

        #[gpui::test]
        fn schedule_feedback_preserves_draft_scope_and_action_layout(cx: &mut TestAppContext) {
            assert!(
                check_schedule_feedback_layout(cx).is_some(),
                "mount the compact Schedule and exercise its real draft and Save controls"
            );
        }

        #[gpui::test]
        fn watch_timer_edit_follows_an_external_cleanup_update(cx: &mut TestAppContext) {
            assert!(check_unedited_cleanup_refresh(cx).is_some());
        }

        fn check_unedited_cleanup_refresh(cx: &mut TestAppContext) -> Option<()> {
            let (studio, cx, _temp) = compact_settings(cx, Language::En)?;
            click(cx, "settings-Schedule")?;
            let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
            pane.update_in(cx, |pane, window, cx| {
                let mut app = fixture();
                app.schedule.cleanup_scope = Some(CleanupScopeDto {
                    configured_mode: ScheduledCleanup::Both,
                    archive_allowed: true,
                    ..CleanupScopeDto::default()
                });
                pane.flags
                    .bind_general(GeneralSettings::from(&app.schedule));
                pane.bind_schedule(&app.schedule, window, cx);
                pane.app = Some(app.clone());
                pane.timers[TimerField::WatchMinutes as usize].update(cx, |input, cx| {
                    input.set_value("61", window, cx);
                });
                pane.refresh_dirty(cx);
                assert!(pane.schedule_dirty);
                let scope = app.schedule.cleanup_scope.as_mut();
                if let Some(scope) = scope {
                    scope.configured_mode = ScheduledCleanup::SearchAndTrash;
                    scope.archive_allowed = false;
                }
                app.schedule.auto_sync_enabled = true;
                app.schedule.auto_sync_times = vec!["06:25".to_owned()];
                app.schedule.auto_sync_interval_hours = 8;
                app.schedule.run_at_login = true;
                app.schedule.close_to_tray = true;
                app.schedule.auto_trash_interval_hours = 24;
                app.schedule.auto_trash_times = vec!["05:00".to_owned()];
                pane.reconcile_schedule(&app.schedule, true, window, cx);
                pane.app = Some(app);
                pane.refresh_dirty(cx);
                assert_eq!(pane.cleanup_mode_choice, ScheduledCleanup::SearchAndTrash);
                assert!(pane.schedule_dirty);
                let request = pane.schedule_request(cx).ok()?;
                assert_eq!(request.cleanup_change, None);
                assert_eq!(request.run_at_login, None);
                assert_eq!(request.close_to_tray, None);
                assert_eq!(
                    pane.flags.general(),
                    GeneralSettings {
                        run_at_login: true,
                        close_to_tray: true
                    }
                );
                assert!(!pane.general_dirty());
                assert!(request.auto_sync_enabled);
                assert_eq!(request.auto_sync_times, ["06:25"]);
                assert_eq!(request.auto_sync_interval_hours, 8);
                assert_eq!(request.live_watch_interval_minutes, 61);
                assert_eq!(request.auto_trash_interval_hours, 24);
                assert_eq!(request.auto_trash_times, ["05:00"]);
                Some(())
            })
        }

        #[gpui::test]
        fn blocked_archive_needs_an_explicit_picker_confirmation(cx: &mut TestAppContext) {
            assert!(check_same_mode_archive_consent(cx).is_some());
        }

        fn check_same_mode_archive_consent(cx: &mut TestAppContext) -> Option<()> {
            let (studio, cx, temp) = compact_settings(cx, Language::En)?;
            let config = temp.path().join("config.toml");
            std::fs::write(
                &config,
                "[desktop]\nauto_trash_enabled = true\nauto_trash_interval_hours = 1\n[search_trash]\nscheduled_cleanup = \"archive_to_trash\"\n",
            ).ok()?;
            w2g_db::SyncDatabase::open(temp.path().join("state.sqlite3")).ok()?;
            click(cx, "settings-Schedule")?;
            let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
            pane.update_in(cx, SettingsPane::refresh);
            redraw(cx);
            assert!(tree(cx)?.contains("Archive to Trash is blocked."));
            assert!(!tree(cx)?.contains("Sweeps tracked uploads"));

            let choose = |cx: &mut VisualTestContext| {
                let form = cx.debug_bounds("settings-form-viewport")?;
                scroll_at(cx, form.center(), -1_500.);
                click(cx, "settings-cleanup-mode")?;
                click(cx, "cleanup-mode-option-archive_to_trash")
            };
            choose(cx)?;
            let pending = pane.read_with(cx, SettingsPane::schedule_request).ok()?;
            assert_eq!(
                pending.cleanup_change.and_then(|change| change.mode),
                Some(ScheduledCleanup::ArchiveToTrash)
            );
            assert!(tree(cx)?.contains("Sweeps tracked uploads"));
            let form = cx.debug_bounds("settings-form-viewport")?;
            scroll_at(cx, form.center(), -1_500.);
            click(cx, "settings-revert-schedule")?;
            assert!(tree(cx)?.contains("Archive to Trash is blocked."));

            cx.update(|window, app| {
                studio.update(app, |studio, cx| {
                    let mut style = Style::current(cx);
                    style.language = Language::Vi;
                    studio.change_style(style, window, cx);
                });
            });
            redraw(cx);
            assert!(tree(cx)?.contains("Chưa cho phép chuyển ảnh lưu trữ vào thùng rác."));
            let reverted = pane.read_with(cx, SettingsPane::schedule_request).ok()?;
            assert!(reverted.cleanup_change.is_none());
            assert!(
                !w2g_core::config::load_config_doc(&config)
                    .ok()?
                    .search_trash
                    .scheduled_archive_allow_all_albums
            );

            choose(cx)?;
            let form = cx.debug_bounds("settings-form-viewport")?;
            scroll_at(cx, form.center(), -1_500.);
            click(cx, "settings-save-schedule")?;
            redraw(cx);
            let saved = w2g_core::config::load_config_doc(&config)
                .ok()?
                .search_trash;
            assert_eq!(saved.scheduled_cleanup, ScheduledCleanup::ArchiveToTrash);
            assert!(saved.scheduled_archive_allow_all_albums);
            assert!(!saved.scheduled_search_allow_all_albums);
            Some(())
        }

        #[gpui::test]
        fn cleanup_mode_select_updates_draft_warning_request_and_revert(cx: &mut TestAppContext) {
            assert!(
                check_cleanup_mode_select_and_revert(cx).is_some(),
                "select a cleanup mode in Studio, preview the warning, verify the typed save request, and revert"
            );
        }

        fn check_cleanup_mode_select_and_revert(cx: &mut TestAppContext) -> Option<()> {
            let (studio, cx, temp) = compact_settings(cx, Language::En)?;
            let cfg_path = temp.path().join("config.toml");
            std::fs::write(
                &cfg_path,
                "[desktop]\nauto_trash_enabled = true\nauto_trash_interval_hours = 1\n\n[search_trash]\nscheduled_search_allow_all_albums = true\n[search_trash.keywords]\nposter = \"all\"\n",
            )
            .ok()?;
            w2g_db::SyncDatabase::open(temp.path().join("state.sqlite3")).ok()?;

            click(cx, "settings-Schedule")?;
            let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
            pane.update_in(cx, SettingsPane::refresh);
            redraw(cx);
            assert!(
                tree(cx)?.contains("1 search source active across all tracked albums."),
                "initial scope summary should report the active source"
            );
            assert!(
                cx.debug_bounds("settings-cleanup-archive-warning")
                    .is_none()
            );

            let form = cx.debug_bounds("settings-form-viewport")?;
            scroll_at(cx, form.center(), -1_500.);
            click(cx, "settings-cleanup-mode")?;
            click(cx, "cleanup-mode-option-both")?;

            assert!(pane.read_with(cx, |pane, _| pane.schedule_dirty));
            assert_eq!(
                pane.read_with(cx, |pane, _| pane.cleanup_mode_choice),
                ScheduledCleanup::Both
            );
            assert!(
                cx.debug_bounds("settings-cleanup-archive-warning")
                    .is_some(),
                "selecting Both must show the Archive warning before saving"
            );
            let req = pane.read_with(cx, SettingsPane::schedule_request).ok()?;
            assert_eq!(
                req.cleanup_change.and_then(|change| change.mode),
                Some(ScheduledCleanup::Both)
            );

            scroll_at(cx, form.center(), -1_500.);
            click(cx, "settings-revert-schedule")?;
            assert!(
                !pane.read_with(cx, |pane, _| pane.schedule_dirty),
                "Revert Draft must clear dirty state"
            );
            assert_eq!(
                pane.read_with(cx, |pane, _| pane.cleanup_mode_choice),
                ScheduledCleanup::SearchAndTrash
            );
            assert!(
                cx.debug_bounds("settings-cleanup-archive-warning")
                    .is_none(),
                "reverting to Search & Trash must hide the Archive warning"
            );

            // Switching Studio language refreshes Cleanup mode option labels live.
            cx.update(|window, app| {
                studio.update(app, |studio, cx| {
                    let mut style = Style::current(cx);
                    style.language = Language::Vi;
                    studio.change_style(style, window, cx);
                });
            });
            redraw(cx);
            assert!(
                tree(cx)?.contains("1 nguồn tìm kiếm đang hoạt động trên mọi album đang theo dõi."),
                "Vietnamese scope summary should update after language switch"
            );
            assert!(
                pane.read_with(cx, |pane, app| {
                    pane.cleanup_mode_select.read(app).selected_value()
                        == Some(&ScheduledCleanup::SearchAndTrash)
                        && pane.cleanup_mode_language == Language::Vi
                }),
                "cleanup mode picker must preserve selection and update language"
            );
            Some(())
        }

        fn check_schedule_feedback_layout(cx: &mut TestAppContext) -> Option<()> {
            const INTERVAL: &str = "timer-4";
            let (studio, cx, temp) = compact_settings(cx, Language::Vi)?;
            // Platform activation is distinct from simulated focus and a11y.
            // GPUI suppresses focus listeners while a test window is inactive.
            cx.update(|window, _| window.activate_window());
            cx.run_until_parked();
            assert!(cx.update(|window, _| window.is_window_active()));
            click(cx, "settings-Schedule")?;
            let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
            pane.update_in(cx, |pane, window, cx| {
                let mut app = fixture();
                app.schedule.cleanup_scope = Some(CleanupScopeDto {
                    configured_mode: ScheduledCleanup::ArchiveToTrash,
                    allowed_mode: Some(ScheduledCleanup::ArchiveToTrash),
                    archive_allowed: true,
                    ..CleanupScopeDto::default()
                });
                app.schedule.auto_trash_enabled = true;
                app.schedule.live_watch_enabled = true;
                app.live_watch.enabled = true;
                pane.bind_schedule(&app.schedule, window, cx);
                pane.app = Some(app);
                pane.refresh_dirty(cx);
                cx.notify();
            });
            redraw(cx);
            let form = cx.debug_bounds("settings-form-viewport")?;
            scroll_at(cx, form.center(), -1_500.);
            let timer = cx.debug_bounds(INTERVAL)?;
            if !form.contains(&timer.center()) {
                scroll_at(
                    cx,
                    form.center(),
                    f32::from(form.center().y - timer.center().y),
                );
            }
            let geometry = schedule_anchors(cx)?;
            assert!(form.contains(&cx.debug_bounds(INTERVAL)?.center()));
            click(cx, INTERVAL)?;
            let focus = pane.read_with(cx, |pane, app| {
                gpui::Focusable::focus_handle(
                    pane.timers[TimerField::CleanupHours as usize].read(app),
                    app,
                )
            });
            assert!(cx.update(|window, _| focus.is_focused(window)));
            cx.simulate_keystrokes("ctrl-a");
            cx.simulate_input("x");
            redraw(cx);
            assert_eq!(schedule_anchors(cx)?, geometry);
            assert!(tree(cx)?.contains("Thay đổi dọn dẹp chưa lưu."));
            assert!(cx.update(|window, _| focus.is_focused(window)));

            check_invalid_cleanup_hours(cx, &geometry, &focus)?;
            check_watch_feedback_layout(&pane, cx, &geometry)?;
            assert!(cx.update(|window, _| focus.is_focused(window)));
            check_schedule_status_keyboard(&pane, cx)?;
            check_fitting_watch_status_wheel(&pane, cx)?;
            assert!(
                pane.read_with(cx, |pane, _| pane.app.as_ref().is_some_and(|app| {
                    app.schedule.cleanup_scope.is_some_and(|scope| {
                        scope.configured_mode == ScheduledCleanup::ArchiveToTrash
                    })
                }))
            );
            assert!(!temp.path().join("config.toml").exists());
            assert!(!temp.path().join("state.sqlite3").exists());
            Some(())
        }

        fn check_invalid_cleanup_hours(
            cx: &mut VisualTestContext,
            geometry: &[gpui::Bounds<Pixels>; 8],
            focus: &gpui::FocusHandle,
        ) -> Option<()> {
            let save = if cfg!(target_os = "macos") {
                "cmd-s"
            } else {
                "ctrl-s"
            };
            cx.simulate_keystrokes(save);
            redraw(cx);
            assert_eq!(&schedule_anchors(cx)?, geometry);
            let invalid = tree(cx)?;
            assert!(invalid.contains("Khoảng dọn dẹp phải là số nguyên."));
            assert!(!invalid.contains("must be a whole number"));
            let archive_warning = cx.update(|_, app| {
                let _palette = paint_scope(app);
                tr(ARCHIVE_WARNING)
            });
            assert!(invalid.contains(archive_warning));
            assert!(cx.update(|window, _| focus.is_focused(window)));
            Some(())
        }

        fn check_watch_feedback_layout(
            pane: &Entity<SettingsPane>,
            cx: &mut VisualTestContext,
            geometry: &[gpui::Bounds<Pixels>; 8],
        ) -> Option<()> {
            const FAIL: &str = "Dữ liệu thử: không thể kiểm tra bảng tin.";
            // Exercise the real viewport with synthetic task states; do not
            // schedule a write or dispatch Live Feed Watch to a provider.
            pane.update(cx, |pane, cx| {
                pane.checking = true;
                pane.saving_settings = Some(Section::Schedule);
                pane.schedule_error = None;
                cx.notify();
            });
            redraw(cx);
            assert_eq!(&schedule_anchors(cx)?, geometry);
            let pending = tree(cx)?;
            assert!(pending.contains("Đang lưu…"));

            pane.update(cx, |pane, cx| {
                pane.checking = false;
                pane.saving_settings = None;
                pane.watch_error = Some(FAIL.repeat(20));
                cx.notify();
            });
            redraw(cx);
            assert_eq!(&schedule_anchors(cx)?, geometry);
            scroll_at(cx, geometry[0].center(), 1_500.);
            let watch = cx.debug_bounds("settings-watch-status")?;
            assert!(geometry[0].contains(&watch.center()));
            assert!(tree(cx)?.contains(FAIL));
            let scroll = pane.read_with(cx, |pane, _| pane.watch_status_scroll.clone());
            scroll_at(cx, watch.center(), -2_000.);
            let end = scroll.offset().y;
            assert!(end < px(0.) && end == -scroll.max_offset().y);
            assert_eq!(cx.debug_bounds("settings-watch-status"), Some(watch));
            // At the lower edge, the next wheel step belongs to the form.
            scroll_at(cx, watch.center(), -32.);
            assert_eq!(scroll.offset().y, end);
            assert!(cx.debug_bounds("settings-watch-status")?.top() < watch.top());
            Some(())
        }

        fn check_schedule_status_keyboard(
            pane: &Entity<SettingsPane>,
            cx: &mut VisualTestContext,
        ) -> Option<()> {
            let (schedule_focus, schedule_scroll, watch_focus, watch_scroll) =
                pane.read_with(cx, |pane, _| {
                    (
                        pane.schedule_status_focus.clone(),
                        pane.schedule_status_scroll.clone(),
                        pane.watch_status_focus.clone(),
                        pane.watch_status_scroll.clone(),
                    )
                });
            pane.update(cx, |pane, cx| {
                pane.schedule_error = Some(ScheduleProblem::Backend(
                    "Dữ liệu thử: lịch phải dùng số nguyên. ".repeat(20),
                ));
                pane.schedule_status_scroll.set_offset(Point::default());
                pane.watch_status_scroll.set_offset(Point::default());
                cx.notify();
            });
            redraw(cx);
            // Leave the actual focused cleanup interval; do not directly focus
            // either status region. Shift-Tab exercises the reverse route.
            let form_scroll = pane.read_with(cx, |pane, _| pane.form_scroll.clone());
            tab_to_status(cx, &schedule_focus, "tab")?;
            assert_status_reveal(
                cx,
                "settings-schedule-status",
                &schedule_focus,
                &form_scroll,
                "tab",
            )?;
            assert_status_paging(cx, "settings-schedule-status", &schedule_scroll)?;
            tab_to_status(cx, &watch_focus, "shift-tab")?;
            assert_status_reveal(
                cx,
                "settings-watch-status",
                &watch_focus,
                &form_scroll,
                "shift-tab",
            )?;
            assert_status_paging(cx, "settings-watch-status", &watch_scroll)?;
            Some(())
        }

        fn tab_to_status(
            cx: &mut VisualTestContext,
            target: &gpui::FocusHandle,
            key: &str,
        ) -> Option<()> {
            assert!(!cx.update(|window, _| target.is_focused(window)));
            // Bound traversal even if the compact form adds another control.
            for _ in 0..16 {
                cx.simulate_keystrokes(key);
                redraw(cx);
                if cx.update(|window, _| target.is_focused(window)) {
                    return Some(());
                }
            }
            None
        }

        fn assert_status_reveal(
            cx: &mut VisualTestContext,
            id: &'static str,
            focus: &gpui::FocusHandle,
            form_scroll: &gpui::ScrollHandle,
            navigation: &str,
        ) -> Option<()> {
            let forward = navigation == "tab";
            let edge = |bounds: gpui::Bounds<Pixels>| {
                if forward {
                    bounds.bottom()
                } else {
                    bounds.top()
                }
            };
            cx.simulate_keystrokes(if forward { "shift-tab" } else { "tab" });
            redraw(cx);
            assert!(!cx.update(|window, _| focus.is_focused(window)));

            // Deliberately put the next tab stop entirely outside the scroll
            // viewport without changing the current focus.
            let form = cx.debug_bounds("settings-form-viewport")?;
            scroll_at(
                cx,
                point(form.left() + px(1.), form.center().y),
                if forward { 1_500. } else { -1_500. },
            );
            let hidden = cx.debug_bounds(id)?;
            assert!(
                if forward {
                    hidden.top() >= form.bottom()
                } else {
                    hidden.bottom() <= form.top()
                },
                "{id} was not offscreen before {navigation}: {hidden:?} in {form:?}"
            );

            let original_offset = form_scroll.offset().y;
            cx.simulate_keystrokes(navigation);
            // GPUI exposes callbacks and drawing as separate test operations.
            cx.run_until_parked();
            assert!(
                cx.update(Window::simulate_next_frame) > 0,
                "{navigation} should schedule a frame to reveal {id}"
            );
            cx.run_until_parked();
            assert!(cx.update(|window, _| focus.is_focused(window)));
            let expected_offset = original_offset + edge(form) - edge(hidden);
            let revealed_offset = form_scroll.offset().y;
            assert!(
                f32::from(revealed_offset - expected_offset).abs() <= 1.,
                "{navigation} must adjust the form to reveal {id}: {revealed_offset:?} vs {expected_offset:?}"
            );
            // Paint the scheduled change without refreshing the view, sending
            // another key, or changing the production scroll offset.
            cx.update(|window, app| window.draw(app).clear(app));
            let shown = cx.debug_bounds(id)?;
            assert_eq!(cx.debug_bounds("settings-form-viewport"), Some(form));
            assert!(
                f32::from(edge(shown) - edge(form)).abs() <= 1.,
                "{navigation} must minimally reveal {id}: {shown:?} in {form:?}"
            );
            Some(())
        }

        fn assert_status_paging(
            cx: &mut VisualTestContext,
            id: &'static str,
            scroll: &gpui::ScrollHandle,
        ) -> Option<()> {
            let viewport = cx.debug_bounds(id)?;
            let form = cx.debug_bounds("settings-form-viewport")?;
            assert!(form.contains(&viewport.center()));
            let anchors = schedule_anchors(cx)?;
            assert_eq!(scroll.offset().y, px(0.));
            cx.simulate_keystrokes("pagedown");
            redraw(cx);
            assert!(
                scroll.offset().y < px(0.),
                "Page Down must scroll the focused {id}"
            );
            assert_eq!(cx.debug_bounds(id), Some(viewport));
            assert_eq!(schedule_anchors(cx)?, anchors);
            cx.simulate_keystrokes("pageup");
            redraw(cx);
            assert_eq!(scroll.offset().y, px(0.));
            assert_eq!(schedule_anchors(cx)?, anchors);
            Some(())
        }

        fn check_fitting_watch_status_wheel(
            pane: &Entity<SettingsPane>,
            cx: &mut VisualTestContext,
        ) -> Option<()> {
            pane.update(cx, |pane, cx| {
                if let Some(app) = pane.app.as_mut() {
                    app.live_watch.enabled = false;
                    app.live_watch.last_error = None;
                }
                pane.flags.watch = false;
                pane.watch_error = None;
                cx.notify();
            });
            redraw(cx);
            let form = cx.debug_bounds("settings-form-viewport")?;
            scroll_at(cx, form.center(), 1_500.);
            let watch = cx.debug_bounds("settings-watch-status")?;
            assert!(form.contains(&watch.center()));
            let scroll = pane.read_with(cx, |pane, _| pane.watch_status_scroll.clone());
            assert_eq!(scroll.max_offset().y, px(0.));
            scroll_at(cx, watch.center(), -32.);
            assert_eq!(scroll.offset().y, px(0.));
            assert!(cx.debug_bounds("settings-watch-status")?.top() < watch.top());
            Some(())
        }

        fn schedule_anchors(cx: &mut VisualTestContext) -> Option<[gpui::Bounds<Pixels>; 8]> {
            Some([
                cx.debug_bounds("settings-form-viewport")?,
                cx.debug_bounds("watch-check")?,
                cx.debug_bounds("settings-watch-status")?,
                cx.debug_bounds("settings-cleanup-mode")?,
                cx.debug_bounds("settings-cleanup-effective-scope")?,
                cx.debug_bounds("settings-cleanup-archive-warning")?,
                cx.debug_bounds("settings-save-schedule")?,
                cx.debug_bounds("settings-revert-schedule")?,
            ])
        }

        #[gpui::test]
        fn settings_search_routes_visible_english_and_vietnamese_labels(cx: &mut TestAppContext) {
            assert_eq!(
                check_localized_settings_search(cx),
                Some(()),
                "search Settings in English and Vietnamese"
            );
        }

        fn check_localized_settings_search(cx: &mut TestAppContext) -> Option<()> {
            let (studio, cx, _temp) = compact_settings(cx, Language::Vi)?;
            let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
            let focus = pane.read_with(cx, |pane, app| {
                gpui::Focusable::focus_handle(pane.search.read(app), app)
            });
            click(cx, "settings-search")?;
            for (query, schedule) in [
                ("syn", true),
                ("sch", true),
                ("Check Now", true),
                ("Kiểm tra ngay", true),
                ("Cleanup mode", true),
                ("Chế độ dọn dẹp", true),
                ("Ayu Dark", false),
                ("color sch", false),
                ("Chế độ màu", false),
                ("Solarized", false),
                ("Fonts by area", false),
                ("Phông chữ theo khu vực", false),
                ("phong chu theo khu vuc", false),
                ("dieu huong", false),
                ("Tables and logs", false),
                ("Bang va nhat ky", false),
            ] {
                // Use the real Search input with the test platform's Unicode clipboard.
                cx.update(|_, app| {
                    app.write_to_clipboard(gpui::ClipboardItem::new_string(query.into()));
                });
                cx.simulate_keystrokes("ctrl-a ctrl-v");
                redraw(cx);
                assert!(cx.update(|window, _| focus.is_focused(window)), "{query}");
                assert_eq!(cx.debug_bounds("timer-0").is_some(), schedule, "{query}");
                assert_eq!(
                    cx.debug_bounds("style-theme-picker").is_some(),
                    !schedule,
                    "{query}"
                );
            }
            Some(())
        }

        #[gpui::test]
        fn launcher_opens_matching_settings_group_without_discarding_drafts(
            cx: &mut TestAppContext,
        ) {
            assert_eq!(check_launcher_settings_route(cx), Some(()));
        }

        fn check_launcher_settings_route(cx: &mut TestAppContext) -> Option<()> {
            let (studio, cx, _temp) = compact_settings(cx, Language::Vi)?;
            let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
            click(cx, "settings-Appearance")?;
            click(cx, "style-color-scheme")?;
            click(cx, "style-option-Sáng")?;
            click(cx, "settings-search")?;
            cx.simulate_input("theme");
            redraw(cx);
            assert!(cx.debug_bounds("style-theme-picker").is_some());
            let scroll = pane.read_with(cx, |pane, _| pane.form_scroll.clone());
            let center = cx.debug_bounds("settings-form-viewport")?.center();
            scroll_at(cx, center, -1_500.);
            assert!(scroll.offset().y < px(0.));

            cx.simulate_keystrokes(if cfg!(target_os = "macos") {
                "cmd-k"
            } else {
                "ctrl-k"
            });
            redraw(cx);
            cx.simulate_input("don dep");
            assert!(tree(cx)?.contains("Cài đặt · Đồng bộ và lịch chạy"));
            cx.simulate_keystrokes("enter");
            redraw(cx);
            assert!(cx.debug_bounds("studio-launcher").is_none());
            assert!(cx.debug_bounds("timer-0").is_some());
            assert!(cx.debug_bounds("style-color-scheme").is_none());
            assert_eq!(scroll.offset().y, px(0.));
            assert!(pane.read_with(cx, |pane, app| {
                pane.previewing() && pane.search.read(app).value().is_empty()
            }));

            cx.simulate_keystrokes(if cfg!(target_os = "macos") {
                "cmd-k"
            } else {
                "ctrl-k"
            });
            redraw(cx);
            cx.simulate_input("ngon ngu");
            assert!(tree(cx)?.contains("Cài đặt · Ngôn ngữ"));
            cx.simulate_keystrokes("enter");
            redraw(cx);
            assert!(cx.debug_bounds("style-language-picker").is_some());
            assert!(cx.debug_bounds("style-color-scheme").is_none());
            assert!(pane.read_with(cx, |pane, _| pane.previewing()));
            Some(())
        }

        #[gpui::test]
        fn empty_settings_search_keeps_focus_and_appearance_draft(cx: &mut TestAppContext) {
            assert_eq!(
                check_empty_settings_search(cx),
                Some(()),
                "use Settings search, clear it, and cancel an existing appearance draft"
            );
        }

        fn check_empty_settings_search(cx: &mut TestAppContext) -> Option<()> {
            let (studio, cx, _temp) = compact_settings(cx, Language::Vi)?;
            let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
            let focus = pane.read_with(cx, |pane, app| {
                gpui::Focusable::focus_handle(pane.search.read(app), app)
            });
            let original = cx.update(|_, app| Style::current(app).theme);
            click(cx, "settings-Appearance")?;
            click(cx, "style-color-scheme")?;
            click(cx, "style-option-Sáng")?;
            let apply = cx.debug_bounds("apply-style")?;
            let cancel = cx.debug_bounds("cancel-style")?;
            assert!(cx.debug_bounds("settings-search-empty").is_none());

            click(cx, "settings-search")?;
            cx.simulate_input("qzxqzx");
            let tree = tree(cx)?;
            let empty = cx.debug_bounds("settings-search-empty")?;
            let viewport = cx.debug_bounds("settings-form-viewport")?;
            assert!(viewport.contains(&empty.center()));
            let rendered: serde_json::Value = serde_json::from_str(&tree).ok()?;
            let label_id = format!(
                "{:?}",
                gpui::ElementId::from("settings-search-empty-message")
            );
            let expected =
                Language::Vi.translate("No settings found. Try another term or clear the search.");
            assert!(
                rendered["nodes"].as_object()?.values().any(|node| {
                    let aria = &node["aria"];
                    node["element_id"].as_str() == Some(label_id.as_str())
                        && aria["role"].as_str() == Some("Label")
                        && aria["value"].as_str() == Some(expected)
                }),
                "the Empty message must expose its full translated text: {expected}"
            );
            assert!(cx.update(|window, _| focus.is_focused(window)));
            assert_eq!(cx.debug_bounds("apply-style"), Some(apply));
            assert_eq!(cx.debug_bounds("cancel-style"), Some(cancel));

            click(cx, "clear-setting-search")?;
            assert!(cx.debug_bounds("settings-search-empty").is_none());
            assert!(cx.update(|window, _| focus.is_focused(window)));
            cx.simulate_input("cỡ chữ");
            redraw(cx);
            assert_eq!(
                pane.read_with(cx, |pane, app| pane.search.read(app).value()),
                "cỡ chữ"
            );
            assert!(cx.debug_bounds("style-theme-picker").is_some());
            assert!(cx.debug_bounds("settings-search-empty").is_none());
            assert_eq!(cx.debug_bounds("apply-style"), Some(apply));
            assert_eq!(cx.debug_bounds("cancel-style"), Some(cancel));
            assert_eq!(
                cx.update(|_, app| Style::current(app).theme),
                Preference::Light
            );

            click(cx, "cancel-style")?;
            assert_eq!(cx.update(|_, app| Style::current(app).theme), original);
            Some(())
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
            cx.simulate_keystrokes("6");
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
            pane.update_in(cx, |pane, window, cx| {
                // Deliver a synthetic response at the real completion boundary:
                // no credential request, keyring write, or provider call.
                pane.credentials = Some(CredentialsForm {
                    inputs: Service::ALL.map(|svc| {
                        let draft = if matches!(svc, Service::GooglePhotos) {
                            "fixture"
                        } else {
                            ""
                        };
                        cx.new(|cx| {
                            InputState::new(window, cx)
                                .default_value(draft)
                                .placeholder(tr(svc.placeholder()))
                                .masked(true)
                        })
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
                    window,
                    cx,
                );
            });
            assert_notice(cx, CREDENTIALS.0, SAVED, false)?;

            cx.simulate_keystrokes("6");
            assert_notice(cx, SCHEDULE.0, EARLY, true)?;
            assert_notice(cx, CREDENTIALS.0, SAVED, true)?;
            assert!(!tree(cx)?.contains(CANARY));
            // The Settings rail has one more group. Reach the older notice
            // through the existing scroll viewport before clicking Dismiss.
            let host = cx.debug_bounds("studio-notices")?;
            scroll_at(cx, host.center(), -1_500.);
            dismiss(cx, SCHEDULE)?;
            assert_notice(cx, CREDENTIALS.0, SAVED, true)?;

            cx.simulate_keystrokes("1");
            assert_notice(cx, CREDENTIALS.0, SAVED, false)?;
            cx.simulate_keystrokes("6");
            assert_notice(cx, SCHEDULE.0, EARLY, false)?;
            assert_notice(cx, CREDENTIALS.0, SAVED, true)?;
            // Keep the same completion; no keyring request or backend success message is replayed.
            cx.update(|window, app| {
                studio.update(app, |studio, cx| {
                    let mut style = Style::current(cx);
                    style.language = Language::Vi;
                    studio.change_style(style, window, cx);
                });
            });
            assert_notice(
                cx,
                CREDENTIALS.0,
                "Đã lưu thông tin đăng nhập Google Photos.",
                true,
            )?;
            assert!(!tree(cx)?.contains(CANARY));
            Some(())
        }

        fn check_rejected_schedule(cx: &mut TestAppContext) -> Option<()> {
            const SAVED: &str = "Schedule saved.";
            const WATCH_SENT: &str = "Live Feed Watch check requested.";
            let (studio, cx, temp) = compact_settings(cx, Language::En)?;
            click(cx, "settings-Schedule")?;
            let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
            pane.update_in(cx, |pane, window, cx| {
                let app = fixture();
                pane.bind_schedule(&app.schedule, window, cx);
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
            pane.update_in(cx, |pane, window, cx| {
                // Set a snapshot directly to isolate the Save path from InputEvent::Change.
                pane.timers[TimerField::WatchMinutes as usize].update(cx, |input, cx| {
                    input.set_value("invalid fixture", window, cx)
                });
                pane.refresh_dirty(cx);
            });
            assert!(pane.read_with(cx, |pane, _| pane.schedule_dirty));
            cx.simulate_keystrokes(save);
            assert_notice(cx, SCHEDULE.0, SAVED, false)?;
            assert_notice(cx, WATCH.0, WATCH_SENT, true)?;
            assert!(pane.read_with(cx, |pane, _| {
                pane.schedule_error
                    .as_ref()
                    .is_some_and(|error| error.display().contains("must be a whole number"))
            }));
            assert!(!temp.path().join("config.toml").exists());
            Some(())
        }

        fn check_overflow(cx: &mut TestAppContext) -> Option<()> {
            const SYNC_ERROR: &str = "The sync job could not be cancelled because the current request timed out. Wait for the job to stop before trying again.";
            let (studio, cx, _temp) = compact_settings(cx, Language::Vi)?;
            let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
            pane.update_in(cx, |pane, window, cx| {
                let app = fixture();
                pane.bind_schedule(&app.schedule, window, cx);
                pane.app = Some(app);
                pane.timers[TimerField::WatchMinutes as usize]
                    .update(cx, |input, cx| input.set_value("73", window, cx));
                pane.refresh_dirty(cx);
                assert!(pane.schedule_dirty);
                cx.notify();
            });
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
            // Tab through every section and once more into the notice viewport.
            for _ in 0..=Section::ALL.len() {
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

        #[cfg(windows)]
        mod qr_test_driver {
            use std::collections::VecDeque;
            use std::sync::Mutex;
            use std::sync::atomic::{AtomicUsize, Ordering};
            use std::time::Duration;

            use w2g_core::shutdown::StopEvent;
            use w2g_weibo::models::WeiboError;
            use w2g_weibo::qr_login::{QrLoginResult, QrPollOutcome};

            use crate::desktop::gpui_ui::weibo_qr::{QrSessionHandle, QrSignInDriver};

            struct StubQrSession {
                png: Vec<u8>,
                outcomes: Mutex<VecDeque<Result<QrPollOutcome, WeiboError>>>,
            }

            impl QrSessionHandle for StubQrSession {
                fn qr_image_bytes(&self) -> &[u8] {
                    &self.png
                }

                fn poll(&self, _stop_event: &StopEvent) -> Result<QrPollOutcome, WeiboError> {
                    self.outcomes
                        .lock()
                        .unwrap()
                        .pop_front()
                        .unwrap_or_else(|| Err(WeiboError::aborted("test pause")))
                }
            }

            pub(super) struct StubQrDriver {
                pub(super) png: Vec<u8>,
                pub(super) starts: AtomicUsize,
                pub(super) last_stop: Mutex<Option<StopEvent>>,
                pub(super) serialized: String,
            }

            impl QrSignInDriver for StubQrDriver {
                fn start(
                    &self,
                    stop_event: &StopEvent,
                ) -> Result<Box<dyn QrSessionHandle>, WeiboError> {
                    *self.last_stop.lock().unwrap() = Some(stop_event.clone());
                    let attempt = self.starts.fetch_add(1, Ordering::SeqCst);
                    let outcomes = match attempt {
                        0 => vec![Ok(QrPollOutcome::Expired)],
                        1 => vec![
                            Ok(QrPollOutcome::Scanned),
                            Err(WeiboError::aborted("pause on scanned")),
                        ],
                        2 => vec![Ok(QrPollOutcome::Confirmed(QrLoginResult::from_parts(
                            self.serialized.clone(),
                            vec!["SUB".to_owned(), "SUBP".to_owned()],
                        )))],
                        _ => vec![Err(WeiboError::aborted("pause on waiting"))],
                    };
                    Ok(Box::new(StubQrSession {
                        png: self.png.clone(),
                        outcomes: Mutex::new(outcomes.into()),
                    }))
                }

                fn poll_interval(&self) -> Duration {
                    Duration::ZERO
                }
            }

            struct MutatingSession {
                png: Vec<u8>,
                serialized: String,
                store: std::sync::Arc<w2g_core::credentials::MemoryCredentialStore>,
                attempt: usize,
                manual_replacement: String,
            }

            impl QrSessionHandle for MutatingSession {
                fn qr_image_bytes(&self) -> &[u8] {
                    &self.png
                }

                fn poll(&self, _stop_event: &StopEvent) -> Result<QrPollOutcome, WeiboError> {
                    use w2g_core::credentials::{
                        CredentialKey, delete_credential_from, save_credential_to,
                    };

                    match self.attempt {
                        0 => {
                            let _ = delete_credential_from(
                                self.store.as_ref(),
                                CredentialKey::WeiboCookie,
                            );
                        }
                        1 => {
                            let _ = save_credential_to(
                                self.store.as_ref(),
                                CredentialKey::WeiboCookie,
                                &self.manual_replacement,
                            );
                        }
                        _ => {}
                    }
                    Ok(QrPollOutcome::Confirmed(QrLoginResult::from_parts(
                        self.serialized.clone(),
                        vec!["SUB".to_owned()],
                    )))
                }
            }

            pub(super) struct MutatingDriver {
                pub(super) png: Vec<u8>,
                pub(super) serialized: String,
                pub(super) store: std::sync::Arc<w2g_core::credentials::MemoryCredentialStore>,
                pub(super) manual_replacement: String,
                pub(super) starts: AtomicUsize,
            }

            impl QrSignInDriver for MutatingDriver {
                fn start(
                    &self,
                    _stop_event: &StopEvent,
                ) -> Result<Box<dyn QrSessionHandle>, WeiboError> {
                    let attempt = self.starts.fetch_add(1, Ordering::SeqCst);
                    Ok(Box::new(MutatingSession {
                        png: self.png.clone(),
                        serialized: self.serialized.clone(),
                        store: std::sync::Arc::clone(&self.store),
                        attempt,
                        manual_replacement: self.manual_replacement.clone(),
                    }))
                }

                fn poll_interval(&self) -> Duration {
                    Duration::ZERO
                }
            }
        }

        #[cfg(windows)]
        #[gpui::test]
        fn weibo_qr_signin_dialog_handles_refresh_confirm_and_cancel(cx: &mut TestAppContext) {
            assert_eq!(
                check_weibo_qr_signin_dialog(cx),
                Some(()),
                "exercise the Weibo QR sign-in modal states, keyring save, and cancellation"
            );
        }

        #[cfg(windows)]
        fn check_weibo_qr_signin_dialog(cx: &mut TestAppContext) -> Option<()> {
            use std::io::Cursor;
            use std::sync::Mutex;
            use std::sync::atomic::AtomicUsize;

            use image::{ImageFormat, Rgba, RgbaImage};
            use w2g_core::credentials::{CredentialKey, CredentialStore};

            const SECRET_SUB: &str = "_2A25StudioQrUiCanarySecret";

            let mut png = Vec::new();
            RgbaImage::from_pixel(24, 24, Rgba([0, 0, 0, 255]))
                .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
                .ok()?;
            let serialized = serde_json::json!([
                {
                    "name": "SUB",
                    "value": SECRET_SUB,
                    "domain": ".weibo.com",
                    "path": "/",
                    "expires": 4_102_444_800.0,
                    "secure": true,
                    "httpOnly": true
                },
                {
                    "name": "SUBP",
                    "value": "0033StudioQrUiSubp",
                    "domain": ".weibo.com",
                    "path": "/",
                    "expires": 4_102_444_800.0,
                    "secure": true,
                    "httpOnly": false
                }
            ])
            .to_string();
            let driver = Arc::new(qr_test_driver::StubQrDriver {
                png,
                starts: AtomicUsize::new(0),
                last_stop: Mutex::new(None),
                serialized: serialized.clone(),
            });
            let store = Arc::new(MemoryCredentialStore::default());
            let (pane, cx, _temp) = mount_qr_settings_pane(cx, Arc::clone(&store), &driver)?;
            let trigger_focus = pane.read_with(cx, |pane, _| pane.qr_trigger_focus.clone());

            // Attempt 0: Expired state inside the real modal.
            click(cx, "weibo-qr-signin")?;
            assert!(cx.debug_bounds("weibo-qr-dialog-body").is_some());
            assert!(cx.debug_bounds("weibo-qr-expired-frame").is_some());
            assert!(tree(cx)?.contains("QR code expired. Select Refresh QR for a new code."));

            // Attempt 1: Refresh -> Scanned state with QR image rendered.
            click(cx, "weibo-qr-refresh")?;
            assert!(cx.debug_bounds("weibo-qr-image-frame").is_some());
            assert!(tree(cx)?.contains("Scanned. Confirm sign-in on your phone."));

            // Attempt 2: Refresh -> Confirmed -> saved to keyring, dialog closed, no secret leaked.
            click(cx, "weibo-qr-refresh")?;
            assert!(cx.debug_bounds("weibo-qr-dialog-body").is_none());
            assert_eq!(
                store.get(CredentialKey::WeiboCookie).ok()?.as_deref(),
                Some(serialized.as_str())
            );
            assert_eq!(
                pane.read_with(cx, |pane, _| pane
                    .app
                    .as_ref()
                    .map(|app| app.auth.weibo_status)),
                Some(ConnectionStatus::Configured)
            );
            assert_notice(cx, CREDENTIALS.0, "Signed in to Weibo via QR.", true)?;
            assert!(!tree(cx)?.contains(SECRET_SUB));
            assert!(cx.update(|window, _| trigger_focus.is_focused(window)));

            verify_qr_dialog_cancel(cx, &pane, &driver, &trigger_focus)
        }

        #[cfg(windows)]
        fn mount_qr_settings_pane<'a>(
            cx: &'a mut TestAppContext,
            store: Arc<MemoryCredentialStore>,
            driver: &Arc<qr_test_driver::StubQrDriver>,
        ) -> Option<(
            Entity<SettingsPane>,
            &'a mut VisualTestContext,
            tempfile::TempDir,
        )> {
            let cloned = Arc::clone(driver);
            let injected: Arc<dyn QrSignInDriver> = cloned;
            mount_qr_settings_pane_with(cx, store, injected)
        }

        #[cfg(windows)]
        fn mount_qr_settings_pane_with(
            cx: &mut TestAppContext,
            store: Arc<MemoryCredentialStore>,
            injected: Arc<dyn QrSignInDriver>,
        ) -> Option<(
            Entity<SettingsPane>,
            &mut VisualTestContext,
            tempfile::TempDir,
        )> {
            let temp = tempfile::tempdir().ok()?;
            let runtime = DesktopRuntime::with_credential_store(
                temp.path().to_path_buf(),
                temp.path().join("config.toml"),
                temp.path().join("state.sqlite3"),
                store,
                Arc::new(|| {}),
                Arc::new(|| {}),
            );
            let (root, cx) =
                cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
            cx.simulate_resize(size(px(1200.), px(760.)));
            cx.simulate_accessibility_activation();
            cx.run_until_parked();
            let studio = root.read_with(cx, |kit, _| StudioRoot::entity(kit))?;
            cx.update(|window, app| {
                studio.update(app, |studio, cx| {
                    let mut style = Style::current(cx);
                    style.language = Language::En;
                    style.reduce_motion = true;
                    studio.change_style(style, window, cx);
                });
            });
            cx.simulate_keystrokes("6");
            redraw(cx);
            let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
            pane.update(cx, |pane, cx| {
                pane.qr_driver = injected;
                cx.notify();
            });
            redraw(cx);
            Some((pane, cx, temp))
        }

        #[cfg(windows)]
        fn verify_qr_dialog_cancel(
            cx: &mut VisualTestContext,
            pane: &Entity<SettingsPane>,
            driver: &qr_test_driver::StubQrDriver,
            trigger_focus: &gpui::FocusHandle,
        ) -> Option<()> {
            click(cx, "weibo-qr-signin")?;
            assert!(cx.debug_bounds("weibo-qr-image-frame").is_some());
            assert!(
                tree(cx)?.contains("Open the Weibo mobile app and scan this QR code to sign in.")
            );
            let active_stop = driver.last_stop.lock().unwrap().clone()?;
            assert!(!active_stop.is_set());
            // Pressing Enter on the dialog body must not dismiss or cancel QR sign-in.
            click(cx, "weibo-qr-dialog-body")?;
            cx.simulate_keystrokes("enter");
            redraw(cx);
            assert!(cx.debug_bounds("weibo-qr-dialog-body").is_some());
            assert!(!active_stop.is_set());
            click(cx, "weibo-qr-cancel")?;
            assert!(cx.debug_bounds("weibo-qr-dialog-body").is_none());
            assert!(active_stop.is_set());
            assert!(pane.read_with(cx, |pane, _| pane.qr_signin.is_none()));
            assert!(cx.update(|window, _| trigger_focus.is_focused(window)));
            Some(())
        }

        #[cfg(windows)]
        #[gpui::test]
        fn weibo_qr_signin_discards_stale_session_after_concurrent_clear_and_replace(
            cx: &mut TestAppContext,
        ) {
            assert_eq!(
                check_weibo_qr_signin_stale_clear_and_replace(cx),
                Some(()),
                "concurrent Clear or Replace must prevent a pending Studio QR sign-in from overwriting credentials"
            );
        }

        #[cfg(windows)]
        fn check_weibo_qr_signin_stale_clear_and_replace(cx: &mut TestAppContext) -> Option<()> {
            use std::io::Cursor;
            use std::sync::atomic::AtomicUsize;

            use image::{ImageFormat, Rgba, RgbaImage};
            use w2g_core::credentials::{CredentialKey, CredentialStore, save_credential_to};

            let mut png = Vec::new();
            RgbaImage::from_pixel(24, 24, Rgba([0, 0, 0, 255]))
                .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
                .ok()?;
            let qr_cookie = serde_json::json!([
                {
                    "name": "SUB",
                    "value": "_2A25StudioQrStaleTest",
                    "domain": ".weibo.com",
                    "path": "/",
                    "expires": 4_102_444_800.0,
                    "secure": true,
                    "httpOnly": true
                }
            ])
            .to_string();
            let manual_cookie = "SUB=_2A25ManualDuringPendingQr".to_owned();
            let store = Arc::new(MemoryCredentialStore::default());
            save_credential_to(store.as_ref(), CredentialKey::WeiboCookie, "SUB=_2A25Old").ok()?;

            let driver: Arc<dyn QrSignInDriver> = Arc::new(qr_test_driver::MutatingDriver {
                png,
                serialized: qr_cookie.clone(),
                store: Arc::clone(&store),
                manual_replacement: manual_cookie.clone(),
                starts: AtomicUsize::new(0),
            });
            let (pane, cx, _temp) = mount_qr_settings_pane_with(cx, Arc::clone(&store), driver)?;

            // Attempt 0: Cleared while pending -> stale QR discarded, keyring stays empty, no success notice.
            click(cx, "weibo-qr-signin")?;
            assert!(cx.debug_bounds("weibo-qr-failed-frame").is_some());
            assert!(tree(cx)?.contains("discarded"));
            assert_notice(cx, CREDENTIALS.0, "Signed in to Weibo via QR.", false)?;
            assert_eq!(store.get(CredentialKey::WeiboCookie).ok()?, None);
            assert_eq!(
                pane.read_with(cx, |pane, _| pane
                    .app
                    .as_ref()
                    .map(|app| app.auth.weibo_status)),
                Some(ConnectionStatus::Visitor)
            );

            // Attempt 1: Replaced while pending -> stale QR discarded, manual cookie preserved.
            click(cx, "weibo-qr-refresh")?;
            assert!(cx.debug_bounds("weibo-qr-failed-frame").is_some());
            assert!(tree(cx)?.contains("discarded"));
            assert_notice(cx, CREDENTIALS.0, "Signed in to Weibo via QR.", false)?;
            assert_eq!(
                store.get(CredentialKey::WeiboCookie).ok()?.as_deref(),
                Some(manual_cookie.as_str())
            );
            assert_eq!(
                pane.read_with(cx, |pane, _| pane
                    .app
                    .as_ref()
                    .map(|app| app.auth.weibo_status)),
                Some(ConnectionStatus::Configured)
            );

            // Attempt 2: Retry with unchanged baseline -> commits new QR session cleanly.
            click(cx, "weibo-qr-refresh")?;
            assert!(cx.debug_bounds("weibo-qr-dialog-body").is_none());
            assert_notice(cx, CREDENTIALS.0, "Signed in to Weibo via QR.", true)?;
            assert_eq!(
                store.get(CredentialKey::WeiboCookie).ok()?.as_deref(),
                Some(qr_cookie.as_str())
            );
            Some(())
        }

        #[cfg(windows)]
        mod google_test_driver {
            use std::collections::VecDeque;
            use std::sync::{Arc, Mutex};

            use w2g_core::credentials::{
                CredentialKey, MemoryCredentialStore, delete_credential_from, save_credential_to,
            };
            use w2g_core::shutdown::StopEvent;
            use w2g_gphotos::auth::REQUIRED_AUTH_KEYS;
            use w2g_gphotos::embedded_auth::VerifiedGooglePhotosAuth;
            use w2g_gphotos::error::RpcError;

            use crate::desktop::gpui_ui::google_auth::GoogleAuthDriver;

            pub(super) fn sample_gp_cred(email: &str, token: &str) -> String {
                REQUIRED_AUTH_KEYS
                    .iter()
                    .map(|k| match *k {
                        "Email" => format!("Email={}", email.replace('@', "%40")),
                        "Token" => format!("Token={token}"),
                        other => format!("{other}=v"),
                    })
                    .collect::<Vec<_>>()
                    .join("&")
            }

            pub(super) enum StepBehavior {
                Verify(VerifiedGooglePhotosAuth),
                Fail(RpcError),
                VerifyAfterClear {
                    verified: VerifiedGooglePhotosAuth,
                    store: Arc<MemoryCredentialStore>,
                },
                VerifyAfterReplace {
                    verified: VerifiedGooglePhotosAuth,
                    store: Arc<MemoryCredentialStore>,
                    replacement: String,
                },
            }

            pub(super) struct StubGoogleDriver {
                pub(super) steps: Mutex<VecDeque<StepBehavior>>,
                pub(super) seen_tokens: Mutex<Vec<String>>,
            }

            impl GoogleAuthDriver for StubGoogleDriver {
                fn connect(
                    &self,
                    oauth_token: &str,
                    _stop_event: &StopEvent,
                ) -> Result<VerifiedGooglePhotosAuth, RpcError> {
                    self.seen_tokens
                        .lock()
                        .unwrap()
                        .push(oauth_token.to_owned());
                    let step = self
                        .steps
                        .lock()
                        .unwrap()
                        .pop_front()
                        .expect("unexpected GoogleAuthDriver::connect call");
                    match step {
                        StepBehavior::Verify(verified) => Ok(verified),
                        StepBehavior::Fail(err) => Err(err),
                        StepBehavior::VerifyAfterClear { verified, store } => {
                            let _ =
                                delete_credential_from(store.as_ref(), CredentialKey::GpAuthData);
                            Ok(verified)
                        }
                        StepBehavior::VerifyAfterReplace {
                            verified,
                            store,
                            replacement,
                        } => {
                            let _ = save_credential_to(
                                store.as_ref(),
                                CredentialKey::GpAuthData,
                                &replacement,
                            );
                            Ok(verified)
                        }
                    }
                }
            }
        }

        #[cfg(windows)]
        fn mount_google_settings_pane(
            cx: &mut TestAppContext,
            store: Arc<MemoryCredentialStore>,
            driver: Arc<dyn GoogleAuthDriver>,
        ) -> Option<(
            Entity<SettingsPane>,
            &mut VisualTestContext,
            tempfile::TempDir,
        )> {
            let temp = tempfile::tempdir().ok()?;
            let runtime = DesktopRuntime::with_credential_store(
                temp.path().to_path_buf(),
                temp.path().join("config.toml"),
                temp.path().join("state.sqlite3"),
                store,
                Arc::new(|| {}),
                Arc::new(|| {}),
            );
            let (root, cx) =
                cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
            cx.simulate_resize(size(px(1200.), px(760.)));
            cx.simulate_accessibility_activation();
            cx.run_until_parked();
            let studio = root.read_with(cx, |kit, _| StudioRoot::entity(kit))?;
            cx.update(|window, app| {
                studio.update(app, |studio, cx| {
                    let mut style = Style::current(cx);
                    style.language = Language::En;
                    style.reduce_motion = true;
                    studio.change_style(style, window, cx);
                });
            });
            cx.simulate_keystrokes("6");
            redraw(cx);
            let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
            pane.update(cx, |pane, cx| {
                pane.google_driver = driver;
                cx.notify();
            });
            redraw(cx);
            Some((pane, cx, temp))
        }

        #[cfg(windows)]
        fn submit_google_token(
            pane: &Entity<SettingsPane>,
            cx: &mut VisualTestContext,
            token: &str,
        ) -> Option<()> {
            pane.update_in(cx, |pane, window, cx| {
                if let Some(flow) = pane.google_signin.as_ref() {
                    flow.token_input
                        .update(cx, |input, cx| input.set_value(token, window, cx));
                }
            });
            redraw(cx);
            click(cx, "google-auth-verify")
        }

        #[cfg(windows)]
        #[gpui::test]
        fn google_photos_embedded_signin_dialog_verifies_confirms_refreshes_and_cancels(
            cx: &mut TestAppContext,
        ) {
            assert_eq!(
                check_google_photos_embedded_signin_dialog(cx),
                Some(()),
                "exercise Connect Google Photos modal verification, account confirmation, mismatch warning, Back, Escape, and Cancel"
            );
        }

        #[cfg(windows)]
        fn check_google_photos_embedded_signin_dialog(cx: &mut TestAppContext) -> Option<()> {
            use std::collections::VecDeque;
            use std::sync::Mutex;

            use w2g_core::credentials::{CredentialKey, CredentialStore};
            use w2g_gphotos::embedded_auth::VerifiedGooglePhotosAuth;
            use w2g_gphotos::error::RpcError;

            const OAUTH_CANARY: &str = "oauth2_4/0ASyntheticStudioCanaryToken999";
            const MASTER_FIRST: &str = "aas_et/SyntheticStudioFirstMaster";
            const MASTER_REFRESH: &str = "aas_et/SyntheticStudioRefreshMaster";
            const MASTER_SECOND: &str = "aas_et/SyntheticStudioSecondMaster";

            let first_cred = google_test_driver::sample_gp_cred("first@example.com", MASTER_FIRST);
            let first_verified =
                VerifiedGooglePhotosAuth::from_verified_credential(&first_cred).ok()?;
            let first_refresh_cred =
                google_test_driver::sample_gp_cred("first@example.com", MASTER_REFRESH);
            let first_refresh =
                VerifiedGooglePhotosAuth::from_verified_credential(&first_refresh_cred).ok()?;
            let second_cred =
                google_test_driver::sample_gp_cred("second@example.com", MASTER_SECOND);
            let second_verified =
                VerifiedGooglePhotosAuth::from_verified_credential(&second_cred).ok()?;

            let driver = Arc::new(google_test_driver::StubGoogleDriver {
                steps: Mutex::new(VecDeque::from([
                    google_test_driver::StepBehavior::Fail(RpcError::GoogleAuthExpired {
                        message: "Google rejected the oauth_token cookie.".to_owned(),
                        status_code: Some(403),
                    }),
                    google_test_driver::StepBehavior::Verify(first_verified.clone()),
                    google_test_driver::StepBehavior::Verify(first_verified.clone()),
                    google_test_driver::StepBehavior::Verify(second_verified),
                    google_test_driver::StepBehavior::Verify(first_refresh.clone()),
                ])),
                seen_tokens: Mutex::new(Vec::new()),
            });
            let store = Arc::new(MemoryCredentialStore::default());
            let cloned_driver = Arc::clone(&driver);
            let injected: Arc<dyn GoogleAuthDriver> = cloned_driver;
            let (pane, cx, _temp) = mount_google_settings_pane(cx, Arc::clone(&store), injected)?;
            let trigger_focus = pane.read_with(cx, |pane, _| pane.google_trigger_focus.clone());

            // 1-2. Local validation, Show/Hide redaction, and server error handling.
            verify_google_input_errors(&pane, cx, &driver, &store, OAUTH_CANARY)?;

            // 3. Verify -> Confirming shows email, wipes input, Back returns cleanly without saving.
            click(cx, "google-auth-verify")?;
            assert!(cx.debug_bounds("google-auth-verified-card").is_some());
            assert!(cx.debug_bounds("google-auth-mismatch-warning").is_none());
            let confirm_tree = tree(cx)?;
            assert!(confirm_tree.contains("Verified Google Photos access for first@example.com."));
            assert!(!confirm_tree.contains(OAUTH_CANARY));
            assert!(!confirm_tree.contains(MASTER_FIRST));
            assert!(pane.read_with(cx, |pane, app| {
                pane.google_signin
                    .as_ref()
                    .is_some_and(|flow| flow.token_input.read(app).value().is_empty())
            }));
            click(cx, "google-auth-back")?;
            assert!(cx.debug_bounds("google-auth-token-input").is_some());
            assert_eq!(store.get(CredentialKey::GpAuthData).ok()?, None);

            // 4. Verify again; Enter on body does not dismiss; Confirm saves & restores focus.
            submit_google_token(&pane, cx, OAUTH_CANARY)?;
            click(cx, "google-auth-dialog-body")?;
            cx.simulate_keystrokes("enter");
            redraw(cx);
            assert!(cx.debug_bounds("google-auth-verified-card").is_some());
            click(cx, "google-auth-confirm")?;
            assert!(cx.debug_bounds("google-auth-dialog-body").is_none());
            assert_eq!(
                store.get(CredentialKey::GpAuthData).ok()?.as_deref(),
                Some(first_verified.serialized())
            );
            assert_notice(cx, CREDENTIALS.0, "Connected Google Photos.", true)?;
            assert!(cx.update(|window, _| trigger_focus.is_focused(window)));

            // 5. Different account is blocked on shared OS keyring; Escape & same-account refresh work.
            verify_google_mismatch_blocked_escape_and_refresh(
                &pane,
                cx,
                &store,
                &trigger_focus,
                OAUTH_CANARY,
                first_verified.serialized(),
                first_refresh.serialized(),
            )
        }

        #[cfg(windows)]
        fn verify_google_input_errors(
            pane: &Entity<SettingsPane>,
            cx: &mut VisualTestContext,
            driver: &google_test_driver::StubGoogleDriver,
            store: &Arc<MemoryCredentialStore>,
            oauth_canary: &str,
        ) -> Option<()> {
            use w2g_core::credentials::{CredentialKey, CredentialStore};

            click(cx, "google-photos-signin")?;
            assert!(cx.debug_bounds("google-auth-dialog-body").is_some());
            assert!(cx.debug_bounds("google-auth-open-signin").is_some());
            click(cx, "google-auth-token-input")?;
            cx.simulate_input("short");
            redraw(cx);
            click(cx, "google-auth-verify")?;
            assert!(cx.debug_bounds("google-auth-error").is_some());
            assert_eq!(driver.seen_tokens.lock().unwrap().len(), 0);

            pane.update_in(cx, |pane, window, cx| {
                if let Some(flow) = pane.google_signin.as_ref() {
                    flow.token_input
                        .update(cx, |input, cx| input.set_value(oauth_canary, window, cx));
                }
            });
            redraw(cx);
            click(cx, "google-auth-toggle-reveal")?;
            assert!(!tree(cx)?.contains(oauth_canary));
            click(cx, "google-auth-toggle-reveal")?;
            click(cx, "google-auth-verify")?;
            assert!(tree(cx)?.contains("Google rejected the oauth_token cookie."));
            assert_eq!(store.get(CredentialKey::GpAuthData).ok()?, None);
            Some(())
        }

        #[cfg(windows)]
        fn verify_google_mismatch_blocked_escape_and_refresh(
            pane: &Entity<SettingsPane>,
            cx: &mut VisualTestContext,
            store: &Arc<MemoryCredentialStore>,
            trigger_focus: &gpui::FocusHandle,
            oauth_canary: &str,
            first_serialized: &str,
            first_refresh_serialized: &str,
        ) -> Option<()> {
            use w2g_core::credentials::{CredentialKey, CredentialStore};

            click(cx, "google-photos-signin")?;
            submit_google_token(pane, cx, oauth_canary)?;
            assert!(cx.debug_bounds("google-auth-mismatch-warning").is_some());
            assert!(cx.debug_bounds("google-auth-confirm").is_none());
            let mismatch_tree = tree(cx)?;
            assert!(mismatch_tree.contains("first@example.com"));
            assert!(mismatch_tree.contains("shared GP_AUTH_DATA"));
            click(cx, "google-auth-cancel")?;
            assert!(cx.debug_bounds("google-auth-dialog-body").is_none());
            assert_eq!(
                store.get(CredentialKey::GpAuthData).ok()?.as_deref(),
                Some(first_serialized)
            );
            assert!(cx.update(|window, _| trigger_focus.is_focused(window)));

            // Escape dismissal wipes typed token and restores trigger focus.
            click(cx, "google-photos-signin")?;
            click(cx, "google-auth-token-input")?;
            cx.simulate_input(oauth_canary);
            redraw(cx);
            cx.simulate_keystrokes("escape");
            redraw(cx);
            assert!(cx.debug_bounds("google-auth-dialog-body").is_none());
            assert!(pane.read_with(cx, |pane, _| pane.google_signin.is_none()));
            assert!(cx.update(|window, _| trigger_focus.is_focused(window)));

            // 6. Proven same-account refresh updates the saved credential cleanly.
            click(cx, "google-photos-signin")?;
            submit_google_token(pane, cx, oauth_canary)?;
            assert!(cx.debug_bounds("google-auth-mismatch-warning").is_none());
            click(cx, "google-auth-confirm")?;
            assert!(cx.debug_bounds("google-auth-dialog-body").is_none());
            assert_eq!(
                store.get(CredentialKey::GpAuthData).ok()?.as_deref(),
                Some(first_refresh_serialized)
            );
            Some(())
        }

        #[cfg(windows)]
        #[gpui::test]
        fn google_photos_embedded_signin_discards_stale_connection_after_concurrent_changes(
            cx: &mut TestAppContext,
        ) {
            assert_eq!(
                check_google_photos_embedded_signin_stale(cx),
                Some(()),
                "concurrent Clear or Replace must prevent a pending Connect Google Photos dialog from overwriting credentials"
            );
        }

        #[cfg(windows)]
        fn check_google_photos_embedded_signin_stale(cx: &mut TestAppContext) -> Option<()> {
            use std::collections::VecDeque;
            use std::sync::Mutex;

            use w2g_core::credentials::{CredentialKey, CredentialStore, save_credential_to};
            use w2g_gphotos::embedded_auth::VerifiedGooglePhotosAuth;

            const OAUTH_TOKEN: &str = "oauth2_4/0ASyntheticStaleUiToken12345";
            let old_cred = google_test_driver::sample_gp_cred("old@example.com", "aas_et/old");
            let manual_cred =
                google_test_driver::sample_gp_cred("old@example.com", "aas_et/manual_new");
            let embedded_cred =
                google_test_driver::sample_gp_cred("old@example.com", "aas_et/embedded_new");
            let verified =
                VerifiedGooglePhotosAuth::from_verified_credential(&embedded_cred).ok()?;

            let store = Arc::new(MemoryCredentialStore::default());
            save_credential_to(store.as_ref(), CredentialKey::GpAuthData, &old_cred).ok()?;

            let driver: Arc<dyn GoogleAuthDriver> =
                Arc::new(google_test_driver::StubGoogleDriver {
                    steps: Mutex::new(VecDeque::from([
                        google_test_driver::StepBehavior::VerifyAfterClear {
                            verified: verified.clone(),
                            store: Arc::clone(&store),
                        },
                        google_test_driver::StepBehavior::VerifyAfterReplace {
                            verified,
                            store: Arc::clone(&store),
                            replacement: manual_cred.clone(),
                        },
                    ])),
                    seen_tokens: Mutex::new(Vec::new()),
                });
            let (pane, cx, _temp) = mount_google_settings_pane(cx, Arc::clone(&store), driver)?;

            // Attempt 0: Cleared while verifying -> Confirm rejects stale save, keyring stays empty.
            click(cx, "google-photos-signin")?;
            submit_google_token(&pane, cx, OAUTH_TOKEN)?;
            click(cx, "google-auth-confirm")?;
            assert!(cx.debug_bounds("google-auth-error").is_some());
            assert!(tree(cx)?.contains("discarded"));
            assert_notice(cx, CREDENTIALS.0, "Connected Google Photos.", false)?;
            assert_eq!(store.get(CredentialKey::GpAuthData).ok()?, None);

            // Attempt 1: Replaced while verifying -> Confirm rejects stale save, manual credential preserved.
            save_credential_to(store.as_ref(), CredentialKey::GpAuthData, &old_cred).ok()?;
            submit_google_token(&pane, cx, OAUTH_TOKEN)?;
            click(cx, "google-auth-confirm")?;
            assert!(cx.debug_bounds("google-auth-error").is_some());
            assert!(tree(cx)?.contains("discarded"));
            assert_notice(cx, CREDENTIALS.0, "Connected Google Photos.", false)?;
            assert_eq!(
                store.get(CredentialKey::GpAuthData).ok()?.as_deref(),
                Some(manual_cred.as_str())
            );
            Some(())
        }

        #[cfg(windows)]
        #[gpui::test]
        fn google_photos_embedded_signin_blocks_cross_home_switch_and_clear_then_connect(
            cx: &mut TestAppContext,
        ) {
            assert_eq!(
                check_google_photos_shared_store_two_homes_block(cx),
                Some(()),
                "clean secondary home sharing the OS keyring must block direct switch and Clear-then-Connect"
            );
        }

        #[cfg(windows)]
        fn check_google_photos_shared_store_two_homes_block(cx: &mut TestAppContext) -> Option<()> {
            use std::collections::VecDeque;
            use std::sync::Mutex;

            use w2g_core::credentials::{
                CredentialKey, CredentialStore, delete_credential_from, save_credential_to,
            };
            use w2g_gphotos::embedded_auth::VerifiedGooglePhotosAuth;

            const OAUTH_TOKEN: &str = "oauth2_4/0ASyntheticPopulatedLibToken1";
            let alice = VerifiedGooglePhotosAuth::from_verified_credential(
                &google_test_driver::sample_gp_cred("alice@example.com", "aas_et/alice"),
            )
            .ok()?;
            let bob = VerifiedGooglePhotosAuth::from_verified_credential(
                &google_test_driver::sample_gp_cred("bob@example.com", "aas_et/bob"),
            )
            .ok()?;

            // Home A is populated with Alice's Google Photos destination in the shared store.
            let home_a = tempfile::tempdir().ok()?;
            let db_a = w2g_db::SyncDatabase::open(home_a.path().join("state.sqlite3")).ok()?;
            db_a.albums.set_album_id("Bound", "ga-bound-1").ok()?;
            db_a.close();

            let store = Arc::new(MemoryCredentialStore::default());
            save_credential_to(
                store.as_ref(),
                CredentialKey::GpAuthData,
                alice.serialized(),
            )
            .ok()?;
            let driver: Arc<dyn GoogleAuthDriver> =
                Arc::new(google_test_driver::StubGoogleDriver {
                    steps: Mutex::new(VecDeque::from([
                        google_test_driver::StepBehavior::Verify(bob.clone()),
                        google_test_driver::StepBehavior::Verify(bob),
                    ])),
                    seen_tokens: Mutex::new(Vec::new()),
                });
            // Studio mounts on a completely clean secondary Home B sharing the same OS keyring.
            let (pane, cx, _home_b) = mount_google_settings_pane(cx, Arc::clone(&store), driver)?;

            // 1. Direct switch to Bob from clean Home B is blocked (Alert shown, no Confirm button).
            click(cx, "google-photos-signin")?;
            submit_google_token(&pane, cx, OAUTH_TOKEN)?;
            assert!(cx.debug_bounds("google-auth-mismatch-warning").is_some());
            assert!(cx.debug_bounds("google-auth-confirm").is_none());
            assert!(tree(cx)?.contains("shared GP_AUTH_DATA"));
            click(cx, "google-auth-cancel")?;
            assert_eq!(
                store.get(CredentialKey::GpAuthData).ok()?.as_deref(),
                Some(alice.serialized())
            );

            // 2. Clear-then-Connect from clean Home B is also blocked (keyring revision > 0).
            delete_credential_from(store.as_ref(), CredentialKey::GpAuthData).ok()?;
            click(cx, "google-photos-signin")?;
            submit_google_token(&pane, cx, OAUTH_TOKEN)?;
            assert!(cx.debug_bounds("google-auth-mismatch-warning").is_some());
            assert!(cx.debug_bounds("google-auth-confirm").is_none());
            assert!(tree(cx)?.contains("previously cleared"));
            click(cx, "google-auth-cancel")?;
            assert_eq!(store.get(CredentialKey::GpAuthData).ok()?, None);
            Some(())
        }

        #[cfg(windows)]
        #[gpui::test]
        fn google_photos_embedded_signin_saving_cannot_be_dismissed_and_shows_outcome(
            cx: &mut TestAppContext,
        ) {
            assert_eq!(
                check_google_photos_saving_non_dismissible(cx),
                Some(()),
                "once keyring write starts, Saving cannot be dismissed by Escape and reports the committed result"
            );
        }

        #[cfg(windows)]
        fn check_google_photos_saving_non_dismissible(cx: &mut TestAppContext) -> Option<()> {
            use std::collections::VecDeque;
            use std::sync::Mutex;

            use w2g_core::credentials::{CredentialKey, CredentialStore, save_credential_to};
            use w2g_gphotos::embedded_auth::VerifiedGooglePhotosAuth;

            const OAUTH_TOKEN: &str = "oauth2_4/0ASyntheticBlockingSaveTok12";
            let verified = VerifiedGooglePhotosAuth::from_verified_credential(
                &google_test_driver::sample_gp_cred("commit@example.com", "aas_et/commit_tok"),
            )
            .ok()?;
            let refreshed = VerifiedGooglePhotosAuth::from_verified_credential(
                &google_test_driver::sample_gp_cred("commit@example.com", "aas_et/commit_tok_2"),
            )
            .ok()?;

            let store = Arc::new(MemoryCredentialStore::default());
            let driver: Arc<dyn GoogleAuthDriver> =
                Arc::new(google_test_driver::StubGoogleDriver {
                    steps: Mutex::new(VecDeque::from([
                        google_test_driver::StepBehavior::Verify(verified),
                        google_test_driver::StepBehavior::Verify(refreshed.clone()),
                    ])),
                    seen_tokens: Mutex::new(Vec::new()),
                });
            let (pane, cx, _temp) = mount_google_settings_pane(cx, Arc::clone(&store), driver)?;
            let trigger_focus = pane.read_with(cx, |pane, _| pane.google_trigger_focus.clone());

            // 1. Start a blocked save, verify Saving cannot be dismissed by Escape, then trigger
            //    a concurrent keyring change so the save fails and restores dismissible Input error UI.
            let (release_err_tx, err_gate) = async_channel::bounded::<()>(1);
            pane.update(cx, |pane, _| {
                pane.google_save_gate = Some(err_gate);
            });
            click(cx, "google-photos-signin")?;
            submit_google_token(&pane, cx, OAUTH_TOKEN)?;
            click(cx, "google-auth-confirm")?;

            assert!(cx.debug_bounds("google-auth-saving-frame").is_some());
            assert!(cx.debug_bounds("google-auth-saving").is_some());
            assert!(cx.debug_bounds("google-auth-cancel").is_none());
            cx.simulate_keystrokes("escape");
            redraw(cx);
            assert!(cx.debug_bounds("google-auth-saving-frame").is_some());

            // Concurrent external credential update causes Saving -> Input error recovery.
            let competing =
                google_test_driver::sample_gp_cred("commit@example.com", "aas_et/manual_mid");
            save_credential_to(store.as_ref(), CredentialKey::GpAuthData, &competing).ok()?;
            release_err_tx.send_blocking(()).ok()?;
            redraw(cx);
            assert!(cx.debug_bounds("google-auth-saving-frame").is_none());
            assert!(cx.debug_bounds("google-auth-dialog-body").is_some());
            assert!(tree(cx)?.contains("discarded"));
            // After exiting Saving on error, Escape must dismiss cleanly without locking controls.
            cx.simulate_keystrokes("escape");
            redraw(cx);
            assert!(cx.debug_bounds("google-auth-dialog-body").is_none());
            assert!(pane.read_with(cx, |pane, _| pane.google_signin.is_none()));

            // 2. Run a normal locked Saving pass (same-account refresh) and verify commit.
            let (release_ok_tx, ok_gate) = async_channel::bounded::<()>(1);
            pane.update(cx, |pane, _| {
                pane.google_save_gate = Some(ok_gate);
            });
            click(cx, "google-photos-signin")?;
            submit_google_token(&pane, cx, OAUTH_TOKEN)?;
            click(cx, "google-auth-confirm")?;
            assert!(cx.debug_bounds("google-auth-saving-frame").is_some());
            cx.simulate_keystrokes("escape");
            redraw(cx);
            assert!(cx.debug_bounds("google-auth-saving-frame").is_some());

            release_ok_tx.send_blocking(()).ok()?;
            redraw(cx);
            assert!(cx.debug_bounds("google-auth-dialog-body").is_none());
            assert_eq!(
                store.get(CredentialKey::GpAuthData).ok()?.as_deref(),
                Some(refreshed.serialized())
            );
            assert_notice(cx, CREDENTIALS.0, "Connected Google Photos.", true)?;
            assert!(cx.update(|window, _| trigger_focus.is_focused(window)));
            Some(())
        }
    }

    fn fixture() -> AppStateDto {
        AppStateDto {
            active_jobs: Vec::new(),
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
