//! GPUI workspaces and typed cross-workspace navigation for Studio.

// GPUI 0.3.0's test macro ignores function return values, including Result.
#![cfg_attr(test, deny(unused_must_use))]

mod album_status;
mod albums;
mod dashboard;
mod input;
mod issues;
mod launcher;
mod photos;
mod settings;
mod theme;
mod thumbnails;

use crate::desktop::gpui_ui::theme::{paint_scope, rgb};
use gpui::{
    AnyView, Context, Entity, EventEmitter, FocusHandle, KeyBinding, Render, Role, Subscription,
    Window, actions, div, prelude::*,
};

use crate::desktop::runtime::DesktopRuntime;

use self::{
    album_status::AlbumStatusPane,
    albums::AlbumsPane,
    dashboard::DashboardPane,
    issues::IssuesPane,
    launcher::{Launcher, LauncherAction},
    photos::PhotosPane,
    settings::SettingsPane,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Workspace {
    #[default]
    Dashboard,
    Issues,
    Photos,
    Albums,
    AlbumStatus,
    Settings,
}

impl Workspace {
    const MAIN: [Self; 5] = [
        Self::Dashboard,
        Self::Issues,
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

    const fn label(self) -> &'static str {
        match self {
            Self::Dashboard => "Dashboard",
            Self::Issues => "Issues",
            Self::Photos => "Photos",
            Self::Albums => "Albums",
            Self::AlbumStatus => "Album Status",
            Self::Settings => "Settings",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum StudioRoute {
    Workspace(Workspace),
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
        }
    }
}

actions!(
    studio_root,
    [
        DashboardTab,
        IssuesTab,
        PhotosTab,
        AlbumsTab,
        SettingsTab,
        RefreshStudio,
        DismissDiscard,
        FocusNext,
        FocusPrev,
        SaveWorkspace,
        ToggleLauncher
    ]
);

/// The window shell owns `DesktopRuntime` lifetime. The root owns each pane's UI state.
pub(crate) struct StudioRoot {
    runtime: DesktopRuntime,
    focus: FocusHandle,
    page: Workspace,
    pending_route: Option<StudioRoute>,
    dashboard: Entity<DashboardPane>,
    status: Option<Entity<AlbumStatusPane>>,
    albums: Option<Entity<AlbumsPane>>,
    issues: Option<Entity<IssuesPane>>,
    photos: Option<Entity<PhotosPane>>,
    settings: Option<Entity<SettingsPane>>,
    subscriptions: Vec<Subscription>,
    launcher: Option<(Entity<Launcher>, Subscription)>,
    return_focus: Option<FocusHandle>,
    hydration_started: bool,
    theme: theme::Preference,
}

impl StudioRoot {
    pub(crate) fn new(
        runtime: DesktopRuntime,
        initially_visible: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let scope = Some("Studio && !StudioLauncher");
        let outside_input = Some("Studio && !StudioInput && !StudioLauncher");
        let (refresh_key, save_key, launcher_key) = if cfg!(target_os = "macos") {
            ("cmd-r", "cmd-s", "cmd-k")
        } else {
            ("ctrl-r", "ctrl-s", "ctrl-k")
        };
        let focus_scope = Some("Studio || StudioDiscard");
        cx.bind_keys([
            KeyBinding::new("1", DashboardTab, outside_input),
            KeyBinding::new("2", IssuesTab, outside_input),
            KeyBinding::new("3", PhotosTab, outside_input),
            KeyBinding::new("4", AlbumsTab, outside_input),
            KeyBinding::new("5", SettingsTab, outside_input),
            KeyBinding::new("alt-1", DashboardTab, scope),
            KeyBinding::new("alt-2", IssuesTab, scope),
            KeyBinding::new("alt-3", PhotosTab, scope),
            KeyBinding::new("alt-4", AlbumsTab, scope),
            KeyBinding::new("alt-5", SettingsTab, scope),
            KeyBinding::new(refresh_key, RefreshStudio, scope),
            KeyBinding::new(save_key, SaveWorkspace, scope),
            KeyBinding::new(launcher_key, ToggleLauncher, Some("Studio")),
            KeyBinding::new("tab", FocusNext, focus_scope),
            KeyBinding::new("shift-tab", FocusPrev, focus_scope),
            KeyBinding::new("escape", DismissDiscard, Some("StudioDiscard")),
        ]);
        Launcher::bind_keys(cx);
        let dashboard = cx.new(|_| DashboardPane::new(runtime.clone()));
        let route = Self::subscribe(&dashboard, window, cx);
        let controls = cx.observe(&dashboard, |_, _, cx| cx.notify());
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let theme = theme::Preference::default();
        theme::update(cx, theme, window.appearance());
        let appearance = cx.observe_window_appearance(window, |studio, window, cx| {
            theme::update(cx, studio.theme, window.appearance());
        });
        let mut studio = Self {
            runtime,
            focus,
            page: Workspace::Dashboard,
            pending_route: None,
            dashboard,
            albums: None,
            status: None,
            issues: None,
            photos: None,
            settings: None,
            subscriptions: vec![route, controls, appearance],
            launcher: None,
            return_focus: None,
            hydration_started: false,
            theme,
        };
        if initially_visible {
            studio.on_window_shown(cx);
        }
        studio
    }

    fn toggle_launcher(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.pending_route.is_some() {
            return;
        }
        if self.launcher.is_some() {
            self.close_launcher(window, cx);
            return;
        }
        let job = self.dashboard.read(cx).launcher_job();
        let loader = self.runtime.clone();
        self.return_focus = window.focused(cx);
        let launcher = cx.new(|cx| Launcher::new(loader, job, cx));
        let subscription = cx.subscribe_in(&launcher, window, |root, _, action, window, cx| {
            root.close_launcher(window, cx);
            match action {
                LauncherAction::Close => {}
                LauncherAction::Navigate(route) => root.navigate(route.clone(), window, cx),
                LauncherAction::CycleTheme => root.cycle_theme(window, cx),
                LauncherAction::Sync(job) => {
                    root.dashboard
                        .update(cx, |dashboard, cx| dashboard.run_launcher_job(*job, cx));
                }
            }
        });
        launcher.update(cx, |launcher, cx| launcher.focus(window, cx));
        self.launcher = Some((launcher, subscription));
        cx.notify();
    }

    fn cycle_theme(&mut self, window: &Window, cx: &mut Context<'_, Self>) {
        self.theme = self.theme.next();
        theme::update(cx, self.theme, window.appearance());
        cx.notify();
    }

    fn close_launcher(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.launcher = None;
        let focus = self
            .return_focus
            .take()
            .unwrap_or_else(|| self.focus.clone());
        focus.focus(window, cx);
        cx.notify();
    }

    pub(crate) fn on_window_shown(&mut self, cx: &mut Context<'_, Self>) {
        self.hydration_started = true;
        self.refresh_status(cx);
    }

    /// Coalescable notification from the scheduler/runtime, dispatched by the shell.
    pub(crate) fn refresh_status(&self, cx: &mut Context<'_, Self>) {
        if !self.hydration_started {
            return;
        }
        self.dashboard.update(cx, DashboardPane::refresh);
        match self.page {
            Workspace::Dashboard => {}
            Workspace::Issues => refresh(self.issues.as_ref(), cx, IssuesPane::refresh),
            Workspace::Albums => refresh(self.albums.as_ref(), cx, AlbumsPane::refresh),
            Workspace::AlbumStatus => refresh(self.status.as_ref(), cx, AlbumStatusPane::refresh),
            Workspace::Photos => refresh(self.photos.as_ref(), cx, PhotosPane::refresh),
            Workspace::Settings => refresh(self.settings.as_ref(), cx, SettingsPane::refresh),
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

    fn navigate(&mut self, route: StudioRoute, window: &mut Window, cx: &mut Context<'_, Self>) {
        // Album-to-album navigation replaces an edit draft even within the same pane.
        let replaces_draft =
            route.workspace() != self.page || matches!(route, StudioRoute::SelectAlbum(_));
        let dirty = match self.page {
            Workspace::Albums => self
                .albums
                .as_ref()
                .is_some_and(|view| view.read(cx).is_dirty()),
            Workspace::Settings => self
                .settings
                .as_ref()
                .is_some_and(|view| view.read(cx).is_dirty()),
            _ => false,
        };
        if replaces_draft && dirty {
            self.pending_route = Some(route);
            self.focus.focus(window, cx);
            cx.notify();
        } else {
            self.apply_route(route, window, cx);
        }
    }

    fn discard_and_continue(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(route) = self.pending_route.take() else {
            return;
        };
        match self.page {
            Workspace::Albums => refresh(self.albums.as_ref(), cx, AlbumsPane::revert),
            Workspace::Settings => refresh(self.settings.as_ref(), cx, SettingsPane::revert),
            _ => {}
        }
        self.apply_route(route, window, cx);
    }

    fn apply_route(&mut self, route: StudioRoute, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.page = route.workspace();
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
                    if let StudioRoute::SelectAlbum(album) = route {
                        pane.show_album(album, cx);
                    }
                    pane.refresh(cx);
                });
            }
            Workspace::Photos => {
                let pane = self.photos.get_or_insert_with(|| {
                    cx.new(|cx| PhotosPane::new(self.runtime.clone(), window, cx))
                });
                pane.update(cx, |pane, cx| match route {
                    StudioRoute::PhotosAlbum(album) => pane.show_album(album, cx),
                    StudioRoute::PhotosStatus(status) => pane.show_status(status, cx),
                    StudioRoute::OpenPhoto { uid, pid } => pane.open_photo(uid, pid, cx),
                    _ => pane.refresh(cx),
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
            Workspace::Settings => {
                let pane = self.settings.get_or_insert_with(|| {
                    cx.new(|cx| SettingsPane::new(self.runtime.clone(), window, cx))
                });
                pane.update(cx, SettingsPane::refresh);
            }
        }
        cx.notify();
    }

    fn active_pane(&self) -> Option<AnyView> {
        match self.page {
            Workspace::Dashboard => Some(self.dashboard.clone().into()),
            Workspace::AlbumStatus => self.status.clone().map(AnyView::from),
            Workspace::Albums => self.albums.clone().map(AnyView::from),
            Workspace::Photos => self.photos.clone().map(AnyView::from),
            Workspace::Issues => self.issues.clone().map(AnyView::from),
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

impl Render for StudioRoot {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let frame = div()
            .id("studio")
            .key_context("Studio")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x16_1f29))
            .font_family("IBM Plex Sans")
            .text_color(rgb(0xe9_eef5))
            .on_action(cx.listener(|_, _: &FocusNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &FocusPrev, window, cx| window.focus_prev(cx)));

        let frame = frame.on_action(cx.listener(|root, _: &ToggleLauncher, window, cx| {
            root.toggle_launcher(window, cx);
        }));
        if let Some((launcher, _)) = &self.launcher {
            return frame.child(launcher.clone());
        }

        if self.pending_route.is_some() {
            return frame
                .key_context("StudioDiscard")
                .on_action(cx.listener(|root, _: &DismissDiscard, _, cx| {
                    root.pending_route = None;
                    cx.notify();
                }))
                .child(discard_dialog(cx));
        }

        let page = self.page;
        frame
            .on_action(cx.listener(|root, _: &DashboardTab, w, cx| {
                root.navigate(StudioRoute::Workspace(Workspace::Dashboard), w, cx);
            }))
            .on_action(cx.listener(|root, _: &IssuesTab, w, cx| {
                root.navigate(StudioRoute::Workspace(Workspace::Issues), w, cx);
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
            .on_action(cx.listener(|root, _: &RefreshStudio, _, cx| root.refresh_status(cx)))
            .on_action(
                cx.listener(|root, _: &SaveWorkspace, _, cx| match root.page {
                    Workspace::Settings => refresh(root.settings.as_ref(), cx, SettingsPane::save),
                    Workspace::Albums => refresh(root.albums.as_ref(), cx, AlbumsPane::save),
                    _ => {}
                }),
            )
            .child(
                div()
                    .px_3()
                    .py_2()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .bg(rgb(0x1a_2734))
                    .child(
                        div()
                            .id("studio-navigation")
                            .role(Role::TabList)
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .children(
                                Workspace::MAIN
                                    .into_iter()
                                    .map(|tab| nav_tab(tab, tab == page.tab(), cx)),
                            ),
                    )
                    .child(
                        nav_button("open-studio-launcher", "Quick launcher", false).on_click(
                            cx.listener(|root, _, window, cx| {
                                root.toggle_launcher(window, cx);
                            }),
                        ),
                    )
                    .child(
                        nav_button("studio-theme", self.theme.label(), false)
                            .debug_selector(|| "studio-theme".to_owned())
                            .on_click(cx.listener(|studio, _, window, cx| {
                                studio.cycle_theme(window, cx);
                            })),
                    )
                    .child(DashboardPane::controls(&self.dashboard, cx)),
            )
            .when(page.tab() == Workspace::Albums, |ui| {
                ui.child(
                    div()
                        .id("album-navigation")
                        .role(Role::TabList)
                        .px_3()
                        .py_2()
                        .flex()
                        .gap_2()
                        .children(
                            [Workspace::Albums, Workspace::AlbumStatus]
                                .into_iter()
                                .map(|pane| nav_tab(pane, page == pane, cx)),
                        ),
                )
            })
            .children(
                self.active_pane()
                    .map(|pane| div().flex_1().min_h_0().child(pane)),
            )
    }
}

fn discard_dialog(cx: &Context<'_, StudioRoot>) -> impl IntoElement {
    div()
        .p_4()
        .gap_3()
        .flex()
        .flex_col()
        .child("Discard unsaved changes?")
        .child("Your edits in this work area have not been saved.")
        .child(
            div()
                .flex()
                .gap_3()
                .child(
                    nav_button("keep-editing", "Keep editing", false).on_click(cx.listener(
                        |root, _, _, cx| {
                            root.pending_route = None;
                            cx.notify();
                        },
                    )),
                )
                .child(
                    nav_button("discard", "Discard changes", false).on_click(cx.listener(
                        |root, _, window, cx| {
                            root.discard_and_continue(window, cx);
                        },
                    )),
                ),
        )
}

fn nav_tab(page: Workspace, selected: bool, cx: &Context<'_, StudioRoot>) -> impl IntoElement {
    nav_button(page.label(), page.label(), selected)
        .role(Role::Tab)
        .aria_selected(selected)
        .on_click(cx.listener(move |root, _, window, cx| {
            root.navigate(StudioRoute::Workspace(page), window, cx);
        }))
}

fn nav_button(id: &'static str, label: &'static str, selected: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .role(Role::Button)
        .focusable()
        .tab_stop(true)
        .focus_visible(|style| style.border_1().border_color(rgb(0xaa_cfff)))
        .cursor_pointer()
        .px_3()
        .py_2()
        .rounded_md()
        .bg(rgb(if selected { 0x34_577f } else { 0x23_3545 }))
        .hover(|style| style.bg(rgb(0x3b_5f84)))
        .child(label)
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

    use gpui::TestAppContext;
    use w2g_core::credentials::MemoryCredentialStore;

    use super::*;

    #[gpui::test]
    fn hidden_startup_defers_dashboard_load_until_studio_is_shown(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let runtime = fixture_runtime(temp.path());
        let (studio, cx) =
            cx.add_window_view(|window, cx| StudioRoot::new(runtime, false, window, cx));
        studio.update(cx, |studio, cx| studio.refresh_status(cx));
        cx.run_until_parked();
        studio.update(cx, |studio, cx| {
            assert!(!studio.dashboard.read(cx).has_loaded_state());
            studio.on_window_shown(cx);
        });
        cx.run_until_parked();
        studio.update(cx, |studio, cx| {
            assert!(studio.dashboard.read(cx).has_loaded_state())
        });
    }

    #[gpui::test]
    fn keyboard_navigation_mounts_each_workspace_and_controls_the_launcher(
        cx: &mut TestAppContext,
    ) {
        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let runtime = fixture_runtime(temp.path());
        let (studio, cx) =
            cx.add_window_view(|window, cx| StudioRoot::new(runtime, true, window, cx));
        cx.run_until_parked();
        // Start on a nondefault tab so even the Dashboard key must cause a change.
        for (key, expected) in [
            ("5", Workspace::Settings),
            ("1", Workspace::Dashboard),
            ("2", Workspace::Issues),
            ("3", Workspace::Photos),
            ("4", Workspace::Albums),
            ("5", Workspace::Settings),
            ("6", Workspace::Settings),
        ] {
            cx.simulate_keystrokes(key);
            studio.update(cx, |studio, _| {
                assert_eq!(studio.page, expected);
                assert!(
                    studio.active_pane().is_some(),
                    "mounted workspace {expected:?}"
                );
                assert!(studio.pending_route.is_none());
            });
        }

        cx.simulate_keystrokes("ctrl-k");
        studio.update(cx, |studio, _| assert!(studio.launcher.is_some()));
        cx.simulate_keystrokes("escape");
        studio.update(cx, |studio, _| {
            assert!(studio.launcher.is_none());
            assert_eq!(studio.page, Workspace::Settings);
        });
    }

    #[gpui::test]
    fn theme_control_cycles_and_changes_the_active_palette(cx: &mut TestAppContext) {
        use gpui::{Modifiers, WindowAppearance};

        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let runtime = fixture_runtime(temp.path());
        let (studio, cx) =
            cx.add_window_view(|window, cx| StudioRoot::new(runtime, true, window, cx));
        cx.run_until_parked();
        let system_background = cx.update(|window, _| match window.appearance() {
            WindowAppearance::Light | WindowAppearance::VibrantLight => 0x00f3_f6fa,
            WindowAppearance::Dark | WindowAppearance::VibrantDark => 0x0016_1f29,
        });
        for (expected, background) in [
            (theme::Preference::Light, 0x00f3_f6fa),
            (theme::Preference::System, system_background),
            (theme::Preference::Dark, 0x0016_1f29),
        ] {
            let button = cx
                .debug_bounds("studio-theme")
                .expect("render the theme control");
            cx.simulate_click(button.center(), Modifiers::default());
            studio.update(cx, |studio, cx| {
                let _palette = paint_scope(cx);
                assert_eq!(studio.theme, expected);
                assert_eq!(rgb(0x0016_1f29), gpui::rgb(background));
            });
        }
    }

    #[gpui::test]
    fn launcher_search_cycles_the_theme_without_switching_workspaces(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let runtime = fixture_runtime(temp.path());
        let (studio, cx) =
            cx.add_window_view(|window, cx| StudioRoot::new(runtime, true, window, cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("5");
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
            assert_eq!(studio.theme, theme::Preference::Light);
            assert_eq!(rgb(0x0016_1f29), gpui::rgb(0x00f3_f6fa));
            assert_eq!(studio.page, Workspace::Settings);
            assert!(studio.launcher.is_none());
        });
    }

    fn fixture_runtime(home: &std::path::Path) -> DesktopRuntime {
        DesktopRuntime::with_credential_store(
            home.to_path_buf(),
            home.join("config.toml"),
            home.join("state.sqlite3"),
            Arc::new(MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        )
    }
}
