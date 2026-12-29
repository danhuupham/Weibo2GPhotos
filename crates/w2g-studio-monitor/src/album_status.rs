//! Album Status roster and saved destination details.

pub(crate) mod data;
mod state;
pub(crate) mod table;
mod view;

#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
pub mod test_support;

use w2g_studio_core::route::StudioRoute;

use std::sync::Arc;

use gpui::{
    App, Context, Entity, FocusHandle, KeyBinding, Subscription, Task, UniformListScrollHandle,
    Window, actions,
};
use gpui_component::{VirtualListScrollHandle, table::TableState};

use data::{SavedDestination, Snapshot, StatusReader};
use table::StatusTable;
use w2g_desktop::runtime::DesktopRuntime;

actions!(
    studio_album_status,
    [
        Previous,
        Next,
        ScrollColumnsLeft,
        ScrollColumnsRight,
        OpenDetails,
        CloseDetails,
        Refresh
    ]
);

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) enum Detail {
    #[default]
    Closed,
    Loading,
    Ready(SavedDestination),
    Error(String),
}

pub struct AlbumStatusPane {
    reader: Arc<dyn StatusReader>,
    pub(crate) focus: FocusHandle,
    pub(crate) close_details_focus: FocusHandle,
    pub(crate) scroll: UniformListScrollHandle,
    pub(crate) horizontal_scroll: VirtualListScrollHandle,
    pub(crate) table: Entity<TableState<StatusTable>>,
    _table_events: Subscription,
    pub(crate) value: Snapshot,
    entrance: crate::entrance::ListEntrance,
    pub(crate) loading: bool,
    pub(crate) error: Option<String>,
    pub(crate) selected: usize,
    pub(crate) detail: Detail,
    pending_status: Option<Task<()>>,
    pub(crate) pending_details: Option<Task<()>>,
}

impl std::fmt::Debug for AlbumStatusPane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AlbumStatusPane")
            .field("loading", &self.loading)
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}

impl AlbumStatusPane {
    pub fn new(runtime: DesktopRuntime, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        Self::bind_keys(cx);
        let mut root = Self::with_reader(Arc::new(runtime), window, cx);
        root.refresh(cx);
        root
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    pub fn bind_keys(cx: &mut App) {
        cx.bind_keys([
            KeyBinding::new("up", Previous, Some("StudioAlbumStatus")),
            KeyBinding::new("down", Next, Some("StudioAlbumStatus")),
            KeyBinding::new("left", ScrollColumnsLeft, Some("StudioAlbumStatus")),
            KeyBinding::new("right", ScrollColumnsRight, Some("StudioAlbumStatus")),
            KeyBinding::new("enter", OpenDetails, Some("StudioAlbumStatus")),
            KeyBinding::new("escape", CloseDetails, Some("StudioAlbumStatus")),
            KeyBinding::new("f5", Refresh, Some("StudioAlbumStatus")),
            // Keep Escape about destination details and keep horizontal panning
            // available with focus inside the read-only Kit grid.
            KeyBinding::new(
                "escape",
                CloseDetails,
                Some("StudioAlbumStatus > DataTable"),
            ),
            KeyBinding::new(
                "left",
                ScrollColumnsLeft,
                Some("StudioAlbumStatus > DataTable"),
            ),
            KeyBinding::new(
                "right",
                ScrollColumnsRight,
                Some("StudioAlbumStatus > DataTable"),
            ),
        ]);
    }
}

impl gpui::EventEmitter<StudioRoute> for AlbumStatusPane {}
