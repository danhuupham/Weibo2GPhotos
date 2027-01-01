//! GPUI Photos workspace, backed by the existing versioned DB cache and desktop action service.

#![forbid(unsafe_code)]
#![cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]

mod cleanup;
mod feed;
mod loupe;
mod marquee;
mod masonry;
mod previews;
mod results;
mod state;
mod thumbnails;
mod view;

#[cfg(test)]
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
mod ui_tests;

use gpui::{Entity, FocusHandle, RenderImage, ScrollHandle, Subscription, WeakFocusHandle};
use gpui_component::input::InputState;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use w2g_core::shutdown::StopEvent;
use w2g_db::ReadOnlyPool;
use w2g_db::queries::{AlbumRow, PhotoAccount, PhotosPage};
use w2g_desktop::dashboard_cache::DashboardState;
use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio_core::notices::NoticeEvent;
pub use w2g_studio_core::route::PHOTO_STATUSES as STATUSES;

pub use loupe::{Loupe, LoupeDetailError, LoupeDetailsScroll, LoupeSurface};

#[derive(Debug)]
pub struct PhotoDialogChanged;

#[doc(hidden)]
pub use state::{Filters, PhotoKey, Selection, photo_key};
#[doc(hidden)]
pub use view::{
    LOUPE_COPY_SELECTORS, LOUPE_DETAILS_ACTIONS_SELECTOR, LOUPE_DETAILS_LOADING_SELECTOR,
    LOUPE_DETAILS_SELECTOR, LOUPE_IMAGE_SELECTOR, LOUPE_PREVIEW_ERROR_SELECTOR,
    LOUPE_PREVIEW_LOADING_SELECTOR, LOUPE_WELL_LOADING_SELECTOR, LOUPE_WELL_SELECTOR, PhotoChoice,
    PhotoPickerList, PhotoPickers, Picker, PickerSnapshot, gallery_metrics,
};

#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
pub mod test_support {
    pub use super::view::gallery_metrics;
    /// Measure a visible gallery item and its fractional clipped height; no key means the first.
    #[must_use]
    pub fn viewport_sample(
        pane: &super::PhotosPane,
        key: Option<&super::PhotoKey>,
    ) -> Option<(super::PhotoKey, f32)> {
        let top = -pane.gallery_scroll.offset().y;
        let bottom = top + pane.gallery_scroll.bounds().size.height;
        pane.page_items()
            .iter()
            .zip(&pane.layout.tiles)
            .find(|(photo, tile)| {
                tile.top() < bottom
                    && tile.bottom() > top
                    && key.is_none_or(|key| key == &super::photo_key(photo))
            })
            .map(|(photo, tile)| {
                (
                    super::photo_key(photo),
                    (tile.top() - top) / tile.size.height,
                )
            })
    }
    /// Focus the real fullscreen control for keyboard activation tests.
    pub fn focus_fullscreen_control(
        pane: &mut super::PhotosPane,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<'_, super::PhotosPane>,
    ) -> gpui::FocusHandle {
        pane.fullscreen_focus.focus(window, cx);
        pane.fullscreen_focus.clone()
    }
    /// Test-only delayed native exit: the actual platform remains fullscreen until confirmation.
    pub fn hold_fullscreen_exit(
        pane: &mut super::PhotosPane,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<'_, super::PhotosPane>,
    ) {
        assert!(window.is_fullscreen());
        pane.fullscreen_epoch = pane.fullscreen_epoch.wrapping_add(1);
        pane.fullscreen_request = Some(super::GalleryFullscreenRequest {
            pending: false,
            desired: false,
            id: pane.fullscreen_epoch,
            unconfirmed: false,
        });
        pane.watch_fullscreen_confirmation(window, cx, pane.fullscreen_epoch);
        window.refresh();
        cx.notify();
    }
    /// Real pointer input reveals an initially hidden Select control in fixture tiles.
    pub fn photo_control_bounds(
        cx: &mut gpui::VisualTestContext,
        selector: &'static str,
    ) -> Option<gpui::Bounds<gpui::Pixels>> {
        let tile = match selector {
            "photos-select-0" => Some("photos-media-0"),
            "photos-select-1" => Some("photos-media-1"),
            "photos-select-2" => Some("photos-media-2"),
            _ => None,
        };
        if let Some(tile) = tile {
            let target = cx
                .debug_bounds(tile)?
                .intersect(&cx.debug_bounds("photos-gallery")?);
            if target.size.width <= gpui::px(0.) || target.size.height <= gpui::px(0.) {
                return None;
            }
            cx.simulate_mouse_move(target.center(), None, gpui::Modifiers::none());
            cx.run_until_parked();
        }
        cx.debug_bounds(selector)
    }
    pub use super::{
        Filters, LOUPE_COPY_SELECTORS, LOUPE_DETAILS_ACTIONS_SELECTOR,
        LOUPE_DETAILS_LOADING_SELECTOR, LOUPE_DETAILS_SELECTOR, LOUPE_IMAGE_SELECTOR,
        LOUPE_PREVIEW_ERROR_SELECTOR, LOUPE_PREVIEW_LOADING_SELECTOR, LOUPE_WELL_LOADING_SELECTOR,
        LOUPE_WELL_SELECTOR, Loupe, LoupeDetailError, LoupeDetailsScroll, LoupeSurface, PhotoKey,
        PhotoPickers, Picker, PickerChoices, Selection, offline_runtime, photo_key,
    };
}

type ThumbResult = Result<Arc<RenderImage>, String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum PickerChoices {
    Loading,
    Ready,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct GalleryFullscreenRequest {
    pending: bool,
    desired: bool,
    id: u64,
    unconfirmed: bool,
}

pub struct PhotosPane {
    notices: Option<Entity<w2g_studio_core::notices::Notices>>,
    runtime: DesktopRuntime,
    data: Arc<DashboardState>,
    loupe_reader: ReadOnlyPool,
    loupe_reads: loupe::LoupeReads,
    cover_in_flight: bool,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub filters: Filters,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    filters: Filters,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub page: Option<PhotosPage>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    page: Option<PhotosPage>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub loading: bool,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    loading: bool,
    retaining_refresh: bool,
    // A retained gallery request can outlive the currently inspected photo.
    retained_loupe_refresh: bool,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub error: Option<String>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    error: Option<String>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub query_id: u64,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    query_id: u64,
    search_id: u64,
    page_epoch: u64,
    loaded_filters: Option<Filters>,
    fullscreen_request: Option<GalleryFullscreenRequest>,
    fullscreen_epoch: u64,
    fullscreen_focus: FocusHandle,
    hovered_photo: Option<PhotoKey>,
    hovered_select: Option<PhotoKey>,
    visible_columns: usize,
    thumbnail_width: u32,
    thumbnail_widths: HashMap<PhotoKey, u32>,
    limited_viewport: Option<(gpui::Pixels, gpui::Pixels)>,
    #[cfg(test)]
    thumbnail_gate: Option<async_channel::Receiver<()>>,
    prefetched_query: Option<(u64, usize, i64)>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub albums: Vec<AlbumRow>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    albums: Vec<AlbumRow>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub users: Vec<PhotoAccount>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    users: Vec<PhotoAccount>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub picker_choices: PickerChoices,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    picker_choices: PickerChoices,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub note: Entity<InputState>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    note: Entity<InputState>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub pickers: PhotoPickers,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pickers: PhotoPickers,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub picker_choices_revision: u64,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    picker_choices_revision: u64,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub selection: Selection,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    selection: Selection,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub workspace_active: bool,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    workspace_active: bool,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub workspace_generation: u64,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    workspace_generation: u64,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub action_gate: Option<async_channel::Receiver<()>>,
    #[cfg(test)]
    page_gate: Option<async_channel::Receiver<()>>,
    #[cfg(test)]
    cover_gate: Option<async_channel::Receiver<()>>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub busy: bool,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    busy: bool,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub loupe: Loupe,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    loupe: Loupe,
    previews: previews::Previews,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub focus: FocusHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    focus: FocusHandle,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub loupe_focus: FocusHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    loupe_focus: FocusHandle,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub gallery_scroll: ScrollHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    gallery_scroll: ScrollHandle,
    marquee: marquee::Marquee,
    cleanup_dialog: Option<gpui_component::dialog::DialogId>,
    layout: masonry::Masonry,
    // The last rendered wall's keyed Inspect and Select handles, in layout order.
    tile_focus: Vec<[FocusHandle; 2]>,
    pending_arrow: Option<(FocusHandle, masonry::Direction)>,
    viewport_anchor: Option<feed::ViewportAnchor>,
    extending: Option<i64>,
    // Prevent a stationary viewport from reversing its last automatic window shift.
    edge_lock: Option<(i64, gpui::Pixels)>,
    extension_failure: Option<feed::FeedFailure>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub loupe_details_scroll: LoupeDetailsScroll,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    loupe_details_scroll: LoupeDetailsScroll,
    loupe_opener: Option<(PhotoKey, WeakFocusHandle)>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub loupe_surface: Option<LoupeSurface>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    loupe_surface: Option<LoupeSurface>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub thumbnails: HashMap<PhotoKey, ThumbResult>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    thumbnails: HashMap<PhotoKey, ThumbResult>,
    queue: VecDeque<(PhotoKey, String)>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub fetching: HashSet<PhotoKey>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    fetching: HashSet<PhotoKey>,
    stop: Arc<StopEvent>,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for PhotosPane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PhotosPane")
            .field("loading", &self.loading)
            .field("busy", &self.busy)
            .finish_non_exhaustive()
    }
}

impl gpui::EventEmitter<PhotoDialogChanged> for PhotosPane {}
impl gpui::EventEmitter<NoticeEvent> for PhotosPane {}

impl Drop for PhotosPane {
    fn drop(&mut self) {
        self.stop.set();
    }
}

/// Every Photos-only fixture uses a disposable DB and a local CDN stand-in.
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
#[must_use]
pub fn offline_runtime(mut runtime: DesktopRuntime) -> DesktopRuntime {
    struct NoNetwork;
    impl w2g_desktop::dashboard_cache::CdnFetcher for NoNetwork {
        fn fetch_bytes(&self, _: &str) -> Result<Vec<u8>, w2g_core::net::sina_cdn::CdnError> {
            Err(w2g_core::net::sina_cdn::CdnError::Fetch(
                "No fixture thumbnail".to_owned(),
            ))
        }
    }
    runtime.fixture_cdn = Some(Arc::new(NoNetwork));
    runtime
}
