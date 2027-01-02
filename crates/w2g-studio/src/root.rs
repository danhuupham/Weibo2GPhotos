//! GPUI workspaces and typed cross-workspace navigation for Studio.

mod chrome;
mod close_review;
mod events;
mod navigation;
mod navigation_cue;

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
use gpui::prelude::*;
use gpui::{App, Context, Entity, FocusHandle, KeyBinding, Subscription, Window};
use gpui_component::Root;
use gpui_component::dialog::{Cancel, DialogId};
use std::sync::Arc;
use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio_albums::AlbumsPane;
use w2g_studio_core::notices::{NoticeFocus, Notices};
use w2g_studio_core::route::{
    FocusNext, FocusPrev, RefreshStudio, SaveWorkspace, StudioRoute, ToggleActivity,
    ToggleLauncher, Workspace, bind_workspace_keys,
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
    navigation_cue: Entity<navigation_cue::NavigationCue>,
    live_pulse: Entity<chrome::LivePulseBadge>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[doc(hidden)]
    pub render_count: usize,
    workspace_epoch: u64,
    workspace_direction: i8,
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
    pub(crate) activity_open_epoch: u64,
    pub(crate) agent: Option<Entity<crate::agent::AgentPanel>>,
    pub(crate) agent_open: bool,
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
    fn rail_index(page: Workspace) -> usize {
        Workspace::MAIN
            .iter()
            .position(|tab| *tab == page.tab())
            .unwrap_or_default()
    }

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
        let scope = "Studio && !StudioLauncher && !StudioPhotoDialog && !StudioNotice";
        let (refresh_key, save_key, launcher_key) = if cfg!(target_os = "macos") {
            ("cmd-r", "cmd-s", "cmd-k")
        } else {
            ("ctrl-r", "ctrl-s", "ctrl-k")
        };
        // Kit Root owns Tab inside photo dialogs so traversal honors their focus traps.
        let focus_scope = Some("Studio && !StudioPhotoDialog");
        bind_workspace_keys(cx, scope);
        let scope = Some(scope);
        cx.bind_keys([
            KeyBinding::new(refresh_key, RefreshStudio, scope),
            KeyBinding::new(save_key, SaveWorkspace, scope),
            KeyBinding::new(
                launcher_key,
                ToggleLauncher,
                Some("Studio && !StudioPhotoDialog"),
            ),
            KeyBinding::new("tab", FocusNext, focus_scope),
            KeyBinding::new("shift-tab", FocusPrev, focus_scope),
            KeyBinding::new("ctrl-j", ToggleActivity, scope),
            KeyBinding::new("ctrl-j", Cancel, Some("Sheet")),
        ]);
        Self::init_kit(cx);
        Launcher::bind_keys(cx);
        let style = preferences::Style::current(cx);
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
            navigation_cue: cx.new(|_| navigation_cue::NavigationCue::default()),
            live_pulse: cx.new(|_| chrome::LivePulseBadge),
            #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
            render_count: 0,
            workspace_epoch: 0,
            workspace_direction: 0,
            page: Workspace::Dashboard,
            pending_route: None,
            close_review: None,
            discard_dialog: None,
            discard_keep_focus: cx.focus_handle().tab_stop(true),
            dashboard,
            notices: cx.new(|cx| Notices::new(focus, window, cx)),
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
            activity_open_epoch: 0,
            agent: None,
            agent_open: false,
            activity_button_focus: cx.focus_handle().tab_stop(true),
            copied_activity: false,
            activity_panel_focus: cx.focus_handle(),
            activity_copy_focus: cx.focus_handle(),
            activity_notice_focus: cx.focus_handle(),
            return_focus: None,
            hydration_started: false,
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
