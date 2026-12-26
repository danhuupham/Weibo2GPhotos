//! GPUI workspaces and typed cross-workspace navigation for Studio.

mod activity;
mod album_status;
mod albums;
mod appearance;
mod dashboard;
#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
mod first_profile_fixture;
mod google_auth;
mod history;
mod issues;
mod launcher;
mod locale;
#[cfg(feature = "studio-demo")]
mod native_typography;
mod notices;
mod photos;
mod preferences;
mod settings;
mod theme;
#[cfg(feature = "studio-demo")]
pub(crate) use native_typography::run as check_native_typography;
mod thumbnails;
mod weibo_qr;

use crate::desktop::gpui_ui::locale::tr;
use std::sync::Arc;
use std::{
    cell::{Cell, OnceCell},
    rc::Rc,
};

use self::theme::paint_scope;
use gpui::{
    AnyView, App, Context, Decorations, Entity, EventEmitter, FocusHandle, KeyBinding, Pixels,
    Render, Role, Size, Subscription, Window, actions, div, prelude::*, px, size,
};
use gpui_component::{
    ActiveTheme, Icon, IconName, Root, Selectable as _, Theme, WindowExt,
    button::{Button, ButtonVariants},
    dialog::{Cancel, DialogEntrance, DialogId},
    h_flex,
    input::{Input as KitInput, InputContentType, InputState},
    kbd::Kbd,
    menu::DropdownMenu,
    sidebar::{Sidebar, SidebarMenu, SidebarMenuItem},
    tab::{Tab, TabBar},
    toolbar::{Toolbar, ToolbarGroup},
    v_flex,
};

use crate::desktop::{runtime::DesktopRuntime, shell::window::SizeObservation};

use self::{
    album_status::AlbumStatusPane,
    albums::AlbumsPane,
    dashboard::DashboardPane,
    history::HistoryPane,
    issues::IssuesPane,
    launcher::{Launcher, LauncherAction},
    notices::{NoticeEvent, NoticeFocus, Notices},
    photos::PhotosPane,
    settings::SettingsPane,
};

#[cfg(test)]
pub(super) use locale::Language as TestLanguage;

#[cfg(windows)]
pub(super) use locale::Language as TrayLanguage;

#[cfg(windows)]
pub(super) fn tray_language(cx: &App) -> TrayLanguage {
    cx.try_global::<preferences::Style>()
        .map_or(TrayLanguage::System, |style| style.language)
        .resolved()
}

// Preference previews, Apply and Cancel can all change the language while every job is idle.
#[cfg(windows)]
pub(super) fn observe_tray_language(cx: &mut App, notify: impl Fn() + 'static) -> Subscription {
    let mut previous = tray_language(cx);
    cx.observe_global::<preferences::Style>(move |cx| {
        let next = tray_language(cx);
        if next != previous {
            previous = next;
            notify();
        }
    })
}

const STUDIO_RAIL_WIDTH: f32 = 196.;
const COMPACT_RAIL_BREAKPOINT: f32 = 1100.;

fn number(value: i64) -> String {
    crate::formatting::format_u64(u64::try_from(value).unwrap_or_default())
}

pub(super) fn sync_input_placeholder(
    state: &Entity<InputState>,
    placeholder: &'static str,
    window: &mut Window,
    cx: &mut App,
) {
    let label = tr(placeholder);
    if state.read(cx).presentation().placeholder().as_ref() != label {
        state.update(cx, |input, cx| input.set_placeholder(label, window, cx));
    }
}

pub(super) fn studio_input(
    state: &Entity<InputState>,
    label: &'static str,
    placeholder: &'static str,
    disabled: bool,
    window: &mut Window,
    cx: &mut App,
) -> KitInput {
    sync_input_placeholder(state, placeholder, window, cx);
    KitInput::new(state)
        .aria_label(tr(label))
        .disabled(disabled)
}

/// Secret credential input built on GPUI Kit's `InputContentType::Password`.
///
/// The underlying `InputState` stays masked unconditionally so native text
/// services (`EntityInputHandler::text_for_range`) never receive plaintext
/// secrets. Copy, Cut, context-menu copy items, and AccessKit value exposure
/// are blocked alongside native redaction.
pub(super) fn secret_input(
    state: &Entity<InputState>,
    label: &'static str,
    placeholder: &'static str,
    disabled: bool,
    window: &mut Window,
    cx: &mut App,
) -> gpui::Div {
    sync_input_placeholder(state, placeholder, window, cx);
    if !state.read(cx).presentation().is_masked() {
        state.update(cx, |input, cx| input.set_masked(true, window, cx));
    }
    let menu_state = state.clone();
    div()
        .w_full()
        .min_w_0()
        .capture_action(|_: &gpui_component::input::Copy, _, cx| cx.stop_propagation())
        .capture_action(|_: &gpui_component::input::Cut, _, cx| cx.stop_propagation())
        .child(
            KitInput::new(state)
                .content_type(InputContentType::Password)
                .aria_label(tr(label))
                .disabled(disabled)
                .context_menu(move |menu, _, cx| {
                    let capabilities = menu_state
                        .read(cx)
                        .context_menu_capabilities()
                        .disabled(disabled)
                        .masked(true);
                    gpui_component::input::default_context_menu(menu, capabilities)
                }),
        )
}

fn content_viewport(window: &Window) -> Size<Pixels> {
    let viewport = window.viewport_size();
    let Decorations::Client { tiling } = window.window_decorations() else {
        return viewport;
    };
    let shadow = gpui_component::window_paddings(window);
    // Kit 1.0's Root adds a 1px border on each untiled edge, inside its public shadow paddings.
    let border = |tiled: bool| if tiled { px(0.) } else { px(1.) };
    size(
        viewport.width - shadow.left - shadow.right - border(tiling.left) - border(tiling.right),
        viewport.height - shadow.top - shadow.bottom - border(tiling.top) - border(tiling.bottom),
    )
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Workspace {
    #[default]
    Dashboard,
    Issues,
    History,
    Photos,
    Albums,
    AlbumStatus,
    Settings,
}

impl Workspace {
    const MAIN: [Self; 6] = [
        Self::Dashboard,
        Self::Issues,
        Self::History,
        Self::Photos,
        Self::Albums,
        Self::Settings,
    ];

    const fn tab(self) -> Self {
        if matches!(self, Self::AlbumStatus) {
            Self::Albums
        } else {
            self
        }
    }

    const fn icon(self) -> IconName {
        match self {
            Self::Dashboard => IconName::LayoutDashboard,
            Self::Issues => IconName::CircleAlert,
            Self::History => IconName::FileText,
            Self::Photos => IconName::GalleryVerticalEnd,
            Self::Albums | Self::AlbumStatus => IconName::FolderOpen,
            Self::Settings => IconName::Settings,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Dashboard => "Dashboard",
            Self::Issues => "Issues",
            Self::History => "History",
            Self::Photos => "Photos",
            Self::Albums => "Albums",
            Self::AlbumStatus => "Album Status",
            Self::Settings => "Settings",
        }
    }
}

const ALBUM_TABS: [(Workspace, &str, &str); 2] = [
    (Workspace::Albums, "Library", "albums-library-tab"),
    (Workspace::AlbumStatus, "Album Status", "albums-status-tab"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
enum StudioRoute {
    Workspace(Workspace),
    Settings(settings::Section),
    PhotosAlbum(String),
    PhotosStatus(String),
    OpenPhoto { uid: String, pid: String },
    SelectAlbum(String),
}

impl StudioRoute {
    const fn workspace(&self) -> Workspace {
        match self {
            Self::Workspace(workspace) => *workspace,
            Self::PhotosAlbum(_) | Self::PhotosStatus(_) | Self::OpenPhoto { .. } => {
                Workspace::Photos
            }
            Self::SelectAlbum(_) => Workspace::Albums,
            Self::Settings(_) => Workspace::Settings,
        }
    }
}

actions!(
    studio_root,
    [
        DashboardTab,
        IssuesTab,
        HistoryTab,
        PhotosTab,
        AlbumsTab,
        SettingsTab,
        RefreshStudio,
        FocusNext,
        FocusPrev,
        SaveWorkspace,
        ToggleLauncher,
        ToggleActivity
    ]
);

#[derive(Clone)]
enum ReturnFocus {
    Element {
        focus: FocusHandle,
        draft_target: bool,
    },
    Notice(NoticeFocus),
}

struct CloseReview {
    previous_focus: Option<ReturnFocus>,
}

/// The window shell owns `DesktopRuntime` lifetime. The root owns each pane's UI state.
pub(crate) struct StudioRoot {
    runtime: DesktopRuntime,
    focus: FocusHandle,
    logo: Arc<gpui::Image>,
    page: Workspace,
    pending_route: Option<StudioRoute>,
    close_review: Option<CloseReview>,
    discard_dialog: Option<DialogId>,
    discard_keep_focus: FocusHandle,
    discard_action_focus: FocusHandle,
    window_size_observation: Option<Rc<SizeObservation>>,
    dashboard: Entity<DashboardPane>,
    notices: Entity<Notices>,
    status: Option<Entity<AlbumStatusPane>>,
    albums: Option<Entity<AlbumsPane>>,
    issues: Option<Entity<IssuesPane>>,
    history: Option<Entity<HistoryPane>>,
    photos: Option<Entity<PhotosPane>>,
    settings: Option<Entity<SettingsPane>>,
    subscriptions: Vec<Subscription>,
    launcher: Option<(Entity<Launcher>, Subscription)>,
    launcher_dialog: Option<DialogId>,
    launcher_button_focus: FocusHandle,
    menu_button_focus: FocusHandle,
    activity_open: bool,
    activity_button_focus: FocusHandle,
    copied_activity: bool,
    activity_panel_focus: FocusHandle,
    activity_copy_focus: FocusHandle,
    activity_notice_focus: FocusHandle,
    return_focus: Option<ReturnFocus>,
    hydration_started: bool,
    theme: theme::Preference,
    preferences: Arc<preferences::PreferenceWrites>,
    style_write: Option<gpui::Task<()>>,
    style_failed: bool,
}

impl StudioRoot {
    pub(crate) fn init_kit(cx: &mut App) {
        locale::extend_component_locales();
        if !cx.has_global::<Theme>() {
            gpui_component::init(cx);
        }
    }

    pub(crate) fn in_kit(
        runtime: DesktopRuntime,
        initially_visible: bool,
        window: &mut Window,
        cx: &mut Context<'_, Root>,
    ) -> Root {
        let studio = cx.new(|cx| Self::new(runtime, initially_visible, window, cx));
        Self::install_close_guard(&studio, window, cx, |_| false);
        Root::new(studio, window, cx)
    }

    pub(crate) fn install_close_guard(
        studio: &Entity<Self>,
        window: &Window,
        cx: &App,
        hide_window: impl Fn(&Window) -> bool + 'static,
    ) {
        let studio = studio.downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            let observed_size = studio.upgrade().and_then(|studio| {
                studio
                    .read(cx)
                    .window_size_observation
                    .as_ref()
                    .map(Rc::clone)
            });
            let hidden = if let Some(observed_size) = observed_size {
                observed_size.capture_before_hide(window, &hide_window)
            } else {
                hide_window(window)
            };
            if hidden {
                return false;
            }
            studio
                .update(cx, |root, cx| root.request_window_close(window, cx))
                .unwrap_or(true)
        });
    }

    fn request_window_close(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> bool {
        if self.close_review.is_some() {
            return false;
        }
        if self.albums.as_ref().is_some_and(|albums| {
            albums.update(cx, |pane, cx| pane.cancel_review_for_close(window, cx))
        }) && (window.has_active_dialog(cx) || window.has_active_sheet(cx))
        {
            // The Albums review is gone; an unrelated owned overlay must
            // not be covered by a competing window-close confirmation.
            return false;
        }
        if !self.has_unsaved_form(cx) {
            self.capture_pending_window_size(window);
            return true;
        }
        if self.pending_route.is_some() || window.has_active_prompt() {
            return false;
        }
        // Carry the already validated caller across synchronous overlay
        // closure; its workspace control may not have painted again yet.
        let closing_overlay = self.launcher.is_some() || self.activity_open;
        let overlay_caller = self.return_focus.clone();
        if self.launcher.is_some() {
            self.close_launcher(window, cx);
        }
        if self.activity_open {
            self.close_activity(window, cx);
        }
        if window.has_active_dialog(cx) {
            return false;
        }
        let contexts = window.context_stack();
        let in_menu = contexts
            .iter()
            .any(|context| context.contains("StudioMenu"))
            && contexts.iter().any(|context| context.contains("PopupMenu"));
        self.close_review = Some(CloseReview {
            // Close review unmounts the transient menu. Return to its retained
            // trigger instead of a focus handle that no longer has a node.
            previous_focus: if closing_overlay {
                overlay_caller
            } else if in_menu {
                Some(ReturnFocus::Element {
                    focus: self.menu_button_focus.clone(),
                    draft_target: true,
                })
            } else {
                self.capture_return_focus(window, cx)
            },
        });
        self.open_discard(window, cx);
        cx.notify();
        false
    }

    pub(in crate::desktop) fn observe_window_size(&mut self, observed: Rc<SizeObservation>) {
        self.window_size_observation = Some(observed);
    }

    fn capture_pending_window_size(&self, window: &Window) {
        if let Some(observed) = &self.window_size_observation {
            observed.capture_pending(window);
        }
    }

    pub(crate) fn entity(root: &Root) -> Option<Entity<Self>> {
        root.view().clone().downcast::<Self>().ok()
    }

    pub(crate) fn new(
        runtime: DesktopRuntime,
        initially_visible: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let scope =
            Some("Studio && !StudioLauncher && !StudioPhotoDialog && !(StudioMenu > PopupMenu)");
        let outside_input = Some(
            "Studio && !Input && !StudioLauncher && !StudioPhotoDialog && !(StudioMenu > PopupMenu)",
        );
        let (refresh_key, save_key, launcher_key) = if cfg!(target_os = "macos") {
            ("cmd-r", "cmd-s", "cmd-k")
        } else {
            ("ctrl-r", "ctrl-s", "ctrl-k")
        };
        // Kit Root owns Tab inside photo dialogs so traversal honors their focus traps.
        let focus_scope = Some("Studio && !StudioPhotoDialog && !(StudioMenu > PopupMenu)");
        // A command menu uses arrow keys, not the underlying Studio or Kit Tab order.
        let menu_scope = Some("StudioMenu > PopupMenu");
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
                Some("Studio && !StudioPhotoDialog && !(StudioMenu > PopupMenu)"),
            ),
            KeyBinding::new("tab", FocusNext, focus_scope),
            KeyBinding::new("shift-tab", FocusPrev, focus_scope),
            KeyBinding::new("tab", gpui::NoAction, menu_scope),
            KeyBinding::new("shift-tab", gpui::NoAction, menu_scope),
            KeyBinding::new("tab", FocusNext, Some("StudioDiscard")),
            KeyBinding::new("shift-tab", FocusNext, Some("StudioDiscard")),
            KeyBinding::new("ctrl-j", ToggleActivity, scope),
            KeyBinding::new("ctrl-j", Cancel, Some("Sheet")),
        ]);
        Self::init_kit(cx);
        Launcher::bind_keys(cx);
        let style = preferences::Style::current(cx);
        let saved_scheme = style.theme;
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
            logo: Arc::new(gpui::Image::from_bytes(
                gpui::ImageFormat::Png,
                crate::platform::assets::W2G_LOGO_PNG.to_vec(),
            )),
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
            menu_button_focus: cx.focus_handle().tab_stop(true),
            activity_open: false,
            activity_button_focus: cx.focus_handle().tab_stop(true),
            copied_activity: false,
            activity_panel_focus: cx.focus_handle(),
            activity_copy_focus: cx.focus_handle(),
            activity_notice_focus: cx.focus_handle(),
            return_focus: None,
            hydration_started: false,
            theme: saved_scheme,
            style_write: None,
            style_failed: false,
        };
        if initially_visible {
            studio.on_window_shown(window, cx);
        }
        studio
    }

    fn toggle_launcher(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.discard_dialog.is_some() || self.activity_open {
            return;
        }
        if self.launcher.is_some() {
            self.close_launcher(window, cx);
            return;
        }
        if window.has_active_dialog(cx) || window.has_active_sheet(cx) {
            return;
        }
        let job = self.dashboard.read(cx).launcher_job();
        let loader = self.runtime.clone();
        self.return_focus = self.capture_return_focus(window, cx);
        self.invalidate_workspace_actions(cx);
        let launcher = cx.new(|cx| Launcher::new(loader, job, window, cx));
        let subscription = cx.subscribe_in(&launcher, window, |root, _, action, window, cx| {
            let previous = root.return_focus.clone();
            root.close_launcher(window, cx);
            match action {
                LauncherAction::Close => {}
                LauncherAction::Activity => root.open_activity(previous, window, cx),
                LauncherAction::Navigate(route) => {
                    root.navigate_from(route.clone(), previous, window, cx);
                }
                LauncherAction::CycleTheme => root.cycle_theme(window, cx),
                LauncherAction::Refresh => root.refresh_status(window, cx),
                LauncherAction::Sync(job) => {
                    root.dashboard
                        .update(cx, |dashboard, cx| dashboard.run_launcher_job(*job, cx));
                }
            }
        });
        let view = launcher.clone();
        let owner = cx.weak_entity();
        let first_focus = Cell::new(true);
        let identity = Rc::new(OnceCell::<DialogId>::new());
        let actual_id = Rc::clone(&identity);
        let id = window.open_dialog(cx, move |dialog, window, cx| {
            let _palette = paint_scope(cx);
            let dialog = dialog
                .title(tr("Studio quick launcher"))
                .w(px(700.))
                .entrance(DialogEntrance::None)
                .overlay_closable(false)
                .close_button(false)
                .on_ok(|_, _, _| false)
                .on_cancel(|_, _, _| false);
            // Kit allocates the ID before painting its retained builder.
            // Until that identity is available, mount no actionable content.
            let Some(id) = actual_id.get().copied() else {
                return dialog;
            };
            if first_focus.replace(false) {
                view.update(cx, |launcher, cx| launcher.focus(window, cx));
            }
            let owner = owner.clone();
            dialog
                .on_cancel(move |_, window, cx| {
                    let _ = owner.update(cx, |root, cx| {
                        if root.launcher_dialog == Some(id) {
                            root.close_launcher(window, cx);
                        }
                    });
                    false
                })
                .child(view.clone())
        });
        let _ = identity.set(id);
        self.launcher_dialog = Some(id);
        self.launcher = Some((launcher, subscription));
        self.project_notices(window, cx);
        cx.notify();
    }

    fn cycle_theme(&mut self, window: &Window, cx: &mut Context<'_, Self>) {
        let mut style = preferences::Style::current(cx);
        style.theme = style.theme.next();
        if let Some(pane) = self
            .settings
            .as_ref()
            .filter(|pane| pane.read(cx).previewing())
        {
            pane.update(cx, |pane, cx| pane.preview(style, cx));
        } else {
            self.change_style(style.clone(), window, cx);
            self.save_style(style, cx);
        }
    }

    fn close_launcher(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.launcher = None;
        if let Some(id) = self.launcher_dialog.take() {
            window.close_dialog_by_id(id, cx);
        }
        self.invalidate_workspace_actions(cx);
        let previous_focus = self.return_focus.take();
        self.restore_return_focus(previous_focus, window, cx);
        cx.notify();
    }

    pub(crate) fn on_window_shown(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.hydration_started = true;
        self.refresh_status(window, cx);
    }

    /// Coalescable notification from the scheduler/runtime, dispatched by the shell.
    pub(crate) fn refresh_status(&self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.hydration_started {
            return;
        }
        self.dashboard.update(cx, DashboardPane::refresh);
        match self.page {
            Workspace::Dashboard => {}
            Workspace::Issues => refresh(self.issues.as_ref(), cx, IssuesPane::refresh),
            Workspace::History => refresh(self.history.as_ref(), cx, HistoryPane::refresh),
            Workspace::Albums => refresh_in(self.albums.as_ref(), window, cx, AlbumsPane::refresh),
            Workspace::AlbumStatus => refresh(self.status.as_ref(), cx, AlbumStatusPane::refresh),
            Workspace::Photos => refresh_in(self.photos.as_ref(), window, cx, PhotosPane::refresh),
            Workspace::Settings => {
                refresh_in(self.settings.as_ref(), window, cx, SettingsPane::refresh);
            }
        }
    }

    fn subscribe<T: EventEmitter<StudioRoute>>(
        pane: &Entity<T>,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) -> Subscription {
        cx.subscribe_in(pane, window, |studio, _, route, window, cx| {
            studio.navigate(route.clone(), window, cx);
        })
    }

    fn subscribe_notice<T: EventEmitter<NoticeEvent>>(
        pane: &Entity<T>,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) -> Subscription {
        cx.subscribe_in(pane, window, |studio, _, event, window, cx| {
            studio
                .notices
                .update(cx, |notices, cx| notices.update(event, window, cx));
        })
    }

    fn invalidate_workspace_actions(&self, cx: &mut Context<'_, Self>) {
        match self.page {
            Workspace::Albums => refresh(
                self.albums.as_ref(),
                cx,
                AlbumsPane::invalidate_workspace_actions,
            ),
            Workspace::Photos => refresh(
                self.photos.as_ref(),
                cx,
                PhotosPane::invalidate_workspace_actions,
            ),
            _ => {}
        }
    }

    fn project_notices(&self, window: &mut Window, cx: &mut App) {
        let suspended = self.discard_dialog.is_some()
            || self.launcher.is_some()
            || self.activity_open
            || (self.page == Workspace::Photos
                && self
                    .photos
                    .as_ref()
                    .is_some_and(|pane| pane.read(cx).dialog_is_open()));
        self.notices.update(cx, |notices, cx| {
            notices.project(self.page, suspended, window, cx);
        });
    }

    fn capture_return_focus(&self, window: &Window, cx: &App) -> Option<ReturnFocus> {
        self.notices
            .read(cx)
            .focused_control(window)
            .map(ReturnFocus::Notice)
            .or_else(|| {
                let focus = window.focused(cx)?;
                // Only the actual Studio subtree owns retained element focus.
                // Kit's outer per-anchor ToastStack is a separate focusable
                // node and may disappear during suspension, even if the
                // same receipts are projected again later.
                if focus != self.focus && !self.focus.contains(&focus, window) {
                    return None;
                }
                let draft_target = focus == self.menu_button_focus
                    || window
                        .context_stack()
                        .iter()
                        .any(|context| context.contains("Input"));
                Some(ReturnFocus::Element {
                    focus,
                    draft_target,
                })
            })
    }

    fn restore_return_focus(
        &self,
        previous: Option<ReturnFocus>,
        window: &mut Window,
        cx: &mut App,
    ) {
        // Shell overlays suspend receipts. The old toast's focus handle is
        // retired immediately, so reproject first and resolve its source.
        self.project_notices(window, cx);
        let focus = match previous {
            Some(ReturnFocus::Element { focus, .. }) => Some(focus),
            Some(ReturnFocus::Notice(target)) => self.notices.read(cx).focus_for(target),
            None => None,
        };
        focus
            .unwrap_or_else(|| self.focus.clone())
            .focus(window, cx);
    }

    fn has_unsaved_form(&self, cx: &App) -> bool {
        match self.page {
            Workspace::Albums => self
                .albums
                .as_ref()
                .is_some_and(|view| view.read(cx).is_dirty()),
            Workspace::Settings => self
                .settings
                .as_ref()
                .is_some_and(|view| view.read(cx).is_dirty()),
            _ => false,
        }
    }

    fn navigate(&mut self, route: StudioRoute, window: &mut Window, cx: &mut Context<'_, Self>) {
        let previous = self.capture_return_focus(window, cx);
        self.navigate_from(route, previous, window, cx);
    }

    fn navigate_from(
        &mut self,
        route: StudioRoute,
        previous: Option<ReturnFocus>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.discard_dialog.is_some() {
            return;
        }
        // Album-to-album navigation replaces an edit draft even within the same pane.
        let replaces_draft =
            route.workspace() != self.page || matches!(route, StudioRoute::SelectAlbum(_));
        if replaces_draft && self.has_unsaved_form(cx) {
            // Kit tabs are rebuilt after the dialog. Studio inputs and the
            // persistent menu trigger retain their focus handles.
            self.return_focus = previous.filter(|target| match target {
                ReturnFocus::Notice(_) => true,
                ReturnFocus::Element { draft_target, .. } => *draft_target,
            });
            self.pending_route = Some(route);
            self.open_discard(window, cx);
            cx.notify();
        } else {
            self.apply_route(route, window, cx);
        }
    }

    fn open_discard(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.invalidate_workspace_actions(cx);
        let owner = cx.weak_entity();
        let keep = self.discard_keep_focus.clone();
        let discard = self.discard_action_focus.clone();
        let first_focus = Cell::new(true);
        let host = Rc::new(OnceCell::<FocusHandle>::new());
        let actual_host = Rc::clone(&host);
        let identity = Rc::new(OnceCell::<DialogId>::new());
        let actual_id = Rc::clone(&identity);
        let closing = self.close_review.is_some();
        let id = window.open_dialog(cx, move |dialog, window, cx| {
            let _locale = paint_scope(cx);
            let dialog = dialog
                .title(tr("Discard unsaved changes?"))
                .centered()
                .w(px(540.))
                .entrance(DialogEntrance::None)
                .overlay_closable(false)
                .close_button(false)
                // The host's unclaimed Enter cannot authorize a destructive
                // action. Only an explicit, focused footer button can act.
                .on_ok(|_, _, _| false)
                .on_cancel(|_, _, _| false);
            // Until Kit provides this exact dialog's identity, no decision
            // can be made. Fail closed without mounting either footer action.
            let Some(id) = actual_id.get().copied() else {
                return dialog;
            };
            if first_focus.replace(false)
                || actual_host
                    .get()
                    .is_some_and(|focus| focus.is_focused(window))
            {
                keep.focus(window, cx);
            }
            let footer = owner
                .update(cx, |root, cx| {
                    discard_footer(
                        id,
                        closing,
                        &root.discard_keep_focus,
                        &root.discard_action_focus,
                        window,
                        cx,
                    )
                    .into_any_element()
                })
                .unwrap_or_else(|_| gpui::Empty.into_any_element());
            let cancel_owner = owner.clone();
            let keep_action = keep.clone();
            let discard_action = discard.clone();
            dialog
                .on_cancel(move |_, window, cx| {
                    let _ = cancel_owner
                        .update(cx, |root, cx| root.resolve_discard(id, false, window, cx));
                    false
                })
                .child(
                    v_flex()
                        .id("discard-confirmation-content")
                        .debug_selector(|| "discard-confirmation-content".into())
                        .role(Role::Group)
                        .aria_label(tr("Your edits in this work area have not been saved."))
                        .key_context("StudioDiscard")
                        .on_action(move |_: &FocusNext, window, cx| {
                            if keep_action.is_focused(window) {
                                discard_action.focus(window, cx);
                            } else {
                                keep_action.focus(window, cx);
                            }
                        })
                        .w_full()
                        .gap_3()
                        .child(tr("Your edits in this work area have not been saved."))
                        .child(footer),
                )
        });
        self.discard_dialog = Some(id);
        let _ = identity.set(id);
        // Remember only this dialog's host. A backdrop/titlebar press may
        // temporarily focus it; repair that focus without stealing focus
        // from either legitimate button or another layer.
        if let Some(focus) = window.focused(cx) {
            let _ = host.set(focus);
        }
        self.project_notices(window, cx);
    }

    fn close_discard(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(id) = self.discard_dialog.take() {
            window.close_dialog_by_id(id, cx);
            self.invalidate_workspace_actions(cx);
        }
    }

    fn resolve_discard(
        &mut self,
        id: DialogId,
        discard: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        // A pending mouse release can dispatch against the previous rendered
        // frame. Neither choice can authorize a different, newer review.
        if self.discard_dialog != Some(id) {
            return;
        }
        if discard {
            self.discard_and_continue(window, cx);
        } else {
            self.keep_editing(window, cx);
        }
    }

    fn keep_editing(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.close_discard(window, cx);
        let previous_focus = if let Some(review) = self.close_review.take() {
            review.previous_focus
        } else {
            self.pending_route = None;
            self.return_focus.take()
        };
        self.restore_return_focus(previous_focus, window, cx);
        cx.notify();
    }

    fn discard_and_continue(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.close_discard(window, cx);
        if self.close_review.take().is_some() {
            self.capture_pending_window_size(window);
            window.remove_window();
            return;
        }
        self.return_focus = None;
        let Some(route) = self.pending_route.take() else {
            return;
        };
        match self.page {
            Workspace::Albums => refresh_in(self.albums.as_ref(), window, cx, AlbumsPane::revert),
            Workspace::Settings => {
                refresh_in(self.settings.as_ref(), window, cx, SettingsPane::revert);
            }
            _ => {}
        }
        self.apply_route(route, window, cx);
    }

    fn apply_route(&mut self, route: StudioRoute, window: &mut Window, cx: &mut Context<'_, Self>) {
        let destination = route.workspace();
        if self.page == Workspace::Photos && destination != Workspace::Photos {
            refresh_in(
                self.photos.as_ref(),
                window,
                cx,
                PhotosPane::leave_workspace,
            );
        }
        if self.page == Workspace::Albums && destination != Workspace::Albums {
            refresh(self.albums.as_ref(), cx, AlbumsPane::leave_workspace);
        }
        self.page = destination;
        self.project_notices(window, cx);
        self.focus.focus(window, cx);
        match self.page {
            Workspace::Dashboard => self.dashboard.update(cx, DashboardPane::refresh),
            Workspace::AlbumStatus => {
                let pane = self.status.get_or_insert_with(|| {
                    let pane = cx.new(|cx| AlbumStatusPane::new(self.runtime.clone(), window, cx));
                    self.subscriptions.push(Self::subscribe(&pane, window, cx));
                    pane
                });
                pane.update(cx, |pane, cx| {
                    pane.focus(window, cx);
                    pane.refresh(cx);
                });
            }
            Workspace::Albums => {
                let pane = self.albums.get_or_insert_with(|| {
                    let pane = cx.new(|cx| AlbumsPane::new(self.runtime.clone(), window, cx));
                    self.subscriptions.push(Self::subscribe(&pane, window, cx));
                    pane
                });
                pane.update(cx, |pane, cx| {
                    pane.enter_workspace();
                    if let StudioRoute::SelectAlbum(album) = route {
                        pane.show_album(album, window, cx);
                    }
                    pane.refresh(window, cx);
                });
            }
            Workspace::Photos => {
                let pane = self.photos.get_or_insert_with(|| {
                    let pane = cx.new(|cx| PhotosPane::new(self.runtime.clone(), window, cx));
                    self.subscriptions
                        .push(Self::subscribe_notice(&pane, window, cx));
                    self.subscriptions.push(cx.subscribe_in(
                        &pane,
                        window,
                        |root, _, _: &photos::PhotoDialogChanged, window, cx| {
                            root.project_notices(window, cx);
                            cx.notify();
                        },
                    ));
                    pane
                });
                pane.update(cx, |pane, cx| {
                    pane.enter_workspace();
                    match route {
                        StudioRoute::PhotosAlbum(album) => pane.show_album(album, window, cx),
                        StudioRoute::PhotosStatus(status) => pane.show_status(status, window, cx),
                        StudioRoute::OpenPhoto { uid, pid } => {
                            pane.open_photo(uid, pid, window, cx);
                        }
                        _ => pane.refresh(window, cx),
                    }
                });
            }
            Workspace::Issues => {
                let pane = self.issues.get_or_insert_with(|| {
                    let pane = cx.new(|cx| IssuesPane::new(self.runtime.clone(), window, cx));
                    self.subscriptions.push(Self::subscribe(&pane, window, cx));
                    pane
                });
                pane.update(cx, IssuesPane::refresh);
            }
            Workspace::History => {
                let pane = self.history.get_or_insert_with(|| {
                    let pane = cx.new(|cx| HistoryPane::new(self.runtime.clone(), window, cx));
                    self.subscriptions.push(Self::subscribe(&pane, window, cx));
                    pane
                });
                pane.update(cx, HistoryPane::refresh);
            }
            Workspace::Settings => {
                let pane = self.settings.get_or_insert_with(|| {
                    let pane = cx.new(|cx| SettingsPane::new(self.runtime.clone(), window, cx));
                    self.subscriptions
                        .push(Self::subscribe_notice(&pane, window, cx));
                    self.subscriptions.push(cx.subscribe_in(
                        &pane,
                        window,
                        |root, _, event, window, cx| match event {
                            preferences::Edit::Preview(style) => {
                                root.change_style(style.clone(), window, cx);
                            }
                            preferences::Edit::Apply(style) => root.save_style(style.clone(), cx),
                        },
                    ));
                    pane
                });
                pane.update(cx, |pane, cx| {
                    if let StudioRoute::Settings(section) = route {
                        pane.open_section(section, window, cx);
                    }
                    pane.refresh(window, cx);
                });
            }
        }
        cx.notify();
    }

    fn rail_brand(&self, compact: bool, cx: &App) -> gpui::Div {
        h_flex()
            .gap_2()
            .py_2()
            .child(gpui::img(Arc::clone(&self.logo)).size_8())
            .when(!compact, |row| {
                row.child(
                    v_flex()
                        .child(
                            div()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child("Weibo2GPhotos"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().primary)
                                .child("STUDIO"),
                        ),
                )
            })
    }

    fn render_rail(&self, compact: bool, cx: &Context<'_, Self>) -> Sidebar<SidebarMenu> {
        let menu = Workspace::MAIN.into_iter().enumerate().map(|(ix, page)| {
            SidebarMenuItem::new(tr(page.label()))
                .id(page.label())
                .icon(Icon::new(page.icon()).size_4())
                .when(!compact, |item| item.min_h(px(40.)).text_base().px_3())
                .suffix(move |_, cx| {
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child((ix + 1).to_string())
                })
                .active(page == self.page.tab())
                .on_click(cx.listener(move |root, _, window, cx| {
                    root.navigate(StudioRoute::Workspace(page), window, cx);
                }))
        });
        Sidebar::new("studio-navigation")
            // Snap to the same width the gallery uses, without Kit's animated pixel wrapper.
            .when_else(
                compact,
                |rail| rail.w_auto().collapsed(true),
                |rail| rail.w(px(STUDIO_RAIL_WIDTH)).collapsible(false),
            )
            .header(self.rail_brand(compact, cx))
            .child(SidebarMenu::new().children(menu))
            .when(!compact, |rail| {
                rail.footer(self.dashboard.read(cx).connections(cx))
            })
    }

    fn render_overlay_context(
        &self,
        frame: gpui::Stateful<gpui::Div>,
        window: &Window,
        cx: &Context<'_, Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let compact = content_viewport(window).width < px(COMPACT_RAIL_BREAKPOINT);
        // Keep recognizable workspace context, not a second live view beneath
        // the modal: mouse occlusion alone cannot remove keyboard/a11y actions.
        let context = div()
            .debug_selector(|| "studio-overlay-context".into())
            .absolute()
            .inset_0()
            .flex()
            .child(
                v_flex()
                    .flex_none()
                    .h_full()
                    .w(if compact {
                        gpui_component::sidebar::COLLAPSED_WIDTH
                    } else {
                        px(STUDIO_RAIL_WIDTH)
                    })
                    .p_3()
                    .when(compact, Styled::p_2)
                    .gap_2()
                    .bg(cx.theme().tokens.sidebar)
                    .text_color(cx.theme().sidebar_foreground)
                    .border_r_1()
                    .border_color(cx.theme().sidebar_border)
                    .child(self.rail_brand(compact, cx))
                    .children(Workspace::MAIN.into_iter().map(|page| {
                        h_flex()
                            .min_h(px(40.))
                            .gap_2()
                            .rounded_md()
                            .px_2()
                            .when(compact, Styled::justify_center)
                            .when(page == self.page.tab(), |row| {
                                row.bg(cx.theme().list_active)
                            })
                            .child(Icon::new(page.icon()).size_4())
                            .when(!compact, |row| row.child(tr(page.label())))
                    })),
            )
            .child(
                div()
                    .id("discard-workspace-heading")
                    .role(Role::Heading)
                    .aria_label(tr(self.page.tab().label()))
                    .flex_1()
                    .min_w_0()
                    .px_5()
                    .py_3()
                    .text_2xl()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(tr(self.page.tab().label())),
            );
        frame.child(context)
    }

    fn render_studio_menu(&self, compact: bool) -> impl IntoElement {
        let focus = self.menu_button_focus.clone();
        div()
            .id("studio-menu")
            .key_context("StudioMenu")
            .flex_none()
            .child(
                Button::new("open-studio-menu")
                    .track_focus(&focus)
                    .ghost()
                    .label(if compact {
                        tr("Menu")
                    } else {
                        tr("Studio menu")
                    })
                    .accessibility_label(tr("Studio menu"))
                    .tooltip(tr("Studio menu"))
                    .dropdown_caret(true)
                    .debug_selector(|| "open-studio-menu".to_owned())
                    // Kit opens on mouse-down. Consume the companion click so AccessKit
                    // advertises Click and its native activation takes that same path.
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, _| {
                        menu.accessibility_label(tr("Studio menu"))
                            // Restore this persistent trigger before dispatch. The same
                            // root handlers enforce draft guards and own destination focus.
                            .action_context(focus.clone())
                            .menu(tr(Workspace::Dashboard.label()), Box::new(DashboardTab))
                            .menu(tr(Workspace::Issues.label()), Box::new(IssuesTab))
                            .menu(tr(Workspace::History.label()), Box::new(HistoryTab))
                            .menu(tr(Workspace::Photos.label()), Box::new(PhotosTab))
                            .menu(tr(Workspace::Albums.label()), Box::new(AlbumsTab))
                            .menu(tr(Workspace::Settings.label()), Box::new(SettingsTab))
                            .separator()
                            .menu(tr("Refresh Studio"), Box::new(RefreshStudio))
                            .menu(tr("Activity"), Box::new(ToggleActivity))
                            .menu(tr("Quick launcher"), Box::new(ToggleLauncher))
                    }),
            )
    }

    fn render_toolbar(
        &self,
        compact: bool,
        dialog_open: bool,
        cx: &Context<'_, Self>,
    ) -> gpui::Div {
        let library_locked = self
            .dashboard
            .read(cx)
            .app
            .as_ref()
            .is_some_and(|app| app.external_lock_holder.is_some());
        let (launcher_hint, launcher_tooltip) = if cfg!(target_os = "macos") {
            ("Cmd+K", tr("Quick launcher (Cmd+K)"))
        } else {
            ("Ctrl+K", tr("Quick launcher (Ctrl+K)"))
        };
        let appearance = match self.theme {
            theme::Preference::Light => IconName::Sun,
            theme::Preference::Dark => IconName::Moon,
            theme::Preference::System => IconName::Palette,
        };
        div()
            .debug_selector(|| "studio-toolbar".into())
            .flex_none()
            .child(
                Toolbar::new("studio-action-bar")
                    .px_5()
                    .py_3()
                    .flex_none()
                    .flex_wrap()
                    .justify_between()
                    .gap_2()
                    .content(
                        div()
                            .id("workspace-heading")
                            .debug_selector(|| "workspace-heading".into())
                            .role(Role::Heading)
                            .text_2xl()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(tr(self.page.tab().label())),
                    )
                    .child(
                        ToolbarGroup::new("studio-workspace-actions")
                            .min_w_0()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                Button::new("open-studio-launcher")
                                    .track_focus(&self.launcher_button_focus)
                                    .outline()
                                    .icon(IconName::Search)
                                    .label(tr("Quick launcher"))
                                    .when_else(
                                        compact,
                                        |button| button.tooltip(launcher_tooltip),
                                        |button| button.child(Kbd::label(launcher_hint).ml_2()),
                                    )
                                    .on_click(cx.listener(|studio, _, window, cx| {
                                        studio.toggle_launcher(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("studio-theme")
                                    .ghost()
                                    .icon(appearance)
                                    .accessibility_label(self.theme.label())
                                    .tooltip(self.theme.label())
                                    .debug_selector(|| "studio-theme".to_owned())
                                    .on_click(cx.listener(|studio, _, window, cx| {
                                        studio.cycle_theme(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("refresh-studio")
                                    .ghost()
                                    .track_focus(&self.dashboard.read(cx).refresh_focus)
                                    .icon(IconName::RefreshCw)
                                    .accessibility_label(tr("Refresh Studio"))
                                    .tooltip(tr("Refresh Studio (Ctrl+R)"))
                                    .on_click(cx.listener(|studio, _, window, cx| {
                                        studio.refresh_status(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("open-activity")
                                    .track_focus(&self.activity_button_focus)
                                    .outline()
                                    .icon(if library_locked {
                                        IconName::TriangleAlert
                                    } else {
                                        IconName::Calendar
                                    })
                                    .label(tr("Activity"))
                                    .tooltip(if library_locked {
                                        tr(dashboard::EXTERNAL_LIBRARY_LOCK_REASON)
                                    } else {
                                        tr("Activity (Ctrl+J)")
                                    })
                                    .debug_selector(|| "open-activity".into())
                                    .on_click(cx.listener(|root, _, window, cx| {
                                        root.toggle_activity(window, cx);
                                    })),
                            )
                            .content(DashboardPane::controls(&self.dashboard, cx))
                            .when(!dialog_open, |toolbar| {
                                toolbar.content(self.render_studio_menu(compact))
                            }),
                    ),
            )
    }

    fn render_album_navigation(&self, cx: &Context<'_, Self>) -> gpui::Div {
        let focus_foreground = cx.theme().foreground;
        let selected = ALBUM_TABS
            .iter()
            .position(|(workspace, _, _)| *workspace == self.page)
            .unwrap_or_default();
        div()
            .px_5()
            .pt_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                TabBar::new("album-navigation")
                    .underline()
                    .selected_index(selected)
                    .children(ALBUM_TABS.into_iter().map(|(_, label, selector)| {
                        Tab::new()
                            .label(tr(label))
                            // The label shows focus independently of Kit's selection underline.
                            .focus(|style| {
                                style
                                    .text_decoration_2()
                                    .text_decoration_color(focus_foreground)
                            })
                            .debug_selector(move || selector.to_owned())
                    }))
                    .on_click(cx.listener(|root, index: &usize, window, cx| {
                        if let Some((workspace, _, _)) = ALBUM_TABS.get(*index) {
                            root.navigate(StudioRoute::Workspace(*workspace), window, cx);
                        }
                    })),
            )
    }

    fn active_pane(&self) -> Option<AnyView> {
        match self.page {
            Workspace::Dashboard => Some(self.dashboard.clone().into()),
            Workspace::AlbumStatus => self.status.clone().map(AnyView::from),
            Workspace::Albums => self.albums.clone().map(AnyView::from),
            Workspace::Photos => self.photos.clone().map(AnyView::from),
            Workspace::Issues => self.issues.clone().map(AnyView::from),
            Workspace::History => self.history.clone().map(AnyView::from),
            Workspace::Settings => self.settings.clone().map(AnyView::from),
        }
    }
}

fn refresh<T: 'static>(
    pane: Option<&Entity<T>>,
    cx: &mut Context<'_, StudioRoot>,
    action: impl FnOnce(&mut T, &mut Context<'_, T>),
) {
    if let Some(entity) = pane {
        entity.update(cx, action);
    }
}

fn refresh_in<T: 'static>(
    pane: Option<&Entity<T>>,
    window: &mut Window,
    cx: &mut Context<'_, StudioRoot>,
    action: impl FnOnce(&mut T, &mut Window, &mut Context<'_, T>),
) {
    if let Some(entity) = pane {
        entity.update(cx, |pane, cx| action(pane, window, cx));
    }
}

impl Render for StudioRoot {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let frame = div()
            .id("studio")
            .debug_selector(|| "studio-frame".into())
            .key_context("Studio")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(|_, _: &FocusNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &FocusPrev, window, cx| window.focus_prev(cx)));

        // Kit mounts its native modal above a recognizable, noninteractive
        // backdrop. Do not keep interactive or private workspace controls
        // mounted underneath a shell review, sheet, or palette.
        if self.discard_dialog.is_some() || self.activity_open || self.launcher.is_some() {
            return self.render_overlay_context(frame, window, cx);
        }

        let frame = frame
            .on_action(cx.listener(|root, _: &ToggleActivity, window, cx| {
                root.toggle_activity(window, cx);
            }))
            .on_action(cx.listener(|root, _: &ToggleLauncher, window, cx| {
                root.toggle_launcher(window, cx);
            }));
        let page = self.page;
        let dialog_open = page == Workspace::Photos
            && self
                .photos
                .as_ref()
                .is_some_and(|pane| pane.read(cx).dialog_is_open());
        let compact = content_viewport(window).width < px(COMPACT_RAIL_BREAKPOINT);
        let rail = self.render_rail_shell(compact, dialog_open, window, cx);
        frame
            .on_action(cx.listener(|root, _: &DashboardTab, w, cx| {
                root.navigate(StudioRoute::Workspace(Workspace::Dashboard), w, cx);
            }))
            .on_action(cx.listener(|root, _: &IssuesTab, w, cx| {
                root.navigate(StudioRoute::Workspace(Workspace::Issues), w, cx);
            }))
            .on_action(cx.listener(|root, _: &HistoryTab, w, cx| {
                root.navigate(StudioRoute::Workspace(Workspace::History), w, cx);
            }))
            .on_action(cx.listener(|root, _: &PhotosTab, w, cx| {
                root.navigate(StudioRoute::Workspace(Workspace::Photos), w, cx);
            }))
            .on_action(cx.listener(|root, _: &AlbumsTab, w, cx| {
                root.navigate(StudioRoute::Workspace(Workspace::Albums), w, cx);
            }))
            .on_action(cx.listener(|root, _: &SettingsTab, w, cx| {
                root.navigate(StudioRoute::Workspace(Workspace::Settings), w, cx);
            }))
            .on_action(cx.listener(|root, _: &RefreshStudio, window, cx| {
                root.refresh_status(window, cx);
            }))
            .on_action(
                cx.listener(|root, _: &SaveWorkspace, window, cx| match root.page {
                    Workspace::Settings => {
                        refresh_in(root.settings.as_ref(), window, cx, SettingsPane::save);
                    }
                    Workspace::Albums => refresh_in(
                        root.albums.as_ref(),
                        window,
                        cx,
                        AlbumsPane::save_from_shortcut,
                    ),
                    _ => {}
                }),
            )
            .child(
                div().flex().flex_1().min_h_0().child(rail).child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(self.render_toolbar(compact, dialog_open, cx).when(dialog_open, |toolbar| {
                            toolbar
                                .relative()
                                .child(loupe_input_shield("studio-loupe-toolbar-shield"))
                        }))
                        .when(self.style_failed, |workspace| workspace.child(
                            div().px_5().text_color(cx.theme().warning).child(tr("Appearance could not be saved. Changes apply only to this session."))
                        ))
                        .when(page.tab() == Workspace::Albums, |workspace| {
                            workspace.child(self.render_album_navigation(cx))
                        })
                        .children(
                            self.active_pane()
                                .map(|pane| div().flex_1().min_h_0().child(pane)),
                        ),
                ),
            )
    }
}

impl StudioRoot {
    fn render_rail_shell(
        &self,
        compact: bool,
        dialog_open: bool,
        window: &Window,
        cx: &Context<'_, Self>,
    ) -> gpui::AnyElement {
        let viewport = window.viewport_size();
        // Kit retains the Sidebar list's overdraw from its first viewport height.
        // A hidden window can be drawn before its native bounds are initialized.
        let rail = if [viewport.width, viewport.height]
            .into_iter()
            .all(|extent| extent > px(0.) && extent.as_f32().is_finite())
        {
            self.render_rail(compact, cx).into_any_element()
        } else {
            div().into_any_element()
        };
        if dialog_open {
            div()
                .relative()
                .flex()
                .flex_none()
                .child(rail)
                .child(loupe_input_shield("studio-loupe-rail-shield"))
                .into_any_element()
        } else {
            rail
        }
    }
}

fn loupe_input_shield(id: &'static str) -> impl IntoElement {
    div().id(id).absolute().inset_0().occlude()
}

fn discard_footer(
    dialog: DialogId,
    closing: bool,
    keep_focus: &FocusHandle,
    discard_focus: &FocusHandle,
    window: &Window,
    cx: &Context<'_, StudioRoot>,
) -> impl IntoElement {
    let discard_label = if closing {
        tr("Discard changes and close")
    } else {
        tr("Discard changes")
    };
    h_flex()
        .flex_wrap()
        .justify_end()
        .gap_3()
        .child(discard_button(
            "keep-editing",
            tr("Keep editing"),
            keep_focus,
            window,
            cx,
            move |root, window, cx| root.resolve_discard(dialog, false, window, cx),
        ))
        .child(discard_button(
            "discard",
            discard_label,
            discard_focus,
            window,
            cx,
            move |root, window, cx| root.resolve_discard(dialog, true, window, cx),
        ))
}

fn discard_button(
    id: &'static str,
    label: &'static str,
    focus: &FocusHandle,
    window: &Window,
    cx: &Context<'_, StudioRoot>,
    action: impl Fn(&mut StudioRoot, &mut Window, &mut Context<'_, StudioRoot>) + 'static,
) -> Button {
    let focused = focus.is_focused(window);
    Button::new(id)
        .label(label)
        .track_focus(focus)
        // A window Close or pointer navigation also hands Keep editing
        // initial focus, so show it regardless of the last input device.
        // Kit's selected state also preserves the focused surface on hover.
        .selected(focused)
        .debug_selector(move || id.to_owned())
        // Do not let a held-only repeat of Enter/Space arm GPUI's key-up click.
        .capture_key_down(|event, window, cx| {
            if event.is_held && matches!(event.keystroke.key.as_str(), "enter" | "space") {
                window.prevent_default();
                cx.stop_propagation();
            }
        })
        .on_click(cx.listener(move |root, _, window, cx| action(root, window, cx)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_keep_photo_filters_and_album_status_uses_the_albums_tab() {
        assert_eq!(Workspace::AlbumStatus.tab(), Workspace::Albums);
        let album = "Ảnh Đà Lạt, 2026".to_owned();
        let route = StudioRoute::PhotosAlbum(album.clone());
        assert_eq!(route.workspace(), Workspace::Photos);
        assert_eq!(route, StudioRoute::PhotosAlbum(album));
        assert_eq!(
            StudioRoute::SelectAlbum("Ảnh".into()).workspace(),
            Workspace::Albums
        );
    }
}

#[cfg(all(test, feature = "gpui-ui-test"))]
mod interaction_tests {

    use std::sync::Arc;

    use gpui::{KeyDownEvent, TestAppContext};
    use w2g_core::credentials::{CredentialStore, MemoryCredentialStore};

    use super::*;

    #[gpui::test]
    fn hidden_startup_defers_dashboard_load_until_studio_is_shown(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let runtime = fixture_runtime(temp.path());
        let (studio, cx) =
            cx.add_window_view(|window, cx| StudioRoot::new(runtime, false, window, cx));
        studio.update_in(cx, |studio, window, cx| studio.refresh_status(window, cx));
        cx.run_until_parked();
        studio.update_in(cx, |studio, window, cx| {
            assert!(!studio.dashboard.read(cx).has_loaded_state());
            studio.on_window_shown(window, cx);
        });
        cx.run_until_parked();
        studio.update(cx, |studio, cx| {
            assert!(studio.dashboard.read(cx).has_loaded_state());
        });
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn startup_sidebar_rows_after_hidden_restore(cx: &mut TestAppContext) {
        // A valid tiny first extent works too. A negative native extent used to
        // cache negative overdraw in Kit's Sidebar and leave all six rows blank.
        for (initial, restored) in [
            (size(px(1600.), px(-3200.)), size(px(1602.), px(932.))),
            (size(px(1.), px(1.)), size(px(960.), px(560.))),
        ] {
            let temp = tempfile::tempdir().expect("create an isolated Studio home");
            let runtime = fixture_runtime(temp.path());
            let handle = cx.open_window(initial, |window, cx| {
                StudioRoot::in_kit(runtime, false, window, cx)
            });
            let mut cx = gpui::VisualTestContext::from_window(*handle, cx);
            cx.simulate_visibility_change(gpui::WindowVisibility::Hidden);
            let studio = handle.root(&mut cx).unwrap().read_with(&cx, |root, _| {
                StudioRoot::entity(root).expect("mount Studio inside Kit")
            });
            cx.simulate_accessibility_activation();
            let hidden = screen(&mut cx).expect("paint the hidden-size fixture");
            assert!(!hidden.contains("\"role\": \"TreeItem\""));

            // Even if Show is dispatched before final native placement,
            // another frame at the unusable extent must not poison the rail.
            studio.update_in(&mut cx, StudioRoot::on_window_shown);
            screen(&mut cx).expect("paint while placement is pending");
            cx.simulate_resize(restored);
            cx.simulate_visibility_change(gpui::WindowVisibility::Visible);
            let shown = screen(&mut cx).expect("paint Studio after show");
            let tree: serde_json::Value = serde_json::from_str(&shown).unwrap();
            let rows: Vec<_> = tree["nodes"]
                .as_object()
                .unwrap()
                .values()
                .filter(|node| node["aria"]["role"] == "TreeItem")
                .collect();
            assert_eq!(
                rows.len(),
                Workspace::MAIN.len(),
                "navigation rows after restoring {initial:?}"
            );
            for page in Workspace::MAIN {
                assert!(
                    rows.iter()
                        .any(|node| node["aria"]["label"] == tr(page.label())),
                    "missing {page:?}"
                );
            }
            // Traverse the actual Sidebar's shared Tab stop and activate its
            // second row rather than bypassing it with a global shortcut.
            cx.simulate_keystrokes("tab down enter");
            cx.run_until_parked();
            assert!(studio.read_with(&cx, |studio, _| studio.page == Workspace::Issues));
        }
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn sidebar_keyboard_navigation_after_hide_and_restore(cx: &mut TestAppContext) {
        for invalid_extent in [false, true] {
            let temp = tempfile::tempdir().expect("create an isolated Studio home");
            let runtime = fixture_runtime(temp.path());
            let handle = cx.open_window(size(px(1602.), px(932.)), |window, cx| {
                StudioRoot::in_kit(runtime, true, window, cx)
            });
            let mut cx = gpui::VisualTestContext::from_window(*handle, cx);
            let studio = handle.root(&mut cx).unwrap().read_with(&cx, |root, _| {
                StudioRoot::entity(root).expect("mount Studio inside Kit")
            });
            cx.simulate_accessibility_activation();
            screen(&mut cx).expect("paint normal Studio");
            cx.simulate_keystrokes("tab down");
            let tree: serde_json::Value =
                serde_json::from_str(&screen(&mut cx).expect("paint the focused navigation row"))
                    .unwrap();
            let active = tree["active_descendant_focus"]
                .as_str()
                .expect("sidebar has a focused row before hiding");
            assert_eq!(tree["nodes"][active]["aria"]["label"], tr("Issues"));
            assert!(studio.read_with(&cx, |studio, _| studio.page == Workspace::Dashboard));

            cx.simulate_visibility_change(gpui::WindowVisibility::Hidden);
            if invalid_extent {
                cx.simulate_resize(size(px(1600.), px(-3200.)));
            }
            screen(&mut cx).expect("paint while hidden");
            if invalid_extent {
                cx.simulate_resize(size(px(1602.), px(932.)));
            }
            cx.simulate_visibility_change(gpui::WindowVisibility::Visible);
            studio.update_in(&mut cx, StudioRoot::on_window_shown);
            screen(&mut cx).expect("paint the restored navigation rail");
            // An ordinary hide retains the focused row. Kit's virtualized menu
            // loses its roving target when no item can be laid out; in that
            // case a keyboard user must still be able to reenter the rail.
            cx.simulate_keystrokes(if invalid_extent {
                "tab down enter"
            } else {
                "enter"
            });
            cx.run_until_parked();
            assert!(
                studio.read_with(&cx, |studio, _| studio.page == Workspace::Issues),
                "keyboard sidebar navigation failed after restore (invalid extent: {invalid_extent})"
            );
        }
    }

    #[gpui::test]
    fn keyboard_navigation_mounts_each_workspace_and_controls_the_launcher(
        cx: &mut TestAppContext,
    ) {
        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        // Render enabled sync/cover and selected-album controls, not only the empty shell.
        let db = w2g_db::SyncDatabase::open(temp.path().join("state.sqlite3"))
            .expect("open fixture database");
        db.albums
            .create_album_entry(&w2g_core::config_profiles::AlbumEntry::new(
                "Studio fixture",
                vec!["99000001".to_owned()],
            ))
            .expect("seed one synthetic album");
        let runtime = fixture_runtime(temp.path());
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
        cx.run_until_parked();
        // Start on a nondefault tab so even the Dashboard key must cause a change.
        for (key, expected) in [
            ("6", Workspace::Settings),
            ("1", Workspace::Dashboard),
            ("2", Workspace::Issues),
            ("3", Workspace::History),
            ("4", Workspace::Photos),
            ("5", Workspace::Albums),
            ("6", Workspace::Settings),
        ] {
            cx.simulate_keystrokes(key);
            cx.run_until_parked();
            studio.update(cx, |studio, _| {
                assert_eq!(studio.page, expected);
                assert!(
                    studio.active_pane().is_some(),
                    "mounted workspace {expected:?}"
                );
                assert!(studio.pending_route.is_none());
            });
            if expected == Workspace::Albums {
                let row = cx
                    .debug_bounds("album-roster-row-0")
                    .expect("paint the configured album row");
                assert!(
                    row.size.width >= px(200.),
                    "album row did not fill the roster"
                );
            }
        }

        cx.simulate_keystrokes("ctrl-k");
        studio.update(cx, |studio, _| assert!(studio.launcher.is_some()));
        cx.simulate_keystrokes("escape");
        studio.update(cx, |studio, _| {
            assert!(studio.launcher.is_none());
            assert_eq!(studio.page, Workspace::Settings);
        });
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn history_page_lists_persisted_job_runs(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let db = w2g_db::SyncDatabase::open(temp.path().join("state.sqlite3"))
            .expect("open fixture database");
        db.job_runs
            .insert(&w2g_db::NewJobRun {
                kind: "search_and_trash".to_owned(),
                outcome: "completed".to_owned(),
                ok: true,
                interrupted: false,
                dry_run: false,
                started_at: "2026-12-23 10:00:00".to_owned(),
                finished_at: "2026-12-23 10:01:00".to_owned(),
                summary: serde_json::to_string(&crate::desktop::types::JobText::new(
                    "Trashed {} of {} matched item(s)",
                    ["2".into(), "2".into()],
                ))
                .expect("encode a Studio receipt"),
                error: Some("provider said 403 at /private/path".to_owned()),
                scope: None,
                phase: None,
                processed: Some(2),
                skipped: None,
                failed: Some(0),
                matched: Some(2),
                remaining: None,
            })
            .expect("seed one finished Studio job");
        db.close();
        let runtime = fixture_runtime(temp.path());
        let (studio, cx) =
            cx.add_window_view(|window, cx| StudioRoot::new(runtime, true, window, cx));
        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        cx.simulate_keystrokes("3");
        cx.run_until_parked();
        studio.update(cx, |studio, _| {
            assert_eq!(studio.page, Workspace::History);
            assert!(studio.active_pane().is_some(), "mounted History");
        });
        assert!(cx.debug_bounds("history-page").is_some(), "paint History");
        assert!(
            cx.debug_bounds("history-run-job-1").is_some(),
            "list the persisted job run"
        );
        assert!(
            cx.debug_bounds("history-error-text-job-1").is_none(),
            "raw diagnostics stay collapsed"
        );
        click(cx, "history-error-job-1");
        assert!(
            cx.debug_bounds("history-error-text-job-1").is_some(),
            "the disclosure shows the full error"
        );

        // Rows keep typed data and translate at paint, so a language switch
        // re-renders them instead of showing the cached strings.
        let _locale = locale::lock_component_locale_for_test();
        cx.update(|window, app| {
            let mut style = preferences::Style::current(app);
            style.language = preferences::Language::Vi;
            app.set_global(style.clone());
            theme::update(app, style, window.appearance());
        });
        studio.update(cx, |_, cx| cx.notify());
        let tree = screen(cx).expect("repaint the History page");
        assert!(tree.contains("Đã hoàn tất"), "tree: {tree}");
        assert!(tree.contains("Đã chuyển vào thùng rác 2 trong 2 mục khớp"));
    }

    #[gpui::test]
    fn full_sync_is_labeled_for_all_albums_even_in_scoped_views(cx: &mut TestAppContext) {
        use gpui::{Modifiers, size};

        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let db_path = temp.path().join("state.sqlite3");
        let db = w2g_db::SyncDatabase::open(&db_path).expect("open the fixture catalog");
        for (name, uid) in [("Studio fixture", "99000001"), ("Other album", "99000002")] {
            db.albums
                .create_album_entry(&w2g_core::config_profiles::AlbumEntry::new(
                    name,
                    vec![uid.to_owned()],
                ))
                .expect("seed a distinct local album");
        }
        db.close();
        let version = w2g_db::db_version_token(&db_path);
        let runtime = fixture_runtime(temp.path());
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime.clone(), true, window, cx));
        cx.simulate_resize(size(px(960.), px(560.)));
        cx.run_until_parked();
        let studio = root.read_with(cx, |root, _| {
            StudioRoot::entity(root).expect("mount Studio inside Kit")
        });
        cx.simulate_keystrokes("5");
        cx.run_until_parked();
        let row = cx
            .debug_bounds("album-roster-row-0")
            .expect("show a configured album");
        cx.simulate_click(row.center(), Modifiers::default());
        cx.run_until_parked();

        let all = cx
            .debug_bounds("Sync all albums")
            .expect("the global action states its full scope");
        let scoped = cx
            .debug_bounds("sync-selected-album")
            .expect("the selected album keeps its separate action");
        assert_ne!(all.center(), scoped.center());

        cx.update(|window, cx| {
            studio.update(cx, |studio, cx| {
                studio.navigate(
                    StudioRoute::PhotosAlbum("Studio fixture".to_owned()),
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Photos));
        assert!(cx.debug_bounds("Sync all albums").is_some());
        assert!(cx.debug_bounds("sync-selected-album").is_none());
        let app = runtime.app_state_sync();
        assert!(app.active_job.is_none() && app.last_outcome.is_none());
        assert_eq!(w2g_db::db_version_token(&db_path), version);
    }

    #[gpui::test]
    fn dashboard_setup_opens_album_library_without_starting_sync(cx: &mut TestAppContext) {
        use gpui::{Modifiers, size};

        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let runtime = fixture_runtime(temp.path());
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime.clone(), true, window, cx));
        cx.simulate_resize(size(px(960.), px(560.)));
        cx.run_until_parked();
        let studio = root.read_with(cx, |root, _| {
            StudioRoot::entity(root).expect("mount Studio inside Kit")
        });
        cx.debug_bounds("dashboard-open-album-library")
            .expect("show a first-run navigation button at compact size");

        // Sidebar, launcher, appearance, refresh, activity, global sync,
        // then the Studio menu, followed by the original first-run setup.
        cx.simulate_keystrokes("tab tab tab tab tab tab tab");
        cx.update(|window, app| {
            assert!(studio.read(app).menu_button_focus.is_focused(window));
        });
        cx.simulate_keystrokes("tab");
        let keystroke = gpui::Keystroke::parse("enter").expect("valid activation key");
        cx.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Dashboard));
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
        cx.run_until_parked();
        studio.read_with(cx, |studio, _| {
            assert_eq!(studio.page, Workspace::Albums);
            assert!(studio.pending_route.is_none());
        });

        cx.simulate_keystrokes("1");
        cx.run_until_parked();
        let connections = cx
            .debug_bounds("dashboard-check-connections")
            .expect("show the first-run connection check");
        cx.simulate_click(connections.center(), Modifiers::default());
        cx.run_until_parked();
        assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Settings));
        settings::select_page(cx, settings::Section::Appearance);
        assert!(cx.debug_bounds("settings-connections-content").is_none());

        cx.simulate_keystrokes("alt-1");
        cx.run_until_parked();
        let connections = cx
            .debug_bounds("dashboard-check-connections")
            .expect("show connection check again");
        cx.simulate_click(connections.center(), Modifiers::default());
        cx.run_until_parked();
        assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Settings));
        assert!(
            cx.debug_bounds("settings-connections-content").is_some(),
            "the Dashboard shortcut must open Connections, not the last Settings section"
        );

        cx.simulate_keystrokes("alt-1");
        cx.run_until_parked();
        let setup = cx
            .debug_bounds("dashboard-open-album-library")
            .expect("show setup after returning to the Dashboard");
        cx.simulate_click(setup.center(), Modifiers::default());
        cx.run_until_parked();
        assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Albums));
        let app = runtime.app_state_sync();
        assert!(app.active_job.is_none() && app.last_outcome.is_none());
        assert!(!temp.path().join("config.toml").exists());
        assert!(!temp.path().join("state.sqlite3").exists());
    }

    #[cfg(debug_assertions)]
    #[derive(Default)]
    struct IssuePhotoArtwork(std::sync::Mutex<Vec<String>>);

    #[cfg(debug_assertions)]
    impl crate::desktop::dashboard_cache::CdnFetcher for IssuePhotoArtwork {
        fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, w2g_core::net::sina_cdn::CdnError> {
            w2g_core::lock_mutex(&self.0).push(url.to_owned());
            Ok(crate::platform::assets::W2G_LOGO_PNG.to_vec())
        }
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn kit_issues_disclosures_and_routes_open_the_synthetic_photo(cx: &mut TestAppContext) {
        use gpui::{Modifiers, size};
        use w2g_core::models::{PhotoStatus, RunStatus};
        use w2g_db::{FinishSyncRunParams, PhotoRecord, SyncDatabase};

        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let db = SyncDatabase::open(temp.path().join("state.sqlite3")).unwrap();
        let run_id = db.runs.start_sync_run(Some("fixture")).unwrap();
        assert_eq!(run_id, 1);
        db.runs
            .finish_sync_run(&FinishSyncRunParams {
                status: RunStatus::Failed,
                error_message: Some("Lỗi nguồn: kiểm tra lại hàng đợi ảnh. ".repeat(28)),
                ..FinishSyncRunParams::completed(run_id)
            })
            .unwrap();
        let mut failed = PhotoRecord::new("fixture-photo", "fixture-post", PhotoStatus::Failed);
        failed.last_error = Some("HTTP 503: Unavailable".into());
        for uid in ["fixture-user", "other-user"] {
            db.photos
                .record_batch_sync(
                    uid,
                    1,
                    &["fixture-post"],
                    std::slice::from_ref(&failed),
                    None,
                    &[],
                )
                .unwrap();
        }
        db.close();

        let artwork = Arc::new(IssuePhotoArtwork::default());
        let mut runtime = fixture_runtime(temp.path());
        runtime.fixture_cdn = Some(Arc::<IssuePhotoArtwork>::clone(&artwork));
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        cx.simulate_resize(size(px(1280.), px(800.)));
        cx.run_until_parked();
        let studio = root
            .read_with(cx, |root, _| StudioRoot::entity(root))
            .expect("Kit hosts the typed Studio view");
        assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Dashboard));
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        // The stock sidebar has one Tab stop; arrow navigation selects its second item.
        cx.simulate_keystrokes("home down enter");
        cx.run_until_parked();
        assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Issues));

        let collapsed = cx
            .debug_bounds("run-error-description-1")
            .expect("show the failing run's short error preview");
        let show = cx
            .debug_bounds("run-error-1")
            .expect("the standalone error disclosure is visible");
        cx.simulate_click(show.center(), Modifiers::default());
        cx.run_until_parked();
        let expanded = cx
            .debug_bounds("run-error-description-1")
            .expect("paint the full wrapping error detail");
        assert!(expanded.size.height > collapsed.size.height);
        let group = cx
            .debug_bounds("issue-group-http 503")
            .expect("show the synthetic HTTP failure category");
        assert!(
            cx.debug_bounds("issue-photo-fixture-user-fixture-photo")
                .is_none()
        );
        cx.simulate_click(group.center(), Modifiers::default());
        cx.run_until_parked();

        cx.simulate_accessibility_activation();
        let tree = screen(cx).unwrap();
        for (uid, button) in [
            ("fixture-user", "retry-failed-fixture-user-fixture-photo"),
            ("other-user", "retry-failed-other-user-fixture-photo"),
        ] {
            let question =
                format!("Queue failed photo fixture-photo from Weibo UID {uid} for the next sync?");
            assert!(tree.contains(&question));
            click(cx, button);
            assert_eq!(cx.pending_prompt().unwrap().0, question);
            cx.simulate_prompt_answer("Cancel");
            cx.run_until_parked();
        }
        let open = cx
            .debug_bounds("issue-photo-fixture-user-fixture-photo")
            .expect("show Open photo after disclosure expands");
        cx.simulate_click(open.center(), Modifiers::default());
        cx.run_until_parked();
        studio.read_with(cx, |studio, cx| {
            assert_eq!(studio.page, Workspace::Photos);
            let photos = studio
                .photos
                .as_ref()
                .expect("hydrate the Photos pane")
                .read(cx);
            assert!(photos.has_loupe_detail("fixture-user", "fixture-photo"));
        });
        assert!(
            cx.debug_bounds("open-studio-menu").is_none(),
            "Studio menu is unavailable during the photo dialog"
        );
        let requests = w2g_core::lock_mutex(&artwork.0);
        assert!(!requests.is_empty());
        assert!(
            requests
                .iter()
                .all(|url| url.ends_with("/fixture-photo.jpg"))
        );
        assert!(!temp.path().join("config.toml").exists());
    }

    #[gpui::test]
    fn theme_control_cycles_and_changes_the_active_palette(cx: &mut TestAppContext) {
        use gpui::Modifiers;
        use gpui_component::{ThemeMode, ThemeRegistry};

        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let runtime = fixture_runtime(temp.path());
        let (studio, cx) =
            cx.add_window_view(|window, cx| StudioRoot::new(runtime, true, window, cx));
        cx.run_until_parked();
        let system_mode = ThemeMode::from(cx.update(|window, _| window.appearance()));
        for (expected, mode) in [
            (theme::Preference::Light, ThemeMode::Light),
            (theme::Preference::System, system_mode),
            (theme::Preference::Dark, ThemeMode::Dark),
        ] {
            let button = cx
                .debug_bounds("studio-theme")
                .expect("render the theme control");
            cx.simulate_click(button.center(), Modifiers::default());
            studio.update(cx, |studio, cx| {
                let _palette = paint_scope(cx);
                assert_eq!(studio.theme, expected);
                let mut kit_default = Theme::default();
                let config = match mode {
                    ThemeMode::Light => ThemeRegistry::global(cx).default_light_theme(),
                    ThemeMode::Dark => ThemeRegistry::global(cx).default_dark_theme(),
                };
                kit_default.apply_config(config);
                let kit = cx.theme();
                assert_eq!(kit.background, kit_default.background, "{expected:?}");
                assert_eq!(
                    kit.tokens.background.color, kit_default.tokens.background.color,
                    "{expected:?}"
                );
                assert_eq!(kit.button_primary, kit_default.button_primary);
                assert_eq!(Theme::global(cx).mode, mode);
            });
        }
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn studio_menu_keyboard_routes_and_restores_focus(cx: &mut TestAppContext) {
        use preferences::{Language, Style};

        let _locale = locale::lock_component_locale_for_test();
        for language in [Language::En, Language::Vi] {
            cx.update(|app| {
                let mut style = Style::current(app);
                style.language = language;
                style.size = 18;
                app.set_global(style);
            });
            let temp = tempfile::tempdir().unwrap();
            let runtime = fixture_runtime(temp.path());
            let (root, cx) = cx.add_window_view(|window, cx| {
                StudioRoot::in_kit(runtime.clone(), true, window, cx)
            });
            cx.simulate_resize(size(px(960.), px(560.)));
            cx.simulate_accessibility_activation();
            let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
            cx.simulate_keystrokes("alt-4");
            let label = language.translate("Studio menu");
            let tree = menu_tree(cx).expect("paint compact toolbar");
            let launcher = menu_nodes(&tree)
                .find(|node| {
                    node["role"] == "Button"
                        && node["label"] == language.translate("Quick launcher")
                })
                .expect("compact Quick launcher button");
            let shortcut = if cfg!(target_os = "macos") {
                "Quick launcher (Cmd+K)"
            } else {
                "Quick launcher (Ctrl+K)"
            };
            assert_eq!(launcher["description"], language.translate(shortcut));
            let trigger = focus_studio_menu(cx, label)
                .expect("named Studio menu trigger is keyboard reachable");
            let bounds = cx
                .debug_bounds("open-studio-menu")
                .expect("menu button is visible");
            assert!(
                bounds.left() >= px(0.)
                    && bounds.right() <= px(960.)
                    && bounds.top() >= px(0.)
                    && bounds.bottom() <= px(560.)
            );
            let heading = cx
                .debug_bounds("workspace-heading")
                .expect("workspace heading");
            assert!(
                f32::from(bounds.center().y - heading.center().y).abs() <= 1.,
                "the compact menu must not add a toolbar row: menu={bounds:?}, heading={heading:?}"
            );
            open_studio_menu(cx, label, "enter").expect("open Studio menu by keyboard");

            let tree = menu_tree(cx).expect("paint Studio accessibility tree");
            let items: Vec<_> = menu_nodes(&tree)
                .filter(|node| node["role"] == "MenuItem")
                .collect();
            assert_eq!(items.len(), 9);
            #[cfg(not(target_os = "macos"))]
            assert!(
                cx.debug_bounds("kbd:ctrl-k").is_some(),
                "the compact menu preserves the launcher's visible shortcut hint"
            );
            for label in Workspace::MAIN.map(Workspace::label).into_iter().chain([
                "Refresh Studio",
                "Activity",
                "Quick launcher",
            ]) {
                assert!(
                    items
                        .iter()
                        .any(|item| item["label"] == language.translate(label))
                );
            }

            // While a menu owns focus, outer workspace shortcuts and Tab must not
            // act on the hidden keyboard path behind it.
            cx.simulate_keystrokes("5 alt-5 ctrl-j ctrl-k tab shift-tab");
            assert!(studio.read_with(cx, |root, _| {
                root.page == Workspace::Photos && !root.activity_open && root.launcher.is_none()
            }));
            let tree = menu_tree(cx).expect("paint Studio accessibility tree");
            let focus = tree["gpui_focus"]
                .as_str()
                .expect("menu owns keyboard focus");
            assert_eq!(tree["nodes"][focus]["aria"]["role"], "Menu");
            cx.simulate_keystrokes("escape");
            assert!(
                menu_nodes(&menu_tree(cx).expect("paint Studio accessibility tree"))
                    .all(|node| node["role"] != "Menu")
            );
            cx.update(|window, _| assert!(trigger.is_focused(window)));

            open_studio_menu(cx, label, "space").expect("open Studio menu by keyboard");
            choose_studio_menu_item(cx, language.translate("Dashboard"))
                .expect("select and activate the requested menu item");
            assert!(studio.read_with(cx, |root, _| root.page == Workspace::Dashboard));
            cx.update(|window, app| {
                assert!(
                    studio.read(app).focus.is_focused(window),
                    "destination owns focus"
                );
            });

            let trigger = focus_studio_menu(cx, label)
                .expect("named Studio menu trigger is keyboard reachable");
            for (command, launcher) in [("Activity", false), ("Quick launcher", true)] {
                open_studio_menu(cx, label, "enter").expect("open Studio menu by keyboard");
                choose_studio_menu_item(cx, language.translate(command))
                    .expect("select and activate the requested menu item");
                assert!(studio.read_with(cx, |root, _| {
                    root.activity_open != launcher && root.launcher.is_some() == launcher
                }));
                assert!(
                    menu_nodes(&menu_tree(cx).expect("paint Studio accessibility tree"))
                        .all(|node| node["role"] != "Menu")
                );
                cx.simulate_keystrokes("escape");
                cx.run_until_parked();
                cx.update(|window, _| assert!(trigger.is_focused(window)));
            }
            cx.simulate_keystrokes("alt-3");
            assert!(studio.read_with(cx, |root, _| root.page == Workspace::History));
            assert!(!temp.path().join("config.toml").exists());
            assert!(runtime.app_state_sync().active_job.is_none());
        }
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn studio_menu_refresh_and_dirty_navigation_use_workspace_actions(cx: &mut TestAppContext) {
        let _locale = locale::lock_component_locale_for_test();
        cx.update(|app| {
            let mut style = preferences::Style::current(app);
            style.language = preferences::Language::En;
            app.set_global(style);
        });
        let temp = tempfile::tempdir().unwrap();
        let db = w2g_db::SyncDatabase::open(temp.path().join("state.sqlite3")).unwrap();
        let runtime = fixture_runtime(temp.path());
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime.clone(), true, window, cx));
        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.simulate_accessibility_activation();
        let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
        cx.simulate_keystrokes("alt-5");
        cx.run_until_parked();
        assert!(cx.debug_bounds("album-roster-row-0").is_none());
        db.albums
            .create_album_entry(&w2g_core::config_profiles::AlbumEntry::new(
                "Menu refresh fixture",
                vec!["99000001".to_owned()],
            ))
            .unwrap();

        // Pointer and keyboard use the same menu path. Dismissal does not refresh.
        click(cx, "open-studio-menu");
        assert!(
            menu_nodes(&menu_tree(cx).expect("paint Studio accessibility tree"))
                .any(|node| node["role"] == "Menu")
        );
        cx.simulate_keystrokes("ctrl-r");
        assert!(
            menu_nodes(&menu_tree(cx).expect("paint Studio accessibility tree"))
                .any(|node| node["role"] == "Menu")
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("album-roster-row-0").is_none());
        focus_studio_menu(cx, "Studio menu")
            .expect("named Studio menu trigger is keyboard reachable");
        open_studio_menu(cx, "Studio menu", "enter").expect("open Studio menu by keyboard");
        choose_studio_menu_item(cx, "Refresh Studio")
            .expect("select and activate the requested menu item");
        assert!(cx.debug_bounds("album-roster-row-0").is_some());
        assert!(screen(cx).is_some_and(|tree| tree.contains("Menu refresh fixture")));
        assert!(studio.read_with(cx, |root, _| root.page == Workspace::Albums));

        // Ordinary navigation does not replace a dirty Settings draft silently.
        cx.simulate_keystrokes("alt-6");
        settings::select_page(cx, settings::Section::Schedule);
        click(cx, "timer-1");
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("12:34");
        assert!(studio.read_with(cx, StudioRoot::has_unsaved_form));
        let trigger = focus_studio_menu(cx, "Studio menu")
            .expect("named Studio menu trigger is keyboard reachable");
        open_studio_menu(cx, "Studio menu", "enter").expect("open Studio menu by keyboard");
        cx.simulate_keystrokes("ctrl-s");
        assert!(studio.read_with(cx, StudioRoot::has_unsaved_form));
        assert!(!temp.path().join("config.toml").exists());

        // Native Close can arrive with the transient popup focused. Canceling
        // its dirty warning returns to the retained trigger, not a dead handle.
        assert!(!cx.simulate_close());
        assert!(studio.read_with(cx, |root, _| root.close_review.is_some()));
        assert!(
            menu_nodes(&menu_tree(cx).expect("paint Studio accessibility tree"))
                .all(|node| node["role"] != "Menu")
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, _| assert!(trigger.is_focused(window)));
        assert!(studio.read_with(cx, StudioRoot::has_unsaved_form));
        assert!(screen(cx).is_some_and(|tree| tree.contains("12:34")));

        open_studio_menu(cx, "Studio menu", "enter").expect("open Studio menu by keyboard");
        choose_studio_menu_item(cx, "Dashboard")
            .expect("select and activate the requested menu item");
        assert!(studio.read_with(cx, |root, _| {
            root.pending_route == Some(StudioRoute::Workspace(Workspace::Dashboard))
        }));
        assert!(cx.debug_bounds("open-studio-menu").is_none());
        assert!(
            menu_nodes(&menu_tree(cx).expect("paint Studio accessibility tree"))
                .all(|node| node["role"] != "Menu")
        );
        cx.simulate_keystrokes("escape");
        assert!(studio.read_with(cx, |root, app| {
            root.page == Workspace::Settings
                && root.pending_route.is_none()
                && root.has_unsaved_form(app)
        }));
        assert!(screen(cx).is_some_and(|tree| tree.contains("12:34")));
        cx.update(|window, _| {
            assert!(
                trigger.is_focused(window),
                "canceling menu navigation must restore its trigger"
            );
        });
        open_studio_menu(cx, "Studio menu", "enter").expect("reopen menu after Keep editing");
        cx.simulate_keystrokes("escape");
        cx.simulate_keystrokes("ctrl-k");
        assert!(studio.read_with(cx, |root, _| root.launcher.is_some()));
        cx.simulate_keystrokes("escape");
        assert!(!temp.path().join("config.toml").exists());
        assert!(runtime.app_state_sync().active_job.is_none());
    }

    #[cfg(debug_assertions)]
    fn menu_tree(cx: &mut gpui::VisualTestContext) -> Option<serde_json::Value> {
        let tree: serde_json::Value = serde_json::from_str(&screen(cx)?).ok()?;
        tree["nodes"].as_object()?;
        Some(tree)
    }

    #[cfg(debug_assertions)]
    fn menu_nodes(tree: &serde_json::Value) -> impl Iterator<Item = &serde_json::Value> {
        tree["nodes"]
            .as_object()
            .into_iter()
            .flat_map(serde_json::Map::values)
            .map(|node| &node["aria"])
    }

    #[cfg(debug_assertions)]
    fn focus_studio_menu(cx: &mut gpui::VisualTestContext, label: &str) -> Option<FocusHandle> {
        let tree = menu_tree(cx)?;
        let trigger =
            menu_nodes(&tree).find(|node| node["role"] == "Button" && node["label"] == label)?;
        assert!(
            trigger["on_action"].as_array().is_some_and(|actions| {
                actions.iter().any(|action| action == "Click")
                    && actions.iter().any(|action| action == "Focus")
            }),
            "the trigger advertises accessible Click and Focus"
        );
        for _ in 0..96 {
            let tree = menu_tree(cx)?;
            if let Some(id) = tree["gpui_focus"].as_str()
                && tree["nodes"][id]["aria"]["role"] == "Button"
                && tree["nodes"][id]["aria"]["label"] == label
            {
                return cx.update(|window, app| window.focused(app));
            }
            cx.simulate_keystrokes("tab");
        }
        None
    }

    #[cfg(debug_assertions)]
    fn open_studio_menu(
        cx: &mut gpui::VisualTestContext,
        label: &str,
        key: &'static str,
    ) -> Option<()> {
        let keystroke = gpui::Keystroke::parse(key).ok()?;
        cx.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
        let tree = menu_tree(cx)?;
        let focus = tree["gpui_focus"].as_str()?;
        assert_eq!(tree["nodes"][focus]["aria"]["role"], "Menu");
        assert_eq!(tree["nodes"][focus]["aria"]["label"], label);
        Some(())
    }

    #[cfg(debug_assertions)]
    fn choose_studio_menu_item(cx: &mut gpui::VisualTestContext, label: &str) -> Option<()> {
        for _ in 0..9 {
            cx.simulate_keystrokes("down");
            if menu_nodes(&menu_tree(cx)?).any(|node| {
                node["role"] == "MenuItem" && node["label"] == label && node["selected"] == true
            }) {
                cx.simulate_keystrokes("enter");
                cx.run_until_parked();
                return Some(());
            }
        }
        None
    }

    #[gpui::test]
    fn escaping_keyboard_opened_launcher_restores_its_button_and_workspace_shortcuts(
        cx: &mut TestAppContext,
    ) {
        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let runtime = fixture_runtime(temp.path());
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
        cx.run_until_parked();
        // Kit buttons activate on key-up; simulate_keystrokes sends only key-down.
        let enter = |cx: &mut gpui::VisualTestContext| {
            let keystroke = gpui::Keystroke::parse("enter").expect("valid activation key");
            cx.simulate_event(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            cx.simulate_event(gpui::KeyUpEvent { keystroke });
        };
        cx.simulate_keystrokes("alt-4 tab tab");
        enter(cx);
        cx.run_until_parked();
        assert!(studio.read_with(cx, |studio, _| studio.launcher.is_some()));
        cx.simulate_keystrokes("alt-5");
        assert_eq!(
            studio.read_with(cx, |studio, _| studio.page),
            Workspace::Photos
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(studio.read_with(cx, |studio, _| studio.launcher.is_none()));
        enter(cx);
        cx.run_until_parked();
        assert!(
            studio.read_with(cx, |studio, _| studio.launcher.is_some()),
            "Enter must reopen the launcher from its restored button"
        );
        cx.simulate_keystrokes("escape alt-5");
        cx.run_until_parked();
        assert_eq!(
            studio.read_with(cx, |studio, _| studio.page),
            Workspace::Albums
        );
    }

    #[gpui::test]
    fn one_escape_with_a_query_restores_the_same_focus_in_the_kit_studio(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let runtime = fixture_runtime(temp.path());
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        let studio = root.read_with(cx, |root, _| {
            StudioRoot::entity(root).expect("mount the Studio inside Kit")
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("6 tab");
        let prior = cx.update(|window, cx| window.focused(cx).expect("focus the workspace"));
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-k"
        } else {
            "ctrl-k"
        });
        cx.run_until_parked();
        cx.simulate_input("Photo");
        cx.run_until_parked();
        assert!(studio.read_with(cx, |studio, _| studio.launcher.is_some()));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        studio.update(cx, |studio, _| {
            assert!(studio.launcher.is_none());
            assert_eq!(studio.page, Workspace::Settings);
            assert!(studio.pending_route.is_none());
        });
        cx.update(|window, _| assert!(prior.is_focused(window)));
    }

    #[gpui::test]
    fn dismissing_the_unsaved_prompt_keeps_the_studio_shortcut_usable(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let runtime = fixture_runtime(temp.path());
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        let studio = root.read_with(cx, |root, _| {
            StudioRoot::entity(root).expect("mount the Studio inside Kit")
        });
        let shortcut = if cfg!(target_os = "macos") {
            "cmd-k"
        } else {
            "ctrl-k"
        };
        cx.run_until_parked();
        cx.simulate_keystrokes("6");
        for dismiss in ["enter", "escape"] {
            cx.update(|window, cx| {
                studio.update(cx, |studio, cx| {
                    assert_eq!(studio.page, Workspace::Settings);
                    // Mount the real pending prompt without changing or saving preferences.
                    studio.pending_route = Some(StudioRoute::Workspace(Workspace::Issues));
                    studio.focus.focus(window, cx);
                    studio.open_discard(window, cx);
                    cx.notify();
                });
            });
            cx.run_until_parked();
            cx.update(|window, cx| {
                assert!(
                    studio.read(cx).discard_keep_focus.is_focused(window),
                    "Keep editing must be initially focused"
                );
            });
            assert!(press_key(cx, dismiss).is_some());
            cx.run_until_parked();
            cx.update(|window, cx| {
                let studio = studio.read(cx);
                assert!(studio.pending_route.is_none());
                assert_eq!(studio.page, Workspace::Settings);
                assert!(studio.focus.is_focused(window));
            });
            cx.simulate_keystrokes(shortcut);
            assert!(studio.read_with(cx, |studio, _| studio.launcher.is_some()));
            cx.simulate_keystrokes("escape");
            assert!(studio.read_with(cx, |studio, _| studio.launcher.is_none()));
        }
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn launcher_refresh_reloads_the_visible_album_roster_only_on_enter(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let db = w2g_db::SyncDatabase::open(temp.path().join("state.sqlite3"))
            .expect("open fixture database");
        let runtime = fixture_runtime(temp.path());
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime.clone(), true, window, cx));
        let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
        cx.simulate_accessibility_activation();
        cx.simulate_keystrokes("alt-5");
        cx.run_until_parked();
        assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Albums));
        assert!(cx.debug_bounds("album-roster-row-0").is_none());

        let name = "Refresh roster fixture";
        db.albums
            .create_album_entry(&w2g_core::config_profiles::AlbumEntry::new(
                name,
                vec!["99000001".to_owned()],
            ))
            .expect("add one synthetic album outside Studio");
        let config = runtime.get_config_sync();
        let launcher = if cfg!(target_os = "macos") {
            "cmd-k"
        } else {
            "ctrl-k"
        };
        for key in ["escape", "enter"] {
            cx.simulate_keystrokes(launcher);
            cx.run_until_parked();
            cx.simulate_input("Refresh Studio");
            cx.run_until_parked();
            cx.simulate_keystrokes(key);
            cx.run_until_parked();
            assert!(
                studio.read_with(cx, |studio, _| studio.launcher.is_none()),
                "{key}"
            );
            assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Albums));
            assert_eq!(
                cx.debug_bounds("album-roster-row-0").is_some(),
                key == "enter"
            );
        }
        assert!(screen(cx).is_some_and(|tree| tree.contains(name)));
        assert_eq!(runtime.get_config_sync(), config);
        assert!(runtime.app_state_sync().active_job.is_none());
    }

    #[gpui::test]
    fn launcher_search_cycles_the_theme_without_switching_workspaces(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let runtime = fixture_runtime(temp.path());
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
        cx.run_until_parked();
        cx.simulate_keystrokes("6");
        cx.simulate_keystrokes("ctrl-k");
        studio.update(cx, |studio, _| {
            assert_eq!(studio.page, Workspace::Settings);
            assert_eq!(studio.theme, theme::Preference::Dark);
            assert!(studio.launcher.is_some());
        });
        cx.simulate_input("appearance theme");
        cx.simulate_keystrokes("enter");
        studio.update(cx, |studio, cx| {
            let _palette = paint_scope(cx);
            let mut expected_light = Theme::default();
            expected_light
                .apply_config(gpui_component::ThemeRegistry::global(cx).default_light_theme());
            assert_eq!(studio.theme, theme::Preference::Light);
            assert_eq!(cx.theme().background, expected_light.background);
            assert_eq!(studio.page, Workspace::Settings);
            assert!(studio.launcher.is_none());
        });
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn photo_notices_never_appear_outside_photos(cx: &mut TestAppContext) {
        assert!(
            check_notice_routes(cx).is_some(),
            "Studio fixture should mount"
        );
    }

    #[cfg(debug_assertions)]
    fn check_notice_routes(cx: &mut TestAppContext) -> Option<()> {
        use super::notices::{NoticeLevel, NoticeSource};

        const EARLY: &str = "Private photo detail fixture";
        const LATE: &str = "Private late photo detail fixture";
        let clock = cx.executor();
        let temp = tempfile::tempdir().ok()?;
        let runtime = fixture_runtime(temp.path());
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        cx.simulate_resize(size(px(960.), px(560.)));
        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        let studio = root.read_with(cx, |root, _| StudioRoot::entity(root))?;
        let dashboard = studio.read_with(cx, |studio, _| studio.dashboard.clone());
        dashboard.update(cx, |_, cx| {
            cx.emit(NoticeEvent::Show(
                NoticeSource::Sync,
                NoticeLevel::Success,
                "Sync result fixture".into(),
            ));
        });
        cx.simulate_keystrokes("4");
        cx.run_until_parked();
        let photos = studio.read_with(cx, |studio, _| studio.photos.clone())?;
        photos.update(cx, |_, cx| {
            cx.emit(NoticeEvent::Show(
                NoticeSource::Photos,
                NoticeLevel::Error,
                EARLY.into(),
            ));
        });
        assert_photo_notice_projection(cx, EARLY, true)?;
        let mounted = cx.update(WindowExt::notifications);
        assert_eq!(mounted.len(), 2);

        cx.simulate_keystrokes("1");
        let first_frame = cx.update(|window, app| {
            window.draw(app).clear(app);
            window.debug_a11y_tree_json()
        })?;
        assert!(
            !first_frame.contains(EARLY),
            "first frame outside Photos is redacted"
        );
        assert_photo_notice_projection(cx, EARLY, false)?;
        clock.advance_clock(std::time::Duration::from_millis(199));
        assert_photo_notice_projection(cx, EARLY, false)?;
        assert!(
            cx.update(|window, app| {
                let exiting = window.notifications(app);
                mounted.iter().all(|note| exiting.contains(note))
            }),
            "private content is redacted even while the exiting toast is retained"
        );
        cx.simulate_keystrokes("6");
        assert_photo_notice_projection(cx, EARLY, false)?;
        cx.simulate_keystrokes("4");
        assert_photo_notice_projection(cx, EARLY, true)?;

        // A completion from the unmounted Photos pane still belongs there.
        cx.simulate_keystrokes("6");
        cx.run_until_parked();
        photos.update(cx, |_, cx| {
            cx.emit(NoticeEvent::Show(
                NoticeSource::Photos,
                NoticeLevel::Warning,
                LATE.into(),
            ));
        });
        assert_photo_notice_projection(cx, LATE, false)?;
        cx.simulate_keystrokes("4");
        assert_photo_notice_projection(cx, LATE, true)?;
        assert!(
            !screen(cx)?.contains(EARLY),
            "new completion replaced the old one"
        );
        Some(())
    }

    #[cfg(debug_assertions)]
    fn assert_photo_notice_projection(
        cx: &mut gpui::VisualTestContext,
        private_message: &str,
        in_photos: bool,
    ) -> Option<()> {
        let tree = screen(cx)?;
        assert!(
            tree.contains("Sync result fixture"),
            "global Sync remains visible"
        );
        assert_eq!(tree.contains(private_message), in_photos);
        assert_eq!(cx.debug_bounds("studio-notice-photos").is_some(), in_photos);
        Some(())
    }

    #[cfg(debug_assertions)]
    fn screen(cx: &mut gpui::VisualTestContext) -> Option<String> {
        cx.run_until_parked();
        cx.update(|window, app| {
            window.draw(app).clear(app);
            window.debug_a11y_tree_json()
        })
    }

    #[cfg(debug_assertions)]
    fn click(cx: &mut gpui::VisualTestContext, control: &'static str) {
        cx.run_until_parked();
        let bounds = cx.debug_bounds(control);
        assert!(bounds.is_some(), "missing control {control}");
        let position = bounds.unwrap_or_default().center();
        cx.simulate_click(position, gpui::Modifiers::none());
        cx.run_until_parked();
    }

    #[cfg(debug_assertions)]
    fn assert_picker_search_prompt(cx: &mut gpui::VisualTestContext, expected: &str) {
        let placeholder = format!("\"placeholder\": \"{expected}\"");
        assert!(screen(cx).is_some_and(|tree| tree.contains(&placeholder)));
    }

    #[cfg(debug_assertions)]
    fn pick_appearance_by_keyboard(
        cx: &mut gpui::VisualTestContext,
        picker: &'static str,
        prompt: &str,
        query: &str,
        option: &'static str,
        excluded: &'static str,
    ) {
        click(cx, picker);
        assert_picker_search_prompt(cx, prompt);
        cx.simulate_input(query);
        cx.run_until_parked();
        assert!(
            cx.debug_bounds(option).is_some(),
            "query must find {option}"
        );
        assert!(
            cx.debug_bounds(excluded).is_none(),
            "query must filter {excluded}"
        );
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert!(
            cx.debug_bounds(option).is_none(),
            "confirm must close the list"
        );
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn settings_shortcut_saves_only_the_visible_language_or_appearance_draft(
        cx: &mut TestAppContext,
    ) {
        use preferences::{Language, Style};
        let _locale = locale::lock_component_locale_for_test();
        cx.update(|app| {
            let mut original = Style::current(app);
            original.language = Language::En;
            app.set_global(original);
        });
        let temp = tempfile::tempdir().unwrap();
        let runtime = fixture_runtime(temp.path());
        let path = runtime.preferences_path();
        let (_, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        cx.simulate_accessibility_activation();
        cx.simulate_resize(size(px(960.), px(560.)));
        cx.run_until_parked();
        cx.simulate_keystrokes("6");
        let save = if cfg!(target_os = "macos") {
            "cmd-s"
        } else {
            "ctrl-s"
        };
        let saved = || Style::parse(&std::fs::read(&path).unwrap()).unwrap();
        settings::select_page(cx, settings::Section::Appearance);
        assert!(cx.debug_bounds("style-language-picker").is_none());
        // The toolbar and Launcher share this command. Cycling from System
        // back to the saved Dark scheme clears the draft without writing.
        click(cx, "style-color-scheme");
        click(cx, "style-option-System");
        assert!(cx.debug_bounds("cancel-style").is_some());
        click(cx, "studio-theme");
        assert!(cx.debug_bounds("cancel-style").is_none());
        assert_eq!(
            cx.update(|_, app| Style::current(app).theme),
            theme::Preference::Dark
        );
        assert!(!path.exists());
        click(cx, "style-color-scheme");
        click(cx, "style-option-Light");
        settings::select_page(cx, settings::Section::Language);
        assert!(cx.debug_bounds("style-color-scheme").is_none());
        // Saving an unchanged visible group never creates a file for the hidden draft.
        cx.simulate_keystrokes(save);
        cx.run_until_parked();
        assert!(!path.exists());
        click(cx, "style-language-picker");
        click(cx, "style-option-Tiếng Việt");
        cx.simulate_keystrokes(save);
        cx.run_until_parked();
        assert_eq!(saved().language, Language::Vi);
        assert_eq!(saved().theme, theme::Preference::Dark);
        assert_eq!(
            cx.update(|_, app| Style::current(app).theme),
            theme::Preference::Light
        );
        assert!(
            screen(cx)
                .is_some_and(|tree| tree.contains("• Giao diện và trợ năng · Thay đổi chưa lưu"))
        );
        click(cx, "cancel-style");
        assert_eq!(cx.update(|_, app| Style::current(app)), saved());

        // Now the visible search result, not the selected Language tab,
        // determines which part of a fresh two-group preview Ctrl+S saves.
        click(cx, "style-language-picker");
        click(cx, "style-option-English");
        settings::focus_search(cx);
        cx.simulate_input("color scheme");
        cx.run_until_parked();
        assert!(cx.debug_bounds("style-language-picker").is_none());
        click(cx, "style-color-scheme");
        click(cx, "style-option-Light");
        cx.simulate_keystrokes(save);
        cx.run_until_parked();
        assert_eq!(saved().theme, theme::Preference::Light);
        assert_eq!(saved().language, Language::Vi);
        assert_eq!(
            cx.update(|_, app| Style::current(app).language),
            Language::En
        );
        settings::focus_search(cx);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(screen(cx).is_some_and(|tree| tree.contains("• Language · Unsaved changes")));
        settings::select_page(cx, settings::Section::Appearance);
        click_reset_appearance_defaults(cx);
        assert_eq!(
            cx.update(|_, app| Style::current(app).language),
            Language::En
        );
        assert_eq!(saved().theme, theme::Preference::Light);
        click(cx, "cancel-style");
        assert_eq!(cx.update(|_, app| Style::current(app)), saved());
        assert!(!temp.path().join("config.toml").exists());
        assert!(!temp.path().join("state.sqlite3").exists());
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn localized_preferences_preview_cancel_and_apply_without_saving_jobs(cx: &mut TestAppContext) {
        use preferences::{Language, Style};
        let _locale = locale::lock_component_locale_for_test();
        cx.update(|app| {
            let mut style = Style::current(app);
            style.language = Language::En;
            app.set_global(style);
        });
        let temp = tempfile::tempdir().unwrap();
        let runtime = fixture_runtime(temp.path());
        let path = runtime.preferences_path();
        let (_, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        cx.simulate_accessibility_activation();
        cx.simulate_resize(size(px(960.), px(560.)));
        cx.run_until_parked();
        cx.simulate_keystrokes("6");
        settings::select_page(cx, settings::Section::Language);
        pick_appearance_by_keyboard(
            cx,
            "style-language-picker",
            "Search options",
            "Việt",
            "style-option-Tiếng Việt",
            "style-option-English",
        );
        assert!(screen(cx).is_some_and(|tree| tree.contains("Giao diện và trợ năng")));
        assert_eq!(&*gpui_component::locale(), "vi");
        click(cx, "style-language-picker");
        assert_picker_search_prompt(cx, "Tìm tùy chọn");
        cx.simulate_keystrokes("escape");
        settings::select_page(cx, settings::Section::Appearance);
        click(cx, "style-color-scheme");
        click(cx, "style-option-Sáng");
        click(cx, "cancel-style");
        assert_eq!(&*gpui_component::locale(), "en");
        settings::select_page(cx, settings::Section::Language);
        click(cx, "style-language-picker");
        assert_picker_search_prompt(cx, "Search options");
        click(cx, "style-option-System");
        let system = Language::System.resolved();
        let heading = system.translate("Language");
        assert!(screen(cx).is_some_and(|tree| tree.contains(heading)));
        cx.update(|_, app| assert_eq!(Style::current(app).language, Language::System));
        assert_eq!(&*gpui_component::locale(), system.locale_id());
        click(cx, "cancel-style");
        cx.update(|_, app| assert_eq!(Style::current(app).language, Language::En));
        assert!(!path.exists());
        for (width, height) in [(960., 560.), (1440., 900.), (1600., 900.)] {
            cx.simulate_resize(size(px(width), px(height)));
            settings::select_page(cx, settings::Section::Language);
            click(cx, "style-language-picker");
            click(cx, "style-option-Tiếng Việt");
            settings::select_page(cx, settings::Section::Appearance);
            click(cx, "style-color-scheme");
            click(cx, "style-option-Sáng");
            pick_appearance_by_keyboard(
                cx,
                "style-text-size-picker",
                "Tìm tùy chọn",
                "Lớn",
                "style-option-Lớn",
                "style-option-Nhỏ",
            );
            let apply = cx.debug_bounds("apply-style").unwrap();
            assert!(apply.bottom() <= px(height) && apply.right() <= px(width));
            if width < 1600. {
                click(cx, "cancel-style");
            }
        }
        click(cx, "style-theme-picker");
        cx.simulate_input("Solarized Dark");
        cx.run_until_parked();
        assert!(cx.debug_bounds("style-option-Ayu Dark").is_none());
        click(cx, "style-option-Solarized Dark");
        assert!(screen(cx).is_some_and(|tree| tree.contains("Solarized Light")));
        click(cx, "apply-style");
        let saved = Style::parse(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved.language, Language::Vi);
        assert_eq!(saved.theme, theme::Preference::Light);
        assert_eq!(saved.palette, appearance::Choice::SolarizedDark);
        assert_eq!(saved.size, 18);
        assert!(!temp.path().join("config.toml").exists());
        assert!(!temp.path().join("state.sqlite3").exists());
        cx.simulate_keystrokes("ctrl-j");
        assert!(screen(cx).is_some_and(|tree| tree.contains("Sao chép chẩn đoán")));
        cx.simulate_keystrokes("ctrl-j");
        assert!(screen(cx).is_some_and(|tree| tree.contains("Giao diện và trợ năng")));
        cx.simulate_keystrokes("ctrl-j");
        click(cx, "copy-diagnostics");
        let report = cx.update(|_, cx| {
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .unwrap()
        });
        assert!(report.contains("Studio") && !report.contains("state.sqlite3"));
        cx.simulate_keystrokes("escape");
        assert!(screen(cx).is_some_and(|tree| tree.contains("Giao diện và trợ năng")));
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn searched_font_previews_cancels_and_applies_without_changing_colors(cx: &mut TestAppContext) {
        use preferences::{FontCatalog, Style};

        const CHOSEN: &str = "Fixture Typographic Family";
        const UNCHOSEN: &str = "Private Unchosen Font Sentinel";
        cx.update(|cx| {
            FontCatalog::get_or_load(cx, |_| [CHOSEN, UNCHOSEN].map(str::to_owned).to_vec());
        });
        let temp = tempfile::tempdir().unwrap();
        let runtime = fixture_runtime(temp.path());
        let path = runtime.preferences_path();
        let (_, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.run_until_parked();
        cx.simulate_keystrokes("6");
        settings::select_page(cx, settings::Section::Appearance);
        let original = cx.update(|_, cx| (Style::current(cx), cx.theme().background));
        let select_font = |cx: &mut gpui::VisualTestContext| {
            click(cx, "style-font-picker");
            cx.simulate_input("Typographic Family");
            cx.run_until_parked();
            cx.simulate_keystrokes("down enter");
            cx.run_until_parked();
        };
        select_font(cx);
        let previewed = cx.update(|_, cx| {
            let style = Style::current(cx);
            assert_eq!(style.font.family(), CHOSEN);
            assert_eq!(cx.theme().font_family, CHOSEN);
            assert_eq!(cx.theme().background, original.1);
            style
        });
        assert!(!path.exists());

        click(cx, "cancel-style");
        assert_eq!(
            cx.update(|_, cx| (Style::current(cx), cx.theme().background)),
            original
        );
        assert!(!path.exists());

        select_font(cx);
        click(cx, "apply-style");
        let saved = std::fs::read_to_string(path).unwrap();
        assert!(!saved.contains(UNCHOSEN));
        assert_eq!(Style::parse(saved.as_bytes()), Some(previewed));
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn community_preview_and_reset_restore_the_actual_default_colors(cx: &mut TestAppContext) {
        use preferences::{Style, Typeface};
        let temp = tempfile::tempdir().unwrap();
        let runtime = fixture_runtime(temp.path());
        let path = runtime.preferences_path();
        let (_, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.run_until_parked();
        cx.simulate_keystrokes("6");
        settings::select_page(cx, settings::Section::Appearance);
        assert!(cx.debug_bounds("style-Accent-0").is_none());
        let color = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| (cx.theme().background, Style::current(cx)))
        };
        let default = color(cx);
        click(cx, "style-theme-picker");
        cx.simulate_input("Ayu Dark");
        cx.run_until_parked();
        click(cx, "style-option-Ayu Dark");
        let (kit_bg, preview) = color(cx);
        assert_ne!(kit_bg, default.0);
        assert_eq!(preview.palette, appearance::Choice::AyuDark);
        assert_eq!(preview.font, Typeface::System);
        click(cx, "cancel-style");
        assert_eq!(color(cx), default);
        assert!(!path.exists());

        click(cx, "style-theme-picker");
        cx.simulate_input("Catppuccin Mocha");
        cx.run_until_parked();
        click(cx, "style-option-Catppuccin Mocha");
        click(cx, "apply-style");
        let saved = Style::parse(&std::fs::read(&path).unwrap()).unwrap();
        let saved_appearance = color(cx);
        assert_eq!(saved_appearance.1, saved);
        assert_ne!(saved_appearance.0, default.0);
        click_reset_appearance_defaults(cx);
        assert_eq!(color(cx), default);
        click(cx, "cancel-style");
        assert_eq!(color(cx), saved_appearance);
        assert_eq!(Style::parse(&std::fs::read(&path).unwrap()), Some(saved));
    }

    #[cfg(debug_assertions)]
    fn click_reset_appearance_defaults(cx: &mut gpui::VisualTestContext) {
        let form = cx.debug_bounds("settings-form-viewport");
        assert!(form.is_some(), "render the Settings form");
        let form = form.unwrap_or_default();
        let reset_visible = |cx: &mut gpui::VisualTestContext| {
            cx.debug_bounds("reset-style")
                .is_some_and(|reset| form.contains(&reset.center()))
        };
        if !reset_visible(cx) {
            cx.simulate_event(gpui::ScrollEvent {
                position: form.center(),
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-1500.))),
                modifiers: gpui::Modifiers::default(),
                touch_phase: gpui::TouchPhase::Moved,
                source: gpui::ScrollSource::Pointer,
            });
            cx.run_until_parked();
            cx.update(|window, app| {
                window.draw(app).clear(app);
            });
        }
        assert!(reset_visible(cx), "Reset should be reachable in Settings");
        click(cx, "reset-style");
    }

    #[gpui::test]
    fn quit_flushes_the_last_apply_even_if_the_first_save_is_delayed(cx: &mut TestAppContext) {
        use preferences::{Language, Style};
        let temp = tempfile::tempdir().unwrap();
        let runtime = fixture_runtime(temp.path());
        let path = runtime.preferences_path();
        let (root, window) = cx.add_window_view(|win, cx| StudioRoot::new(runtime, false, win, cx));
        let mut latest = window.update(|_, cx| Style::current(cx));
        latest.language = Language::Vi;
        latest.size = 18;
        root.update(window, |studio, cx| {
            // Block the queue before the first save. Neither task can reach disk before quit.
            studio.style_write = Some(cx.spawn(async |_, _| std::future::pending().await));
            studio.save_style(Style::current(cx), cx);
            cx.set_global(latest.clone());
            studio.save_style(Style::current(cx), cx);
            cx.set_global(Style::default()); // A later uncommitted preview.
        });
        assert!(!path.exists());
        cx.quit();
        assert_eq!(Style::parse(&std::fs::read(path).unwrap()), Some(latest));
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn settings_search_and_discard_return_to_the_named_timer(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let runtime = fixture_runtime(temp.path());
        let (_, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        cx.simulate_keystrokes("6");
        settings::focus_search(cx);
        cx.simulate_input("dong bo");
        assert!(screen(cx).is_some_and(
            |tree| tree.contains("Daily sync times") && !tree.contains("Paste GP_AUTH_DATA")
        ));
        settings::select_page(cx, settings::Section::Schedule);
        click(cx, "timer-1");
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("12:3");
        let tree = screen(cx).unwrap();
        assert!(tree.contains("12:3") && tree.contains("Unsaved changes"));
        let timer = cx.update(|window, cx| window.focused(cx).unwrap());
        cx.simulate_keystrokes("alt-1");
        let tree = screen(cx).unwrap();
        assert!(tree.contains("Keep editing"));
        cx.simulate_keystrokes("escape");
        cx.update(|window, _| assert!(timer.is_focused(window)));
        cx.simulate_input("4");
        assert!(
            screen(cx)
                .is_some_and(|tree| tree.contains("12:34") && tree.contains("Daily sync times"))
        );
        assert!(!temp.path().join("config.toml").exists());
    }

    #[cfg(debug_assertions)]
    fn assert_discard_surface(
        cx: &mut gpui::VisualTestContext,
        id: &'static str,
        expected: fn(&Theme) -> gpui::Hsla,
    ) -> Option<()> {
        let center = cx.debug_bounds(id)?.center();
        cx.update(|window, app| {
            let center = center.scale(window.scale_factor());
            let surface = window
                .painted_quads()
                .into_iter()
                .filter(|quad| {
                    !quad.background.is_transparent()
                        && quad.bounds.contains(&center)
                        && quad.content_mask.bounds.contains(&center)
                })
                .max_by_key(|quad| quad.order)?;
            assert_eq!(
                surface.background.as_solid(),
                Some(expected(app.theme())),
                "{id} surface at {center:?}",
            );
            Some(())
        })
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn discard_hover_keeps_focused_surface(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let runtime = fixture_runtime(temp.path());
        let (_root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        cx.simulate_keystrokes("6");
        settings::select_page(cx, settings::Section::Schedule);
        click(cx, "timer-1");
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("12:34");
        assert!(!cx.simulate_close());
        cx.run_until_parked();

        let keep = cx.debug_bounds("keep-editing").unwrap().center();
        let discard = cx.debug_bounds("discard").unwrap().center();
        cx.simulate_mouse_move(keep, None, gpui::Modifiers::none());
        assert_discard_surface(cx, "keep-editing", |t| t.button_active)
            .expect("discard action painted");
        assert_discard_surface(cx, "discard", |t| t.button).expect("discard action painted");
        cx.simulate_keystrokes("tab");
        // GPUI may clear hover during keyboard traversal. A real mouse
        // move inside the now-unfocused action still shows its hover surface.
        cx.simulate_mouse_move(
            keep + gpui::point(px(1.), px(0.)),
            None,
            gpui::Modifiers::none(),
        );
        assert_discard_surface(cx, "keep-editing", |t| t.button_hover)
            .expect("discard action painted");
        assert_discard_surface(cx, "discard", |t| t.button_active).expect("discard action painted");
        cx.simulate_mouse_move(discard, None, gpui::Modifiers::none());
        assert_discard_surface(cx, "discard", |t| t.button_active).expect("discard action painted");
        assert_discard_surface(cx, "keep-editing", |t| t.button).expect("discard action painted");
        cx.simulate_keystrokes("shift-tab");
        cx.simulate_mouse_move(
            discard + gpui::point(px(1.), px(0.)),
            None,
            gpui::Modifiers::none(),
        );
        assert_discard_surface(cx, "discard", |t| t.button_hover).expect("discard action painted");
        assert_discard_surface(cx, "keep-editing", |t| t.button_active)
            .expect("discard action painted");
        cx.simulate_keystrokes("escape");
        assert!(!temp.path().join("config.toml").exists());
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn discard_dialog_is_centered_and_modal_for_close_and_navigation(cx: &mut TestAppContext) {
        use preferences::{Language, Style};
        let _locale = locale::lock_component_locale_for_test();
        for language in [Language::En, Language::Vi] {
            for (width, height) in [(960., 560.), (1440., 900.)] {
                cx.update(|app| {
                    let mut style = Style::current(app);
                    style.language = language;
                    app.set_global(style);
                });
                let temp = tempfile::tempdir().unwrap();
                let runtime = fixture_runtime(temp.path());
                let (root, cx) =
                    cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
                let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
                cx.simulate_resize(size(px(1440.), px(900.)));
                cx.simulate_accessibility_activation();
                cx.run_until_parked();
                cx.simulate_keystrokes("6");
                settings::select_page(cx, settings::Section::Schedule);
                click(cx, "timer-1");
                cx.simulate_keystrokes("ctrl-a");
                cx.simulate_input("12:34");
                assert!(studio.read_with(cx, StudioRoot::has_unsaved_form));
                let timer = cx.update(|window, cx| window.focused(cx).unwrap());
                cx.simulate_resize(size(px(width), px(height)));

                // Navigate from the real dirty field. A canceled review keeps its draft.
                cx.simulate_keystrokes("alt-1");
                assert!(studio.read_with(cx, |root, _| root.pending_route.is_some()));
                assert_discard_modal(cx, &studio, language, false)
                    .expect("verify dirty-navigation modal");
                cx.simulate_keystrokes("escape");
                cx.update(|window, _| assert!(timer.is_focused(window)));
                assert!(screen(cx).is_some_and(|tree| tree.contains("12:34")));

                // Use the real window-close guard too; only an explicit action may close.
                assert!(!cx.simulate_close());
                assert_discard_modal(cx, &studio, language, true)
                    .expect("verify dirty-close modal");
                assert!(!cx.simulate_close(), "repeated Close cannot discard");
                cx.simulate_keystrokes("escape");
                cx.update(|window, _| assert!(timer.is_focused(window)));
                assert!(studio.read_with(cx, StudioRoot::has_unsaved_form));

                // A second actual navigation can discard, not save. Verify the destination.
                cx.simulate_keystrokes("alt-1");
                assert_discard_modal(cx, &studio, language, false)
                    .expect("verify dirty-navigation modal");
                cx.simulate_keystrokes("tab");
                assert!(press_key(cx, "space").is_some());
                cx.run_until_parked();
                assert!(studio.read_with(cx, |root, app| {
                    root.page == Workspace::Dashboard
                        && root.pending_route.is_none()
                        && !root.settings.as_ref().unwrap().read(app).is_dirty()
                }));
                assert!(!temp.path().join("config.toml").exists());

                // Return to dirty Settings and explicitly confirm Close.
                cx.simulate_resize(size(px(1440.), px(900.)));
                cx.simulate_keystrokes("6");
                settings::select_page(cx, settings::Section::Schedule);
                click(cx, "timer-1");
                cx.simulate_keystrokes("ctrl-a");
                cx.simulate_input("12:34");
                cx.simulate_resize(size(px(width), px(height)));
                assert!(!cx.simulate_close());
                assert_discard_modal(cx, &studio, language, true)
                    .expect("verify dirty-close modal");
                let window = cx.update(|window, _| window.window_handle());
                if language == Language::En {
                    cx.simulate_keystrokes("tab");
                    assert!(press_key(cx, "enter").is_some());
                } else {
                    click(cx, "discard");
                }
                assert!(!cx.windows().contains(&window));
                assert!(!temp.path().join("config.toml").exists());
            }
        }
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn stale_discard_callbacks_cannot_resolve_a_new_review(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let runtime = fixture_runtime(temp.path());
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.run_until_parked();
        cx.simulate_keystrokes("6");
        settings::select_page(cx, settings::Section::Schedule);
        click(cx, "timer-1");
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("12:34");
        assert!(studio.read_with(cx, StudioRoot::has_unsaved_form));

        cx.simulate_keystrokes("alt-1");
        let old = studio.read_with(cx, |root, _| root.discard_dialog.unwrap());
        // Rotate from a navigation review to native Close before rendering
        // another frame. These are the exact IDs a queued callback retains.
        cx.update(|window, app| {
            studio.update(app, |root, cx| {
                assert!(root.pending_route.is_some());
                root.resolve_discard(old, false, window, cx);
                assert!(!root.request_window_close(window, cx));
                let current = root.discard_dialog.unwrap();
                assert_ne!(current, old);
                for discard in [true, false] {
                    root.resolve_discard(old, discard, window, cx);
                    assert_eq!(root.discard_dialog, Some(current));
                    assert!(root.close_review.is_some());
                    assert!(root.pending_route.is_none());
                    assert!(root.has_unsaved_form(cx));
                }
            });
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        assert!(studio.read_with(cx, |root, app| {
            root.discard_dialog.is_none()
                && root.close_review.is_none()
                && root.page == Workspace::Settings
                && root.has_unsaved_form(app)
        }));
        assert!(!temp.path().join("config.toml").exists());
    }

    #[cfg(debug_assertions)]
    fn assert_retired_toast_stack_focus(
        cx: &mut gpui::VisualTestContext,
        studio: &Entity<StudioRoot>,
        notices: &Entity<Notices>,
        receipt: &str,
    ) -> Option<()> {
        use notices::NoticeSource;

        // Kit exposes a focusable outer anchor stack as well as the two
        // receipt controls. Its focus handle is retired when the stack exits.
        let (message, dismiss) = notices.read_with(cx, |notices, _| {
            Some((
                notices.test_message_focus(NoticeSource::Schedule)?,
                notices.test_dismiss_focus(NoticeSource::Schedule)?,
            ))
        })?;
        let workspace = studio.read_with(cx, |root, _| root.focus.clone());
        let stack = (0..100).find_map(|_| {
            let focused = cx.update(|window, app| {
                window.focused(app).filter(|focus| {
                    focus != &message
                        && focus != &dismiss
                        && focus.contains(&message, window)
                        && focus.contains(&dismiss, window)
                })
            });
            if focused.is_none() {
                cx.simulate_keystrokes("tab");
                cx.run_until_parked();
            }
            focused
        });
        assert!(stack.is_some(), "Tab reaches the native receipt stack");
        let stack = stack?;
        assert!(cx.update(|window, _| {
            stack.is_focused(window)
                && stack.is_rendered(window)
                && !workspace.contains(&stack, window)
        }));
        assert!(!cx.simulate_close(), "dirty Close requires review");
        assert!(screen(cx).is_some_and(|tree| !tree.contains(receipt)));
        for _ in 0..3 {
            cx.background_executor
                .advance_clock(std::time::Duration::from_millis(400));
            cx.update(Window::simulate_next_frame);
            screen(cx)?;
        }
        assert!(cx.update(|window, _| !stack.is_rendered(window)));
        assert!(press_key(cx, "escape").is_some());
        assert!(screen(cx).is_some_and(|tree| tree.contains(receipt)));
        assert!(
            cx.update(|window, _| {
                workspace.is_rendered(window) && workspace.is_focused(window)
            }),
            "a retired outer stack must restore live Studio focus"
        );
        assert!(studio.read_with(cx, StudioRoot::has_unsaved_form));
        Some(())
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn dirty_close_restores_the_reprojected_notice_control_or_workspace(cx: &mut TestAppContext) {
        use notices::{NoticeLevel, NoticeSource};

        const RECEIPT: &str = "Synthetic schedule receipt";

        let temp = tempfile::tempdir().unwrap();
        let runtime = fixture_runtime(temp.path());
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.simulate_accessibility_activation();
        cx.update(|window, app| {
            let mut style = preferences::Style::current(app);
            style.reduce_motion = true;
            theme::update(app, style, window.appearance());
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("6");
        settings::select_page(cx, settings::Section::Schedule);
        click(cx, "timer-1");
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("12:34");
        assert!(studio.read_with(cx, StudioRoot::has_unsaved_form));
        let (settings, notices) = studio.read_with(cx, |root, _| {
            (root.settings.clone().unwrap(), root.notices.clone())
        });
        settings.update(cx, |_, cx| {
            cx.emit(NoticeEvent::Show(
                NoticeSource::Schedule,
                NoticeLevel::Success,
                RECEIPT.into(),
            ));
        });
        cx.run_until_parked();

        assert_retired_toast_stack_focus(cx, &studio, &notices, RECEIPT)
            .expect("verify focus after the exact native toast stack retires");

        for (dismiss, key, clear) in [
            (false, "escape", false),
            (true, "enter", false),
            (true, "escape", true),
        ] {
            let mounted_focus = |cx: &mut gpui::VisualTestContext| {
                notices.read_with(cx, |notices, _| {
                    if dismiss {
                        notices.test_dismiss_focus(NoticeSource::Schedule)
                    } else {
                        notices.test_message_focus(NoticeSource::Schedule)
                    }
                })
            };
            let previous = mounted_focus(cx).expect("receipt control is mounted");
            for _ in 0..100 {
                if cx.update(|window, _| previous.is_focused(window)) {
                    break;
                }
                cx.simulate_keystrokes("tab");
                cx.run_until_parked();
            }
            assert!(cx.update(|window, _| previous.is_focused(window)));
            assert!(!cx.simulate_close(), "dirty Close requires review");
            assert!(screen(cx).is_some_and(|tree| !tree.contains(RECEIPT)));
            if clear {
                settings.update(cx, |_, cx| {
                    cx.emit(NoticeEvent::Clear(NoticeSource::Schedule));
                });
            }
            assert!(press_key(cx, key).is_some());
            cx.run_until_parked();
            assert!(studio.read_with(cx, |root, app| {
                root.close_review.is_none()
                    && root.page == Workspace::Settings
                    && root.has_unsaved_form(app)
            }));
            let restored = if clear {
                assert!(mounted_focus(cx).is_none());
                studio.read_with(cx, |root, _| root.focus.clone())
            } else {
                mounted_focus(cx).expect("receipt is reprojected")
            };
            assert_ne!(
                previous, restored,
                "a new projection owns a new focus handle"
            );
            assert!(
                cx.update(|window, _| {
                    restored.is_rendered(window) && restored.is_focused(window)
                }),
                "Keep editing must restore a live control, not the retired receipt handle"
            );
            assert!(!temp.path().join("config.toml").exists());
        }
    }

    fn press_key(cx: &mut gpui::VisualTestContext, key: &'static str) -> Option<()> {
        let keystroke = gpui::Keystroke::parse(key).ok()?;
        cx.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
        Some(())
    }

    #[cfg(debug_assertions)]
    fn assert_discard_modal(
        cx: &mut gpui::VisualTestContext,
        studio: &Entity<StudioRoot>,
        language: preferences::Language,
        closing: bool,
    ) -> Option<()> {
        let keep = language.translate("Keep editing");
        let discard = language.translate(if closing {
            "Discard changes and close"
        } else {
            "Discard changes"
        });
        let frame = assert_discard_layout(cx, language, keep, discard)?;

        let assert_pending = |cx: &mut gpui::VisualTestContext| {
            studio.update(cx, |studio, app| {
                assert_eq!(studio.page, Workspace::Settings);
                assert_eq!(studio.close_review.is_some(), closing);
                assert_eq!(
                    studio.pending_route,
                    (!closing).then_some(StudioRoute::Workspace(Workspace::Dashboard))
                );
                assert!(studio.has_unsaved_form(app));
                assert!(studio.launcher.is_none() && !studio.activity_open);
            });
        };
        let assert_focus = |cx: &mut gpui::VisualTestContext, expected: &str| -> Option<()> {
            let tree = screen(cx)?;
            let tree = serde_json::from_str::<serde_json::Value>(&tree).ok()?;
            let id = tree["gpui_focus"].as_str()?;
            assert_eq!(tree["nodes"][id]["aria"]["role"].as_str(), Some("Button"));
            assert_eq!(tree["nodes"][id]["aria"]["label"].as_str(), Some(expected));
            Some(())
        };
        assert_focus(cx, keep)?;
        for (keys, label) in [
            ("tab", discard),
            ("tab", keep),
            ("shift-tab", discard),
            ("shift-tab", keep),
        ] {
            cx.simulate_keystrokes(keys);
            assert_focus(cx, label)?;
        }

        // A held-only key press must not become a synthetic click on key release.
        cx.simulate_keystrokes("tab");
        for (key, is_held) in [("enter", true), ("space", true), ("ctrl-enter", false)] {
            let keystroke = gpui::Keystroke::parse(key).ok()?;
            cx.simulate_event(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held,
                prefer_character_input: false,
            });
            cx.simulate_event(gpui::KeyUpEvent { keystroke });
            assert_pending(cx);
            assert_focus(cx, discard)?;
        }
        cx.simulate_keystrokes("shift-tab");
        assert_focus(cx, keep)?;

        // Click on the dimmed shell, not the card. No background command or discard.
        cx.simulate_click(
            frame.origin + gpui::point(px(12.), px(12.)),
            gpui::Modifiers::none(),
        );
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "alt-2 cmd-k ctrl-j cmd-r cmd-s"
        } else {
            "alt-2 ctrl-k ctrl-j ctrl-r ctrl-s"
        });
        assert!(screen(cx).is_some_and(|tree| tree.contains(keep) && tree.contains(discard)));
        assert_pending(cx);
        assert_focus(cx, keep)?;
        Some(())
    }

    #[cfg(debug_assertions)]
    fn assert_discard_layout(
        cx: &mut gpui::VisualTestContext,
        language: preferences::Language,
        keep: &str,
        discard: &str,
    ) -> Option<gpui::Bounds<Pixels>> {
        let tree = screen(cx)?;
        let frame = cx.debug_bounds("studio-frame")?;
        let card = cx.debug_bounds("dialog-0")?;
        let content = cx.debug_bounds("discard-confirmation-content")?;
        let delta = card.center() - frame.center();
        assert!(
            f32::from(delta.x).abs() <= 1. && f32::from(delta.y).abs() <= 1.,
            "native dialog surface is not centered: {card:?} in {frame:?}"
        );
        assert!(cx.debug_bounds("dialog-layer").is_some());
        assert_eq!(cx.debug_bounds("studio-overlay-context"), Some(frame));
        assert!(frame.contains(&card.origin) && frame.contains(&card.bottom_right()));
        assert!(card.contains(&content.origin) && card.contains(&content.bottom_right()));
        let expected_title_offset = cx.update(|window, _| window.rem_size() * 0.875);
        assert!((content.size.width - px(506.)).abs() <= px(1.));
        assert!((content.center().x - card.center().x).abs() <= px(2.));
        assert!((content.center().y - card.center().y - expected_title_offset).abs() <= px(2.));
        for id in ["keep-editing", "discard"] {
            let button = cx.debug_bounds(id)?;
            // GPUI's measured footprint includes the focus ring, which can
            // extend outside the inner group but must stay in the actual card.
            assert!(card.contains(&button.origin) && card.contains(&button.bottom_right()));
        }
        assert!(tree.contains(language.translate("Discard unsaved changes?")));
        assert!(tree.contains(language.translate("Settings")));
        assert!(
            !tree.contains("12:34"),
            "editable field is not mounted beneath the modal"
        );
        assert!(cx.debug_bounds("studio-toolbar").is_none());
        let tree = serde_json::from_str::<serde_json::Value>(&tree).ok()?;
        let nodes = tree["nodes"].as_object()?;
        assert!(nodes.values().any(|node| {
            node["aria"]["role"] == "Dialog"
                && node["aria"]["label"] == language.translate("Discard unsaved changes?")
        }));
        assert!(nodes.values().any(|node| {
            node["aria"]["role"] == "Group"
                && node["aria"]["label"]
                    == language.translate("Your edits in this work area have not been saved.")
        }));
        let mut actions = nodes
            .values()
            .map(|node| &node["aria"])
            .filter(|aria| {
                aria["on_action"].as_array().is_some_and(|items| {
                    items.iter().any(|action| action.as_str() == Some("Click"))
                })
            })
            .map(|aria| {
                assert_eq!(aria["role"].as_str(), Some("Button"));
                aria["label"].as_str()
            })
            .collect::<Option<Vec<_>>>()?;
        actions.sort_unstable();
        let mut expected = [keep, discard];
        expected.sort_unstable();
        assert_eq!(actions, expected, "only the dialog actions are clickable");

        Some(frame)
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn window_close_defaults_to_keep_editing_and_discards_only_after_confirmation(
        cx: &mut TestAppContext,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let runtime = fixture_runtime(temp.path());
        cx.update(|cx| {
            let mut style = preferences::Style::current(cx);
            style.language = preferences::Language::En;
            cx.set_global(style);
        });
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
        assert!(cx.simulate_close(), "a clean window permits closing");

        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        cx.simulate_keystrokes("6");
        settings::select_page(cx, settings::Section::Schedule);
        click(cx, "timer-1");
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("12:34");
        assert!(studio.read_with(cx, StudioRoot::has_unsaved_form));
        let timer = cx.update(|window, cx| window.focused(cx).unwrap());

        // Simulate the successful hide-to-tray branch without a native tray.
        cx.update(|window, cx| StudioRoot::install_close_guard(&studio, window, cx, |_| true));
        assert!(!cx.simulate_close());
        assert!(studio.read_with(cx, |root, cx| {
            root.has_unsaved_form(cx) && root.close_review.is_none()
        }));
        cx.update(|window, cx| StudioRoot::install_close_guard(&studio, window, cx, |_| false));

        assert!(!cx.simulate_close());
        assert!(
            !cx.simulate_close(),
            "a repeated Close cannot confirm discard"
        );
        assert!(screen(cx).is_some_and(|tree| tree.contains("Discard changes and close")));
        cx.update(|window, cx| {
            let root = studio.read(cx);
            assert!(root.close_review.is_some());
            assert!(root.discard_keep_focus.is_focused(window));
        });
        assert!(press_key(cx, "enter").is_some());
        cx.update(|window, cx| {
            let root = studio.read(cx);
            assert!(root.close_review.is_none() && root.has_unsaved_form(cx));
            assert!(timer.is_focused(window));
        });
        assert!(screen(cx).is_some_and(|tree| tree.contains("12:34")));

        let window = cx.update(|window, _| window.window_handle());
        assert!(!cx.simulate_close());
        cx.run_until_parked();
        cx.simulate_keystrokes("tab");
        let held = gpui::Keystroke::parse("space").unwrap();
        cx.simulate_event(KeyDownEvent {
            keystroke: held.clone(),
            is_held: true,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke: held });
        assert!(
            cx.windows().contains(&window),
            "releasing a held-only key must not confirm discard"
        );
        assert!(studio.read_with(cx, |root, cx| {
            root.close_review.is_some() && root.has_unsaved_form(cx)
        }));
        assert!(press_key(cx, "enter").is_some());
        assert!(!cx.windows().contains(&window), "explicit discard closes");
        assert!(!temp.path().join("config.toml").exists());
    }

    #[cfg(all(windows, debug_assertions))]
    #[gpui::test]
    fn simulated_native_credential_answer_clears_only_the_chosen_service_once(
        cx: &mut TestAppContext,
    ) {
        use std::sync::Mutex;
        use w2g_core::{
            credentials::{CredentialError, CredentialKey},
            lock_mutex,
        };

        #[derive(Debug, PartialEq, Eq)]
        enum Mutation {
            Set(CredentialKey),
            Delete(CredentialKey),
        }

        #[derive(Debug, Default)]
        struct RecordingStore {
            entries: MemoryCredentialStore,
            mutations: Mutex<Vec<Mutation>>,
        }

        impl CredentialStore for RecordingStore {
            fn get(&self, key: CredentialKey) -> Result<Option<String>, CredentialError> {
                self.entries.get(key)
            }

            fn set(&self, key: CredentialKey, value: &str) -> Result<(), CredentialError> {
                lock_mutex(&self.mutations).push(Mutation::Set(key));
                self.entries.set(key, value)
            }

            fn delete(&self, key: CredentialKey) -> Result<(), CredentialError> {
                lock_mutex(&self.mutations).push(Mutation::Delete(key));
                self.entries.delete(key)
            }

            fn backend_label(&self) -> &'static str {
                self.entries.backend_label()
            }
        }

        let temp = tempfile::tempdir().unwrap();
        let store = Arc::new(RecordingStore::default());
        store
            .entries
            .set(CredentialKey::WeiboCookie, "SUB=fixture")
            .unwrap();
        store
            .entries
            .set(CredentialKey::GpAuthData, "fixture")
            .unwrap();
        let injected_store = Arc::clone(&store);
        let runtime = fixture_with_store(temp.path(), injected_store);
        let (_, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.run_until_parked();
        cx.simulate_keystrokes("6");
        // TestPlatform can answer the native prompt but cannot deliver its
        // keyboard events. This checks the app's answer handling, not Windows keys.
        let clear_weibo = [Mutation::Delete(CredentialKey::WeiboCookie)];
        for (answer, remaining_weibo, expected_mutations) in [
            ("Cancel", Some("SUB=fixture"), &[][..]),
            ("Clear credential", None, &clear_weibo[..]),
        ] {
            click(cx, "clear-credential-0");
            assert_eq!(
                cx.pending_prompt().unwrap().0,
                "Clear the saved Weibo credential on this computer?"
            );
            assert_eq!(lock_mutex(&store.mutations).len(), 0);
            cx.simulate_prompt_answer(answer);
            cx.run_until_parked();
            assert_eq!(
                lock_mutex(&store.mutations).as_slice(),
                expected_mutations,
                "{answer}"
            );
            assert_eq!(
                store.get(CredentialKey::WeiboCookie).unwrap().as_deref(),
                remaining_weibo
            );
            assert_eq!(
                store.get(CredentialKey::GpAuthData).unwrap().as_deref(),
                Some("fixture")
            );
        }
    }

    #[gpui::test]
    fn secret_input_blocks_copy_cut_accessibility_and_native_text_services(
        cx: &mut TestAppContext,
    ) {
        use gpui::{ClipboardItem, EntityInputHandler as _, Focusable as _};

        struct Harness {
            state: Entity<InputState>,
        }

        impl Render for Harness {
            fn render(
                &mut self,
                window: &mut Window,
                cx: &mut Context<'_, Self>,
            ) -> impl IntoElement {
                div().w(px(420.)).child(secret_input(
                    &self.state,
                    "Google Photos",
                    "Paste GP_AUTH_DATA",
                    false,
                    window,
                    cx,
                ))
            }
        }

        cx.update(StudioRoot::init_kit);
        let (view, cx) = cx.add_window_view(|window, cx| {
            let state = cx.new(|cx| InputState::new(window, cx).masked(true));
            Harness { state }
        });
        cx.simulate_accessibility_activation();
        cx.update(|window, app| {
            app.write_to_clipboard(ClipboardItem::new_string("kept".to_owned()));
            view.read(app)
                .state
                .read(app)
                .focus_handle(app)
                .focus(window, app);
        });
        let secret = "Ả活🎞secret-token";
        let utf16_len = secret.encode_utf16().count();
        let expected_mask = "•".repeat(utf16_len);
        cx.simulate_input(secret);
        let (copy, cut, select_all) = if cfg!(target_os = "macos") {
            ("cmd-c", "cmd-x", "cmd-a")
        } else {
            ("ctrl-c", "ctrl-x", "ctrl-a")
        };
        for attempt_unmask in [false, true] {
            if attempt_unmask {
                // Even if a caller accidentally unmasks the state, rendering
                // secret_input must restore masked(true) unconditionally.
                view.update_in(cx, |harness, window, cx| {
                    harness
                        .state
                        .update(cx, |input, cx| input.set_masked(false, window, cx));
                    cx.notify();
                });
            }
            cx.run_until_parked();
            cx.simulate_keystrokes(select_all);
            cx.simulate_keystrokes(copy);
            cx.simulate_keystrokes(cut);
            cx.update(|window, app| {
                let state = view.read(app).state.clone();
                assert!(
                    state.read(app).presentation().is_masked(),
                    "attempt_unmask={attempt_unmask}: underlying InputState must stay masked"
                );
                let mut adjusted = None;
                let visible = state.update(app, |input, cx| {
                    input.text_for_range(0..utf16_len, &mut adjusted, window, cx)
                });
                assert_eq!(
                    visible.as_deref(),
                    Some(expected_mask.as_str()),
                    "attempt_unmask={attempt_unmask}: native text services must always receive bullets"
                );
                assert_eq!(adjusted, Some(0..utf16_len));
                assert_eq!(
                    app.read_from_clipboard()
                        .and_then(|item| item.text())
                        .as_deref(),
                    Some("kept"),
                    "attempt_unmask={attempt_unmask}: clipboard must not receive secret text"
                );
                assert_eq!(
                    state.read(app).value(),
                    secret,
                    "attempt_unmask={attempt_unmask}: Cut must not remove secret text"
                );
                window.refresh();
                window.draw(app).clear(app);
                let tree = window
                    .debug_a11y_tree_json()
                    .expect("accessibility tree for secret input");
                assert!(
                    !tree.contains("secret-token") && !tree.contains("Ả活🎞"),
                    "attempt_unmask={attempt_unmask}: accessibility tree must not expose secret value"
                );
            });
        }
    }

    fn fixture_runtime(home: &std::path::Path) -> DesktopRuntime {
        fixture_with_store(home, Arc::new(MemoryCredentialStore::default()))
    }

    fn fixture_with_store(
        home: &std::path::Path,
        store: Arc<dyn CredentialStore>,
    ) -> DesktopRuntime {
        DesktopRuntime::with_credential_store(
            home.to_path_buf(),
            home.join("config.toml"),
            home.join("state.sqlite3"),
            store,
            Arc::new(|| {}),
            Arc::new(|| {}),
        )
    }
}

#[cfg(all(windows, test, feature = "gpui-ui-test", debug_assertions))]
#[gpui::test]
fn tray_wakes_on_an_idle_language_change_and_revert(cx: &mut gpui::TestAppContext) {
    use std::cell::Cell;

    let wake_count = Rc::new(Cell::new(0));
    let _subscription = cx.update(|cx| {
        let mut style = preferences::Style::current(cx);
        style.language = TrayLanguage::En;
        cx.set_global(style);
        let wakes = Rc::clone(&wake_count);
        observe_tray_language(cx, move || wakes.set(wakes.get() + 1))
    });
    for (language, expected) in [
        (TrayLanguage::En, 0),
        (TrayLanguage::Vi, 1),
        (TrayLanguage::Vi, 1),
        (TrayLanguage::En, 2),
    ] {
        cx.update(|cx| {
            let mut style = preferences::Style::current(cx);
            style.language = language;
            cx.set_global(style);
        });
        cx.run_until_parked();
        assert_eq!(wake_count.get(), expected);
    }
}
