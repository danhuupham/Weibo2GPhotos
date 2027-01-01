//! Standalone Album fixtures mount the same Kit Root used by Studio.

use crate::AlbumsPane;
use gpui::prelude::*;
use gpui::{
    AnyWindowHandle, App, AppContext, Context, Entity, TestAppContext, VisualTestContext, Window,
    WindowHandle,
};
use gpui_component::Root;
use w2g_studio_core::{
    notices::{NoticeEvent, Notices},
    route::Workspace,
};

/// Feature-only fixtures keep the real overlay and its subscription mounted.
struct AlbumHost {
    pane: Entity<AlbumsPane>,
    _subscription: gpui::Subscription,
}

impl Render for AlbumHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        self.pane.clone()
    }
}

pub(super) fn mount_album(
    window: &mut Window,
    cx: &mut Context<'_, Root>,
    build: impl FnOnce(&mut Window, &mut Context<'_, AlbumsPane>) -> AlbumsPane,
) -> Root {
    w2g_studio_core::theme::init_kit(cx);
    let style = w2g_studio_core::preferences::Style::current(cx);
    w2g_studio_core::theme::update(cx, style, window.appearance());
    let pane = cx.new(|cx| build(window, cx));
    let focus = pane.read(cx).pane_focus.clone();
    let notices = cx.new(|cx| Notices::new(focus, window, cx));
    pane.update(cx, |pane, _| pane.notices = Some(notices.clone()));
    let projected = notices;
    let subscription = cx.subscribe_in(
        &pane,
        window,
        move |_, _, event: &NoticeEvent, window, cx| {
            projected.update(cx, |notices, cx| {
                notices.project(Workspace::Albums, false, window, cx);
                notices.update(event, window, cx);
            });
        },
    );
    let host = cx.new(|_| AlbumHost {
        pane,
        _subscription: subscription,
    });
    Root::new(host, window, cx)
}

pub(super) fn add_album_view(
    cx: &mut TestAppContext,
    build: impl FnOnce(&mut Window, &mut Context<'_, AlbumsPane>) -> AlbumsPane,
) -> gpui::Result<(Entity<AlbumsPane>, &mut VisualTestContext)> {
    let (root, cx) = cx.add_window_view(|window, cx| mount_album(window, cx, build));
    let pane = root.read_with(cx, album_entity)?;
    Ok((pane, cx))
}

fn album_entity(root: &Root, cx: &App) -> gpui::Result<Entity<AlbumsPane>> {
    root.view()
        .clone()
        .downcast::<AlbumHost>()
        .ok()
        .map(|host| host.read(cx).pane.clone())
        .ok_or_else(|| std::io::Error::other("Kit Root must contain AlbumHost").into())
}

#[derive(Clone, Copy)]
pub(super) struct TestAlbumWindow(pub(super) WindowHandle<Root>);

impl From<TestAlbumWindow> for AnyWindowHandle {
    fn from(value: TestAlbumWindow) -> Self {
        value.0.into()
    }
}

impl TestAlbumWindow {
    pub(super) fn root<C: AppContext>(&self, cx: &C) -> gpui::Result<Entity<AlbumsPane>> {
        self.0.read_with(cx, album_entity)?
    }

    pub(super) fn update<C: AppContext, R>(
        &self,
        cx: &mut C,
        update: impl FnOnce(&mut AlbumsPane, &mut Window, &mut Context<'_, AlbumsPane>) -> R,
    ) -> gpui::Result<R> {
        self.0.update(cx, |root, window, cx| {
            Ok(album_entity(root, cx)?.update(cx, |pane, cx| update(pane, window, cx)))
        })?
    }

    pub(super) fn read_with<C: AppContext, R>(
        &self,
        cx: &C,
        read: impl FnOnce(&AlbumsPane, &App) -> R,
    ) -> gpui::Result<R> {
        self.0.read_with(cx, |root, cx| {
            Ok(read(album_entity(root, cx)?.read(cx), cx))
        })?
    }
}
