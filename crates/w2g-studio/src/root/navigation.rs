use super::events::{refresh, refresh_in};
use super::{ReturnFocus, StudioRoot};
use crate::launcher::{Launcher, LauncherAction};
use gpui::prelude::*;
use gpui::{Context, Window, px};
use gpui_component::WindowExt;
use gpui_component::dialog::{DialogEntrance, DialogId};
use std::cell::{Cell, OnceCell};
use std::rc::Rc;
use w2g_studio_albums::AlbumsPane;
use w2g_studio_core::locale::tr;
use w2g_studio_core::route::{StudioRoute, Workspace};
use w2g_studio_core::theme::{paint_scope, toggle_target};
use w2g_studio_core::{preferences, sync_plan};
use w2g_studio_monitor::album_status::AlbumStatusPane;
use w2g_studio_monitor::dashboard::DashboardPane;
use w2g_studio_monitor::history::HistoryPane;
use w2g_studio_monitor::issues::IssuesPane;
use w2g_studio_photos::{PhotoDialogChanged, PhotosPane};
use w2g_studio_settings::SettingsPane;

impl StudioRoot {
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
        let subscription =
            cx.subscribe_in(&launcher, window, |root, source, action, window, cx| {
                if root
                    .launcher
                    .as_ref()
                    .is_none_or(|(view, _)| view != source)
                {
                    return;
                }
                let previous = root.return_focus.clone();
                if !root.close_launcher(window, cx) {
                    return;
                }
                match action {
                    LauncherAction::Close => {}
                    LauncherAction::Activity => root.open_activity(previous, window, cx),
                    LauncherAction::Navigate(route) => {
                        root.navigate_from(route.clone(), previous, window, cx);
                    }
                    LauncherAction::ToggleTheme => root.toggle_theme(window, cx),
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
        // Kit retains this exact view for the exit, independent of the next launcher.
        let view = launcher.clone();
        let _palette = paint_scope(cx);
        let title = tr("Studio quick launcher");
        let owner = cx.weak_entity();
        let first_focus = Cell::new(true);
        let identity = Rc::new(OnceCell::<DialogId>::new());
        let actual_id = Rc::clone(&identity);
        let id = window.open_dialog(cx, move |dialog, window, cx| {
            let dialog = dialog
                .title(title)
                .w(px(700.))
                .entrance(DialogEntrance::FadeSlide)
                .overlay_closable(true)
                .close_button(false)
                .on_ok(|_, _, _| false)
                .on_cancel(|_, _, _| false);
            // Kit allocates the ID before painting its retained builder.
            // Until that identity is available, mount no actionable content.
            let Some(id) = actual_id.get().copied() else {
                return dialog;
            };
            if first_focus.get() && window.active_dialog(cx) == Some(id) {
                first_focus.set(false);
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

    pub(super) fn toggle_theme(&mut self, window: &Window, cx: &mut Context<'_, Self>) {
        let mut style = preferences::Style::current(cx);
        style.color_scheme = toggle_target(cx);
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

    #[doc(hidden)]
    pub fn close_launcher(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> bool {
        // A queued command must not dismiss or act through a newer modal.
        let Some(id) = self
            .launcher_dialog
            .take_if(|id| window.active_dialog(cx) == Some(*id))
        else {
            return false;
        };
        if let Some((launcher, _)) = self.launcher.take() {
            launcher.update(cx, |launcher, _| launcher.dismiss());
        }
        window.close_dialog_by_id(id, cx);
        self.invalidate_workspace_actions(cx);
        let previous_focus = self.return_focus.take();
        self.restore_return_focus(previous_focus, window, cx);
        cx.notify();
        true
    }

    #[doc(hidden)]
    pub fn navigate(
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
        if self.discard_dialog.is_some()
            || self
                .settings
                .as_ref()
                .is_some_and(|pane| pane.read(cx).update_handoff_pending())
        {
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

    pub(super) fn apply_route(
        &mut self,
        route: StudioRoute,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let destination = route.workspace();
        if self.page == Workspace::Settings
            && destination != Workspace::Settings
            && let Some(pane) = &self.settings
        {
            pane.read(cx).leave_workspace();
        }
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
        if destination != self.page {
            let order = |page| (Self::rail_index(page), page == Workspace::AlbumStatus);
            self.workspace_direction = if order(destination) > order(self.page) {
                1
            } else {
                -1
            };
            self.workspace_epoch = self.workspace_epoch.wrapping_add(1);
            self.navigation_cue
                .update(cx, |cue, cx| cue.enter(destination, cx));
            self.page = destination;
        }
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
                    let pane = cx.new(|cx| {
                        AlbumsPane::new(self.runtime.clone(), window, cx)
                            .with_notices(self.notices.clone())
                    });
                    self.subscriptions
                        .push(Self::subscribe_notice(&pane, window, cx));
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
                    let pane = cx.new(|cx| {
                        PhotosPane::new(self.runtime.clone(), window, cx)
                            .with_notices(self.notices.clone())
                    });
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
                    self.subscriptions
                        .push(Self::subscribe_notice(&pane, window, cx));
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
                    pane.enter_workspace(window, cx);
                });
            }
        }
        cx.notify();
    }
}
