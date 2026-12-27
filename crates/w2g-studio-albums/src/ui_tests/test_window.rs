//! Standalone Album fixtures mount the same Kit Root used by Studio.

use gpui::{
    AnyWindowHandle, App, AppContext, Context, Entity, TestAppContext, VisualTestContext, Window,
    WindowHandle,
};
use gpui_component::Root;

use crate::AlbumsPane;

pub(super) fn mount_album(
    window: &mut Window,
    cx: &mut Context<'_, Root>,
    build: impl FnOnce(&mut Window, &mut Context<'_, AlbumsPane>) -> AlbumsPane,
) -> Root {
    w2g_studio_core::theme::init_kit(cx);
    let style = w2g_studio_core::preferences::Style::current(cx);
    w2g_studio_core::theme::update(cx, style, window.appearance());
    let pane = cx.new(|cx| build(window, cx));
    Root::new(pane, window, cx)
}

pub(super) fn add_album_view(
    cx: &mut TestAppContext,
    build: impl FnOnce(&mut Window, &mut Context<'_, AlbumsPane>) -> AlbumsPane,
) -> gpui::Result<(Entity<AlbumsPane>, &mut VisualTestContext)> {
    let (root, cx) = cx.add_window_view(|window, cx| mount_album(window, cx, build));
    let pane = root.read_with(cx, |root, _| album_entity(root))?;
    Ok((pane, cx))
}

fn album_entity(root: &Root) -> gpui::Result<Entity<AlbumsPane>> {
    root.view()
        .clone()
        .downcast::<AlbumsPane>()
        .ok()
        .ok_or_else(|| std::io::Error::other("Kit Root must contain AlbumsPane").into())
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
        self.0.read_with(cx, |root, _| album_entity(root))?
    }

    pub(super) fn update<C: AppContext, R>(
        &self,
        cx: &mut C,
        update: impl FnOnce(&mut AlbumsPane, &mut Window, &mut Context<'_, AlbumsPane>) -> R,
    ) -> gpui::Result<R> {
        self.0.update(cx, |root, window, cx| {
            Ok(album_entity(root)?.update(cx, |pane, cx| update(pane, window, cx)))
        })?
    }

    pub(super) fn read_with<C: AppContext, R>(
        &self,
        cx: &C,
        read: impl FnOnce(&AlbumsPane, &App) -> R,
    ) -> gpui::Result<R> {
        self.0
            .read_with(cx, |root, cx| Ok(read(album_entity(root)?.read(cx), cx)))?
    }
}
