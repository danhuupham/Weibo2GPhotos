//! GPUI Photos workspace, backed by the existing versioned DB cache and desktop action service.

#![forbid(unsafe_code)]
#![cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]

mod faces;
mod state;
mod view;

#[cfg(test)]
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
mod ui_tests;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AppContext as _, Context, Entity, FocusHandle, Focusable as _, RenderImage, ScrollHandle,
    Subscription, WeakFocusHandle, Window,
};
use gpui_component::{
    WindowExt as _,
    dialog::DialogId,
    input::{InputEvent, InputState},
};
use w2g_core::net::sina_cdn::ThumbSize;
use w2g_core::shutdown::StopEvent;
use w2g_db::ReadOnlyPool;
use w2g_db::queries::{AlbumRow, PhotoAccount, PhotoDetail, PhotoItem, PhotosPage};
use w2g_db::records::CoverSlotSnapshot;
use w2g_desktop::dashboard_cache::DashboardState;
use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio_core::{
    input::content_viewport,
    locale::{cover_apply_failed, message, tr},
    notices::{NoticeEvent, NoticeLevel, NoticeSource, NoticeText},
    theme::init_kit,
    thumbnails::{cdn_fetcher, load_thumbnail},
};
use w2g_sync::maint::photo_actions::{
    PhotoActionKind, PhotoActionOutcome, PhotoActionSummary, PhotoCleanupPreview,
    preview_photo_cleanup,
};
use w2g_sync::maint::set_covers::ExactCoverScope;

pub use w2g_studio_core::route::PHOTO_STATUSES as STATUSES;

const THUMB_WORKERS: usize = 4;
const MAX_THUMB_CACHE: usize = 256;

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

#[doc(hidden)]
pub struct LoupeDetailsScroll {
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub handle: ScrollHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    handle: ScrollHandle,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub actions: [FocusHandle; 2],
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    actions: [FocusHandle; 2],
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub copies: [FocusHandle; 3],
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    copies: [FocusHandle; 3],
}

impl std::fmt::Debug for LoupeDetailsScroll {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoupeDetailsScroll").finish_non_exhaustive()
    }
}

impl LoupeDetailsScroll {
    // The detail panel's children are heading, summary, actions, metadata, then copy rows.
    const ACTIONS_ROW: usize = 2;
    const FIRST_COPY_ROW: usize = 4;

    fn new(
        window: &mut Window,
        cx: &mut Context<'_, PhotosPane>,
        subscriptions: &mut Vec<Subscription>,
    ) -> Self {
        let actions = std::array::from_fn(|_| cx.focus_handle().tab_stop(true));
        let copies = std::array::from_fn(|_| cx.focus_handle().tab_stop(true));
        for handle in &actions {
            subscriptions.push(cx.on_focus(handle, window, |pane, window, cx| {
                pane.reveal_loupe_details_row(Self::ACTIONS_ROW, window, cx);
            }));
        }
        for (index, handle) in copies.iter().enumerate() {
            subscriptions.push(cx.on_focus(handle, window, move |pane, window, cx| {
                pane.reveal_loupe_details_row(Self::FIRST_COPY_ROW + index, window, cx);
            }));
        }
        Self {
            handle: ScrollHandle::new(),
            actions,
            copies,
        }
    }
}

type ThumbResult = Result<Arc<RenderImage>, String>;

#[doc(hidden)]
pub struct CleanupReview {
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub id: u64,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    id: u64,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub kind: PhotoActionKind,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    kind: PhotoActionKind,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub hidden: usize,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    hidden: usize,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub result: Option<Result<PhotoCleanupPreview, String>>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    result: Option<Result<PhotoCleanupPreview, String>>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub scroll: ScrollHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    scroll: ScrollHandle,
}

impl std::fmt::Debug for CleanupReview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CleanupReview")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// Keep the result semantic until paint: a worker has no window locale, and the
/// user can change languages while the result is still visible.
enum CoverPickResult {
    Moved,
    NoDestination(String),
    NoMatch(String),
    Applying(String),
    ApplyFailed { album: String, detail: String },
    PickFailed(String),
}

impl CoverPickResult {
    fn text(&self) -> String {
        match self {
            Self::Moved => {
                tr("The photo moved to another album. No remote cover change was started.")
                    .to_owned()
            }
            Self::NoDestination(album) => message(
                "Cover picked for {}; no Google Photos destination was saved when opened.",
                &[album],
            ),
            Self::NoMatch(album) => message(
                "Cover picked for {}; the photo has no saved Google Photos match key.",
                &[album],
            ),
            Self::Applying(album) => message("Cover picked for {}; applying", &[album]),
            Self::ApplyFailed { album, detail } => cover_apply_failed(album, detail),
            Self::PickFailed(detail) => message("Could not pick this cover: {}", &[detail]),
        }
    }
}

#[doc(hidden)]
pub struct LoupeSurface {
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub id: DialogId,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    id: DialogId,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub host_focus: Option<FocusHandle>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    host_focus: Option<FocusHandle>,
    _host_redirect: Option<Subscription>,
}

impl std::fmt::Debug for LoupeSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoupeSurface").finish_non_exhaustive()
    }
}

#[derive(Default)]
#[doc(hidden)]
pub struct Loupe {
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub target: Option<PhotoKey>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    target: Option<PhotoKey>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub detail: Option<PhotoDetail>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    detail: Option<PhotoDetail>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub cover_slot: Option<CoverSlotSnapshot>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    cover_slot: Option<CoverSlotSnapshot>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub preview: Option<ThumbResult>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    preview: Option<ThumbResult>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub error: Option<String>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    error: Option<String>,
    cover_result: Option<CoverPickResult>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub cover_busy: bool,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    cover_busy: bool,
    version: u64,
}

impl std::fmt::Debug for Loupe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Loupe")
            .field("target", &self.target)
            .field("cover_busy", &self.cover_busy)
            .finish_non_exhaustive()
    }
}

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

impl PhotosPane {
    pub fn new(runtime: DesktopRuntime, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        init_kit(cx);
        let note = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Find by note…")));
        let jump = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("1")
                .placeholder(tr("Page"))
        });
        let mut subscriptions = vec![
            cx.subscribe_in(
                &note,
                window,
                |this, field, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => this.note_changed(field, window, cx),
                    InputEvent::PressEnter {
                        secondary: false,
                        shift: false,
                    } => this.submit_note(field, window, cx),
                    _ => {}
                },
            ),
            cx.subscribe_in(&jump, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(
                    event,
                    InputEvent::PressEnter {
                        secondary: false,
                        shift: false,
                    }
                ) {
                    this.jump_to_page(window, cx);
                }
            }),
        ];
        let pickers = PhotoPickers::new(window, cx, &mut subscriptions);
        let data = Arc::new(DashboardState::new(
            runtime.db_path().to_path_buf(),
            cdn_fetcher(&runtime),
        ));
        let loupe_reader = ReadOnlyPool::with_actor(runtime.db_path(), "studio-loupe");
        let loupe_details_scroll = LoupeDetailsScroll::new(window, cx, &mut subscriptions);
        // The route owns the initial query. Seed its page size before either a
        // scoped route or the first frame can submit work for the wrong page.
        let viewport = content_viewport(window);
        let (columns, rows, _, _) =
            gallery_metrics(f32::from(viewport.width), f32::from(viewport.height));
        Self {
            runtime,
            data,
            loupe_reader,
            filters: Filters {
                per_page: columns * rows,
                ..Filters::default()
            },
            page: None,
            loading: false,
            retaining_refresh: false,
            error: None,
            query_id: 0,
            search_id: 0,
            visible_columns: 0,
            prefetched_query: None,
            albums: Vec::new(),
            users: Vec::new(),
            picker_choices: PickerChoices::Loading,
            note,
            pickers,
            jump,
            picker_choices_revision: 0,
            selection: Selection::default(),
            workspace_active: true,
            workspace_generation: 0,
            cleanup_review: None,
            #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
            cleanup_preview_gate: None,
            #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
            action_gate: None,
            cleanup_id: 0,
            busy: false,
            loupe: Loupe::default(),
            preview_active: false,
            preview_pending: None,
            focus: cx.focus_handle(),
            loupe_focus: cx.focus_handle(),
            cleanup_focus: cx.focus_handle(),
            cleanup_cancel: cx.focus_handle().tab_stop(true),
            cleanup_triggers: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            cleanup_dialog_id: None,
            gallery_scroll: ScrollHandle::new(),
            wide_gallery_chrome: None,
            body_scroll: ScrollHandle::new(),
            loupe_details_scroll,
            loupe_opener: None,
            loupe_surface: None,
            thumbnails: HashMap::new(),
            queue: VecDeque::new(),
            fetching: HashSet::new(),
            face_attempted: HashSet::new(),
            face_busy: false,
            stop: Arc::new(StopEvent::new()),
            _subscriptions: subscriptions,
        }
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.loading {
            self.load(true, window, cx);
            // A settled empty page is still a successful result for this query.
            self.retaining_refresh = self.page.is_some();
        }
    }

    pub fn show_album(&mut self, name: String, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.reset(window, cx);
        self.filters.album = name;
        self.load(true, window, cx);
    }

    pub fn show_status(&mut self, status: String, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.reset(window, cx);
        self.filters.status = status;
        self.load(true, window, cx);
    }

    fn reset(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.filters = Filters {
            per_page: self.filters.per_page,
            ..Filters::default()
        };
        self.note
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.search_id = self.search_id.wrapping_add(1);
        self.selection.clear();
        self.close_review(window, cx);
        self.reset_scroll();
        self.dismiss_loupe(window, cx);
    }

    fn reset_scroll(&self) {
        self.gallery_scroll.set_offset(gpui::Point::default());
        self.body_scroll.set_offset(gpui::Point::default());
    }

    fn note_pending(&self, cx: &Context<'_, Self>) -> bool {
        self.note.read(cx).value().trim() != self.filters.note.trim()
    }

    fn results_loading(&self, cx: &Context<'_, Self>) -> bool {
        self.loading || self.note_pending(cx)
    }

    fn retaining_refresh_results(&self, cx: &Context<'_, Self>) -> bool {
        self.retaining_refresh && !self.note_pending(cx)
    }

    fn note_changed(
        &mut self,
        field: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.search_id = self.search_id.wrapping_add(1);
        let id = self.search_id;
        let text = field.read(cx).value().trim().to_owned();
        cx.notify();
        if self.filters.note.trim() == text.as_str() {
            return;
        }
        let timer = cx.background_executor().timer(Duration::from_millis(250));
        cx.spawn_in(window, async move |this, cx| {
            timer.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.search_id == id && this.filters.note.trim() != text.as_str() {
                    this.filters.note = text;
                    this.change_filter(window, cx);
                }
            });
        })
        .detach();
    }

    fn submit_note(
        &mut self,
        field: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.search_id = self.search_id.wrapping_add(1);
        let text = field.read(cx).value().trim().to_owned();
        if self.filters.note.trim() == text.as_str() {
            cx.notify();
        } else {
            self.filters.note = text;
            self.change_filter(window, cx);
        }
    }

    fn change_filter(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.filters.page = 1;
        self.filters.resize_anchor = 0;
        self.reset_scroll();
        self.load(false, window, cx);
    }

    fn load(&mut self, refresh_choices: bool, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.close_review(window, cx);
        // A resize can supersede the first page query before it returns. Carry
        // unresolved choices into its replacement; a successful empty list is ready.
        let refresh_choices = refresh_choices || self.picker_choices != PickerChoices::Ready;
        if refresh_choices {
            self.picker_choices = PickerChoices::Loading;
        }
        self.query_id = self.query_id.wrapping_add(1);
        let query_id = self.query_id;
        self.loading = true;
        self.retaining_refresh = false;
        self.error = None;
        self.jump.update(cx, |input, cx| {
            input.set_value(self.filters.page.to_string(), window, cx);
        });
        let data = Arc::clone(&self.data);
        let filters = self.filters.clone();
        let task = cx.background_spawn(async move {
            let result = data
                .photos_blocking(&filters.query())
                .map_err(|err| err.to_string());
            let choices = refresh_choices.then(|| {
                (
                    data.albums_blocking(false).ok().map(|v| v.as_ref().clone()),
                    data.photo_accounts_blocking().ok(),
                )
            });
            (result, choices)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (result, choices) = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.query_id != query_id {
                    return;
                }
                if let Some(choices) = choices {
                    this.picker_choices = if let (Some(albums), Some(users)) = choices {
                        this.albums = albums;
                        this.users = users;
                        this.picker_choices_revision = this.picker_choices_revision.wrapping_add(1);
                        PickerChoices::Ready
                    } else {
                        PickerChoices::Unavailable
                    };
                }
                this.loading = false;
                this.retaining_refresh = false;
                match result {
                    Ok(page) => {
                        this.filters.page = page.page;
                        this.jump.update(cx, |input, cx| {
                            input.set_value(page.page.to_string(), window, cx);
                        });
                        this.selection.update_statuses(&page.items);
                        this.page = Some(page);
                        this.prepare_thumbnails(cx);
                    }
                    Err(error) => {
                        this.page = None;
                        this.error = Some(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[must_use]
    pub fn page_items(&self) -> &[PhotoItem] {
        self.page.as_ref().map_or(&[], |page| page.items.as_slice())
    }

    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    fn page_items(&self) -> &[PhotoItem] {
        self.page.as_ref().map_or(&[], |page| page.items.as_slice())
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub fn set_page_for_test(
        &mut self,
        page: i64,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.set_page(page, window, cx);
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub fn focus_search_for_test(&self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.focus_search(window, cx);
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub fn run_action_for_test(
        &mut self,
        kind: PhotoActionKind,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        work: impl FnOnce(DesktopRuntime, &StopEvent) -> Result<PhotoActionSummary, String>
        + Send
        + 'static,
    ) {
        self.run_action(kind, window, cx, work);
    }

    fn set_page(&mut self, page: i64, window: &mut Window, cx: &mut Context<'_, Self>) {
        let pages = self.page.as_ref().map_or(1, |data| data.pages.max(1));
        let chosen = page.clamp(1, pages);
        if chosen != self.filters.page {
            self.filters.page = chosen;
            self.reset_scroll();
            self.load(false, window, cx);
        }
    }

    fn prepare_thumbnails(&mut self, cx: &mut Context<'_, Self>) {
        if self.thumbnails.len() >= MAX_THUMB_CACHE {
            let visible: HashSet<_> = self.page_items().iter().map(photo_key).collect();
            for (_, result) in self.thumbnails.extract_if(|key, _| !visible.contains(key)) {
                if let Ok(image) = result {
                    cx.drop_image(image, None);
                }
            }
            self.face_attempted.retain(|key| visible.contains(key));
        }
        self.queue = self
            .page_items()
            .iter()
            .map(|photo| (photo_key(photo), photo.ext.clone()))
            .filter(|(key, _)| !self.fetching.contains(key) && !self.thumbnails.contains_key(key))
            .collect();
        self.load_next_thumbnails(cx);
        self.backfill_faces(cx);
        self.prefetch_first_row(cx);
    }

    fn retry_thumbnails(&mut self, cx: &mut Context<'_, Self>) {
        self.thumbnails.retain(|_, result| result.is_ok());
        self.prepare_thumbnails(cx);
        cx.notify();
    }

    fn load_next_thumbnails(&mut self, cx: &mut Context<'_, Self>) {
        if !self.workspace_active || self.loading {
            return;
        }
        while self.fetching.len() < THUMB_WORKERS {
            let Some((key, ext)) = self.queue.pop_front() else {
                break;
            };
            self.fetching.insert(key.clone());
            let data = Arc::clone(&self.data);
            let remote = key.1.clone();
            let stop = Arc::clone(&self.stop);
            let task = cx.background_spawn(async move {
                if stop.is_set() {
                    return Err(tr("Thumbnail request cancelled").to_owned());
                }
                load_thumbnail(&data, &remote, Some(&ext), ThumbSize::Grid)
            });
            cx.spawn(async move |this, cx| {
                let result = task.await;
                let _ = this.update(cx, |this, cx| {
                    this.fetching.remove(&key);
                    this.thumbnails.insert(key, result);
                    this.load_next_thumbnails(cx);
                    this.backfill_faces(cx);
                    this.prefetch_first_row(cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn prefetch_first_row(&mut self, cx: &mut Context<'_, Self>) {
        let query = (self.query_id, self.visible_columns);
        if !self.workspace_active
            || self.loading
            || self.visible_columns == 0
            || self.prefetched_query == Some(query)
            || !self.queue.is_empty()
            || !self.fetching.is_empty()
            || !self
                .page
                .as_ref()
                .is_some_and(|page| !page.items.is_empty() && page.page < page.pages)
        {
            return;
        }
        self.prefetched_query = Some(query);
        let data = Arc::clone(&self.data);
        let mut filters = self.filters.clone();
        filters.page = filters.page.saturating_add(1);
        let task = cx.background_spawn(async move { data.photos_blocking(&filters.query()) });
        cx.spawn(async move |this, cx| {
            let Ok(page) = task.await else { return };
            let _ = this.update(cx, |this, cx| {
                if this.query_id != query.0 || this.visible_columns != query.1 {
                    return;
                }
                this.queue.extend(
                    page.items
                        .into_iter()
                        .take(query.1)
                        .map(|photo| (photo_key(&photo), photo.ext))
                        .filter(|(key, _)| {
                            !this.thumbnails.contains_key(key) && !this.fetching.contains(key)
                        }),
                );
                this.load_next_thumbnails(cx);
            });
        })
        .detach();
    }

    fn backfill_faces(&mut self, cx: &mut Context<'_, Self>) {
        if !self.workspace_active || self.face_busy || self.loading {
            return;
        }
        let work: Vec<_> = self
            .page_items()
            .iter()
            .filter_map(|photo| {
                if !photo.has_faces || photo.face_box_norm.is_some() {
                    return None;
                }
                let key = photo_key(photo);
                if self.face_attempted.contains(&key) {
                    return None;
                }
                let image = Arc::clone(self.thumbnails.get(&key)?.as_ref().ok()?);
                Some(faces::FacePreview {
                    key,
                    album: photo.album_name.clone(),
                    image,
                })
            })
            .take(8)
            .collect();
        if work.is_empty() {
            return;
        }
        self.face_attempted
            .extend(work.iter().map(|item| item.key.clone()));
        self.face_busy = true;
        let runtime = self.runtime.clone();
        let stop = Arc::clone(&self.stop);
        let task =
            cx.background_spawn(async move { faces::backfill_existing(&runtime, work, &stop) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.face_busy = false;
                if let Ok(saved) = result
                    && let Some(page) = &mut this.page
                {
                    for face in saved {
                        if let Some(photo) = page
                            .items
                            .iter_mut()
                            .find(|photo| photo.uid == face.uid && photo.pid == face.pid)
                        {
                            photo.face_box_norm = Some(face.bounds);
                        }
                    }
                }
                this.backfill_faces(cx);
                cx.notify();
            });
        })
        .detach();
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[must_use]
    pub fn has_loupe_detail(&self, uid: &str, pid: &str) -> bool {
        self.loupe
            .detail
            .as_ref()
            .is_some_and(|detail| detail.item.uid == uid && detail.item.pid == pid)
    }

    #[must_use]
    pub const fn dialog_is_open(&self) -> bool {
        self.loupe_is_open() || self.cleanup_review.is_some()
    }

    #[must_use]
    pub const fn loupe_is_open(&self) -> bool {
        self.loupe.target.is_some()
    }

    pub fn open_photo(
        &mut self,
        uid: String,
        pid: String,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        // A first-entry deep link also needs a gallery behind its dialog.
        if self.query_id == 0 {
            self.refresh(window, cx);
        }
        self.close_review(window, cx);
        self.loupe_opener = None;
        self.load_loupe_photo(uid, pid, cx);
        self.open_loupe_dialog(window, cx);
    }

    fn open_loupe_dialog(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.loupe_surface.is_none() {
            self.loupe_details_scroll.handle = ScrollHandle::new();
            let pane = cx.weak_entity();
            let previous_focus = window.focused(cx);
            let id = window.open_dialog(cx, move |dialog, window, app| {
                if let Some(pane) = pane.upgrade() {
                    // Observe live pane state: a single dialog survives detail/preview loading.
                    pane.update(app, |pane, cx| pane.loupe_dialog(dialog, window, cx))
                } else {
                    dialog
                }
            });
            // Kit focuses its native host on open or a blocked backdrop click.
            // Keep the Loupe's arrow-key context live when that exact host has
            // focus, without affecting other stacked dialogs or their controls.
            let host_focus = window
                .focused(cx)
                .filter(|host| Some(host) != previous_focus.as_ref());
            let host_redirect = host_focus.as_ref().map(|host| {
                let focus = host.clone();
                cx.on_focus(host, window, move |pane, window, cx| {
                    if pane.loupe_surface.is_some()
                        && focus.is_focused(window)
                        && pane.loupe_focus.is_rendered(window)
                    {
                        pane.loupe_focus.focus(window, cx);
                    }
                })
            });
            self.loupe_surface = Some(LoupeSurface {
                id,
                host_focus,
                _host_redirect: host_redirect,
            });
            cx.emit(PhotoDialogChanged);
        }
        self.loupe_focus.focus(window, cx);
        cx.notify();
    }

    fn reveal_loupe_details_row(&self, row: usize, window: &Window, cx: &Context<'_, Self>) {
        if self.loupe.detail.is_some() {
            // Focus listeners run after prepaint. Request a follow-up frame so
            // the minimal reveal is applied even if there is no further input.
            self.loupe_details_scroll.handle.scroll_to_item(row);
            let pane = cx.entity_id();
            window.on_next_frame(move |_, app| app.notify(pane));
        }
    }

    fn open_photo_from_tile(
        &mut self,
        key: PhotoKey,
        opener: WeakFocusHandle,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(handle) = opener.upgrade().filter(|handle| handle.is_rendered(window)) {
            handle.focus(window, cx);
        }
        self.open_photo(key.0.clone(), key.1.clone(), window, cx);
        self.loupe_opener = Some((key, opener));
    }

    fn step_loupe(&mut self, delta: isize, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some((uid, pid)) = self.neighbour(delta) {
            // The loaded controls unmount while the detail changes. Keep the key
            // dispatch path in the modal without disturbing the persistent header.
            if self
                .loupe_details_scroll
                .actions
                .iter()
                .chain(&self.loupe_details_scroll.copies)
                .any(|handle| handle.is_focused(window))
            {
                self.loupe_focus.focus(window, cx);
            }
            self.load_loupe_photo(uid, pid, cx);
        }
    }

    fn load_loupe_photo(&mut self, uid: String, pid: String, cx: &mut Context<'_, Self>) {
        self.clear_loupe_photo(cx);
        self.loupe.target = Some((uid.clone(), pid.clone()));
        let version = self.loupe.version;
        let reader = self.loupe_reader.clone();
        let db_path = self.runtime.db_path().to_path_buf();
        let task = cx.background_spawn(async move {
            if uid.is_empty() || pid.is_empty() || !db_path.is_file() {
                return Ok(None);
            }
            reader
                .query_photo_detail_with_cover_slot(&uid, &pid)
                .map_err(|err| err.to_string())
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.loupe.version != version {
                    return;
                }
                match result {
                    Ok(Some((detail, cover_slot))) => {
                        this.load_preview(&detail.item, version, cx);
                        this.loupe.detail = Some(detail);
                        this.loupe.cover_slot = cover_slot;
                    }
                    Ok(None) => {
                        this.loupe.error = Some(tr("Photo not found in local state.").to_owned());
                    }
                    Err(error) => this.loupe.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn load_preview(&mut self, photo: &PhotoItem, version: u64, cx: &mut Context<'_, Self>) {
        self.preview_pending = Some((photo.pid.clone(), photo.ext.clone(), version));
        self.drive_preview(cx);
    }

    fn drive_preview(&mut self, cx: &mut Context<'_, Self>) {
        if self.preview_active {
            return;
        }
        let Some((pid, ext, version)) = self.preview_pending.take() else {
            return;
        };
        self.preview_active = true;
        let data = Arc::clone(&self.data);
        let task = cx.background_spawn(async move {
            load_thumbnail(&data, &pid, Some(&ext), ThumbSize::Preview)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.preview_active = false;
                if this.loupe.version == version {
                    this.loupe.preview = Some(result);
                    cx.notify();
                }
                this.drive_preview(cx);
            });
        })
        .detach();
    }

    fn clear_loupe_photo(&mut self, cx: &mut Context<'_, Self>) {
        self.preview_pending = None;
        if let Some(Ok(image)) = self.loupe.preview.take() {
            cx.drop_image(image, None);
        }
        self.loupe = Loupe {
            version: self.loupe.version.wrapping_add(1),
            ..Loupe::default()
        };
    }

    pub fn enter_workspace(&mut self, cx: &mut Context<'_, Self>) {
        if !self.workspace_active {
            self.workspace_active = true;
            self.load_next_thumbnails(cx);
            self.backfill_faces(cx);
            self.prefetch_first_row(cx);
        }
    }

    fn accepts_rendered_action(
        &self,
        generation: u64,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> bool {
        // Shell overlays keep this route active. Invalidate each transition
        // as well as checking active layers: a native surface may open and
        // close before a previous frame's held pointer is released.
        self.workspace_active
            && self.workspace_generation == generation
            && !window.has_active_dialog(cx)
            && !window.has_active_sheet(cx)
    }

    pub fn invalidate_workspace_actions(&mut self, cx: &mut Context<'_, Self>) {
        self.workspace_generation = self.workspace_generation.wrapping_add(1);
        cx.notify();
    }

    pub fn leave_workspace(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        // Pointer dispatch can still use the previous frame after navigation.
        // Re-entering before a paint must not revive one of those listeners.
        self.workspace_active = false;
        self.invalidate_workspace_actions(cx);
        self.close_review(window, cx);
        self.dismiss_loupe(window, cx);
    }

    fn dismiss_loupe(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(surface) = self.loupe_surface.take() else {
            return;
        };
        let opener = self.loupe_opener.take();
        let owned_focus = self.loupe_focus.contains_focused(window, cx)
            || surface
                .host_focus
                .as_ref()
                .is_some_and(|host| host.is_focused(window));
        let id = surface.id;
        drop(surface);
        self.clear_loupe_photo(cx);
        window.close_dialog_by_id(id, cx);
        // Closing a buried dialog must not steal focus from the surface above it.
        if owned_focus {
            let restore = opener
                .filter(|(key, _)| {
                    !self.loading
                        && !self.busy
                        && self.error.is_none()
                        && self
                            .page_items()
                            .iter()
                            .any(|photo| photo.uid == key.0 && photo.pid == key.1)
                })
                .and_then(|(_, handle)| handle.upgrade())
                .filter(|handle| handle.is_rendered(window));
            restore.as_ref().unwrap_or(&self.focus).focus(window, cx);
        }
        cx.emit(PhotoDialogChanged);
        cx.notify();
    }

    fn neighbour(&self, delta: isize) -> Option<PhotoKey> {
        let key = self.loupe.target.as_ref()?;
        let index = self
            .page_items()
            .iter()
            .position(|photo| photo.uid == key.0 && photo.pid == key.1)?;
        self.page_items()
            .get(index.checked_add_signed(delta)?)
            .map(photo_key)
    }

    fn pick_cover(&mut self, cx: &mut Context<'_, Self>) {
        let (Some(detail), Some(expected_slot)) =
            (self.loupe.detail.as_ref(), self.loupe.cover_slot.clone())
        else {
            return;
        };
        let Some(expected_album) = detail.item.album_name.clone() else {
            return;
        };
        if self.loupe.cover_busy {
            return;
        }
        self.loupe.cover_busy = true;
        self.loupe.cover_result = None;
        let version = self.loupe.version;
        let (uid, pid) = photo_key(&detail.item);
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move {
            let target = match runtime.picker().pick_cover_target_if_current_blocking(
                &uid,
                &pid,
                expected_slot.key,
            ) {
                Ok((target, _)) => target,
                Err(error) => return CoverPickResult::PickFailed(error.to_string()),
            };
            if target.logical_album != expected_album {
                return CoverPickResult::Moved;
            }
            let album = target.title;
            if expected_slot.album_id.trim().is_empty() {
                return CoverPickResult::NoDestination(album);
            }
            if target
                .record
                .dedup_key
                .as_deref()
                .is_none_or(|key| key.trim().is_empty())
            {
                return CoverPickResult::NoMatch(album);
            }
            let scope = ExactCoverScope::Pinned {
                name: target.logical_album,
                title: album.clone(),
                album_id: expected_slot.album_id,
                pick: Box::new(target.record),
            };
            let apply = runtime.start_exact_cover_job(scope, false, false);
            match apply {
                Ok(_) => CoverPickResult::Applying(album),
                Err(err) => CoverPickResult::ApplyFailed {
                    album,
                    detail: err.message,
                },
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.loupe.version == version {
                    this.loupe.cover_busy = false;
                    this.loupe.cover_result = Some(result);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn request_action(
        &mut self,
        kind: PhotoActionKind,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.busy || self.loading || self.loupe.target.is_some() || self.cleanup_review.is_some()
        {
            return;
        }
        if matches!(kind, PhotoActionKind::Archive | PhotoActionKind::Trash) {
            self.request_cleanup_review(kind, window, cx);
            return;
        }
        let targets: Vec<_> = self.selection.targets(kind).cloned().collect();
        if targets.is_empty() {
            return;
        }
        // Focus the persistent pane at dispatch, before selection changes
        // remove the clicked action. A later completion must not take focus.
        self.focus.focus(window, cx);
        self.run_action(kind, window, cx, move |runtime, stop| {
            runtime
                .apply_photo_action_sync(kind, targets, Some(stop))
                .map_err(|err| err.message)
        });
    }

    fn request_cleanup_review(
        &mut self,
        kind: PhotoActionKind,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.results_loading(cx) {
            return;
        }
        // Kit buttons don't take focus on pointer down. Explicitly focus the
        // real trigger so Cancel/Escape returns there for either input path.
        let trigger = match kind {
            PhotoActionKind::Trash => &self.cleanup_triggers[0],
            _ => &self.cleanup_triggers[1],
        };
        if trigger.is_rendered(window) {
            trigger.focus(window, cx);
        }
        let targets: Vec<_> = self
            .page_items()
            .iter()
            .map(photo_key)
            .filter(|key| self.selection.selected.contains_key(key))
            .collect();
        let hidden = self.selection.selected.len().saturating_sub(targets.len());
        self.cleanup_id = self.cleanup_id.wrapping_add(1);
        let id = self.cleanup_id;
        let empty = targets.is_empty();
        self.cleanup_review = Some(CleanupReview {
            id,
            kind,
            hidden,
            result: empty.then(|| Err(tr("No selected photos are on this page.").to_owned())),
            scroll: ScrollHandle::new(),
        });
        let pane = cx.weak_entity();
        self.cleanup_dialog_id = Some(window.open_dialog(cx, move |dialog, window, app| {
            if let Some(pane) = pane.upgrade() {
                pane.update(app, |pane, cx| pane.cleanup_dialog(dialog, id, window, cx))
            } else {
                dialog
            }
        }));
        self.cleanup_cancel.focus(window, cx);
        cx.emit(PhotoDialogChanged);
        cx.notify();
        if empty {
            return;
        }
        let db_path = self.runtime.db_path().to_path_buf();
        #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
        let gate = self.cleanup_preview_gate.take();
        let task = cx.background_spawn(async move {
            #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
            if let Some(gate) = gate
                && let Ok(Some(error)) = gate.recv().await
            {
                return Err(error);
            }
            preview_photo_cleanup(&db_path, kind, targets).map_err(|err| err.to_string())
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(review) = this
                    .cleanup_review
                    .as_mut()
                    .filter(|review| review.id == id)
                {
                    review.result = Some(result);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn close_review(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(review) = self.cleanup_review.take() {
            let owned_focus = self.cleanup_focus.contains_focused(window, cx);
            if let Some(id) = self.cleanup_dialog_id.take() {
                window.close_dialog_by_id(id, cx);
            }
            if owned_focus {
                let trigger = match review.kind {
                    PhotoActionKind::Trash => &self.cleanup_triggers[0],
                    _ => &self.cleanup_triggers[1],
                };
                if trigger.is_rendered(window) {
                    trigger.focus(window, cx);
                } else {
                    self.focus.focus(window, cx);
                }
            }
            cx.emit(PhotoDialogChanged);
            cx.notify();
        }
    }

    fn confirm_cleanup(&mut self, id: u64, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.busy || self.results_loading(cx) || self.cleanup_review.as_ref().is_none_or(|review| {
            review.id != id
                || !matches!(&review.result, Some(Ok(preview)) if preview.actionable_count() > 0)
        }) {
            return;
        }
        let Some(CleanupReview {
            kind,
            result: Some(Ok(preview)),
            ..
        }) = self.cleanup_review.take()
        else {
            return;
        };
        // Apply can remove the reviewed action's toolbar button. Unlike
        // Cancel, return focus to the persistent pane immediately so a
        // subsequent navigation or dialog can own focus without interference.
        if let Some(id) = self.cleanup_dialog_id.take() {
            window.close_dialog_by_id(id, cx);
        }
        self.focus.focus(window, cx);
        cx.emit(PhotoDialogChanged);
        self.run_action(kind, window, cx, move |runtime, stop| {
            runtime
                .apply_photo_cleanup_sync(preview, Some(stop))
                .map_err(|err| err.message)
        });
    }

    fn run_action(
        &mut self,
        kind: PhotoActionKind,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        work: impl FnOnce(DesktopRuntime, &StopEvent) -> Result<PhotoActionSummary, String>
        + Send
        + 'static,
    ) {
        self.busy = true;
        cx.emit(NoticeEvent::Clear(NoticeSource::Photos));
        let runtime = self.runtime.clone();
        let stop = Arc::clone(&self.stop);
        #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
        let gate = self.action_gate.take();
        let task = cx.background_spawn(async move {
            #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
            if let Some(gate) = gate
                && gate.recv().await.is_err()
            {
                return Err("Fixture action gate closed".to_owned());
            }
            work(runtime, &stop)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.action_done(kind, result, window, cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn action_done(
        &mut self,
        kind: PhotoActionKind,
        result: Result<PhotoActionSummary, String>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.busy = false;
        let (level, message) = match result {
            Ok(summary) => {
                for item in &summary.items {
                    if item.outcome == PhotoActionOutcome::Applied
                        && let (Some(uid), Some(pid)) = (&item.uid, &item.pid)
                    {
                        self.selection.selected.remove(&(uid.clone(), pid.clone()));
                    }
                }
                let detail = summary.items.iter().find_map(|item| {
                    (item.outcome == PhotoActionOutcome::Failed)
                        .then_some(item.reason.as_deref())
                        .flatten()
                });
                let level = match (summary.applied, summary.has_failures(), summary.skipped) {
                    (0, true, _) => NoticeLevel::Error,
                    (_, true, _) | (_, _, 1..) => NoticeLevel::Warning,
                    _ => NoticeLevel::Success,
                };
                let receipt = NoticeText::PhotoAction {
                    kind,
                    applied: summary.applied,
                    skipped: summary.skipped,
                    failed: summary.failed,
                    detail: detail.map(str::to_owned),
                };
                (level, receipt)
            }
            Err(error) => (NoticeLevel::Error, error.into()),
        };
        cx.emit(NoticeEvent::Show(NoticeSource::Photos, level, message));
        self.load(true, window, cx);
    }

    fn focus_search(&self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.note.read(cx).focus_handle(cx).focus(window, cx);
    }
}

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

// Every Photos-only fixture uses a disposable DB and a local CDN stand-in.
