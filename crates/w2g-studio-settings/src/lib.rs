//! GPUI Settings: local accounts, preferences, schedules and diagnostics.

#![forbid(unsafe_code)]
#![cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]

mod google_auth;
mod weibo_qr;

#[cfg(test)]
#[cfg(all(windows, feature = "gpui-ui-test", debug_assertions))]
mod ui_tests;

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, ClickEvent, Context, Div, Entity, IntoElement, Render, Subscription, Window, div,
    prelude::*, px,
};
use gpui_component::{
    ActiveTheme, Disableable, IconName, Sizable, WindowExt as _,
    button::{Button, ButtonVariants},
    dialog::DialogId,
    form::{Field, Form},
    h_flex,
    input::{InputEvent, InputState},
    live_region::LiveRegion,
    scroll::{ScrollableElement as _, ScrollableMask},
    select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState},
    setting::{
        SelectIndex, SettingField, SettingGroup, SettingItem, SettingPage, Settings, SettingsState,
    },
    skeleton::Skeleton,
    switch::Switch,
    v_flex,
};
use w2g_core::config_profiles::{
    MAX_INTERVAL_HOURS, MAX_WATCH_INTERVAL_MINUTES, MIN_WATCH_INTERVAL_MINUTES,
};
use w2g_core::shutdown::StopEvent;
use w2g_core::text::vietnamese_fold;
use w2g_desktop::{
    config_service::{CLEANUP_SETTINGS_CHANGED, validate_schedule_req},
    runtime::DesktopRuntime,
    types::{
        AppStateDto, AuthStatusDto, BackendErrorKind, CleanupScheduleChange,
        CleanupScheduleSnapshot, CleanupScopeDto, ConnectionStatus, CredentialSource,
        CredentialsUpdateReq, CredentialsUpdateResp, GeneralSettings, GeneralUpdateReq,
        LiveWatchState, LiveWatchStatusDto, ScheduleDto, ScheduleUpdateReq, ScheduledCleanup,
    },
};
use w2g_platform::desktop_config::CleanupModeSettings;
use w2g_studio_core::{
    appearance::{DarkTheme, LightTheme, ThemeVariant, all_variant_names},
    diagnostics::{DIAGNOSTICS_DISCLOSURE, diagnostics_clipboard},
    input::{inert_text_mirror, modal_open, secret_input, studio_input},
    locale::{message, tr},
    notices::{NoticeEvent, NoticeLevel, NoticeSource, NoticeText},
    preferences::{Edit, FontCatalog, Language, Style, Typeface},
    theme::{Preference, init_kit, paint_scope},
};

pub use w2g_studio_core::route::SettingsSection as Section;

#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
pub mod test_support {
    pub const ARCHIVE_WARNING: &str = super::ARCHIVE_WARNING;
    pub use super::{
        CredentialEdit, CredentialsForm, ScheduleProblem, Service, SettingsFlags, TimerField,
        show_notice,
    };
    pub use w2g_desktop::types::CredentialsUpdateResp;

    #[must_use]
    pub fn section_index(section: super::Section) -> gpui_component::setting::SelectIndex {
        use super::SectionExt as _;
        section.index()
    }
}

use crate::google_auth::{
    GoogleAuthDialogPhase, GoogleAuthDriver, GoogleDialogActions, GoogleSignInFlow,
    LiveGoogleAuthDriver, render_google_auth_dialog,
};
use crate::weibo_qr::{
    DialogAction, LiveWeiboQrDriver, QrDialogPhase, QrFailure, QrSignInDriver, QrSignInFlow,
    QrStepUpdate, render_qr_dialog, run_qr_signin_worker,
};

const READ_ONLY: &str = "Credentials are read-only on Linux. Mount owner-only credential files in a private directory, set W2G_CREDENTIALS_DIR or CREDENTIALS_DIRECTORY, and restart Studio.";
const ARCHIVE_WARNING: &str = "Archive to Trash covers all tracked uploads in Archive, including photos you archived manually. Search album exclusions don't limit it.";

const WATCH_CHECK_LABEL: &str = "Check Now";
const CLEANUP_MODE_LABEL: &str = "Cleanup mode";
const RESET_STYLE_LABEL: &str = "Reset to defaults";
const DEFAULT_FONT_LABEL: &str = "Default font";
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

type SchemeList = Vec<PickerItem<Preference>>;
type AppearanceList<T> = SearchableVec<PickerItem<T>>;
type FontList = SearchableVec<FontItem>;
#[doc(hidden)]
pub type CleanupModeList = Vec<CleanupModeItem>;

#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct CleanupModeItem {
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub value: ScheduledCleanup,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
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
    value: Typeface,
    label: gpui::SharedString,
    unavailable: bool,
}

impl SelectItem for FontItem {
    type Value = Typeface;

    fn title(&self) -> gpui::SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Typeface {
        &self.value
    }

    fn disabled(&self) -> bool {
        self.unavailable
    }
}

struct AppearancePickers {
    light_theme: Entity<SelectState<AppearanceList<LightTheme>>>,
    dark_theme: Entity<SelectState<AppearanceList<DarkTheme>>>,
    scheme: Entity<SelectState<SchemeList>>,
    interface_language: Entity<SelectState<AppearanceList<Language>>>,
    text_size: Entity<SelectState<AppearanceList<u8>>>,
    font: FontPicker,
    language: Language,
}

struct FontPicker {
    state: Entity<SelectState<FontList>>,
    missing: Option<Typeface>,
}

impl FontPicker {
    fn new(style: &Style, window: &mut Window, cx: &mut Context<'_, SettingsPane>) -> Self {
        let current = &style.font;
        let catalog = FontCatalog::get(cx);
        let missing = missing_font(catalog, current);
        let items = font_items(style.language.resolved(), catalog, missing.as_ref());
        let state = cx.new(|cx| {
            let mut state = SelectState::new(items, None, window, cx).searchable(true);
            state.set_selected_value(current, window, cx);
            state
        });
        Self { state, missing }
    }

    fn sync(
        &mut self,
        style: &Style,
        language_changed: bool,
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
    ) {
        let current = &style.font;
        let catalog = FontCatalog::get(cx);
        let missing = missing_font(catalog, current);
        if language_changed || self.missing != missing {
            let items = font_items(style.language.resolved(), catalog, missing.as_ref());
            self.missing = missing;
            self.state
                .update(cx, |state, cx| state.set_items(items, window, cx));
        }
        // Kit clears the search query on programmatic selection, so leave it alone unless changed.
        if self.state.read(cx).selected_value() != Some(current) {
            self.state.update(cx, |state, cx| {
                state.set_selected_value(current, window, cx);
            });
        }
    }
}

fn missing_font(catalog: &FontCatalog, value: &Typeface) -> Option<Typeface> {
    value.unavailable(catalog).then(|| value.clone())
}

fn font_items(language: Language, catalog: &FontCatalog, missing: Option<&Typeface>) -> FontList {
    let installed = catalog.choices().map(|value| {
        let label = match &value {
            Typeface::System => language.translate("System").into(),
            _ => value.family(),
        };
        FontItem {
            value,
            label,
            unavailable: false,
        }
    });
    let missing = missing.map(|font| FontItem {
        value: font.clone(),
        label: language
            .translate("Missing font: {} (using System)")
            .replacen("{}", font.family().as_str(), 1)
            .into(),
        unavailable: true,
    });
    SearchableVec::new(installed.chain(missing).collect::<Vec<_>>())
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

fn theme_items<T: Copy + PartialEq>(
    default: T,
    variants: &[ThemeVariant<T>],
    language: Language,
) -> AppearanceList<T> {
    let default = PickerItem {
        value: default,
        label: language.translate("Default"),
    };
    let items = std::iter::once(default)
        .chain(variants.iter().map(|variant| PickerItem {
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
            state.set_selected_value(&style.color_scheme, window, cx);
            state
        });
        let light_theme = new_appearance_picker(
            theme_items(LightTheme::Default, LightTheme::VARIANTS, language),
            style.light_theme,
            |style| &mut style.light_theme,
            window,
            cx,
            subscriptions,
        );
        let dark_theme = new_appearance_picker(
            theme_items(DarkTheme::Default, DarkTheme::VARIANTS, language),
            style.dark_theme,
            |style| &mut style.dark_theme,
            window,
            cx,
            subscriptions,
        );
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
        let font = FontPicker::new(&style, window, cx);
        subscriptions.push(cx.subscribe(
            &scheme,
            |pane, _, event: &SelectEvent<SchemeList>, cx| {
                if let SelectEvent::Confirm(Some(next)) = event {
                    let mut style = Style::current(cx);
                    if style.color_scheme != *next {
                        style.color_scheme = *next;
                        pane.preview(style, cx);
                    }
                }
            },
        ));
        subscriptions.push(cx.subscribe(
            &font.state,
            |pane, _, event: &SelectEvent<FontList>, cx| {
                if let SelectEvent::Confirm(Some(next)) = event {
                    let mut style = Style::current(cx);
                    if style.font != *next {
                        style.font = next.clone();
                        pane.preview(style, cx);
                    }
                }
            },
        ));
        Self {
            light_theme,
            dark_theme,
            scheme,
            interface_language,
            text_size,
            font,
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
        }
        // set_selected_value clears a Kit search. Do not call it on passive renders.
        if self.scheme.read(cx).selected_value() != Some(&style.color_scheme) {
            self.scheme.update(cx, |state, cx| {
                state.set_selected_value(&style.color_scheme, window, cx);
            });
        }
        sync_appearance_picker(
            &self.light_theme,
            style.light_theme,
            language_changed
                .then(|| theme_items(LightTheme::Default, LightTheme::VARIANTS, language)),
            window,
            cx,
        );
        sync_appearance_picker(
            &self.dark_theme,
            style.dark_theme,
            language_changed
                .then(|| theme_items(DarkTheme::Default, DarkTheme::VARIANTS, language)),
            window,
            cx,
        );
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
        self.font.sync(style, language_changed, window, cx);
    }
}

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

    const fn input_width(self) -> f32 {
        match self {
            Self::SyncTimes | Self::CleanupTimes => 14.,
            Self::WatchMinutes | Self::SyncHours | Self::CleanupHours => 11.5,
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
    fn from_dto(dto: &ScheduleDto) -> Self {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum Service {
    Weibo,
    GooglePhotos,
}

impl Service {
    pub const ALL: [Self; 2] = [Self::Weibo, Self::GooglePhotos];

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Weibo => "Weibo",
            Self::GooglePhotos => "Google Photos",
        }
    }

    #[must_use]
    pub fn placeholder(self) -> &'static str {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum CredentialEdit {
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

#[doc(hidden)]
pub struct CredentialsForm {
    pub inputs: [Entity<InputState>; 2],
    pub dirty: bool,
    pub saving: bool,
    pub error: Option<String>,
}

impl std::fmt::Debug for CredentialsForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialsForm")
            .field("dirty", &self.dirty)
            .field("saving", &self.saving)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, PartialEq, Eq)]
struct CleanupView {
    state: String,
    state_warning: bool,
    archive_warning: bool,
}

fn cleanup_view(
    app: Option<&AppStateDto>,
    selected_mode: ScheduledCleanup,
    draft_enabled: bool,
    draft_authorizes_archive: bool,
) -> CleanupView {
    let Some(app) = app else {
        return CleanupView {
            state: tr("Checking saved cleanup scope…").to_owned(),
            state_warning: false,
            archive_warning: false,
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
pub struct SettingsPane {
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub settings: Entity<SettingsState>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    settings: Entity<SettingsState>,
    pickers: AppearancePickers,
    visible_page: Rc<std::cell::Cell<Option<Section>>>,
    original: Option<Style>,
    runtime: DesktopRuntime,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub app: Option<AppStateDto>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    app: Option<AppStateDto>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub timers: [Entity<InputState>; 5],
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    timers: [Entity<InputState>; 5],
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub flags: SettingsFlags,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    flags: SettingsFlags,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub cleanup_mode_choice: ScheduledCleanup,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    cleanup_mode_choice: ScheduledCleanup,
    confirm_archive_mode: bool,
    cleanup_saved: CleanupScheduleSnapshot,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub cleanup_mode_select: Entity<SelectState<CleanupModeList>>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    cleanup_mode_select: Entity<SelectState<CleanupModeList>>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub cleanup_mode_language: Language,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    cleanup_mode_language: Language,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub schedule_dirty: bool,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    schedule_dirty: bool,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub saving_settings: Option<Section>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    saving_settings: Option<Section>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub general_error: Option<String>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    general_error: Option<String>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub last_valid_tray: Option<bool>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    last_valid_tray: Option<bool>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub schedule_error: Option<ScheduleProblem>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    schedule_error: Option<ScheduleProblem>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub schedule_status_scroll: gpui::ScrollHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    schedule_status_scroll: gpui::ScrollHandle,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub schedule_status_focus: gpui::FocusHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    schedule_status_focus: gpui::FocusHandle,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub credentials: Option<CredentialsForm>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    credentials: Option<CredentialsForm>,
    qr_signin: Option<QrSignInFlow>,
    qr_trigger_focus: gpui::FocusHandle,
    qr_generation: u64,
    qr_driver: Arc<dyn QrSignInDriver>,
    google_signin: Option<GoogleSignInFlow>,
    google_trigger_focus: gpui::FocusHandle,
    google_generation: u64,
    google_driver: Arc<dyn GoogleAuthDriver>,
    #[cfg(all(test, windows, feature = "gpui-ui-test", debug_assertions))]
    google_save_gate: Option<async_channel::Receiver<()>>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub checking: bool,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    checking: bool,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub watch_error: Option<String>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    watch_error: Option<String>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub watch_status_scroll: gpui::ScrollHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    watch_status_scroll: gpui::ScrollHandle,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub watch_status_focus: gpui::FocusHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    watch_status_focus: gpui::FocusHandle,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub refreshing: bool,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    refreshing: bool,
    refresh_again: bool,
    save_generation: u64,
    _subscriptions: Vec<Subscription>,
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

impl std::fmt::Debug for SettingsPane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SettingsPane")
            .field("schedule_dirty", &self.schedule_dirty)
            .field("refreshing", &self.refreshing)
            .finish_non_exhaustive()
    }
}

impl gpui::EventEmitter<NoticeEvent> for SettingsPane {}

impl SettingsPane {
    pub fn new(runtime: DesktopRuntime, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        init_kit(cx);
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
        let settings = cx.new(|cx| SettingsState::new(window, cx));
        settings.update(cx, |state, cx| {
            state.set_selected_index(Section::Connections.index(), cx);
        });
        subscriptions.push(cx.observe(&settings, |_, _, cx| cx.notify()));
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
            settings,
            pickers,
            visible_page: Rc::default(),
            original: None,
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

    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.previewing()
            || self.general_dirty()
            || self.schedule_dirty
            || self.credentials.as_ref().is_some_and(|c| c.dirty)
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

    pub fn save(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(section) = self.visible_page.get() else {
            return;
        };
        match section {
            Section::Schedule => self.save_schedule(window, cx),
            Section::General => self.save_general(window, cx),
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

    fn reset_secret(
        form: &mut CredentialsForm,
        service: Service,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let i = service.index();
        form.inputs[i].update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.set_masked(true, window, cx);
        });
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
        result: Result<CredentialsUpdateResp, w2g_desktop::types::BackendError>,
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
        let last_phase = Rc::new(std::cell::RefCell::new(GoogleAuthDialogPhase::Input {
            error: None,
        }));
        let dialog_id = window.open_dialog(cx, move |dialog, window, cx| {
            let current_id = id_cell.get();
            if let Some(live_phase) = pane.upgrade().and_then(|entity| {
                entity
                    .read(cx)
                    .google_signin
                    .as_ref()
                    .filter(|flow| current_id.is_none_or(|id| flow.dialog_id == id))
                    .map(|flow| flow.phase.clone())
            }) {
                *last_phase.borrow_mut() = live_phase;
            }
            let rendered_phase = last_phase.borrow().clone();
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
            render_google_auth_dialog(dialog, &rendered_phase, &render_input, actions, window, cx)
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

    pub fn open_section(
        &mut self,
        section: Section,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.settings.update(cx, |state, cx| {
            state.set_query("", window, cx);
            state.set_selected_index(section.index(), cx);
        });
    }

    fn account_description(&self) -> String {
        let auth = self.app.as_ref().map(|app| &app.auth);
        let backend = auth
            .map(|a| a.keyring_backend.as_str())
            .filter(|b| !b.is_empty())
            .unwrap_or(if cfg!(windows) {
                tr("OS keyring")
            } else {
                tr("Mounted credentials")
            });
        if self.runtime.is_demo() {
            tr("Offline demo. Credentials and online actions are disabled.").to_owned()
        } else {
            message("{} · Credential readiness checked locally", &[&backend])
        }
    }

    fn connection(&self, service: Service, window: &mut Window, cx: &mut Context<'_, Self>) -> Div {
        let auth = self.app.as_ref().map(|app| &app.auth);
        let status = service.state(auth);
        let mut section = v_flex()
            .gap_2()
            .when(matches!(service, Service::Weibo), |section| {
                section
                    .debug_selector(|| "settings-connections-content".to_owned())
                    .when(
                        self.credentials.is_none() && !self.runtime.is_demo(),
                        |section| section.child(note(tr(READ_ONLY), cx)),
                    )
            })
            .child(
                h_flex()
                    .gap_2()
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
            let input = if modal_open(window, cx) {
                let value = form.inputs[i].read(cx).value();
                inert_text_mirror(
                    value.as_ref(),
                    tr(service.placeholder()),
                    true,
                    form.saving,
                    gpui_component::Size::Medium,
                    None,
                    cx,
                )
            } else {
                secret_input(
                    &form.inputs[i],
                    service.name(),
                    service.placeholder(),
                    form.saving,
                    window,
                    cx,
                )
            };
            section = section.child(
                Form::new()
                    .child(Field::new().child(input).description(service.note()))
                    .footer(
                        self.credential_actions(service, status.has_keyring_entry, form, cx)
                            .w_full(),
                    ),
            );
            if matches!(service, Service::GooglePhotos) {
                if form.saving {
                    section = section.child(note(tr("Saving credentials…"), cx));
                }
                if let Some(error) = &form.error {
                    section = section.child(warning(error.clone(), cx));
                }
            }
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
        h_flex()
            .gap_2()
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
        label: impl Into<gpui::SharedString>,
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
        div().w(gpui::rems(field.input_width())).max_w_full().child(
            Form::new().child(
                Field::new().label(label.into()).child(
                    div()
                        .debug_selector(move || format!("timer-{}", field as usize))
                        .child(input),
                ),
            ),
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
        window: &mut Window,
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
            .disabled(!self.flag_editable(toggle) || modal_open(window, cx))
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

    fn watch_settings(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> Div {
        let watch = self.app.as_ref().map(|a| &a.live_watch);
        let (status, color) = self.watch_status(watch, cx);
        v_flex()
            .gap_2()
            .child(
                div()
                    .debug_selector(|| "settings-watch-switch".into())
                    .child(self.toggle_control(
                        "watch-toggle",
                        tr("Live Feed Watch"),
                        Toggle::Watch,
                        window,
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .gap_3()
                    .flex_wrap()
                    .items_end()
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
        let mut rule = v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .justify_between()
                    .child(self.toggle_control(id, label, toggle, window, cx))
                    .children(next.map(|s| note(message("Next {}", &[&display_stamp(s)]), cx))),
            )
            .child(
                h_flex()
                    .gap_3()
                    .flex_wrap()
                    .items_end()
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
                            .w_80()
                            .max_w_full()
                            .child(
                                Select::new(&self.cleanup_mode_select)
                                    .id("settings-cleanup-mode-select")
                                    .w_full()
                                    .disabled(
                                        !self.schedule_flags_editable() || modal_open(window, cx),
                                    )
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

    fn cleanup(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> Div {
        let cleanup = cleanup_view(
            self.app.as_ref(),
            self.cleanup_mode_choice,
            self.flags.cleanup,
            self.cleanup_mode_edit()
                .is_some_and(ScheduledCleanup::includes_archive),
        );
        self.schedule_rule(Some(cleanup), window, cx)
    }

    fn general(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> Div {
        let result = v_flex().gap_3();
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
                    v_flex().gap_2().items_start()
                        .child(div().debug_selector(|| "settings-at-login".into()).child(
                            self.toggle_control(
                                "at-login",
                                tr("Start in the tray when I sign in to Windows"),
                                Toggle::StartAtLogin,
                                window,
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
                                    window,
                                    cx,
                                )),
                        ),
                )
                .child(
                    h_flex().gap_2()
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

    fn schedule_actions(&self, cx: &Context<'_, Self>) -> Div {
        let (status, color) = if let Some(error) = &self.schedule_error {
            (error.display(), cx.theme().warning)
        } else if self.saving_settings == Some(Section::Schedule) {
            (tr("Saving…").to_owned(), cx.theme().muted_foreground)
        } else if self.cleanup_schedule_dirty(cx) {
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
        h_flex()
            .gap_2()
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
        v_flex()
            .gap_4()
            .debug_selector(|| "settings-storage-content".to_owned())
            .child(local_path(
                tr("Local database"),
                "settings-db-path-pending",
                self.app.as_ref().map(|app| app.db_path.as_str()),
                cx,
            ))
            .child(
                v_flex()
                    .gap_1()
                    .child(local_path(
                        tr("Configuration file"),
                        "settings-config-path-pending",
                        self.app.as_ref().map(|app| app.config_path.as_str()),
                        cx,
                    ))
                    .child(note(
                        gpui::text!(
                            id = "settings-config-note",
                            tr("Quit Studio before editing it.")
                        ),
                        cx,
                    )),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(title(tr("Diagnostics")))
                    .child(note(
                        gpui::text!(
                            id = "settings-diagnostics-disclosure",
                            tr(DIAGNOSTICS_DISCLOSURE)
                        ),
                        cx,
                    ))
                    .child(
                        h_flex().gap_2().child(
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
}

trait SectionExt {
    fn style_changes(self, original: &Style, preview: &Style) -> Option<Style>;
    fn index(self) -> SelectIndex;
    fn keywords(self) -> [gpui::SharedString; 2];
    fn search_terms(self) -> String;
    fn search_score(self, query: &str) -> Option<(bool, usize, usize)>;
}

impl SectionExt for Section {
    fn style_changes(self, original: &Style, preview: &Style) -> Option<Style> {
        (self == Self::Appearance && preview != original).then(|| preview.clone())
    }

    fn index(self) -> SelectIndex {
        SelectIndex {
            page_ix: self as usize,
            group_ix: None,
        }
    }

    // Keep each draft's controls, warnings and actions together when filtering.
    fn keywords(self) -> [gpui::SharedString; 2] {
        static KEYWORDS: std::sync::LazyLock<[[gpui::SharedString; 2]; Section::ALL.len()]> =
            std::sync::LazyLock::new(|| {
                Section::ALL.map(|section| {
                    let terms = section.search_terms();
                    // Let users omit the ampersand when searching for a page title.
                    let folded = vietnamese_fold(&terms).replace(" & ", " ");
                    [terms.into(), folded.into()]
                })
            });
        KEYWORDS[self as usize].clone()
    }

    fn search_terms(self) -> String {
        let terms = match self {
            Self::General => {
                "General startup window tray sign in close to tray Windows login launch khởi động cửa sổ khay chung"
            }
            Self::Connections => {
                "Accounts Connections Weibo Google Photos account cookie keyring credential login authentication token QR scan Embedded Setup oauth_token \
                 Kết nối tài khoản đăng nhập kho khóa hệ điều hành mã quét QR"
            }
            Self::Appearance => {
                "Appearance & accessibility font text size theme color scheme accessibility \
                 reduce motion light dark system reset defaults language locale Vietnamese \
                 Giao diện và trợ năng phông chữ cỡ chữ chủ đề chế độ màu giảm chuyển động \
                 sáng tối hệ thống đặt lại mặc định ngôn ngữ tiếng Anh"
            }
            Self::Schedule => {
                "Sync & schedules scheduled cleanup archive trash interval hours times live feed watch minutes \
                 save schedule Đồng bộ và lịch chạy dọn dẹp định kỳ hẹn giờ \
                 theo dõi bảng tin phút lưu lịch"
            }
            Self::Storage => {
                "Storage local files paths database SQLite diagnostics photo history \
                 Advanced configuration file config.toml \
                 Lưu trữ cơ sở dữ liệu trên máy chẩn đoán nâng cao tệp cấu hình"
            }
        };
        let commands: &[&str] = match self {
            Self::General => &[
                "Startup and window",
                "Start in the tray when I sign in to Windows",
                "Keep Studio in the tray when I close the window",
                "Save General",
            ],
            Self::Connections => &[
                "Sign in with QR…",
                "Connect Google Photos…",
                "Save Cookie",
                "Save Token",
                "Clear Weibo cookie…",
                "Clear Google Photos token…",
            ],
            Self::Appearance => &[
                "Language",
                DEFAULT_FONT_LABEL,
                RESET_STYLE_LABEL,
                "Text size",
                "Reduce motion",
            ],
            Self::Schedule => &[
                "Live Feed Watch",
                "Scheduled Sync",
                "Scheduled Cleanup",
                WATCH_CHECK_LABEL,
                CLEANUP_MODE_LABEL,
                "Search & Trash",
                "Archive to Trash",
            ],
            Self::Storage => &[
                "Local database",
                "Configuration file",
                "Diagnostics",
                "Copy diagnostics",
            ],
        };
        let keys = commands
            .iter()
            .copied()
            .chain(
                Language::CHOICES
                    .iter()
                    .filter(|_| self == Self::Appearance)
                    .map(|&(_, label)| label),
            )
            .chain((self == Self::Appearance).then_some("Color scheme"))
            .chain((self == Self::Appearance).then_some("Light theme"))
            .chain((self == Self::Appearance).then_some("Dark theme"))
            .chain((self == Self::Appearance).then_some("Default"))
            .chain(all_variant_names().filter(|_| self == Self::Appearance));
        let mut terms = terms.to_owned();
        push_search_key(&mut terms, self.label_key());
        if self == Self::Schedule {
            for field in TimerField::ALL {
                push_search_key(&mut terms, field.name());
            }
        }
        for key in keys {
            push_search_key(&mut terms, key);
        }
        terms
    }

    // Only Quick Launcher ranks partial word matches. Settings filters its own items.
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
        let mut titles = String::new();
        push_search_key(&mut titles, self.label_key());
        let terms = self.search_terms();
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

pub fn search_sections(query: &str) -> impl Iterator<Item = Section> + use<> {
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

    fn apply_style(&mut self, saved: Style, cx: &mut Context<'_, Self>) {
        if self.original.is_some() {
            self.original = (saved != Style::current(cx)).then(|| saved.clone());
            cx.emit(Edit::Apply(saved));
            clear_notice(NoticeSource::Appearance, cx);
            cx.notify();
        }
    }

    fn cancel_style(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(style) = self.original.take() {
            cx.emit(Edit::Preview(style));
            clear_notice(NoticeSource::Appearance, cx);
        }
        cx.notify();
    }

    fn page(
        &self,
        section: Section,
        style: &Style,
        modal_inert: bool,
        cx: &Context<'_, Self>,
    ) -> SettingPage {
        let dirty = match section {
            Section::General => self.general_dirty(),
            Section::Connections => self.credentials.as_ref().is_some_and(|form| form.dirty),
            Section::Appearance => self
                .original
                .as_ref()
                .is_some_and(|original| section.style_changes(original, style).is_some()),
            Section::Schedule => self.schedule_dirty,
            Section::Storage => false,
        };
        let label = section.label();
        let visible = Rc::clone(&self.visible_page);
        let page = SettingPage::new(if dirty {
            // The sidebar can truncate the trailing status at large text sizes.
            format!("• {}", message("{} · Unsaved changes", &[&label]))
        } else {
            label.to_owned()
        })
        .title_suffix(move |_, _| {
            visible.set(Some(section));
            gpui::Empty
        });
        let group = SettingGroup::new();
        let preview = tr("Preview changes throughout Studio. Apply to keep them on this computer.");
        let custom =
            |id: &'static str, render: fn(&Self, &mut Window, &mut Context<'_, Self>) -> Div| {
                let owner = cx.entity();
                let settings = self.settings.clone();
                SettingItem::render(move |_, window, cx| {
                    let _palette = paint_scope(cx);
                    let settings = settings.clone();
                    owner
                        .update(cx, |this, cx| render(this, window, cx))
                        .on_children_prepainted(move |_, window, cx| {
                            // GPUI 0.3's List retries autoscroll in the same frame,
                            // duplicating accessibility nodes. Let Kit reveal the field.
                            let Some(target) = window.take_autoscroll() else {
                                return;
                            };
                            let viewport = window.content_mask().bounds;
                            if target.top() < viewport.top() || target.bottom() > viewport.bottom()
                            {
                                let settings = settings.clone();
                                window.defer(cx, move |_, cx| {
                                    settings.update(cx, |state, cx| state.reveal_item(id, cx));
                                });
                            }
                        })
                })
                .id(id)
                .keywords(section.keywords())
            };
        match section {
            Section::General => page
                .icon(IconName::Settings)
                .description(tr(
                    "Choose how Studio starts and behaves when its window closes.",
                ))
                .group(
                    (if cfg!(windows) {
                        group.title(tr("Startup and window"))
                    } else {
                        group
                    })
                    .item(custom("general", |pane, window, cx| {
                        pane.general(window, cx)
                    })),
                ),
            Section::Connections => page
                .icon(IconName::Network)
                .description(self.account_description())
                .group(
                    group
                        .item(custom("weibo", |pane, window, cx| {
                            pane.connection(Service::Weibo, window, cx)
                        }))
                        .item(custom("google", |pane, window, cx| {
                            pane.connection(Service::GooglePhotos, window, cx)
                        })),
                ),
            Section::Schedule => page
                .icon(IconName::Calendar)
                .description(tr(
                    "Choose when Studio checks your feed, syncs photos and runs cleanup.",
                ))
                .group(
                    group
                        .item(custom("watch", Self::watch_settings))
                        .item(custom("sync", |pane, window, cx| {
                            pane.schedule_rule(None, window, cx)
                        }))
                        .item(custom("cleanup", Self::cleanup))
                        .item(custom("schedule-actions", |pane, _, cx| {
                            pane.schedule_actions(cx)
                        })),
                ),
            Section::Appearance => page
                .icon(IconName::Palette)
                .description(preview)
                .group(self.appearance(modal_inert, cx)),
            Section::Storage => page
                .icon(IconName::HardDrive)
                .description(tr("Local database, configuration file and diagnostics."))
                .group(group.item(custom("diagnostics", |pane, _, cx| {
                    pane.storage_diagnostics(cx)
                }))),
        }
    }

    fn appearance(&self, modal_inert: bool, cx: &Context<'_, Self>) -> SettingGroup {
        let pane = cx.entity();
        let reset = pane.clone();
        let items = [
            picker(
                "Color scheme",
                "style-color-scheme",
                &self.pickers.scheme,
                None,
            ),
            picker(
                "Light theme",
                "style-light-theme-picker",
                &self.pickers.light_theme,
                Some(tr("Search themes")),
            ),
            picker(
                "Dark theme",
                "style-dark-theme-picker",
                &self.pickers.dark_theme,
                Some(tr("Search themes")),
            ),
            picker(
                "Language",
                "style-language-picker",
                &self.pickers.interface_language,
                Some(tr("Search options")),
            ),
            picker(
                DEFAULT_FONT_LABEL,
                "style-font-picker",
                &self.pickers.font.state,
                Some(tr("Search fonts")),
            ),
            picker(
                "Text size",
                "style-text-size-picker",
                &self.pickers.text_size,
                Some(tr("Search options")),
            ),
            SettingItem::new(
                tr("Reduce motion"),
                SettingField::switch(
                    |cx| Style::current(cx).reduce_motion,
                    move |checked, cx| {
                        pane.update(cx, |pane, cx| {
                            let mut style = Style::current(cx);
                            style.reduce_motion = checked;
                            pane.preview(style, cx);
                        });
                    },
                ),
            )
            .disabled(modal_inert)
            .id("reduce-motion"),
            SettingItem::render(move |_, _, cx| {
                let _palette = paint_scope(cx);
                h_flex().child(reset.update(cx, |_, cx| {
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
                    .outline()
                    .debug_selector(|| "reset-style".into())
                }))
            })
            .id("reset"),
        ];
        SettingGroup::new().items(items.map(|item| item.keywords(Section::Appearance.keywords())))
    }
}

fn picker<D: gpui_component::select::SelectDelegate + 'static>(
    label: &'static str,
    id: &'static str,
    state: &Entity<SelectState<D>>,
    search: Option<&'static str>,
) -> SettingItem {
    let state = state.clone();
    let title = tr(label);
    SettingItem::new(
        title,
        SettingField::render(move |_, window, cx| {
            div()
                .w_48()
                .max_w_full()
                .debug_selector(move || id.to_owned())
                .child(
                    Select::new(&state)
                        .id(id)
                        .w_full()
                        .disabled(modal_open(window, cx))
                        .accessibility_label(title)
                        .when_some(search, Select::search_placeholder),
                )
        }),
    )
    .id(id)
}

const SETTINGS_ID: &str = "studio-settings";
const SETTINGS_SIDEBAR_DEFAULT_WIDTH: gpui::Pixels = px(250.);
const SETTINGS_SIDEBAR_MIN_WIDTH: gpui::Pixels = px(160.);
const SETTINGS_SIDEBAR_MAX_WIDTH: gpui::Pixels = px(360.);
const RESIZABLE_PANEL_MIN_SIZE: gpui::Pixels = px(100.);

/// Resolve the exact laid-out width of Kit `Settings`'s sidebar panel from
/// `h_resizable(SETTINGS_ID)`'s live `ResizableState`, independent of whether
/// any setting pages match the current search query.
fn settings_sidebar_width(sizes: &[gpui::Pixels], container_width: gpui::Pixels) -> gpui::Pixels {
    let [raw_sidebar, raw_content, ..] = sizes else {
        return SETTINGS_SIDEBAR_DEFAULT_WIDTH
            .min((container_width - RESIZABLE_PANEL_MIN_SIZE).max(SETTINGS_SIDEBAR_MIN_WIDTH));
    };
    if *raw_sidebar == RESIZABLE_PANEL_MIN_SIZE
        && *raw_content == RESIZABLE_PANEL_MIN_SIZE
        && container_width > RESIZABLE_PANEL_MIN_SIZE * 2.
    {
        return SETTINGS_SIDEBAR_DEFAULT_WIDTH;
    }
    let basis0 = (*raw_sidebar).clamp(SETTINGS_SIDEBAR_MIN_WIDTH, SETTINGS_SIDEBAR_MAX_WIDTH);
    let basis1 = (*raw_content).max(RESIZABLE_PANEL_MIN_SIZE);
    if basis0 + basis1 > container_width {
        (container_width - basis1).clamp(SETTINGS_SIDEBAR_MIN_WIDTH, basis0)
    } else {
        basis0
    }
}

fn settings_resizable_state(
    window: &mut Window,
    cx: &mut App,
) -> Entity<gpui_component::resizable::ResizableState> {
    window.with_id(std::any::type_name::<Settings>(), |window| {
        window.with_id(
            std::any::type_name::<gpui_component::resizable::ResizablePanelGroup>(),
            |window| {
                window.use_keyed_state(SETTINGS_ID, cx, |_, _| {
                    gpui_component::resizable::ResizableState::default()
                })
            },
        )
    })
}

impl Render for SettingsPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let modal_inert = modal_open(window, cx);
        let style = Style::current(cx);
        self.pickers.sync(&style, window, cx);
        self.sync_cleanup_mode_picker(&style, window, cx);
        // Kit keeps its last selection for an empty search. Only a rendered
        // page header can enable Save or clear the no-results announcement.
        let visible = Rc::clone(&self.visible_page);
        visible.set(None);
        // While a modal is open, omit Kit's live search Input via searchable(false)
        // so SettingsState's search_input keeps its text, selection, scroll, and undo
        // stack untouched while exposing zero SetValue/Focus actions, offset the
        // sidebar by the exact header height (pt_3() + h_8() = 2.75rem), and clear
        // Sidebar's h_full() so ResizablePanel stretches it to viewport - 2.75rem.
        let mut sidebar_style = gpui::StyleRefinement::default();
        if modal_inert {
            sidebar_style.margin.top = Some(gpui::rems(2.75).into());
            sidebar_style.size.height = Some(gpui::Length::Auto);
        }
        let settings = Settings::new(SETTINGS_ID)
            .state(&self.settings)
            .searchable(!modal_inert)
            .sidebar_style(&sidebar_style)
            .pages(Section::ALL.map(|section| self.page(section, &style, modal_inert, cx)));
        v_flex()
            .debug_selector(|| "settings-workspace".into())
            .size_full()
            .child(
                div()
                    .relative()
                    .overflow_hidden()
                    .flex_1()
                    .min_h_0()
                    .debug_selector(|| "settings-form-viewport".into())
                    .child(settings)
                    .when(modal_inert, |viewport| {
                        let query = self.settings.read(cx).query(cx);
                        let placeholder = gpui_component::_rust_i18n_translate(
                            &gpui_component::locale(),
                            "Settings.search_placeholder",
                        );
                        // Reads the exact keyed ResizableState that Kit's
                        // `Settings -> h_resizable(SETTINGS_ID)` uses (matching
                        // GPUI's stateless-component type_name stack), after
                        // `settings` has prepainted its panels.
                        viewport.child(
                            gpui::container_query(move |size, window, cx| {
                                let resizable = settings_resizable_state(window, cx);
                                let width =
                                    settings_sidebar_width(resizable.read(cx).sizes(), size.width);
                                div()
                                    .debug_selector(|| "settings-search-mirror".into())
                                    .w(width)
                                    .h_full()
                                    .pt_3()
                                    .px_3()
                                    .bg(cx.theme().tokens.sidebar)
                                    .child(inert_text_mirror(
                                        query.as_ref(),
                                        placeholder.as_ref(),
                                        false,
                                        false,
                                        gpui_component::Size::Medium,
                                        Some(IconName::Search),
                                        cx,
                                    ))
                            })
                            .absolute()
                            .top_0()
                            .left_0()
                            .w_full()
                            .h(gpui::rems(2.75)),
                        )
                    })
                    .child(
                        gpui::container_query(move |_, _, _| {
                            // Kit draws the empty state as plain text outside the accessibility tree.
                            let status = if visible.get().is_none() {
                                gpui_component::_rust_i18n_translate(
                                    &gpui_component::locale(),
                                    "Settings.no_results",
                                )
                                .into_owned()
                            } else {
                                String::new()
                            };
                            LiveRegion::new("settings-search-status", status)
                                .size_0()
                                .overflow_hidden()
                        })
                        .absolute()
                        .size_0(),
                    ),
            )
            .when(self.previewing(), |pane| {
                pane.child(
                    h_flex()
                        .flex_none()
                        .flex_wrap()
                        .gap_2()
                        .p_3()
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
            })
    }
}

fn display_stamp(raw: &str) -> String {
    let text = raw.replace('T', " ");
    text.get(..16).map_or_else(|| text.clone(), str::to_owned)
}

fn title(text: &str) -> gpui::Stateful<Div> {
    div()
        .id(gpui::SharedString::from(text.to_owned()))
        .role(gpui::Role::Heading)
        .text_base()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(text.to_owned())
}

fn local_path(label: &str, id: &'static str, path: Option<&str>, cx: &App) -> Div {
    let row = v_flex().gap_2().child(title(label));
    if let Some(path) = path {
        let copy_path = path.to_owned();
        row.child(
            h_flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .p_2p5()
                .rounded_md()
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().secondary)
                .child(
                    note(gpui::text!(id = id, path.to_owned()), cx)
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal(),
                )
                .child(
                    Button::new(gpui::SharedString::from(format!("copy-path-{id}")))
                        .small()
                        .ghost()
                        .icon(IconName::Copy)
                        .label(tr("Copy"))
                        .accessibility_label(message("Copy {}", &[&label]))
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                copy_path.clone(),
                            ));
                        }),
                ),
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

#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
pub fn show_notice(source: NoticeSource, key: &'static str, cx: &mut Context<'_, SettingsPane>) {
    cx.emit(NoticeEvent::Show(
        source,
        NoticeLevel::Success,
        NoticeText::Label(key),
    ));
}

#[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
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
    use w2g_desktop::types::CleanupScopeDto;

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
                Section::Appearance,
                &[
                    "Appearance & accessibility",
                    "Giao diện và trợ năng",
                    "Language",
                    "English",
                    "Vietnamese",
                    "ngon ngu",
                    "Tiếng Việt",
                    "tieng Anh",
                    "Color scheme",
                    "che do mau",
                    "Default font",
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
                &[
                    "Storage & diagnostics",
                    "Dữ liệu trên máy",
                    "chan doan",
                    "Advanced",
                    "Nâng cao",
                    "Configuration file",
                ],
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
            ("configuration file", "Storage & diagnostics"),
            ("config.toml", "Storage & diagnostics"),
            ("tệp cấu hình", "Storage & diagnostics"),
            ("nang cao", "Storage & diagnostics"),
            ("Nâng cao", "Storage & diagnostics"),
            ("giao dien va tro nang", "Appearance & accessibility"),
            ("Language", "Appearance & accessibility"),
            ("ngon ngu", "Appearance & accessibility"),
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
            (Section::Appearance, DEFAULT_FONT_LABEL),
            (Section::Appearance, RESET_STYLE_LABEL),
        ]
        .into_iter()
        .chain(all_variant_names().map(|name| (Section::Appearance, name)))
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
            ("eng", Section::Appearance),
            ("sched clean", Section::Schedule),
            ("syn hou", Section::Schedule),
            ("goo tok", Section::Connections),
            ("viet lan", Section::Appearance),
            ("eng fon", Section::Appearance),
        ] {
            assert!(search_sections(query).eq([expected]), "{query}");
        }
        assert!(search_sections("syn goo").next().is_none());
        for (query, other) in [("s", Section::Appearance), ("ti", Section::Appearance)] {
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
        // "Cao" matches "Nâng cao" (folded into Storage & diagnostics).
        assert!(search_sections("cao").eq([Section::Storage]));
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
        let off = cleanup_view(Some(&app), ScheduledCleanup::Both, false, false);
        assert_eq!(off.state, "Saved schedule: Off");
        assert!(!off.state_warning && off.archive_warning);

        app.schedule.auto_trash_enabled = true;
        let all_excluded = cleanup_view(Some(&app), ScheduledCleanup::Both, true, false);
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
        let partial = cleanup_view(Some(&app), ScheduledCleanup::SearchAndTrash, true, false);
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
        let all_active = cleanup_view(Some(&app), ScheduledCleanup::SearchAndTrash, true, false);
        assert_eq!(
            all_active.state,
            "17 search sources active across all tracked albums."
        );
        assert!(!all_active.state_warning && !all_active.archive_warning);

        if let Some(scope) = &mut app.schedule.cleanup_scope {
            scope.restricted_albums = true;
            scope.unrestricted_search_sources = 5;
        }
        let mixed = cleanup_view(Some(&app), ScheduledCleanup::SearchAndTrash, true, false);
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
        let blocked = cleanup_view(Some(&app), ScheduledCleanup::ArchiveToTrash, true, false);
        assert!(blocked.state.contains("Archive to Trash is blocked."));
        assert!(!blocked.state.contains("Sweeps"));
        assert!(blocked.state_warning);
        let preview = cleanup_view(Some(&app), ScheduledCleanup::ArchiveToTrash, true, true);
        assert!(preview.state.contains("Sweeps"));
        assert!(!preview.state.contains("blocked"));

        app.db_exists = false;
        assert!(
            cleanup_view(Some(&app), ScheduledCleanup::Both, true, false)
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
            w2g_studio_core::theme::update(cx, style, window.appearance());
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
                Section::Storage,
                "settings-config-path-pending",
                "Checking Studio status…",
                "fixture/config.toml",
            ),
        ] {
            settings.update(cx, |pane, cx| {
                pane.settings.update(cx, |state, cx| {
                    state.set_selected_index(section.index(), cx);
                });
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
            fn render(
                &mut self,
                window: &mut Window,
                cx: &mut Context<'_, Self>,
            ) -> impl IntoElement {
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
                                    window,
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
                w2g_studio_core::theme::update(cx, style, window.appearance());
                SettingsPane::new(runtime, window, cx)
            });
            cx.simulate_resize(gpui::size(px(1440.), px(900.)));
            cx.simulate_accessibility_activation();
            cx.run_until_parked();
            pane.update(cx, |pane, cx| {
                pane.settings.update(cx, |state, cx| {
                    state.set_selected_index(Section::Schedule.index(), cx);
                });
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
