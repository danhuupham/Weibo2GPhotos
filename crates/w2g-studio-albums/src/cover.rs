//! Cover Sheet and binding handoff. Local picks never apply a remote cover.

mod actions;
mod binding;
mod feedback;
pub(crate) mod grid;
mod probe;

use feedback::cover_feedback_line;
use gpui::{Div, ElementId, RenderImage, Stateful, StatefulInteractiveElement as _};
use gpui_component::ActiveTheme as _;
use grid::cover_tile_id;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use w2g_db::records::CoverSlotKey;
use w2g_desktop::dashboard_cache::DashboardState;
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::thumbnails::cdn_fetcher;
use w2g_sync::maint::cover_picker::{PickerAlbum, PickerAlbumsPayload, PickerCell};
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
use w2g_sync::maint::set_covers::ExactCoverScope;

#[derive(Debug, Default)]
pub struct FocusedCovers {
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub album_num: Option<u32>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    album_num: Option<u32>,
    pub(crate) primary_id: Option<String>,
    shard_ids: HashMap<i32, String>,
    applied_covers: HashMap<i32, (String, String)>,
    pub(crate) picker: PickerAlbumsPayload,
}

impl FocusedCovers {
    fn targets(&self) -> impl Iterator<Item = &PickerAlbum> {
        self.picker
            .albums
            .iter()
            .filter(|album| Some(album.album_num) == self.album_num)
    }
}

#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
pub type ThumbnailStub = Arc<dyn Fn(&str) -> Option<Arc<RenderImage>> + Send + Sync>;

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct ThumbnailSource {
    pid: String,
    ext: String,
}

impl ThumbnailSource {
    pub(crate) fn new(pid: &str, ext: &str) -> Self {
        // Match DashboardState::resolve_thumb_url_with_ext_blocking; blank means DB lookup.
        let mut ext = ext.trim().to_ascii_lowercase();
        if !ext.is_empty() && !ext.starts_with('.') {
            ext.insert(0, '.');
        }
        Self {
            pid: pid.to_owned(),
            ext,
        }
    }
}

enum CoverNotice {
    Picked(String),
    AlbumRequired,
    UpdateStarted,
    Failure(String),
}

impl CoverNotice {
    fn line(&self, cx: &gpui::App) -> Stateful<Div> {
        let (color, text) = match self {
            Self::Picked(title) => (
                cx.theme().success,
                message("Saved cover selection for {}.", &[title]),
            ),
            Self::AlbumRequired => (
                cx.theme().danger,
                tr("Select a loaded album before applying its covers.").to_owned(),
            ),
            Self::UpdateStarted => {
                return cover_feedback_line(
                    "cover-job-notice",
                    cx.theme().success,
                    tr("Cover update started.").to_owned(),
                )
                .aria_label(tr("Google Photos cover update started."));
            }
            Self::Failure(detail) => (cx.theme().danger, detail.clone()),
        };
        cover_feedback_line("cover-job-notice", color, text)
    }
}

pub struct CoverSheet {
    pub(super) roster: PickerAlbumsPayload,
    dashboard: DashboardState,
    probe: probe::Probe,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub focused: FocusedCovers,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    focused: FocusedCovers,
    focus_name: Option<String>,
    pub(crate) focus_error: Option<String>,
    notice: Option<CoverNotice>,
    pub(crate) feedback_scroll: gpui::ScrollHandle,
    grid: Option<grid::CoverGrid>,
    pub(crate) generation: u64,
    pub(crate) target: Option<i32>,
    pub(crate) page: usize,
    pub(crate) page_size: usize,
    pub(crate) tile_generation: u64,
    pub(crate) thumbnails_running: HashMap<ThumbnailSource, u64>,
    pub(crate) thumbnail_queue: Vec<ThumbnailSource>,
    pub(crate) thumbnails: HashMap<ThumbnailSource, Option<Arc<RenderImage>>>,
    tile_focus: HashMap<ElementId, gpui::FocusHandle>,
    pub(crate) loading: bool,
    pub(crate) picking: bool,
    pub(crate) applying: bool,
    all_albums: bool,
    pub(crate) force: bool,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub job_trace: Option<Vec<(Option<ExactCoverScope>, bool)>>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub thumbnail_stub: Option<ThumbnailStub>,
    #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
    pub(crate) job_result: Option<async_channel::Receiver<Result<String, String>>>,
}

impl std::fmt::Debug for CoverSheet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoverSheet")
            .field("page", &self.page)
            .field("loading", &self.loading)
            .finish_non_exhaustive()
    }
}

impl CoverSheet {
    pub(super) fn new(runtime: &w2g_desktop::runtime::DesktopRuntime) -> Self {
        Self {
            roster: PickerAlbumsPayload::default(),
            probe: probe::Probe::default(),
            dashboard: DashboardState::new(runtime.db_path().to_path_buf(), cdn_fetcher(runtime)),
            focused: FocusedCovers::default(),
            focus_name: None,
            focus_error: None,
            notice: None,
            feedback_scroll: gpui::ScrollHandle::new(),
            grid: None,
            generation: 0,
            target: None,
            page: 0,
            page_size: MAX_COVER_PAGE_SIZE,
            tile_generation: 0,
            thumbnails_running: HashMap::new(),
            thumbnail_queue: Vec::new(),
            thumbnails: HashMap::new(),
            tile_focus: HashMap::new(),
            loading: false,
            picking: false,
            applying: false,
            all_albums: false,
            force: false,
            #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
            job_trace: None,
            #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
            thumbnail_stub: None,
            #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
            job_result: None,
        }
    }

    pub(super) fn has_notice(&self) -> bool {
        self.notice.is_some()
    }

    pub(super) fn picked_album_titles(&self) -> HashSet<&str> {
        // Match shards by number. A separate album's exact title may end in a year.
        let incomplete = self
            .roster
            .albums
            .iter()
            .filter(|album| !album.picked)
            .map(|album| album.album_num)
            .collect::<HashSet<_>>();
        self.roster
            .albums
            .iter()
            .filter(|album| album.start_year == i32::MIN && !incomplete.contains(&album.album_num))
            .map(|album| album.album_name.as_str())
            .collect()
    }

    pub(crate) fn current(&self) -> Option<&PickerAlbum> {
        self.focused
            .targets()
            .find(|album| Some(album.start_year) == self.target)
    }

    pub(crate) fn thumbnail(&self, cell: &PickerCell) -> Option<&Option<Arc<RenderImage>>> {
        self.thumbnails
            .get(&ThumbnailSource::new(&cell.pid, &cell.ext))
    }

    pub(super) fn sync_tile_focus(&mut self, visible: bool, cx: &gpui::App) {
        // Only retain handles for exact identities on the mounted page.
        let ids: HashSet<_> = if visible {
            self.current()
                .into_iter()
                .flat_map(|album| {
                    let slot = CoverSlotKey {
                        album_num: album.album_num,
                        start_year: album.start_year,
                    };
                    self.page_slice(album)
                        .2
                        .iter()
                        .map(move |cell| cover_tile_id(slot, cell))
                })
                .collect()
        } else {
            HashSet::new()
        };
        self.tile_focus.retain(|id, _| ids.contains(id));
        for id in ids {
            self.tile_focus
                .entry(id)
                .or_insert_with(|| cx.focus_handle().tab_stop(true));
        }
    }

    fn max_page(&self) -> usize {
        self.current().map_or(0, |album| {
            album.cells.len().saturating_sub(1) / self.page_size
        })
    }

    pub(crate) fn page_slice<'a>(
        &self,
        album: &'a PickerAlbum,
    ) -> (usize, usize, &'a [PickerCell]) {
        self.page_window(album, 0)
    }

    fn thumbnail_window<'a>(
        &self,
        album: &'a PickerAlbum,
    ) -> (Option<&'a PickerCell>, &'a [PickerCell]) {
        const PREFETCH: usize = 4;
        let (_, _, cells) = self.page_window(album, PREFETCH);
        (album.cover_cell.as_ref(), cells)
    }

    fn page_window<'a>(
        &self,
        album: &'a PickerAlbum,
        lookahead: usize,
    ) -> (usize, usize, &'a [PickerCell]) {
        let total_pages = album.cells.len().div_ceil(self.page_size).max(1);
        let page = self.page.min(total_pages - 1);
        let start = page * self.page_size;
        let end = (start + self.page_size + lookahead).min(album.cells.len());
        let cells = album.cells.get(start..end).unwrap_or_default();
        (page, total_pages, cells)
    }
}

pub(crate) const MAX_COVER_PAGE_SIZE: usize = 18;
