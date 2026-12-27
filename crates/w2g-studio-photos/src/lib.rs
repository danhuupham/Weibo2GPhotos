//! GPUI Photos workspace, backed by the existing versioned DB cache and desktop action service.

#![forbid(unsafe_code)]
#![cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]

mod cleanup;
mod faces;
mod loupe;
mod results;
mod state;
mod thumbnails;
mod view;

#[cfg(test)]
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
mod ui_tests;

use gpui::{Entity, FocusHandle, RenderImage, ScrollHandle, Subscription, WeakFocusHandle};
use gpui_component::dialog::DialogId;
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

pub use cleanup::CleanupReview;
pub use loupe::{Loupe, LoupeDetailsScroll, LoupeSurface};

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
    pub use super::{
        CleanupReview, Filters, LOUPE_COPY_SELECTORS, LOUPE_DETAILS_ACTIONS_SELECTOR,
        LOUPE_DETAILS_LOADING_SELECTOR, LOUPE_DETAILS_SELECTOR, LOUPE_IMAGE_SELECTOR,
        LOUPE_PREVIEW_ERROR_SELECTOR, LOUPE_PREVIEW_LOADING_SELECTOR, LOUPE_WELL_LOADING_SELECTOR,
        LOUPE_WELL_SELECTOR, Loupe, LoupeDetailsScroll, LoupeSurface, PhotoKey, PhotoPickers,
        Picker, PickerChoices, Selection, offline_runtime, photo_key,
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

pub struct PhotosPane {
    runtime: DesktopRuntime,
    data: Arc<DashboardState>,
    loupe_reader: ReadOnlyPool,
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
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub error: Option<String>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    error: Option<String>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub query_id: u64,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    query_id: u64,
    search_id: u64,
    visible_columns: usize,
    prefetched_query: Option<(u64, usize)>,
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
    pub jump: Entity<InputState>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    jump: Entity<InputState>,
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
    pub cleanup_review: Option<CleanupReview>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    cleanup_review: Option<CleanupReview>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub cleanup_preview_gate: Option<async_channel::Receiver<Option<String>>>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub action_gate: Option<async_channel::Receiver<()>>,
    cleanup_id: u64,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub busy: bool,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    busy: bool,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub loupe: Loupe,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    loupe: Loupe,
    preview_active: bool,
    preview_pending: Option<(String, String, u64)>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub focus: FocusHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    focus: FocusHandle,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub loupe_focus: FocusHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    loupe_focus: FocusHandle,
    cleanup_focus: FocusHandle,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub cleanup_cancel: FocusHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    cleanup_cancel: FocusHandle,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub cleanup_triggers: [FocusHandle; 2],
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    cleanup_triggers: [FocusHandle; 2],
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub cleanup_dialog_id: Option<DialogId>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    cleanup_dialog_id: Option<DialogId>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub gallery_scroll: ScrollHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    gallery_scroll: ScrollHandle,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub wide_gallery_chrome: Option<gpui::Pixels>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    wide_gallery_chrome: Option<gpui::Pixels>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub body_scroll: ScrollHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    body_scroll: ScrollHandle,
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
    face_attempted: HashSet<PhotoKey>,
    face_busy: bool,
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
