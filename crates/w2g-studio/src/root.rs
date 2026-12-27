//! GPUI workspaces and typed cross-workspace navigation for Studio.

mod chrome;
mod close_review;
mod events;
mod navigation;

#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
#[doc(hidden)]
pub use chrome::{logo_target_px, render_scaled_logo};
#[cfg(windows)]
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
#[doc(hidden)]
pub use w2g_studio_core::locale::Language as TrayLanguage;
#[cfg(windows)]
#[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
pub(crate) use w2g_studio_core::locale::Language as TrayLanguage;

use crate::launcher::Launcher;
use crate::shell::window::SizeObservation;
use gpui::prelude::*;
use gpui::{App, Context, Entity, FocusHandle, KeyBinding, Subscription, Window};
use gpui_component::Root;
use gpui_component::dialog::{Cancel, DialogId};
use std::rc::Rc;
use std::sync::Arc;
use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio_albums::AlbumsPane;
use w2g_studio_core::notices::{NoticeFocus, Notices};
use w2g_studio_core::route::{
    AlbumsTab, DashboardTab, FocusNext, FocusPrev, HistoryTab, IssuesTab, PhotosTab, RefreshStudio,
    SaveWorkspace, SettingsTab, StudioRoute, ToggleActivity, ToggleLauncher, Workspace,
};
use w2g_studio_core::{preferences, theme};
use w2g_studio_monitor::album_status::AlbumStatusPane;
use w2g_studio_monitor::dashboard::DashboardPane;
use w2g_studio_monitor::history::HistoryPane;
use w2g_studio_monitor::issues::IssuesPane;
use w2g_studio_photos::PhotosPane;
use w2g_studio_settings::SettingsPane;

#[cfg(windows)]
pub(crate) fn tray_language(cx: &App) -> TrayLanguage {
    cx.try_global::<preferences::Style>()
        .map_or(TrayLanguage::System, |style| style.language)
        .resolved()
}

// Preference previews, Apply and Cancel can all change the language while every job is idle.
#[cfg(all(windows, feature = "gpui-ui-test", debug_assertions))]
#[doc(hidden)]
pub fn observe_tray_language(cx: &mut App, notify: impl Fn() + 'static) -> Subscription {
    observe_tray_language_inner(cx, notify)
}

#[cfg(all(windows, not(all(feature = "gpui-ui-test", debug_assertions))))]
pub(crate) fn observe_tray_language(cx: &mut App, notify: impl Fn() + 'static) -> Subscription {
    observe_tray_language_inner(cx, notify)
}

#[cfg(windows)]
fn observe_tray_language_inner(cx: &mut App, notify: impl Fn() + 'static) -> Subscription {
    let mut previous = tray_language(cx);
    cx.observe_global::<preferences::Style>(move |cx| {
        let next = tray_language(cx);
        if next != previous {
            previous = next;
            notify();
        }
    })
}

#[derive(Clone)]
pub(crate) enum ReturnFocus {
    Element {
        focus: FocusHandle,
        draft_target: bool,
    },
    Notice(NoticeFocus),
}

pub(crate) struct CloseReview {
    pub(crate) previous_focus: Option<ReturnFocus>,
}

/// The window shell owns `DesktopRuntime` lifetime. The root owns each pane's UI state.
pub struct StudioRoot {
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    pub runtime: DesktopRuntime,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(crate) runtime: DesktopRuntime,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    pub focus: FocusHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(crate) focus: FocusHandle,
    logo: Option<(u32, Arc<gpui::RenderImage>)>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    pub page: Workspace,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(crate) page: Workspace,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    pub pending_route: Option<StudioRoute>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(crate) pending_route: Option<StudioRoute>,
    pub(crate) close_review: Option<CloseReview>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    pub discard_dialog: Option<DialogId>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(crate) discard_dialog: Option<DialogId>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    pub discard_keep_focus: FocusHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(crate) discard_keep_focus: FocusHandle,
    pub(crate) discard_action_focus: FocusHandle,
    window_size_observation: Option<Rc<SizeObservation>>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    pub dashboard: Entity<DashboardPane>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(crate) dashboard: Entity<DashboardPane>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    pub notices: Entity<Notices>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(crate) notices: Entity<Notices>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    pub status: Option<Entity<AlbumStatusPane>>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(crate) status: Option<Entity<AlbumStatusPane>>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    pub albums: Option<Entity<AlbumsPane>>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(crate) albums: Option<Entity<AlbumsPane>>,
    pub(crate) issues: Option<Entity<IssuesPane>>,
    pub(crate) history: Option<Entity<HistoryPane>>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    pub photos: Option<Entity<PhotosPane>>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(crate) photos: Option<Entity<PhotosPane>>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    pub settings: Option<Entity<SettingsPane>>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(crate) settings: Option<Entity<SettingsPane>>,
    subscriptions: Vec<Subscription>,
    pub(crate) launcher: Option<(Entity<Launcher>, Subscription)>,
    pub(crate) launcher_dialog: Option<DialogId>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    pub launcher_button_focus: FocusHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(crate) launcher_button_focus: FocusHandle,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    pub activity_open: bool,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(crate) activity_open: bool,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    pub activity_button_focus: FocusHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(crate) activity_button_focus: FocusHandle,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    pub copied_activity: bool,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(crate) copied_activity: bool,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    pub activity_panel_focus: FocusHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(crate) activity_panel_focus: FocusHandle,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    pub activity_copy_focus: FocusHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(crate) activity_copy_focus: FocusHandle,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    pub activity_notice_focus: FocusHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(crate) activity_notice_focus: FocusHandle,
    pub(crate) return_focus: Option<ReturnFocus>,
    pub(crate) hydration_started: bool,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    pub color_scheme: theme::Preference,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(crate) color_scheme: theme::Preference,
    preferences: Arc<preferences::PreferenceWrites>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    pub style_write: Option<gpui::Task<()>>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(crate) style_write: Option<gpui::Task<()>>,
    pub(crate) style_failed: bool,
}

impl std::fmt::Debug for StudioRoot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StudioRoot")
            .field("page", &self.page)
            .field("activity_open", &self.activity_open)
            .field("hydration_started", &self.hydration_started)
            .finish_non_exhaustive()
    }
}

impl StudioRoot {
    pub fn init_kit(cx: &mut App) {
        theme::init_kit(cx);
    }

    /// Read saved Studio preferences before starting the native event loop.
    pub fn load_preferences(runtime: &DesktopRuntime) -> impl FnOnce(&mut App) + use<> {
        preferences::load_into_app(runtime)
    }

    #[doc(hidden)]
    #[must_use]
    pub fn entity(root: &Root) -> Option<Entity<Self>> {
        root.view().clone().downcast::<Self>().ok()
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    #[must_use]
    pub const fn launcher_open(&self) -> bool {
        self.launcher.is_some()
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    #[must_use]
    pub const fn close_review_open(&self) -> bool {
        self.close_review.is_some()
    }

    #[doc(hidden)]
    pub fn new(
        runtime: DesktopRuntime,
        initially_visible: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let scope = Some("Studio && !StudioLauncher && !StudioPhotoDialog");
        let outside_input = Some("Studio && !Input && !StudioLauncher && !StudioPhotoDialog");
        let (refresh_key, save_key, launcher_key) = if cfg!(target_os = "macos") {
            ("cmd-r", "cmd-s", "cmd-k")
        } else {
            ("ctrl-r", "ctrl-s", "ctrl-k")
        };
        // Kit Root owns Tab inside photo dialogs so traversal honors their focus traps.
        let focus_scope = Some("Studio && !StudioPhotoDialog");
        cx.bind_keys([
            KeyBinding::new("1", DashboardTab, outside_input),
            KeyBinding::new("2", IssuesTab, outside_input),
            KeyBinding::new("3", HistoryTab, outside_input),
            KeyBinding::new("4", PhotosTab, outside_input),
            KeyBinding::new("5", AlbumsTab, outside_input),
            KeyBinding::new("6", SettingsTab, outside_input),
            KeyBinding::new("alt-1", DashboardTab, scope),
            KeyBinding::new("alt-2", IssuesTab, scope),
            KeyBinding::new("alt-3", HistoryTab, scope),
            KeyBinding::new("alt-4", PhotosTab, scope),
            KeyBinding::new("alt-5", AlbumsTab, scope),
            KeyBinding::new("alt-6", SettingsTab, scope),
            KeyBinding::new(refresh_key, RefreshStudio, scope),
            KeyBinding::new(save_key, SaveWorkspace, scope),
            KeyBinding::new(
                launcher_key,
                ToggleLauncher,
                Some("Studio && !StudioPhotoDialog"),
            ),
            KeyBinding::new("tab", FocusNext, focus_scope),
            KeyBinding::new("shift-tab", FocusPrev, focus_scope),
            KeyBinding::new("tab", FocusNext, Some("StudioDiscard")),
            KeyBinding::new("shift-tab", FocusNext, Some("StudioDiscard")),
            KeyBinding::new("ctrl-j", ToggleActivity, scope),
            KeyBinding::new("ctrl-j", Cancel, Some("Sheet")),
        ]);
        Self::init_kit(cx);
        Launcher::bind_keys(cx);
        let style = preferences::Style::current(cx);
        let saved_scheme = style.color_scheme;
        theme::update(cx, style, window.appearance());
        let dashboard = cx.new(|cx| DashboardPane::new(runtime.clone(), cx));
        let route = Self::subscribe(&dashboard, window, cx);
        let feedback = Self::subscribe_notice(&dashboard, window, cx);
        let controls = cx.observe(&dashboard, |_, _, cx| cx.notify());
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let appearance = cx.observe_window_appearance(window, |_, window, cx| {
            let style = preferences::Style::current(cx);
            theme::update(cx, style, window.appearance());
        });
        let mut studio = Self {
            preferences: preferences::PreferenceWrites::install(runtime.preferences_path(), cx),
            runtime,
            focus: focus.clone(),
            logo: None,
            page: Workspace::Dashboard,
            pending_route: None,
            close_review: None,
            discard_dialog: None,
            discard_keep_focus: cx.focus_handle().tab_stop(true),
            discard_action_focus: cx.focus_handle().tab_stop(true),
            window_size_observation: None,
            dashboard,
            notices: cx.new(|_| Notices::new(focus)),
            albums: None,
            status: None,
            issues: None,
            history: None,
            photos: None,
            settings: None,
            subscriptions: vec![route, controls, appearance, feedback],
            launcher: None,
            launcher_dialog: None,
            launcher_button_focus: cx.focus_handle().tab_stop(true),
            activity_open: false,
            activity_button_focus: cx.focus_handle().tab_stop(true),
            copied_activity: false,
            activity_panel_focus: cx.focus_handle(),
            activity_copy_focus: cx.focus_handle(),
            activity_notice_focus: cx.focus_handle(),
            return_focus: None,
            hydration_started: false,
            color_scheme: saved_scheme,
            style_write: None,
            style_failed: false,
        };
        if initially_visible {
            studio.on_window_shown(window, cx);
        }
        studio
    }
}

#[cfg(test)]
mod tests;
