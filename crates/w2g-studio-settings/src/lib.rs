//! GPUI Settings: local accounts, preferences, schedules and diagnostics.

#![forbid(unsafe_code)]
#![cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]

mod actions;
mod anchor;
mod credentials;
mod google_auth;
mod google_signin;
mod library;
mod pickers;
mod search;
mod state;
mod view;
mod weibo_qr;
mod weibo_signin;

#[cfg(test)]
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
mod ui_tests;

use crate::google_auth::{GoogleAuthDriver, GoogleSignInFlow};
use crate::pickers::AppearancePickers;
use crate::weibo_qr::{QrSignInDriver, QrSignInFlow};
use gpui::{Context, Entity, Subscription};
use gpui_component::input::InputState;
use gpui_component::select::SelectState;
use gpui_component::setting::SettingsState;
use std::rc::Rc;
use std::sync::Arc;
use w2g_desktop::runtime::DesktopRuntime;
use w2g_desktop::types::{AppStateDto, CleanupScheduleSnapshot, ScheduledCleanup};
use w2g_studio_core::notices::{NoticeEvent, NoticeLevel, NoticeSource, NoticeText};
use w2g_studio_core::preferences::{Edit, Language, Style};
pub use w2g_studio_core::route::SettingsSection as Section;

pub use credentials::{CredentialEdit, CredentialsForm, Service};
pub use pickers::{CleanupModeItem, CleanupModeList};
pub use search::search_sections;
pub use state::{ScheduleProblem, SettingsFlags, TimerField};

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
        use crate::search::SectionExt as _;
        section.index()
    }
}

const READ_ONLY: &str = "Credentials are read-only on Linux. Mount owner-only credential files in a private directory, set W2G_CREDENTIALS_DIR or CREDENTIALS_DIRECTORY, and restart Studio.";
const ARCHIVE_WARNING: &str = "Archive to Trash covers all tracked uploads in Archive, including photos you archived manually. Search album exclusions don't limit it.";

const WATCH_CHECK_LABEL: &str = "Check Now";
const CLEANUP_MODE_LABEL: &str = "Cleanup mode";
const RESET_STYLE_LABEL: &str = "Reset to defaults";
const DEFAULT_FONT_LABEL: &str = "Default font";

/// All data access uses the current typed runtime API on a background task.
pub struct SettingsPane {
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub settings: Entity<SettingsState>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    settings: Entity<SettingsState>,
    pickers: AppearancePickers,
    visible_page: Rc<std::cell::Cell<Option<Section>>>,
    section_epoch: u64,
    section_direction: i8,
    section_slide: w2g_studio_core::motion::SlideFadeSample,
    original: Option<Style>,
    runtime: DesktopRuntime,
    updates: view::UpdateState,
    one_click_updates: bool,
    #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
    update_fixture: Option<view::UpdateFixture>,
    #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
    manual_check_fixture: Option<
        async_channel::Receiver<
            Result<w2g_desktop::updates::UpdateCheck, w2g_desktop::updates::UpdateError>,
        >,
    >,
    library: Vec<library::Draft>,
    devices: library::device::Devices,
    library_pickers: library::selectors::LibraryPickers,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub app: Option<AppStateDto>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    app: Option<AppStateDto>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub timers: [Entity<InputState>; 5],
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    timers: [Entity<InputState>; 5],
    clock_select: [Entity<SelectState<Vec<pickers::ScheduleClock>>>; 2],
    slot_picker: [Entity<gpui_component::time_field::TimeFieldState>; 2],
    anchors: [anchor::AnchorDraft; 2],
    anchored_mode: [bool; 2],
    running_now: bool,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub flags: SettingsFlags,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    flags: SettingsFlags,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub cleanup_mode_choice: ScheduledCleanup,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    cleanup_mode_choice: ScheduledCleanup,
    confirm_archive_mode: bool,
    watch_sync_saved: w2g_desktop::types::WatchSyncSnapshot,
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

impl std::fmt::Debug for SettingsPane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SettingsPane")
            .field("schedule_dirty", &self.schedule_dirty)
            .field("refreshing", &self.refreshing)
            .finish_non_exhaustive()
    }
}

impl gpui::EventEmitter<NoticeEvent> for SettingsPane {}

impl gpui::EventEmitter<Edit> for SettingsPane {}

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

#[cfg(test)]
mod tests;
