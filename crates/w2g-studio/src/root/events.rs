use super::StudioRoot;
use gpui::prelude::*;
use gpui::{App, Context, Entity, EventEmitter, Subscription, Window};
use gpui_component::Root;
use std::sync::Arc;
use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio_albums::AlbumsPane;
use w2g_studio_core::notices::NoticeEvent;
use w2g_studio_core::route::{StudioRoute, Workspace};
use w2g_studio_core::{preferences, theme};
use w2g_studio_monitor::album_status::AlbumStatusPane;
use w2g_studio_monitor::history::HistoryPane;
use w2g_studio_monitor::issues::IssuesPane;
use w2g_studio_photos::PhotosPane;
use w2g_studio_settings::SettingsPane;

impl StudioRoot {
    #[doc(hidden)]
    pub fn change_style(
        &mut self,
        style: preferences::Style,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) {
        theme::update(cx, style, window.appearance());
        cx.refresh_windows();
    }

    #[doc(hidden)]
    pub fn save_style(&mut self, saved: preferences::Style, cx: &mut Context<'_, Self>) {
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

    #[doc(hidden)]
    pub fn in_kit(
        runtime: DesktopRuntime,
        initially_visible: bool,
        window: &mut Window,
        cx: &mut Context<'_, Root>,
    ) -> Root {
        let studio = cx.new(|cx| Self::new(runtime, initially_visible, window, cx));
        Self::install_close_guard(&studio, window, cx, |_| false);
        Root::new(studio, window, cx)
    }

    #[doc(hidden)]
    pub fn on_window_shown(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.hydration_started = true;
        self.refresh_status(window, cx);
    }

    /// Refresh requested by the user (or when the window is shown).
    #[doc(hidden)]
    pub fn refresh_status(&self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.refresh_workspaces(window, cx, true);
    }

    pub(crate) fn on_runtime_changed(&self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.refresh_workspaces(window, cx, false);
    }

    /// At midnight only Settings' relative date captions need an updated paint.
    pub(crate) fn on_local_day_changed(&self, cx: &mut Context<'_, Self>) {
        if self.page == Workspace::Settings {
            refresh(
                self.settings.as_ref(),
                cx,
                SettingsPane::refresh_schedule_labels,
            );
        }
    }

    fn refresh_workspaces(&self, window: &mut Window, cx: &mut Context<'_, Self>, immediate: bool) {
        if !self.hydration_started {
            return;
        }
        self.dashboard.update(cx, |pane, cx| {
            if immediate {
                pane.refresh_now(cx);
            } else {
                pane.refresh(cx);
            }
        });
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

    pub(super) fn subscribe<T: EventEmitter<StudioRoute>>(
        pane: &Entity<T>,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) -> Subscription {
        cx.subscribe_in(pane, window, |studio, _, route, window, cx| {
            studio.navigate(route.clone(), window, cx);
        })
    }

    pub(super) fn subscribe_notice<T: EventEmitter<NoticeEvent>>(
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

    #[doc(hidden)]
    pub fn invalidate_workspace_actions(&self, cx: &mut Context<'_, Self>) {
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
            || self.agent_open
            || (self.page == Workspace::Photos
                && self
                    .photos
                    .as_ref()
                    .is_some_and(|pane| pane.read(cx).dialog_is_open()));
        self.notices.update(cx, |notices, cx| {
            notices.project(self.page, suspended, window, cx);
        });
    }
}

pub(super) fn refresh<T: 'static>(
    pane: Option<&Entity<T>>,
    cx: &mut Context<'_, StudioRoot>,
    action: impl FnOnce(&mut T, &mut Context<'_, T>),
) {
    if let Some(entity) = pane {
        entity.update(cx, action);
    }
}

pub(super) fn refresh_in<T: 'static>(
    pane: Option<&Entity<T>>,
    window: &mut Window,
    cx: &mut Context<'_, StudioRoot>,
    action: impl FnOnce(&mut T, &mut Window, &mut Context<'_, T>),
) {
    if let Some(entity) = pane {
        entity.update(cx, |pane, cx| action(pane, window, cx));
    }
}
