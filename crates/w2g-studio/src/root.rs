//! GPUI workspaces and typed cross-workspace navigation for Studio.

use std::cell::{Cell, OnceCell};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyView, App, Context, Entity, EventEmitter, FocusHandle, KeyBinding, Pixels, Render, Role,
    Subscription, Window, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme, Icon, IconName, Root, Selectable as _, Sizable as _, WindowExt,
    button::{Button, ButtonVariants},
    dialog::{Cancel, DialogEntrance, DialogId},
    h_flex,
    kbd::Kbd,
    sidebar::{Sidebar, SidebarMenu, SidebarMenuItem},
    tab::{Tab, TabBar},
    toolbar::{Toolbar, ToolbarGroup},
    v_flex,
};
use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio_albums::AlbumsPane;
use w2g_studio_core::{
    assets::W2G_LOGO_PNG,
    input::{COMPACT_RAIL_BREAKPOINT, STUDIO_RAIL_WIDTH, content_viewport},
    locale::tr,
    notices::{NoticeEvent, NoticeFocus, Notices},
    preferences,
    route::{
        ALBUM_TABS, AlbumsTab, DashboardTab, FocusNext, FocusPrev, HistoryTab, IssuesTab,
        PhotosTab, RefreshStudio, SaveWorkspace, SettingsSection, SettingsTab, StudioRoute,
        ToggleActivity, ToggleLauncher, Workspace,
    },
    sync_plan,
    theme::{self, paint_scope},
};
use w2g_studio_monitor::{
    album_status::AlbumStatusPane,
    dashboard::{self, DashboardPane},
    history::HistoryPane,
    issues::IssuesPane,
};
use w2g_studio_photos::{PhotoDialogChanged, PhotosPane};
use w2g_studio_settings::SettingsPane;

use crate::launcher::{Launcher, LauncherAction};
use crate::shell::window::SizeObservation;

#[cfg(windows)]
pub(crate) use w2g_studio_core::locale::Language as TrayLanguage;

#[cfg(windows)]
pub(crate) fn tray_language(cx: &App) -> TrayLanguage {
    cx.try_global::<preferences::Style>()
        .map_or(TrayLanguage::System, |style| style.language)
        .resolved()
}

// Preference previews, Apply and Cancel can all change the language while every job is idle.
#[cfg(windows)]
pub(crate) fn observe_tray_language(cx: &mut App, notify: impl Fn() + 'static) -> Subscription {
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
    pub(crate) runtime: DesktopRuntime,
    pub(crate) focus: FocusHandle,
    logo: Option<(u32, Arc<gpui::RenderImage>)>,
    pub(crate) page: Workspace,
    pub(crate) pending_route: Option<StudioRoute>,
    pub(crate) close_review: Option<CloseReview>,
    pub(crate) discard_dialog: Option<DialogId>,
    pub(crate) discard_keep_focus: FocusHandle,
    pub(crate) discard_action_focus: FocusHandle,
    window_size_observation: Option<Rc<SizeObservation>>,
    pub(crate) dashboard: Entity<DashboardPane>,
    pub(crate) notices: Entity<Notices>,
    pub(crate) status: Option<Entity<AlbumStatusPane>>,
    pub(crate) albums: Option<Entity<AlbumsPane>>,
    pub(crate) issues: Option<Entity<IssuesPane>>,
    pub(crate) history: Option<Entity<HistoryPane>>,
    pub(crate) photos: Option<Entity<PhotosPane>>,
    pub(crate) settings: Option<Entity<SettingsPane>>,
    subscriptions: Vec<Subscription>,
    pub(crate) launcher: Option<(Entity<Launcher>, Subscription)>,
    pub(crate) launcher_dialog: Option<DialogId>,
    pub(crate) launcher_button_focus: FocusHandle,
    pub(crate) activity_open: bool,
    pub(crate) activity_button_focus: FocusHandle,
    pub(crate) copied_activity: bool,
    pub(crate) activity_panel_focus: FocusHandle,
    pub(crate) activity_copy_focus: FocusHandle,
    pub(crate) activity_notice_focus: FocusHandle,
    pub(crate) return_focus: Option<ReturnFocus>,
    pub(crate) hydration_started: bool,
    pub(crate) color_scheme: theme::Preference,
    preferences: Arc<preferences::PreferenceWrites>,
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

    pub(crate) fn change_style(
        &mut self,
        style: preferences::Style,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.color_scheme = style.color_scheme;
        theme::update(cx, style, window.appearance());
        cx.refresh_windows();
    }

    pub(crate) fn save_style(&mut self, saved: preferences::Style, cx: &mut Context<'_, Self>) {
        let writes = Arc::clone(&self.preferences);
        writes.stage(saved);
        let previous = self.style_write.take();
        self.style_write = Some(cx.spawn(async move |root, cx| {
            if let Some(task) = previous {
                task.await;
            }
            let result = cx.background_spawn(async move { writes.flush() }).await;
            let _ = root.update(cx, |root, cx| {
                root.style_failed = result.is_err();
                cx.notify();
            });
        }));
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

    pub(crate) fn request_window_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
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
        self.close_review = Some(CloseReview {
            previous_focus: if closing_overlay {
                overlay_caller
            } else {
                self.capture_return_focus(window, cx)
            },
        });
        self.open_discard(window, cx);
        cx.notify();
        false
    }

    pub(crate) fn observe_window_size(&mut self, observed: Rc<SizeObservation>) {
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

    pub(crate) fn toggle_launcher(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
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
                LauncherAction::InspectSyncPlan => {
                    let owner = cx.weak_entity();
                    if sync_plan::open(
                        root.runtime.clone(),
                        None,
                        move |cx| {
                            let _ = owner.update(cx, |root, cx| {
                                root.invalidate_workspace_actions(cx);
                            });
                        },
                        window,
                        cx,
                    ) {
                        root.invalidate_workspace_actions(cx);
                    }
                }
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
                .overlay_closable(true)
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
        style.color_scheme = style.color_scheme.next();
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

    pub(crate) fn close_launcher(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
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

    pub(crate) fn invalidate_workspace_actions(&self, cx: &mut Context<'_, Self>) {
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
            Workspace::Settings => refresh(self.settings.as_ref(), cx, |_, cx| cx.notify()),
            _ => {}
        }
    }

    pub(crate) fn project_notices(&self, window: &mut Window, cx: &mut App) {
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

    pub(crate) fn capture_return_focus(&self, window: &Window, cx: &App) -> Option<ReturnFocus> {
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
                let draft_target = window
                    .context_stack()
                    .iter()
                    .any(|context| context.contains("Input"));
                Some(ReturnFocus::Element {
                    focus,
                    draft_target,
                })
            })
    }

    pub(crate) fn restore_return_focus(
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

    pub(crate) fn has_unsaved_form(&self, cx: &App) -> bool {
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

    pub(crate) fn navigate(
        &mut self,
        route: StudioRoute,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let previous = self.capture_return_focus(window, cx);
        self.navigate_from(route, previous, window, cx);
    }

    pub(crate) fn navigate_from(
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
            // Kit tabs are rebuilt after the dialog. Draft inputs retain their focus handles.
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

    pub(crate) fn open_discard(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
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

    pub(crate) fn resolve_discard(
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
                        |root, _, _: &PhotoDialogChanged, window, cx| {
                            root.project_notices(window, cx);
                            cx.notify();
                        },
                    ));
                    pane
                });
                pane.update(cx, |pane, cx| {
                    match route {
                        StudioRoute::PhotosAlbum(album) => pane.show_album(album, window, cx),
                        StudioRoute::PhotosStatus(status) => pane.show_status(status, window, cx),
                        StudioRoute::OpenPhoto { uid, pid } => {
                            pane.open_photo(uid, pid, window, cx);
                        }
                        _ => pane.refresh(window, cx),
                    }
                    pane.enter_workspace(cx);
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

    fn scaled_logo(&mut self, window: &mut Window, cx: &mut App) -> Arc<gpui::RenderImage> {
        let target_px = logo_target_px(window.rem_size(), window.scale_factor());
        if let Some((cached_px, image)) = &self.logo
            && *cached_px == target_px
        {
            return Arc::clone(image);
        }
        let image = render_scaled_logo(target_px);
        if let Some((_, previous)) = self.logo.replace((target_px, Arc::clone(&image))) {
            cx.drop_image(previous, Some(window));
        }
        image
    }

    fn rail_brand(logo: Arc<gpui::RenderImage>, compact: bool, cx: &App) -> gpui::Div {
        h_flex()
            .gap_2()
            .py_2()
            .child(gpui::img(logo).size_8())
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

    fn render_rail(
        &self,
        logo: Arc<gpui::RenderImage>,
        compact: bool,
        cx: &Context<'_, Self>,
    ) -> Sidebar<SidebarMenu> {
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
        let open_accounts = cx.listener(|root, _, window, cx| {
            root.navigate(
                StudioRoute::Settings(SettingsSection::Connections),
                window,
                cx,
            );
        });
        Sidebar::new("studio-navigation")
            // Snap to the same width the gallery uses, without Kit's animated pixel wrapper.
            .when_else(
                compact,
                |rail| rail.w_auto().collapsed(true),
                |rail| rail.w(px(STUDIO_RAIL_WIDTH)).collapsible(false),
            )
            .header(Self::rail_brand(logo, compact, cx))
            .child(SidebarMenu::new().children(menu))
            .footer(
                self.dashboard
                    .read(cx)
                    .connections(compact, open_accounts, cx),
            )
    }

    fn render_toolbar(&self, compact: bool, cx: &Context<'_, Self>) -> gpui::Div {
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
        let appearance = match self.color_scheme {
            theme::Preference::Light => IconName::Sun,
            theme::Preference::Dark => IconName::Moon,
            theme::Preference::System => IconName::Palette,
        };
        let divider = |cx: &Context<'_, Self>| {
            div()
                .w(px(1.))
                .h_5()
                .mx_0p5()
                .flex_none()
                .bg(cx.theme().border)
        };
        let active_job_running = self
            .dashboard
            .read(cx)
            .app
            .as_ref()
            .is_some_and(|app| app.active_job.is_some() || app.maintenance_job.is_some());
        let heading_area = h_flex()
            .gap_3()
            .child(
                div()
                    .id("workspace-heading")
                    .debug_selector(|| "workspace-heading".into())
                    .role(Role::Heading)
                    .text_2xl()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(tr(self.page.tab().label())),
            )
            .when(self.page.tab() == Workspace::Albums, |row| {
                row.child(self.render_album_navigation(cx))
            });
        div()
            .debug_selector(|| "studio-toolbar".into())
            .flex_none()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Toolbar::new("studio-action-bar")
                    .px_5()
                    .py_3()
                    .flex_none()
                    .flex_wrap()
                    .justify_between()
                    .gap_2()
                    .content(heading_area)
                    .child(
                        ToolbarGroup::new("studio-workspace-actions")
                            .min_w_0()
                            .flex_wrap()
                            .gap_1p5()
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
                                    .accessibility_label(self.color_scheme.label())
                                    .tooltip(self.color_scheme.label())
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
                            .content(divider(cx))
                            .child(self.render_activity_button(
                                library_locked,
                                active_job_running,
                                cx,
                            ))
                            .content(DashboardPane::controls(&self.dashboard, cx)),
                    ),
            )
    }

    fn render_activity_button(
        &self,
        library_locked: bool,
        active_job_running: bool,
        cx: &Context<'_, Self>,
    ) -> Button {
        Button::new("open-activity")
            .track_focus(&self.activity_button_focus)
            .outline()
            .icon(if library_locked {
                IconName::TriangleAlert
            } else {
                IconName::Calendar
            })
            .label(tr("Activity"))
            .when(active_job_running, |button| {
                button.child(div().ml_1().size_2().rounded_full().bg(cx.theme().primary))
            })
            .tooltip(if library_locked {
                tr(dashboard::EXTERNAL_LIBRARY_LOCK_REASON)
            } else {
                tr("Activity (Ctrl+J)")
            })
            .debug_selector(|| "open-activity".into())
            .on_click(cx.listener(|root, _, window, cx| {
                root.toggle_activity(window, cx);
            }))
    }

    fn render_album_navigation(&self, cx: &Context<'_, Self>) -> TabBar {
        let focus_foreground = cx.theme().foreground;
        let selected = ALBUM_TABS
            .iter()
            .position(|(workspace, _, _)| *workspace == self.page)
            .unwrap_or_default();
        TabBar::new("album-navigation")
            .segmented()
            .small()
            .selected_index(selected)
            .children(ALBUM_TABS.into_iter().map(|(_, label, selector)| {
                Tab::new()
                    .label(tr(label))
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
            }))
    }

    pub(crate) fn active_pane(&self) -> Option<AnyView> {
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
        let shell_overlay_open =
            self.discard_dialog.is_some() || self.activity_open || self.launcher.is_some();
        let page = self.page;
        let dialog_open = page == Workspace::Photos
            && self
                .photos
                .as_ref()
                .is_some_and(|pane| pane.read(cx).dialog_is_open());
        let compact = content_viewport(window).width < px(COMPACT_RAIL_BREAKPOINT);
        let logo = self.scaled_logo(window, cx);
        let rail =
            self.render_rail_shell(logo, compact, dialog_open || shell_overlay_open, window, cx);
        div()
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
            // Keep the live shell mounted beneath Kit Dialog/Sheet modals so
            // opening or closing Quick Launcher, Activity, or Discard never
            // blanks or shifts the workspace. Suppress Studio shortcuts while a
            // shell overlay is open; Kit's modal Dialog/Sheet owns pointer
            // occlusion, focus trapping, and modal accessibility isolation.
            .when(!shell_overlay_open, |frame| {
                frame
                    .on_action(cx.listener(|_, _: &FocusNext, window, cx| window.focus_next(cx)))
                    .on_action(cx.listener(|_, _: &FocusPrev, window, cx| window.focus_prev(cx)))
                    .on_action(cx.listener(|root, _: &ToggleActivity, window, cx| {
                        root.toggle_activity(window, cx);
                    }))
                    .on_action(cx.listener(|root, _: &ToggleLauncher, window, cx| {
                        root.toggle_launcher(window, cx);
                    }))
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
            })
            .child(
                div().flex().flex_1().min_h_0().child(rail).child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            self.render_toolbar(compact, cx).relative().when(
                                dialog_open || shell_overlay_open,
                                |toolbar| {
                                    toolbar.child(loupe_input_shield("studio-loupe-toolbar-shield"))
                                },
                            ),
                        )
                        .when(self.style_failed, |workspace| workspace.child(
                            div().px_5().text_color(cx.theme().warning).child(tr("Appearance could not be saved. Changes apply only to this session."))
                        ))
                        .children(
                            self.active_pane()
                                .map(|pane| div().flex_1().min_h_0().debug_selector(|| "studio-active-pane".into()).child(pane)),
                        ),
                ),
            )
    }
}

impl StudioRoot {
    fn render_rail_shell(
        &self,
        logo: Arc<gpui::RenderImage>,
        compact: bool,
        shield_input: bool,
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
            self.render_rail(logo, compact, cx).into_any_element()
        } else {
            div().into_any_element()
        };
        // Keep the wrapper nesting identical whether or not an overlay shields
        // input so Sidebar retains its GPUI element identity and layout bounds.
        div()
            .debug_selector(|| "studio-rail".into())
            .relative()
            .flex()
            .flex_none()
            .h_full()
            .child(rail)
            .when(shield_input, |shell| {
                shell.child(loupe_input_shield("studio-loupe-rail-shield"))
            })
            .into_any_element()
    }
}

pub(crate) fn logo_target_px(rem_size: Pixels, scale_factor: f32) -> u32 {
    let physical = f32::from(rem_size) * 2. * scale_factor.max(1.);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped positive pixel edge in 16..=512 fits cleanly in u32"
    )]
    {
        physical.round().clamp(16., 512.) as u32
    }
}

fn decoded_logo_source() -> &'static image::RgbaImage {
    static SOURCE: std::sync::OnceLock<image::RgbaImage> = std::sync::OnceLock::new();
    SOURCE.get_or_init(|| {
        image::load_from_memory(W2G_LOGO_PNG)
            .map_or_else(|_| image::RgbaImage::new(1, 1), |img| img.to_rgba8())
    })
}

/// Pre-scale the bundled 512x512 logo to exact physical pixels using
/// premultiplied-alpha Lanczos3 resampling so GPUI renders smooth edges at
/// every text size and display scale factor without haloing.
pub(crate) fn render_scaled_logo(target_px: u32) -> Arc<gpui::RenderImage> {
    let source = decoded_logo_source();
    let resized_bgra = if source.width() == target_px && source.height() == target_px {
        let mut bgra = source.clone();
        for pixel in bgra.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        bgra
    } else {
        let mut premul = image::Rgba32FImage::new(source.width(), source.height());
        for (dst, src) in premul.pixels_mut().zip(source.pixels()) {
            let a = f32::from(src[3]) / 255.;
            dst.0 = [
                (f32::from(src[0]) / 255.) * a,
                (f32::from(src[1]) / 255.) * a,
                (f32::from(src[2]) / 255.) * a,
                a,
            ];
        }
        let scaled = image::imageops::resize(
            &premul,
            target_px,
            target_px,
            image::imageops::FilterType::Lanczos3,
        );
        let mut bgra = image::RgbaImage::new(target_px, target_px);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "normalized channel values are clamped to 0.0..=1.0 before scaling to 0..=255"
        )]
        for (dst, src) in bgra.pixels_mut().zip(scaled.pixels()) {
            let a = src[3].clamp(0., 1.);
            let alpha = (a * 255.).round() as u8;
            if alpha > 0 {
                let r = ((src[0] / a).clamp(0., 1.) * 255.).round() as u8;
                let g = ((src[1] / a).clamp(0., 1.) * 255.).round() as u8;
                let b = ((src[2] / a).clamp(0., 1.) * 255.).round() as u8;
                dst.0 = [b, g, r, alpha];
            } else {
                dst.0 = [0, 0, 0, 0];
            }
        }
        bgra
    };
    Arc::new(gpui::RenderImage::new([image::Frame::new(resized_bgra)]))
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

    #[test]
    fn dashboard_badges_embed_svg_bytes_without_the_builders_asset_tree() {
        use gpui_component::IconNamed as _;
        use rust_embed::RustEmbed;
        use std::borrow::Cow;

        for icon in [
            IconName::CircleCheck,
            IconName::Inbox,
            IconName::TriangleAlert,
        ] {
            let path = icon.path();
            let file = <gpui_kit_assets::Assets as RustEmbed>::get(&path)
                .unwrap_or_else(|| panic!("missing Dashboard icon {path}"));
            // RustEmbed returns owned bytes when it reads the builder's Cargo registry.
            assert!(
                matches!(file.data, Cow::Borrowed(svg) if svg.starts_with(b"<svg")),
                "Dashboard icon {path} must be embedded SVG data"
            );
        }
    }
}
