//! GPUI Photos workspace, backed by the existing versioned DB cache and desktop action service.

mod faces;
mod state;
mod view;

#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
mod first_profile_cleanup;
#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
pub(super) use first_profile_cleanup::run_first_profile_cleanup;
#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
pub(super) use gpui_tests::{require, require_equal};

#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
mod loupe_tests;

use crate::desktop::gpui_ui::{
    locale::{message, tr},
    theme::language,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AppContext as _, Context, Entity, FocusHandle, Focusable as _, RenderImage, ScrollHandle,
    Subscription, WeakFocusHandle, Window,
};
use w2g_core::net::sina_cdn::ThumbSize;
use w2g_core::shutdown::StopEvent;
use w2g_db::ReadOnlyPool;
use w2g_db::queries::{AlbumRow, PhotoAccount, PhotoDetail, PhotoItem, PhotosPage};
use w2g_db::records::CoverSlotSnapshot;
use w2g_sync::maint::photo_actions::{
    PhotoActionKind, PhotoActionOutcome, PhotoActionSummary, PhotoCleanupPreview,
    preview_photo_cleanup,
};
use w2g_sync::maint::set_covers::ExactCoverScope;

use super::notices::{NoticeEvent, NoticeLevel, NoticeSource, NoticeText};
use super::thumbnails::{cdn_fetcher, load_thumbnail};
use crate::desktop::dashboard_cache::DashboardState;
use crate::desktop::runtime::DesktopRuntime;
use gpui_component::{
    WindowExt as _,
    dialog::DialogId,
    input::{InputEvent, InputState},
};
use state::{Filters, PhotoKey, Selection, photo_key};

pub(super) const STATUSES: &[(&str, &str)] = &[
    ("", "All statuses"),
    ("uploaded", "Uploaded"),
    ("pending", "Pending"),
    ("failed", "Failed"),
    ("duplicate", "Duplicate"),
    ("gif", "GIF"),
    ("no_face", "No face"),
    ("multi_face", "Multiple faces"),
    ("invalid_ratio", "Invalid ratio"),
    ("trashed", "Trashed"),
];

const THUMB_WORKERS: usize = 4;
const MAX_THUMB_CACHE: usize = 256;

pub(super) struct PhotoDialogChanged;

struct LoupeDetailsScroll {
    handle: ScrollHandle,
    actions: [FocusHandle; 2],
    copies: [FocusHandle; 3],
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

struct CleanupReview {
    id: u64,
    kind: PhotoActionKind,
    hidden: usize,
    result: Option<Result<PhotoCleanupPreview, String>>,
    scroll: ScrollHandle,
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
            Self::ApplyFailed { album, detail } => rust_i18n::t!(
                "app.photos.cover_apply_failed",
                locale = language().locale_id(),
                album = album,
                detail = detail
            )
            .into_owned(),
            Self::PickFailed(detail) => message("Could not pick this cover: {}", &[detail]),
        }
    }
}

struct LoupeSurface {
    id: DialogId,
    host_focus: Option<FocusHandle>,
    _host_redirect: Option<Subscription>,
}

#[derive(Default)]
struct Loupe {
    target: Option<PhotoKey>,
    detail: Option<PhotoDetail>,
    cover_slot: Option<CoverSlotSnapshot>,
    preview: Option<ThumbResult>,
    error: Option<String>,
    cover_result: Option<CoverPickResult>,
    cover_busy: bool,
    version: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PickerChoices {
    Loading,
    Ready,
    Unavailable,
}

pub(crate) struct PhotosPane {
    runtime: DesktopRuntime,
    data: Arc<DashboardState>,
    loupe_reader: ReadOnlyPool,
    filters: Filters,
    page: Option<PhotosPage>,
    loading: bool,
    retaining_refresh: bool,
    error: Option<String>,
    query_id: u64,
    search_id: u64,
    visible_columns: usize,
    prefetched_query: Option<(u64, usize)>,
    albums: Vec<AlbumRow>,
    users: Vec<PhotoAccount>,
    picker_choices: PickerChoices,
    note: Entity<InputState>,
    pickers: view::PhotoPickers,
    jump: Entity<InputState>,
    picker_choices_revision: u64,
    selection: Selection,
    workspace_active: bool,
    workspace_generation: u64,
    cleanup_review: Option<CleanupReview>,
    #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
    cleanup_preview_gate: Option<async_channel::Receiver<Option<String>>>,
    #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
    action_gate: Option<async_channel::Receiver<()>>,
    cleanup_id: u64,
    busy: bool,
    loupe: Loupe,
    preview_active: bool,
    preview_pending: Option<(String, String, u64)>,
    focus: FocusHandle,
    loupe_focus: FocusHandle,
    cleanup_focus: FocusHandle,
    cleanup_cancel: FocusHandle,
    cleanup_triggers: [FocusHandle; 2],
    cleanup_dialog_id: Option<DialogId>,
    gallery_scroll: ScrollHandle,
    wide_gallery_chrome: Option<gpui::Pixels>,
    body_scroll: ScrollHandle,
    loupe_details_scroll: LoupeDetailsScroll,
    loupe_opener: Option<(PhotoKey, WeakFocusHandle)>,
    loupe_surface: Option<LoupeSurface>,
    fields_disabled: bool,
    thumbnails: HashMap<PhotoKey, ThumbResult>,
    queue: VecDeque<(PhotoKey, String)>,
    fetching: HashSet<PhotoKey>,
    face_attempted: HashSet<PhotoKey>,
    face_busy: bool,
    stop: Arc<StopEvent>,
    _subscriptions: Vec<Subscription>,
}

impl gpui::EventEmitter<PhotoDialogChanged> for PhotosPane {}
impl gpui::EventEmitter<NoticeEvent> for PhotosPane {}

impl PhotosPane {
    pub(crate) fn new(
        runtime: DesktopRuntime,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        super::StudioRoot::init_kit(cx);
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
        let pickers = view::PhotoPickers::new(window, cx, &mut subscriptions);
        let data = Arc::new(DashboardState::new(
            runtime.db_path().to_path_buf(),
            cdn_fetcher(&runtime),
        ));
        let loupe_reader = ReadOnlyPool::with_actor(runtime.db_path(), "studio-loupe");
        let loupe_details_scroll = LoupeDetailsScroll::new(window, cx, &mut subscriptions);
        // The route owns the initial query. Seed its page size before either a
        // scoped route or the first frame can submit work for the wrong page.
        let viewport = super::content_viewport(window);
        let (columns, rows, _, _) =
            view::gallery_metrics(f32::from(viewport.width), f32::from(viewport.height));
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
            #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
            cleanup_preview_gate: None,
            #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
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
            fields_disabled: false,
            thumbnails: HashMap::new(),
            queue: VecDeque::new(),
            fetching: HashSet::new(),
            face_attempted: HashSet::new(),
            face_busy: false,
            stop: Arc::new(StopEvent::new()),
            _subscriptions: subscriptions,
        }
    }

    pub(crate) fn refresh(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.loading {
            self.load(true, window, cx);
            // A settled empty page is still a successful result for this query.
            self.retaining_refresh = self.page.is_some();
        }
    }

    pub(crate) fn show_album(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.reset(window, cx);
        self.filters.album = name;
        self.load(true, window, cx);
    }

    pub(crate) fn show_status(
        &mut self,
        status: String,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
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

    fn page_items(&self) -> &[PhotoItem] {
        self.page.as_ref().map_or(&[], |page| page.items.as_slice())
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

    #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
    pub(super) fn has_loupe_detail(&self, uid: &str, pid: &str) -> bool {
        self.loupe
            .detail
            .as_ref()
            .is_some_and(|detail| detail.item.uid == uid && detail.item.pid == pid)
    }

    pub(super) const fn dialog_is_open(&self) -> bool {
        self.loupe_is_open() || self.cleanup_review.is_some()
    }

    pub(super) const fn loupe_is_open(&self) -> bool {
        self.loupe.target.is_some()
    }

    pub(crate) fn open_photo(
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

    pub(super) fn enter_workspace(&mut self, cx: &mut Context<'_, Self>) {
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

    pub(super) fn invalidate_workspace_actions(&mut self, cx: &mut Context<'_, Self>) {
        self.workspace_generation = self.workspace_generation.wrapping_add(1);
        cx.notify();
    }

    pub(super) fn leave_workspace(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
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
        #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
        let gate = self.cleanup_preview_gate.take();
        let task = cx.background_spawn(async move {
            #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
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
        #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
        let gate = self.action_gate.take();
        let task = cx.background_spawn(async move {
            #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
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

    fn sync_field_availability(&mut self, cx: &mut Context<'_, Self>) {
        let disabled = self.loupe.target.is_some() || self.cleanup_review.is_some();
        if disabled != self.fields_disabled {
            self.fields_disabled = disabled;
            for field in [&self.note, &self.jump] {
                field.update(cx, |input, cx| input.set_disabled(disabled, cx));
            }
        }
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

// Every Photos-only fixture uses a disposable DB and a local CDN stand-in.
#[cfg(all(test, feature = "gpui-ui-test"))]
fn offline_runtime(mut runtime: DesktopRuntime) -> DesktopRuntime {
    struct NoNetwork;
    impl crate::desktop::dashboard_cache::CdnFetcher for NoNetwork {
        fn fetch_bytes(&self, _: &str) -> Result<Vec<u8>, w2g_core::net::sina_cdn::CdnError> {
            Err(w2g_core::net::sina_cdn::CdnError::Fetch(
                "No fixture thumbnail".to_owned(),
            ))
        }
    }
    runtime.fixture_cdn = Some(Arc::new(NoNetwork));
    runtime
}

#[cfg(all(test, feature = "gpui-ui-test"))]
mod gpui_tests {
    use gpui::TestAppContext;
    use w2g_sync::maint::photo_actions::PhotoActionKind;

    use super::*;

    fn mount_photos(
        cx: &mut TestAppContext,
        build: impl FnOnce(&mut Window, &mut Context<'_, PhotosPane>) -> PhotosPane,
    ) -> Result<(Entity<PhotosPane>, &mut gpui::VisualTestContext), String> {
        let (root, cx) = cx.add_window_view(|window, cx| {
            let pane = cx.new(|cx| {
                let mut pane = build(window, cx);
                if pane.query_id == 0 {
                    pane.refresh(window, cx);
                }
                pane
            });
            gpui_component::Root::new(pane, window, cx)
        });
        let pane = root
            .read_with(cx, |root, _| root.view().clone().downcast::<PhotosPane>())
            .map_err(|error| format!("Kit Root did not contain Photos: {error:?}"))?;
        Ok((pane, cx))
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn first_scoped_entry_queries_only_the_requested_album_and_viewport(cx: &mut TestAppContext) {
        use crate::desktop::gpui_ui::{StudioRoot, StudioRoute};
        use gpui::{px, size};
        use w2g_core::config_profiles::AlbumEntry;

        let home = tempfile::tempdir().expect("create synthetic Studio home");
        let path = home.path().join("state.sqlite3");
        let db = w2g_db::SyncDatabase::open(&path).expect("create synthetic library");
        db.albums
            .upsert_album_entry(None, AlbumEntry::new("Bờ biển", vec!["31000".to_owned()]))
            .expect("seed the scoped route");
        drop(db);
        let runtime = offline_runtime(DesktopRuntime::with_credential_store(
            home.path().to_path_buf(),
            home.path().join("config.toml"),
            path,
            Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        ));
        cx.update(StudioRoot::init_kit);
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        let studio = root
            .read_with(cx, |root, _| StudioRoot::entity(root))
            .expect("mount Studio inside Kit");
        cx.simulate_resize(size(px(960.), px(560.)));
        cx.run_until_parked();
        cx.update(|window, app| {
            studio.update(app, |studio, cx| {
                studio.navigate(StudioRoute::PhotosAlbum("Bờ biển".to_owned()), window, cx);
            });
        });
        cx.run_until_parked();
        let pane = studio.read_with(cx, |studio, _| studio.photos.as_ref().unwrap().clone());
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.filters.album, "Bờ biển");
            assert_eq!(pane.picker_choices, PickerChoices::Ready);
            assert_eq!(pane.page.as_ref().unwrap().per_page, pane.filters.per_page);
            assert_eq!(
                pane.query_id, 1,
                "one load generation for first scoped navigation"
            );
        });
    }

    #[gpui::test]
    fn thumbnail_workers_pause_after_leaving_photos_and_resume_on_return(cx: &mut TestAppContext) {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct SyntheticThumbs {
            requests: AtomicUsize,
            png: Vec<u8>,
        }
        impl crate::desktop::dashboard_cache::CdnFetcher for SyntheticThumbs {
            fn fetch_bytes(&self, _: &str) -> Result<Vec<u8>, w2g_core::net::sina_cdn::CdnError> {
                self.requests.fetch_add(1, Ordering::SeqCst);
                Ok(self.png.clone())
            }
        }

        let home = tempfile::tempdir().expect("synthetic cache home");
        let db_path = home.path().join("state.sqlite3");
        drop(w2g_db::SyncDatabase::open(&db_path).unwrap());
        let mut runtime = DesktopRuntime::with_credential_store(
            home.path().to_path_buf(),
            home.path().join("config.toml"),
            db_path,
            Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(360, 360, image::Rgba([72, 81, 90, 255]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let cdn = Arc::new(SyntheticThumbs {
            requests: AtomicUsize::new(0),
            png: png.into_inner(),
        });
        runtime.fixture_cdn = Some(Arc::<SyntheticThumbs>::clone(&cdn));
        cx.update(gpui_component::init);
        let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx))
            .expect("mount Photos");
        cx.run_until_parked();
        cx.update(|window, app| {
            pane.update(app, |pane, cx| {
                pane.queue = (0..18)
                    .map(|i| {
                        (
                            ("fixture".to_owned(), format!("sample-{i}")),
                            ".png".to_owned(),
                        )
                    })
                    .collect();
                pane.load_next_thumbnails(cx);
                assert_eq!(pane.fetching.len(), THUMB_WORKERS);
                pane.leave_workspace(window, cx);
            });
        });
        cx.run_until_parked();
        let retained: usize = pane.read_with(cx, |pane, _| {
            pane.thumbnails
                .values()
                .filter_map(|image| image.as_ref().ok()?.as_bytes(0))
                .map(<[u8]>::len)
                .sum()
        });
        assert_eq!(
            (cdn.requests.load(Ordering::SeqCst), retained),
            (THUMB_WORKERS, THUMB_WORKERS * 360 * 360 * 4),
            "only already-dispatched work may finish while Photos is hidden"
        );
        pane.update(cx, PhotosPane::enter_workspace);
        cx.run_until_parked();
        assert_eq!(cdn.requests.load(Ordering::SeqCst), 18);
    }

    #[gpui::test]
    fn first_resize_carries_unresolved_album_and_uid_choices_into_the_replacement_page(
        cx: &mut TestAppContext,
    ) {
        use w2g_core::config_profiles::AlbumEntry;

        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("state.sqlite3");
        let db = w2g_db::SyncDatabase::open(&db_path).unwrap();
        db.albums
            .upsert_album_entry(
                None,
                AlbumEntry::new("Fixture album", vec!["31000".to_owned()]),
            )
            .unwrap();
        drop(db); // Close the writer before the Photos pane opens the fixture.

        let runtime = offline_runtime(DesktopRuntime::with_credential_store(
            temp.path().to_path_buf(),
            temp.path().join("config.toml"),
            db_path,
            Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        ));
        cx.update(gpui_component::init);
        let (pane, cx) = mount_photos(cx, |window, cx| {
            let mut pane = PhotosPane::new(runtime, window, cx);
            pane.refresh(window, cx);
            assert_eq!(pane.picker_choices, PickerChoices::Loading);
            let first = pane.query_id;
            // Queue the replacement before yielding to either background load.
            assert!(pane.filters.resize_page(4));
            pane.load(false, window, cx);
            assert_ne!(pane.query_id, first);
            pane
        })
        .expect("mount Photos in Kit Root");
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.picker_choices, PickerChoices::Ready);
            assert_eq!(pane.page.as_ref().map(|page| page.total), Some(0));
            assert_eq!(
                pane.albums.first().map(|album| album.album_name.as_str()),
                Some("Fixture album")
            );
            assert_eq!(
                pane.users.first().map(|user| user.uid.as_str()),
                Some("31000")
            );
        });
    }

    #[cfg(debug_assertions)]
    fn note_search_status(
        cx: &mut gpui::VisualTestContext,
    ) -> Result<([String; 2], bool), Box<dyn std::error::Error>> {
        let tree = cx
            .update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                window.debug_a11y_tree_json()
            })
            .ok_or("capture the rendered Photos accessibility tree")?;
        let tree: serde_json::Value = serde_json::from_str(&tree)?;
        let nodes = tree["nodes"].as_object().ok_or("find AccessKit nodes")?;
        let read_label = |id: &'static str| {
            // GPUI stores the Debug form of the leaf ID in the tree snapshot.
            let element_id = format!("{:?}", gpui::ElementId::from(id));
            nodes
                .values()
                .find(|node| {
                    node["element_id"].as_str() == Some(element_id.as_str())
                        && node["aria"]["role"].as_str() == Some("Status")
                })
                .and_then(|node| node["aria"]["label"].as_str())
                .map(str::to_owned)
                .ok_or_else(|| format!("Photos Status node {id} has no accessible label"))
        };
        let labels = [
            read_label("photos-state")?,
            read_label("photos-page-summary")?,
        ];
        let pending = labels[0] == "Loading photos";
        let square = cx.debug_bounds("photos-loading-square");
        if pending != square.is_some()
            || pending != cx.debug_bounds("photos-pending-summary").is_some()
        {
            return Err("gallery/footer skeleton visibility disagrees with loading status".into());
        }
        if square.is_some_and(|bounds| {
            bounds.size.width <= gpui::px(0.) || bounds.size.width != bounds.size.height
        }) {
            return Err("the empty-gallery skeleton is not a nonzero square".into());
        }
        Ok((labels, cx.debug_bounds("clear-note").is_some()))
    }

    #[cfg(debug_assertions)]
    fn check_photos_refresh_interval(
        pane: &Entity<PhotosPane>,
        cx: &mut gpui::VisualTestContext,
        clock: &gpui::BackgroundExecutor,
        refresh_key: &gpui::Keystroke,
        mut check: impl FnMut(&mut gpui::VisualTestContext, bool),
    ) {
        let previous = pane.read_with(cx, |pane, _| pane.query_id);
        cx.update(|window, app| window.dispatch_keystroke(refresh_key.clone(), app));
        pane.read_with(cx, |pane, _| {
            assert!(pane.loading);
            assert_eq!(pane.query_id, previous.wrapping_add(1));
        });
        for _ in 0..256 {
            let pending = pane.read_with(cx, |pane, _| pane.loading);
            check(cx, pending);
            assert_eq!(
                cx.debug_bounds("photos-refresh-loading")
                    .is_some_and(|bounds| {
                        bounds.size.width > gpui::px(0.) && bounds.size.height > gpui::px(0.)
                    }),
                pending,
                "show a visible progress indicator without replacing the settled count"
            );
            if !pending {
                break;
            }
            assert!(
                clock.tick(),
                "the real Photos refresh must still be runnable"
            );
        }
        pane.read_with(cx, |pane, _| {
            assert!(
                !pane.loading && pane.error.is_none(),
                "sample the entire refresh"
            );
            assert_eq!(pane.query_id, previous.wrapping_add(1));
        });
        cx.run_until_parked();
        check(cx, false);
        assert!(cx.debug_bounds("photos-refresh-loading").is_none());
    }

    #[cfg(debug_assertions)]
    fn photos_refresh_summary(
        cx: &mut gpui::VisualTestContext,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let tree = cx
            .update(|window, app| {
                window.refresh();
                window.draw(app).clear(app);
                window.debug_a11y_tree_json()
            })
            .ok_or("render Photos")?;
        let tree: serde_json::Value = serde_json::from_str(&tree)?;
        let id = format!("{:?}", gpui::ElementId::from("photos-page-summary"));
        let nodes = tree["nodes"]
            .as_object()
            .ok_or("find the accessibility node map")?;
        let label = nodes
            .values()
            .find(|node| node["element_id"] == id && node["aria"]["role"] == "Status")
            .and_then(|node| node["aria"]["label"].as_str())
            .ok_or("announce the rendered photo summary")?;
        if cx.debug_bounds("photos-pending-summary").is_some() {
            return Err("retain the settled summary".into());
        }
        Ok(label.to_owned())
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn studio_refresh_keeps_settled_empty_and_populated_photos_visible(cx: &mut TestAppContext) {
        use crate::desktop::gpui_ui::{
            StudioRoot,
            preferences::{Language, Style},
        };
        use gpui::{px, size};

        let home = tempfile::tempdir().unwrap();
        let db_path = home.path().join("state.sqlite3");
        drop(w2g_db::SyncDatabase::open(&db_path).unwrap());
        let runtime = offline_runtime(DesktopRuntime::with_credential_store(
            home.path().to_path_buf(),
            home.path().join("config.toml"),
            db_path.clone(),
            Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        ));
        let clock = cx.executor();
        cx.update(|app| {
            let mut style = Style::current(app);
            style.language = Language::En;
            style.reduce_motion = true;
            app.set_global(style);
        });
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        cx.simulate_accessibility_activation();
        cx.simulate_keystrokes("4");
        cx.run_until_parked();
        let studio = root
            .read_with(cx, |root, _| StudioRoot::entity(root))
            .unwrap();
        let pane = studio.read_with(cx, |studio, _| studio.photos.as_ref().unwrap().clone());

        let refresh_key = gpui::Keystroke::parse(if cfg!(target_os = "macos") {
            "cmd-r"
        } else {
            "ctrl-r"
        })
        .expect("parse Studio refresh shortcut");
        let sizes = [(960., 560.), (1440., 900.)];
        for (width, height) in sizes {
            cx.simulate_resize(size(px(width), px(height)));
            cx.run_until_parked();
            let settled = note_search_status(cx).expect("render the settled empty Photos view");
            assert_eq!(settled.0, ["No photos yet", "0 photos · Page 1 of 1"]);
            let gallery = cx.debug_bounds("photos-gallery").unwrap();
            let footer = cx.debug_bounds("photos-pagination").unwrap();
            check_photos_refresh_interval(&pane, cx, &clock, &refresh_key, |cx, pending| {
                let labels = note_search_status(cx).expect("keep the settled empty Photos view");
                assert_eq!(labels.0[0], "No photos yet");
                assert_eq!(
                    labels.0[1],
                    if pending {
                        "0 photos · Page 1 of 1 · Loading photos…"
                    } else {
                        "0 photos · Page 1 of 1"
                    }
                );
                assert_eq!(cx.debug_bounds("photos-gallery"), Some(gallery));
                assert_eq!(cx.debug_bounds("photos-pagination"), Some(footer));
            });
        }

        let key = photo_key(&make_cleanup_fixture(&db_path).expect("seed one real photo"));
        pane.update(cx, |pane, _| {
            let image = image::RgbaImage::from_pixel(32, 32, image::Rgba([60, 90, 130, 255]));
            pane.thumbnails.insert(
                key.clone(),
                Ok(Arc::new(RenderImage::new([image::Frame::new(image)]))),
            );
        });
        let token = w2g_db::db_version_token(&db_path);
        check_photos_refresh_interval(&pane, cx, &clock, &refresh_key, |cx, pending| {
            if pending {
                let labels = note_search_status(cx)
                    .expect("the previous empty page remains until the new DB read settles");
                assert_eq!(
                    labels.0,
                    ["No photos yet", "0 photos · Page 1 of 1 · Loading photos…"]
                );
            } else {
                assert_eq!(
                    photos_refresh_summary(cx).expect("retain the rendered page summary"),
                    "1 photo · Page 1 of 1"
                );
                assert!(cx.debug_bounds("photos-media-0").is_some());
            }
        });
        click_cleanup_control(cx, "photos-select-0").expect("select the real fixture tile");

        for (width, height) in sizes {
            cx.simulate_resize(size(px(width), px(height)));
            cx.run_until_parked();
            assert_eq!(
                photos_refresh_summary(cx).expect("retain the rendered page summary"),
                "1 photo · Page 1 of 1"
            );
            let media = cx.debug_bounds("photos-media-0").unwrap();
            let footer = cx.debug_bounds("photos-pagination").unwrap();
            check_photos_refresh_interval(&pane, cx, &clock, &refresh_key, |cx, pending| {
                assert_eq!(
                    photos_refresh_summary(cx).expect("retain the rendered page summary"),
                    if pending {
                        "1 photo · Page 1 of 1 · Loading photos…"
                    } else {
                        "1 photo · Page 1 of 1"
                    }
                );
                assert_eq!(cx.debug_bounds("photos-media-0"), Some(media));
                assert_eq!(cx.debug_bounds("photos-pagination"), Some(footer));
                pane.read_with(cx, |pane, _| {
                    assert_eq!(pane.page_items().first().map(photo_key), Some(key.clone()));
                    assert!(pane.selection.selected.contains_key(&key));
                    assert!(pane.thumbnails.get(&key).is_some_and(Result::is_ok));
                });
            });
        }
        assert_eq!(w2g_db::db_version_token(&db_path), token);
    }

    #[cfg(debug_assertions)]
    fn edit_note_during_refresh(
        pane: &Entity<PhotosPane>,
        cx: &mut gpui::VisualTestContext,
        previous: u64,
        edit: gpui::Keystroke,
    ) -> u64 {
        let refresh_query = pane.update_in(cx, |pane, window, cx| {
            pane.refresh(window, cx);
            assert!(pane.loading);
            assert_eq!(pane.query_id, previous.wrapping_add(1));
            pane.query_id
        });
        cx.update(|window, app| window.dispatch_keystroke(edit, app));
        pane.read_with(cx, |pane, app| {
            assert!(pane.loading);
            assert_eq!(pane.note.read(app).value(), "missinga");
        });
        refresh_query
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn compact_note_search_keeps_no_results_pending_until_the_latest_edit_settles(
        cx: &mut TestAppContext,
    ) {
        use crate::desktop::gpui_ui::{
            preferences::{Language, Style},
            theme,
        };

        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("state.sqlite3");
        let item = make_cleanup_fixture(&db_path).expect("seed one uploaded photo");
        let key = photo_key(&item);
        let version = w2g_db::db_version_token(&db_path);
        let runtime = offline_runtime(DesktopRuntime::with_credential_store(
            dir.path().to_path_buf(),
            dir.path().join("config.toml"),
            db_path.clone(),
            Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        ));
        let clock = cx.background_executor.clone();
        cx.update(|cx| {
            gpui_component::init(cx);
            let mut style = Style::current(cx);
            style.language = Language::En;
            style.reduce_motion = true;
            theme::update(cx, style, gpui::WindowAppearance::Dark);
        });
        let (pane, cx) = mount_photos(cx, |window, cx| {
            let mut pane = PhotosPane::new(runtime, window, cx);
            let image = image::RgbaImage::from_pixel(32, 32, image::Rgba([60, 90, 130, 255]));
            let cached = Arc::new(RenderImage::new([image::Frame::new(image)]));
            pane.thumbnails.insert(key.clone(), Ok(cached));
            pane.filters.album = "Album A".to_owned();
            pane.filters.uid = key.0.clone();
            pane.filters.status = "uploaded".to_owned();
            pane.filters.order = w2g_db::queries::PhotoSortOrder::Oldest;
            pane.selection
                .selected
                .insert(key.clone(), "uploaded".to_owned());
            pane.change_filter(window, cx);
            pane
        })
        .expect("mount Photos in Kit Root");
        cx.simulate_resize(gpui::size(gpui::px(960.), gpui::px(560.)));
        cx.simulate_accessibility_activation();
        cx.run_until_parked();

        let status = |cx: &mut gpui::VisualTestContext| {
            note_search_status(cx).expect("read Photos Status labels")
        };
        let settled = (
            ["No photos match these filters", "0 photos · Page 1 of 1"].map(str::to_owned),
            true,
        );
        let pending = (
            ["Loading photos", "Loading photos…"].map(str::to_owned),
            false,
        );
        cx.update(|window, app| {
            pane.update(app, |pane, cx| pane.focus_search(window, cx));
        });
        cx.simulate_input("missing");
        cx.update(|window, app| window.draw(app).clear(app));
        assert!(cx.debug_bounds("photos-media-0").is_some());
        assert!(cx.debug_bounds("photos-loading-square").is_none());
        assert!(cx.debug_bounds("photos-pending-summary").is_some());
        clock.advance_clock(Duration::from_millis(250));
        cx.run_until_parked();
        let first_query = pane.read_with(cx, |pane, _| {
            assert_eq!(pane.filters.note, "missing");
            assert!(!pane.loading && pane.error.is_none());
            assert_eq!(pane.page.as_ref().map(|page| page.total), Some(0));
            pane.query_id
        });
        assert_eq!(status(cx), settled);

        // A real note edit during a same-query refresh must supersede its retained empty result.
        let first_query =
            edit_note_during_refresh(&pane, cx, first_query, gpui::Keystroke::parse("a").unwrap());
        assert_eq!(status(cx), pending);
        assert!(cx.debug_bounds("photos-refresh-loading").is_none());

        clock.advance_clock(Duration::from_millis(150));
        cx.simulate_input("b");
        clock.advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.query_id, first_query);
            assert_eq!(pane.filters.note, "missing");
        });
        assert_eq!(status(cx), pending);

        clock.advance_clock(Duration::from_millis(150));
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.query_id, first_query.wrapping_add(1));
            assert_eq!(pane.filters.note, "missingab");
            assert!(!pane.loading && pane.error.is_none());
            assert_eq!(pane.page.as_ref().map(|page| page.total), Some(0));
        });
        assert_eq!(status(cx), settled);

        cx.simulate_keystrokes("space");
        pane.read_with(cx, |pane, app| {
            assert_eq!(pane.note.read(app).value(), "missingab ");
        });
        assert_eq!(status(cx), settled);
        clock.advance_clock(Duration::from_millis(250));
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.query_id, first_query.wrapping_add(1));
            assert_eq!(pane.filters.note, "missingab");
        });

        let clear = cx.debug_bounds("clear-note").unwrap();
        cx.simulate_click(clear.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        pane.read_with(cx, |pane, app| {
            assert_eq!(pane.filters.album, "Album A");
            assert_eq!(pane.filters.uid, key.0);
            assert_eq!(pane.filters.status, "uploaded");
            assert_eq!(pane.filters.order, w2g_db::queries::PhotoSortOrder::Oldest);
            assert_eq!(pane.note.read(app).value(), "");
            assert!(pane.filters.note.is_empty() && pane.selection.selected.contains_key(&key));
            assert_eq!(pane.page_items().first().map(photo_key), Some(key));
        });
        assert_eq!(w2g_db::db_version_token(&db_path), version);
    }

    #[cfg(debug_assertions)]
    #[track_caller]
    pub(in crate::desktop::gpui_ui) fn require(
        condition: bool,
        expectation: &str,
    ) -> Result<(), String> {
        if condition {
            Ok(())
        } else {
            Err(format!("{}: {expectation}", std::panic::Location::caller()))
        }
    }

    #[cfg(debug_assertions)]
    #[track_caller]
    pub(in crate::desktop::gpui_ui) fn require_equal<L, R>(
        actual: &L,
        expected: &R,
    ) -> Result<(), String>
    where
        L: std::fmt::Debug + PartialEq<R> + ?Sized,
        R: std::fmt::Debug + ?Sized,
    {
        if actual == expected {
            Ok(())
        } else {
            Err(format!(
                "{}: expected {expected:?}, got {actual:?}",
                std::panic::Location::caller()
            ))
        }
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn compact_cleanup_waits_for_the_latest_note_query(cx: &mut TestAppContext) {
        let result = check_latest_note_cleanup(cx);
        assert!(result.is_ok(), "{result:?}");
    }

    #[cfg(debug_assertions)]
    fn check_latest_note_cleanup(
        cx: &mut TestAppContext,
    ) -> Result<(), Box<dyn std::error::Error>> {
        use crate::desktop::gpui_ui::{
            preferences::{Language, Style},
            theme,
        };

        let temp = tempfile::tempdir()?;
        let db_path = temp.path().join("state.sqlite3");
        let keys = seed_note_cleanup(&db_path)?;
        let version = w2g_db::db_version_token(&db_path);
        let runtime = offline_runtime(DesktopRuntime::with_credential_store(
            temp.path().to_path_buf(),
            temp.path().join("config.toml"),
            db_path.clone(),
            Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        ));
        let clock = cx.background_executor.clone();
        cx.update(|cx| {
            gpui_component::init(cx);
            let mut style = Style::current(cx);
            style.language = Language::Vi;
            style.size = 18;
            style.reduce_motion = true;
            theme::update(cx, style, gpui::WindowAppearance::Dark);
        });
        let (settle, gate) = async_channel::bounded(1);
        let (pane, cx) = mount_photos(cx, |window, cx| {
            let mut pane = PhotosPane::new(runtime, window, cx);
            for key in &keys {
                pane.thumbnails
                    .insert(key.clone(), Err("offline fixture thumbnail".to_owned()));
                pane.selection
                    .selected
                    .insert(key.clone(), "uploaded".to_owned());
            }
            pane.cleanup_preview_gate = Some(gate);
            pane
        })?;
        cx.simulate_resize(gpui::size(gpui::px(960.), gpui::px(560.)));
        cx.run_until_parked();
        cx.update(|window, _| require_equal(&window.rem_size(), &gpui::px(18.)))?;
        let selection = pane.read_with(cx, |pane, _| {
            require(
                !pane.loading && pane.error.is_none(),
                "the initial page loaded successfully",
            )?;
            require_equal(&pane.page_items().len(), &2)?;
            Ok::<_, String>(pane.selection.selected.clone())
        })?;
        cx.update(|window, app| pane.update(app, |pane, cx| pane.focus_search(window, cx)));
        cx.simulate_input("ghi chu moi");
        clock.advance_clock(Duration::from_millis(249));
        cx.run_until_parked();
        reject_cleanup_while_note_is_pending(&pane, cx)?;
        require_equal(
            &pane.read_with(cx, |pane, _| pane.selection.selected.clone()),
            &selection,
        )?;
        require_equal(&w2g_db::db_version_token(&db_path), &version)?;

        clock.advance_clock(Duration::from_millis(1));
        cx.run_until_parked();
        review_latest_note_match(&pane, cx, &keys[1], &settle)?;
        require_equal(
            &pane.read_with(cx, |pane, _| pane.selection.selected.clone()),
            &selection,
        )?;
        require_equal(&w2g_db::db_version_token(&db_path), &version)?;
        Ok(())
    }

    #[cfg(debug_assertions)]
    fn seed_note_cleanup(path: &std::path::Path) -> Result<[PhotoKey; 2], w2g_db::DbError> {
        use w2g_core::config_profiles::AlbumEntry;
        use w2g_core::models::PhotoStatus;
        use w2g_db::records::{PhotoRecord, PostRecord};

        let db = w2g_db::SyncDatabase::open(path)?;
        db.albums
            .upsert_album_entry(None, AlbumEntry::new("Album A", vec!["100".to_owned()]))?;
        db.albums.set_album_id("Album A", "saved-fixture")?;
        let pids = ["old-match", "new-match"];
        let mut records = pids.map(|pid| {
            let mut photo = PhotoRecord::new(pid, "post", PhotoStatus::Uploaded);
            photo.dedup_key = Some(format!("dedup-{pid}"));
            photo.media_key = Some(format!("media-{pid}"));
            photo
        });
        records[1].last_error = Some("Ghi chú mới".to_owned());
        db.photos.record_batch_sync(
            "100",
            1,
            &["post"],
            &records,
            Some("Album A"),
            &[PostRecord::new("post")],
        )?;
        Ok(pids.map(|pid| ("100".to_owned(), pid.to_owned())))
    }

    #[cfg(debug_assertions)]
    fn reject_cleanup_while_note_is_pending(
        pane: &Entity<PhotosPane>,
        cx: &mut gpui::VisualTestContext,
    ) -> Result<(), String> {
        let id = pane.read_with(cx, |pane, app| {
            require(
                !pane.loading && pane.filters.note.is_empty(),
                "the old page remains cached until debounce settles",
            )?;
            require_equal(&pane.note.read(app).value().as_ref(), &"ghi chu moi")?;
            require_equal(&pane.page_items().len(), &2)?;
            Ok::<_, String>(pane.cleanup_id)
        })?;
        require(
            cx.debug_bounds("photos-pending-summary").is_some(),
            "pending search is visible",
        )?;
        for (kind, label) in [
            (PhotoActionKind::Archive, tr("Review Archive")),
            (PhotoActionKind::Trash, tr("Review Trash")),
        ] {
            click_cleanup_control(cx, label)?;
            require(
                cx.debug_bounds("cleanup-cancel").is_none(),
                "pending search cannot open cleanup",
            )?;
            // A stale rendered callback must also be rejected by the pane itself.
            cx.update(|window, app| {
                pane.update(app, |pane, cx| pane.request_action(kind, window, cx));
            });
        }
        pane.read_with(cx, |pane, _| {
            require_equal(&pane.cleanup_id, &id)?;
            require(
                pane.cleanup_review.is_none() && !pane.busy,
                "pending search cannot dispatch cleanup",
            )?;
            require(
                pane.cleanup_preview_gate.is_some(),
                "no local review request was started",
            )
        })
    }

    #[cfg(debug_assertions)]
    fn review_latest_note_match(
        pane: &Entity<PhotosPane>,
        cx: &mut gpui::VisualTestContext,
        fresh: &PhotoKey,
        settle: &async_channel::Sender<Option<String>>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        pane.read_with(cx, |pane, _| {
            require_equal(&pane.filters.note, &"ghi chu moi")?;
            require(
                !pane.loading && pane.error.is_none(),
                "the latest page loaded successfully",
            )?;
            require_equal(&pane.page_items().len(), &1)?;
            require_equal(&photo_key(&pane.page_items()[0]), fresh)
        })?;
        require(
            cx.debug_bounds("photos-pending-summary").is_none(),
            "settled query has no pending notice",
        )?;
        click_cleanup_control(cx, tr("Review Trash"))?;
        settle.try_send(None)?;
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            let review = pane
                .cleanup_review
                .as_ref()
                .ok_or("latest note review missing")?;
            let preview = review
                .result
                .as_ref()
                .and_then(|result| result.as_ref().ok())
                .ok_or("latest note preview did not succeed")?;
            require_equal(&review.hidden, &1)
                .map_err(|error| format!("the stale selection stays off this page: {error}"))?;
            require_equal(&preview.actionable_count(), &1)?;
            require_equal(&preview.items().len(), &1)?;
            require_equal(&preview.items()[0].uid.as_deref(), &Some(fresh.0.as_str()))?;
            require_equal(&preview.items()[0].pid.as_deref(), &Some(fresh.1.as_str()))?;
            Ok::<_, String>(())
        })?;
        cx.update(|window, app| {
            pane.update(app, |pane, cx| {
                let id = pane
                    .cleanup_review
                    .as_ref()
                    .ok_or("ready review missing")?
                    .id;
                // A stale Apply callback must stop even with an otherwise valid preview.
                pane.note
                    .update(cx, |input, cx| input.set_value("changed note", window, cx));
                require(
                    pane.results_loading(cx),
                    "the changed input invalidates the review",
                )?;
                pane.confirm_cleanup(id, window, cx);
                require(!pane.busy, "stale Apply must not start an action")?;
                require_equal(
                    &pane.cleanup_review.as_ref().map(|review| review.id),
                    &Some(id),
                )?;
                pane.note
                    .update(cx, |input, cx| input.set_value("ghi chu moi", window, cx));
                Ok::<_, String>(())
            })
        })?;
        click_cleanup_control(cx, "cleanup-cancel")?;
        pane.read_with(cx, |pane, _| {
            require(
                pane.cleanup_review.is_none() && !pane.busy,
                "Cancel closes the review without dispatch",
            )
        })?;
        Ok(())
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn clicking_reset_replaces_an_in_flight_photo_filter_query(cx: &mut TestAppContext) {
        use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput, px, size};

        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let db_path = temp.path().join("state.sqlite3");
        let key = photo_key(&make_cleanup_fixture(&db_path).expect("seed the current photo"));
        let version = w2g_db::db_version_token(&db_path);
        let runtime = offline_runtime(DesktopRuntime::with_credential_store(
            temp.path().to_path_buf(),
            temp.path().join("config.toml"),
            db_path.clone(),
            Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        ));
        cx.update(gpui_component::init);
        let (pane, cx) = mount_photos(cx, |window, cx| {
            let mut pane = PhotosPane::new(runtime, window, cx);
            // Settle the local catalog normally but never ask the CDN for this fixture.
            pane.thumbnails
                .insert(key.clone(), Err("offline fixture".to_owned()));
            pane
        })
        .expect("mount Photos in Kit Root");
        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.run_until_parked();
        pane.update_in(cx, |pane, window, cx| {
            pane.filters.note = "missing note".into();
            pane.note
                .update(cx, |input, cx| input.set_value("missing note", window, cx));
            pane.filters.status = "uploaded".into();
            pane.selection
                .selected
                .insert(key.clone(), "uploaded".to_owned());
            pane.change_filter(window, cx);
        });
        cx.run_until_parked();
        let clear = cx.debug_bounds("clear-note").expect("clear only the note");
        cx.simulate_click(clear.center(), Modifiers::none());
        cx.run_until_parked();
        pane.read_with(cx, |pane, app| {
            assert_eq!(pane.filters.status, "uploaded");
            assert_eq!(pane.note.read(app).value(), "");
            assert!(pane.selection.selected.contains_key(&key));
            assert_eq!(pane.page_items().first().map(photo_key), Some(key.clone()));
        });
        let position = cx
            .debug_bounds("photos-reset-filters")
            .expect("show Reset filters in the wide layout")
            .center();
        cx.update(|window, app| {
            let filtered_query = pane.update(app, |pane, cx| {
                assert!(!pane.loading);
                assert_eq!(pane.page_items().first().map(photo_key), Some(key.clone()));
                pane.selection
                    .selected
                    .insert(key.clone(), "uploaded".to_owned());
                pane.filters.note = "no matching note".to_owned();
                pane.note.update(cx, |input, cx| {
                    input.set_value("no matching note", window, cx);
                });
                pane.change_filter(window, cx);
                assert!(pane.loading);
                pane.query_id
            });
            // VisualTestContext::simulate_click parks after each event, which would settle
            // the first query before release. Deliver both halves in this app update.
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                app,
            );
            window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                }),
                app,
            );
            pane.read_with(app, |pane, app| {
                assert_eq!(pane.query_id, filtered_query.wrapping_add(1));
                assert!(pane.loading);
                assert!(pane.filters.note.is_empty() && pane.note.read(app).value().is_empty());
                assert!(pane.selection.selected.is_empty());
            });
        });
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            assert!(!pane.loading && pane.error.is_none());
            assert_eq!(
                pane.page.as_ref().map(|page| (page.page, page.total)),
                Some((1, 1))
            );
            assert_eq!(pane.page_items().first().map(photo_key), Some(key));
        });
        assert_eq!(w2g_db::db_version_token(&db_path), version);
    }

    #[cfg(debug_assertions)]
    fn populate_grid(
        pane: &mut PhotosPane,
        fixture: &PhotoItem,
    ) -> Result<(), std::num::TryFromIntError> {
        use image::{Frame, Rgba, RgbaImage};

        let per_page = pane.filters.per_page;
        // The actual test window renders a normal page with in-memory pixels
        // instead of asking the CDN to resolve any of the synthetic item keys.
        let items: Vec<_> = [(120, 180), (150, 200), (180, 120)]
            .into_iter()
            .cycle()
            .take(usize::try_from(per_page)?)
            .enumerate()
            .map(|(i, (width, height))| {
                let mut photo = fixture.clone();
                photo.pid = format!("fixture-{i}");
                photo.filename = Some(format!("Ảnh mùa đông 微博精选 {i}.jpg"));
                photo.album_name = Some("Mùa thu Hà Nội 微博精选".to_owned());
                photo.width = Some(i64::from(width));
                photo.height = Some(i64::from(height));
                let image = RgbaImage::from_pixel(width, height, Rgba([60, 90, 130, 255]));
                pane.thumbnails.insert(
                    photo_key(&photo),
                    Ok(Arc::new(RenderImage::new([Frame::new(image)]))),
                );
                photo
            })
            .collect();
        pane.page = Some(PhotosPage {
            items,
            total: per_page * 3,
            page: 1,
            per_page,
            pages: 3,
        });
        Ok(())
    }

    #[cfg(debug_assertions)]
    fn check_grid_position(
        cx: &mut gpui::VisualTestContext,
        select: gpui::Point<gpui::Pixels>,
    ) -> Option<()> {
        let before = cx.debug_bounds("photos-media-0")?;
        for id in ["photos-album", "photos-account"] {
            let trigger = cx.debug_bounds(id)?;
            cx.simulate_click(trigger.center(), gpui::Modifiers::default());
            cx.run_until_parked();
            let picker = cx.debug_bounds("photos-picker-all")?;
            assert!(picker.top() >= trigger.bottom() || picker.bottom() <= trigger.top());
            assert!(picker.left() < trigger.right() && picker.right() >= trigger.left());
            assert_eq!(cx.debug_bounds("photos-media-0"), Some(before));
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            assert!(cx.debug_bounds("photos-picker-all").is_none());
        }
        assert!(cx.debug_bounds("photos-selection-actions").is_none());
        cx.simulate_click(select, gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("photos-selection-actions").is_some());
        assert_eq!(cx.debug_bounds("photos-media-0"), Some(before));
        Some(())
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn studio_photo_grid_renders_square_media_and_first_row_actions(cx: &mut TestAppContext) {
        use crate::desktop::gpui_ui::{StudioRoot, StudioRoute, Workspace};
        use gpui::{Decorations, Tiling, px, size};

        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("empty.sqlite3");
        drop(w2g_db::SyncDatabase::open(&db_path).unwrap());
        let fixture = make_cleanup_fixture(&temp.path().join("fixture.sqlite3"))
            .expect("seed the grid photo");
        let runtime = offline_runtime(DesktopRuntime::with_credential_store(
            temp.path().to_path_buf(),
            temp.path().join("config.toml"),
            db_path,
            Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        ));
        let platform = cx.clone();
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        let studio = root
            .read_with(cx, |root, _| StudioRoot::entity(root))
            .expect("Kit hosts the typed Studio view");
        let handle = cx.update(|window, app| {
            studio.update(app, |studio, cx| {
                studio.navigate(StudioRoute::Workspace(Workspace::Photos), window, cx);
            });
            window.window_handle()
        });
        cx.run_until_parked();
        let pane = studio.read_with(cx, |studio, cx| {
            assert!(studio.dashboard.read(cx).has_loaded_state());
            studio.photos.as_ref().unwrap().clone()
        });
        let four = ("photos-media-3", "photos-select-3");
        let five = ("photos-media-4", "photos-select-4");
        let six = ("photos-media-5", "photos-select-5");
        let seven = ("photos-media-6", "photos-select-6");
        for (width, height, client, compact, (last_tile, last_select)) in [
            (960., 560., false, true, four),
            (1024., 768., false, true, five),
            (1100., 660., false, true, four),
            (1280., 720., false, false, five),
            (1440., 900., false, false, six),
            (1600., 900., false, false, seven),
            (960., 560., true, true, four),
        ] {
            cx.simulate_resize(size(px(width), px(height)));
            platform.simulate_window_decorations_change(
                handle,
                if client {
                    Decorations::Client {
                        tiling: Tiling::default(),
                    }
                } else {
                    Decorations::Server
                },
            );
            cx.run_until_parked();
            pane.update(cx, |pane, cx| {
                assert!(!pane.loading && pane.error.is_none());
                populate_grid(pane, &fixture).expect("valid fixture page size");
                cx.notify();
            });
            cx.run_until_parked();
            let mut bounds = |id| {
                cx.debug_bounds(id)
                    .unwrap_or_else(|| panic!("{width}x{height}: missing rendered {id}"))
            };
            let first = bounds("photos-media-0");
            let last = bounds(last_tile);
            let select = bounds(last_select);
            let body = bounds("photos-body");
            let gallery = bounds("photos-gallery");
            let footer = bounds("photos-pagination");
            let (actual_viewport, scale) =
                cx.update(|window, _| (window.viewport_size(), window.scale_factor()));
            assert_eq!(actual_viewport, size(px(width), px(height)));
            assert!(
                cx.debug_bounds("photos-status").is_some()
                    && cx.debug_bounds("photos-sort").is_some(),
                "unified status and sort pickers should stay visible at {width}x{height}, scale {scale}"
            );
            assert_eq!(first.size.width, first.size.height);
            assert_eq!(first.size, last.size);
            assert_eq!(first.origin.y, last.origin.y);
            assert!(first.origin.x < last.origin.x && last.right() <= body.right());
            assert!(
                select.origin.y >= last.bottom(),
                "{width}x{height}, scale {scale}: Select {select:?} overlaps square media {last:?}"
            );
            assert!(
                select.bottom() <= body.bottom() && select.bottom() <= gallery.bottom(),
                "{width}x{height}, scale {scale}, client {client}, compact {compact}: Select {select:?} is clipped; media {last:?}, gallery {gallery:?}, body {body:?}, footer {footer:?}"
            );
            assert!(
                select.origin.x >= last.origin.x && select.right() <= last.right(),
                "{width}x{height}, scale {scale}: Select {select:?} extends outside its card width {last:?}"
            );
            assert!(footer.origin.y >= body.bottom());
            // Kit's client border is one pixel plus its 20px Linux shadow.
            let frame_bottom = if client {
                if cfg!(target_os = "linux") { 21. } else { 1. }
            } else {
                0.
            };
            assert_eq!(footer.bottom(), px(height - 12. - frame_bottom));
            check_grid_position(cx, select.center())
                .expect("open and close both filters before selecting a photo");
            pane.update(cx, |pane, cx| {
                assert_eq!(pane.selection.selected.len(), 1);
                pane.selection.clear();
                cx.notify();
            });
        }
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn photos_gallery_fills_viewport_height_without_bottom_void(cx: &mut TestAppContext) {
        use crate::desktop::gpui_ui::{StudioRoot, StudioRoute, Workspace};
        use gpui::{px, size};

        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("empty.sqlite3");
        drop(w2g_db::SyncDatabase::open(&db_path).unwrap());
        let fixture = make_cleanup_fixture(&temp.path().join("fixture.sqlite3"))
            .expect("seed the grid photo");
        let runtime = offline_runtime(DesktopRuntime::with_credential_store(
            temp.path().to_path_buf(),
            temp.path().join("config.toml"),
            db_path,
            Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        ));
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        let studio = root
            .read_with(cx, |root, _| StudioRoot::entity(root))
            .expect("Kit hosts the typed Studio view");
        cx.update(|window, app| {
            studio.update(app, |studio, cx| {
                studio.navigate(StudioRoute::Workspace(Workspace::Photos), window, cx);
            });
        });
        cx.run_until_parked();
        let pane = studio.read_with(cx, |studio, _| studio.photos.as_ref().unwrap().clone());
        for (width, height) in [
            (960., 560.),
            (1024., 768.),
            (1100., 720.),
            (1280., 720.),
            (1440., 900.),
            (1600., 900.),
            (1920., 1080.),
        ] {
            cx.simulate_resize(size(px(width), px(height)));
            cx.run_until_parked();
            let (count, query) = pane.update(cx, |pane, cx| {
                populate_grid(pane, &fixture).expect("valid fixture page size");
                cx.notify();
                (pane.page_items().len(), pane.query_id)
            });
            settle_gallery_layout(cx);
            let body = cx.debug_bounds("photos-body").expect("photos body");
            let gallery = cx.debug_bounds("photos-gallery").expect("photos gallery");
            let last_tile = cx
                .debug_bounds("photos-tile-last")
                .expect("last photo tile");
            let (_, _, _, compact) = view::gallery_metrics(width, height);
            let container_bottom = if compact {
                body.bottom()
            } else {
                gallery.bottom()
            };
            let slack = container_bottom - last_tile.bottom();
            if compact {
                assert!(
                    slack <= px(12.),
                    "{width}x{height}: gallery {gallery:?}, body {body:?}, last_tile {last_tile:?}, slack {slack:?} (per_page={count})"
                );
            } else {
                assert!(
                    last_tile.bottom() <= gallery.bottom(),
                    "{width}x{height}: last tile {last_tile:?} overflows gallery {gallery:?} (per_page={count})"
                );
                assert!(
                    slack <= px(64.),
                    "{width}x{height}: gallery {gallery:?}, last_tile {last_tile:?}, slack {slack:?} (per_page={count})"
                );
                let viewport_height =
                    cx.update(|window, _| super::super::content_viewport(window).height);
                pane.read_with(cx, |pane, _| {
                    assert_eq!(
                        pane.wide_gallery_chrome
                            .map(|chrome| viewport_height - chrome),
                        Some(gallery.size.height),
                        "{width}x{height}: fit the rendered gallery instead of estimated chrome"
                    );
                    assert_eq!(
                        pane.query_id, query,
                        "fitting chrome must not query another page"
                    );
                    assert_eq!(pane.page_items().len(), count);
                    assert_eq!(
                        pane.gallery_scroll.max_offset().y,
                        px(0.),
                        "{width}x{height}: wide gallery should fit without vertical scroll"
                    );
                });
            }
        }
        check_photo_notice(cx, &pane, &fixture);
        assert!(
            check_mixed_notice_scrolling(cx, &studio, &pane, &fixture).is_some(),
            "both notices and the compact viewport must be rendered"
        );
    }

    #[cfg(debug_assertions)]
    fn settle_gallery_layout(cx: &mut gpui::VisualTestContext) {
        // TestWindow has no platform frame loop. A resize can already have
        // queued a sample before populated results mounted their selection bar.
        for _ in 0..2 {
            cx.run_until_parked();
            cx.update(|window, app| {
                window.simulate_next_frame(app);
            });
        }
        cx.run_until_parked();
    }

    #[cfg(debug_assertions)]
    fn check_photo_notice(
        cx: &mut gpui::VisualTestContext,
        pane: &Entity<PhotosPane>,
        fixture: &PhotoItem,
    ) {
        use gpui::{px, size};

        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.run_until_parked();
        let populated = pane.update(cx, |pane, cx| {
            let result = populate_grid(pane, fixture);
            cx.notify();
            result
        });
        assert!(populated.is_ok(), "{populated:?}");
        settle_gallery_layout(cx);
        let geometry = |cx: &mut gpui::VisualTestContext| {
            ["photos-gallery", "photos-body", "photos-tile-last"].map(|name| cx.debug_bounds(name))
        };
        let before = geometry(cx);
        assert!(before.iter().all(Option::is_some));
        pane.update(cx, |_, cx| {
            cx.emit(NoticeEvent::Show(
                NoticeSource::Photos,
                NoticeLevel::Warning,
                "Ảnh chưa được chuyển vì thao tác dọn dẹp cần kiểm tra lại. "
                    .repeat(8)
                    .into(),
            ));
        });
        cx.run_until_parked();
        let notice = cx.debug_bounds("studio-notice-photos");
        assert!(notice.is_some_and(|notice| notice.size.height > px(80.)));
        assert_eq!(
            geometry(cx),
            before,
            "the wrapped toast must not move the gallery"
        );
        assert_eq!(
            pane.read_with(cx, |pane, _| pane.gallery_scroll.max_offset().y),
            px(0.)
        );

        let dismiss = cx.debug_bounds("dismiss-studio-notice-photos");
        assert!(dismiss.is_some());
        if let Some(dismiss) = dismiss {
            cx.simulate_click(dismiss.center(), gpui::Modifiers::default());
            cx.run_until_parked();
        }
        assert!(cx.debug_bounds("studio-notice-photos").is_none());
        assert_eq!(geometry(cx), before);

        check_gallery_page_reset_when_scrolled(cx, pane);
        check_photo_pager_with_notice(cx, pane, fixture);
    }

    #[cfg(debug_assertions)]
    fn check_gallery_page_reset_when_scrolled(
        cx: &mut gpui::VisualTestContext,
        pane: &Entity<PhotosPane>,
    ) {
        use gpui::{point, px};

        // Add another set of rendered tiles with distinct keys and existing
        // in-memory thumbnails. The overflow must come from content, not a toast.
        pane.update(cx, |pane, cx| {
            add_fixture_overflow(pane);
            cx.notify();
        });
        cx.run_until_parked();
        let max_scroll = pane.read_with(cx, |pane, _| pane.gallery_scroll.max_offset().y);
        assert!(
            max_scroll > px(0.),
            "extra rendered rows must overflow the gallery"
        );
        pane.update(cx, |pane, cx| {
            pane.gallery_scroll
                .set_offset(point(px(0.), -max_scroll.min(px(120.))));
            cx.notify();
        });
        cx.run_until_parked();
        pane.update_in(cx, |pane, window, cx| {
            assert!(
                pane.gallery_scroll.offset().y < px(0.),
                "a painted frame must be scrolled"
            );
            pane.set_page(2, window, cx);
            assert_eq!(pane.filters.page, 2);
            assert_eq!(pane.gallery_scroll.offset().y, px(0.));
        });
    }

    #[cfg(debug_assertions)]
    fn add_fixture_overflow(pane: &mut PhotosPane) {
        if let Some(page) = &mut pane.page {
            let first_rows = page.items.clone();
            for mut photo in first_rows {
                let thumbnail = pane.thumbnails.get(&photo_key(&photo)).cloned();
                photo.pid += "-overflow";
                if let Some(thumbnail) = thumbnail {
                    pane.thumbnails.insert(photo_key(&photo), thumbnail);
                }
                page.items.push(photo);
            }
        }
    }

    #[cfg(debug_assertions)]
    fn check_photo_pager_with_notice(
        cx: &mut gpui::VisualTestContext,
        pane: &Entity<PhotosPane>,
        fixture: &PhotoItem,
    ) {
        use crate::desktop::gpui_ui::{preferences::Style, theme};
        use gpui::{px, size};

        cx.simulate_resize(size(px(960.), px(560.)));
        cx.update(|window, app| {
            let mut style = Style::current(app);
            style.size = 18;
            style.reduce_motion = true;
            theme::update(app, style, window.appearance());
        });
        cx.run_until_parked();
        let populated = pane.update_in(cx, |pane, window, cx| {
            pane.filters.page = 1;
            let result = populate_grid(pane, fixture);
            pane.jump
                .update(cx, |jump, cx| jump.set_value("2", window, cx));
            cx.emit(NoticeEvent::Show(
                NoticeSource::Photos,
                NoticeLevel::Success,
                "Photos checked and updated.".into(),
            ));
            cx.notify();
            result
        });
        assert!(populated.is_ok(), "{populated:?}");
        cx.run_until_parked();
        let notice = cx.debug_bounds("studio-notice-photos");
        let pager = cx.debug_bounds("photos-pagination");
        assert!(
            notice
                .zip(pager)
                .is_some_and(|(n, p)| n.bottom() < p.origin.y)
        );
        let before = pane.read_with(cx, |pane, cx| {
            assert_eq!(pane.filters.page, 1);
            assert_eq!(pane.jump.read(cx).value(), "2");
            pane.query_id
        });
        let go = cx.debug_bounds("photos-page-go");
        assert!(go.is_some());
        if let Some(go) = go {
            cx.simulate_click(go.center(), gpui::Modifiers::default());
            cx.run_until_parked();
        }
        // The empty SQLite fixture can clamp a settled page 2 back to 1,
        // but the clickable Go button must still dispatch a new page query.
        assert_ne!(pane.read_with(cx, |pane, _| pane.query_id), before);
        assert!(cx.debug_bounds("studio-notice-photos").is_some());
    }

    #[cfg(debug_assertions)]
    fn check_mixed_notice_scrolling(
        cx: &mut gpui::VisualTestContext,
        studio: &Entity<crate::desktop::gpui_ui::StudioRoot>,
        pane: &Entity<PhotosPane>,
        fixture: &PhotoItem,
    ) -> Option<()> {
        use gpui::px;

        // The compact pager check leaves its photo notice showing at 960×560.
        // Emit an older Sync result, then replace the photo result with a
        // longer one so the scrollable receipt and an older dismissal coexist.
        let (dashboard, notices) = studio.read_with(cx, |studio, _| {
            (studio.dashboard.clone(), studio.notices.clone())
        });
        dashboard.update(cx, |_, cx| {
            cx.emit(NoticeEvent::Show(
                NoticeSource::Sync,
                NoticeLevel::Success,
                "Global Sync fixture finished.".into(),
            ));
        });
        let body = pane.update(cx, |pane, cx| {
            pane.filters.page = 1;
            populate_grid(pane, fixture).ok()?;
            add_fixture_overflow(pane);
            cx.emit(NoticeEvent::Show(
                NoticeSource::Photos,
                NoticeLevel::Warning,
                "Photo review found an item that needs a closer look before changing the library. "
                    .repeat(24)
                    .into(),
            ));
            cx.notify();
            Some(pane.body_scroll.clone())
        })?;
        settle_gallery_layout(cx);
        let scroll = notices.read_with(cx, |notices, _| {
            notices.test_message_scroll(NoticeSource::Photos)
        })?;
        let position = cx.debug_bounds("studio-notice-message-photos")?.center();
        cx.simulate_mouse_move(position, None, gpui::Modifiers::none());
        settle_gallery_layout(cx);
        let position = cx.debug_bounds("studio-notice-message-photos")?.center();
        let max_scroll = scroll.max_offset().y;
        assert!(max_scroll > px(0.), "the full receipt exceeds its viewport");
        assert_eq!(scroll.offset().y, px(0.));
        assert!(body.max_offset().y > px(0.), "Photos can also scroll");
        let old_body_offset = body.offset();
        cx.simulate_event(gpui::ScrollEvent {
            position,
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), -max_scroll)),
            modifiers: gpui::Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        settle_gallery_layout(cx);
        assert_eq!(
            scroll.offset().y,
            -max_scroll,
            "the final line is reachable"
        );
        assert_eq!(
            body.offset(),
            old_body_offset,
            "Photos did not take the wheel"
        );

        let dismiss = cx.debug_bounds("dismiss-studio-notice-sync")?.center();
        assert!(cx.update(|window, _| window.fully_visible_bounds().contains(&dismiss)));
        cx.simulate_click(dismiss, gpui::Modifiers::none());
        settle_gallery_layout(cx);
        assert!(cx.debug_bounds("studio-notice-sync").is_none());
        assert!(cx.debug_bounds("studio-notice-photos").is_some());
        Some(())
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn selected_restore_notice_distinguishes_request_acceptance_from_photo_confirmation(
        cx: &mut TestAppContext,
    ) {
        use crate::desktop::gpui_ui::{
            StudioRoot, Workspace, locale,
            preferences::{Language, Style},
            theme,
        };
        use gpui::{px, size};

        let _locale = locale::lock_component_locale_for_test();
        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let db_path = temp.path().join("state.sqlite3");
        w2g_db::SyncDatabase::open(&db_path)
            .expect("create an empty photo catalog")
            .close();
        let version = w2g_db::db_version_token(&db_path);
        let runtime = offline_runtime(DesktopRuntime::with_credential_store(
            temp.path().to_path_buf(),
            temp.path().join("config.toml"),
            db_path.clone(),
            Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        ));
        cx.update(|app| {
            let mut style = Style::current(app);
            style.language = Language::En;
            app.set_global(style);
        });
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
        cx.simulate_resize(size(px(960.), px(560.)));
        cx.simulate_accessibility_activation();
        let studio = root
            .read_with(cx, |root, _| StudioRoot::entity(root))
            .expect("mount Studio inside Kit");
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-j");
        cx.run_until_parked();
        click_cleanup_control(cx, "activity-route-Open trash").expect("open Trash from Activity");
        let pane = studio.read_with(cx, |studio, _| {
            assert_eq!(studio.page, Workspace::Photos);
            assert!(!studio.activity_open);
            studio.photos.clone().expect("open the Photos trash view")
        });
        pane.read_with(cx, |pane, _| assert_eq!(pane.filters.status, "trashed"));

        for (action, accepted_entries, english, vietnamese) in [
            (
                PhotoActionKind::Restore,
                2,
                "Google Photos accepted restore batches without confirming individual photos. Selected entries: 2 in accepted batches; 1 skipped; 1 failed.",
                "Google Photos đã tiếp nhận yêu cầu khôi phục theo lô nhưng chưa xác nhận từng ảnh. Trong các mục đã chọn: 2 thuộc lô đã tiếp nhận, 1 bị bỏ qua, 1 gặp lỗi.",
            ),
            (
                PhotoActionKind::Restore,
                0,
                "No restore request was confirmed. 1 skipped, 1 failed.",
                "Chưa có yêu cầu khôi phục nào được xác nhận. Bỏ qua 1, lỗi 1.",
            ),
            (
                PhotoActionKind::Archive,
                1,
                "Archive: 1 applied, 1 skipped, 1 failed",
                "Lưu trữ: đã áp dụng 1, bỏ qua 1, lỗi 1",
            ),
        ] {
            let summary = synthetic_restore_summary(action, accepted_entries);
            pane.update_in(cx, |pane, window, cx| {
                pane.run_action(action, window, cx, move |_, _| Ok(summary));
            });
            cx.run_until_parked();
            for (language, expected) in [(Language::En, english), (Language::Vi, vietnamese)] {
                let tree = cx
                    .update(|window, app| {
                        let mut style = Style::current(app);
                        style.language = language;
                        theme::update(app, style, window.appearance());
                        window.refresh();
                        window.draw(app).clear(app);
                        window.debug_a11y_tree_json()
                    })
                    .expect("capture the same retained Photos receipt after changing language");
                assert!(cx.debug_bounds("studio-notice-message-photos").is_some());
                assert!(
                    tree.contains(&format!("{expected} • Synthetic batch failure")),
                    "{tree}"
                );
            }
        }

        assert_eq!(w2g_db::db_version_token(&db_path), version);
    }

    #[cfg(debug_assertions)]
    fn synthetic_restore_summary(
        action: PhotoActionKind,
        accepted_entries: usize,
    ) -> PhotoActionSummary {
        use w2g_sync::maint::photo_actions::PhotoActionItemResult;

        let items = [
            ("local-1", PhotoActionOutcome::Applied, None),
            ("local-2", PhotoActionOutcome::Applied, None),
            (
                "skipped",
                PhotoActionOutcome::Skipped,
                Some("Synthetic skip"),
            ),
            (
                "failed",
                PhotoActionOutcome::Failed,
                Some("Synthetic batch failure"),
            ),
        ]
        .into_iter()
        .enumerate()
        .filter(|(offset, (_, outcome, _))| {
            *offset < accepted_entries || *outcome != PhotoActionOutcome::Applied
        })
        .map(|(_, (pid, outcome, reason))| PhotoActionItemResult {
            uid: Some("fixture-account".to_owned()),
            pid: Some(pid.to_owned()),
            post_id: None,
            album: None,
            previous_status: None,
            status: None,
            dedup_key: (outcome == PhotoActionOutcome::Applied)
                .then(|| "fixture-shared-remote-key".to_owned()),
            outcome,
            reason: reason.map(str::to_owned),
        })
        .collect::<Vec<_>>();
        PhotoActionSummary {
            action,
            dry_run: false,
            note: None,
            requested: items.len(),
            eligible: items.len() - 1,
            applied: accepted_entries,
            skipped: 1,
            failed: 1,
            items,
        }
    }

    #[gpui::test]
    fn cleanup_review_excludes_other_pages_and_escape_leaves_selection_unmodified(
        cx: &mut TestAppContext,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("state.sqlite3");
        let runtime = offline_runtime(DesktopRuntime::with_credential_store(
            temp.path().to_path_buf(),
            temp.path().join("config.toml"),
            db_path.clone(),
            Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        ));
        cx.update(gpui_component::init);
        let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx))
            .expect("mount Photos in Kit Root");
        cx.run_until_parked();
        let item = make_cleanup_fixture(&db_path).expect("seed the current photo");
        let version = w2g_db::db_version_token(&db_path);

        for kind in [PhotoActionKind::Archive, PhotoActionKind::Trash] {
            pane.update(cx, |pane, cx| {
                assert!(!pane.loading);
                pane.page = Some(PhotosPage {
                    items: vec![item.clone()],
                    total: pane.filters.per_page + 1,
                    page: 2,
                    per_page: pane.filters.per_page,
                    pages: 2,
                });
                pane.selection
                    .selected
                    .insert(photo_key(&item), "uploaded".to_owned());
                pane.selection.selected.insert(
                    ("200".to_owned(), "off-page".to_owned()),
                    "uploaded".to_owned(),
                );
                cx.notify();
            });
            cx.run_until_parked();
            #[cfg(debug_assertions)]
            {
                assert!(cx.debug_bounds("photos-all-pages").is_some());
                let label = if kind == PhotoActionKind::Archive {
                    "Review Archive"
                } else {
                    "Review Trash"
                };
                for status in ["pending", "trashed", "uploaded"] {
                    pane.update(cx, |pane, cx| {
                        let items = &mut pane.page.as_mut().unwrap().items;
                        items[0].status = status.to_owned();
                        pane.selection.update_statuses(items);
                        cx.notify();
                    });
                    cx.run_until_parked();
                    let button = cx.debug_bounds(label).unwrap();
                    cx.simulate_click(button.center(), gpui::Modifiers::default());
                    cx.run_until_parked();
                    pane.read_with(cx, |pane, _| {
                        assert_eq!(
                            pane.cleanup_review.as_ref().map(|r| r.kind),
                            (status == "uploaded").then_some(kind),
                            "{label} with {status}"
                        );
                    });
                }
            }
            #[cfg(not(debug_assertions))]
            cx.update(|window, app| {
                pane.update(app, |pane, cx| pane.request_action(kind, window, cx));
            });
            cx.run_until_parked();
            pane.read_with(cx, |pane, _| {
                let review = pane.cleanup_review.as_ref().unwrap();
                assert_eq!(review.hidden, 1);
                let preview = review.result.as_ref().unwrap().as_ref().unwrap();
                assert_eq!(preview.actionable_count(), 1);
                assert_eq!(preview.items()[0].pid.as_deref(), Some("current-page"));
            });
            cx.simulate_keystrokes("escape");
            pane.read_with(cx, |pane, _| {
                assert!(pane.cleanup_review.is_none());
                assert!(!pane.busy);
                assert_eq!(pane.selection.selected.len(), 2);
            });
            assert_eq!(w2g_db::db_version_token(&db_path), version);
        }
    }

    #[cfg(debug_assertions)]
    pub(super) fn seed_cleanup_pages(
        path: &std::path::Path,
        per_page: i64,
    ) -> Result<Vec<PhotoKey>, Box<dyn std::error::Error>> {
        use w2g_core::config_profiles::AlbumEntry;
        use w2g_core::models::PhotoStatus;
        use w2g_db::records::{PhotoRecord, PostRecord};

        let db = w2g_db::SyncDatabase::open(path)?;
        db.albums
            .upsert_album_entry(None, AlbumEntry::new("Album A", vec!["100".to_owned()]))?;
        db.albums.set_album_id("Album A", "saved-fixture")?;
        let photos: Vec<_> = (0..=per_page)
            .map(|n| {
                let mut photo =
                    PhotoRecord::new(format!("fixture-{n}"), "post", PhotoStatus::Uploaded);
                photo.dedup_key = Some(format!("dedup-{n}"));
                photo.media_key = Some(format!("media-{n}"));
                photo
            })
            .collect();
        db.photos.record_batch_sync(
            "100",
            1,
            &["post"],
            &photos,
            Some("Album A"),
            &[PostRecord::new("post")],
        )?;
        Ok(photos
            .into_iter()
            .map(|photo| ("100".to_owned(), photo.pid))
            .collect())
    }

    #[cfg(debug_assertions)]
    fn click_cleanup_control(
        cx: &mut gpui::VisualTestContext,
        selector: &'static str,
    ) -> Result<(), String> {
        let bounds = cx
            .debug_bounds(selector)
            .ok_or_else(|| format!("missing {selector}"))?;
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        Ok(())
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn cleanup_review_requires_a_selected_uploaded_photo_on_this_page(cx: &mut TestAppContext) {
        use crate::desktop::gpui_ui::{
            preferences::{Language, Style},
            theme,
        };
        use gpui::{px, size};

        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let db_path = temp.path().join("state.sqlite3");
        drop(w2g_db::SyncDatabase::open(&db_path).expect("create empty fixture database"));
        let runtime = offline_runtime(DesktopRuntime::with_credential_store(
            temp.path().to_path_buf(),
            temp.path().join("config.toml"),
            db_path.clone(),
            Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        ));
        cx.update(gpui_component::init);
        let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx))
            .expect("mount Photos in Kit Root");
        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.update(|window, cx| {
            let mut style = Style::current(cx);
            style.language = Language::En;
            theme::update(cx, style, window.appearance());
        });
        cx.run_until_parked();
        let per_page = pane.read_with(cx, |pane, _| pane.filters.per_page);
        let keys = seed_cleanup_pages(&db_path, per_page).expect("seed both fixture pages");
        let version = w2g_db::db_version_token(&db_path);
        pane.update_in(cx, |pane, window, cx| {
            // Suppress CDN fetches on both pages, including the prefetched page.
            for key in keys {
                pane.thumbnails
                    .insert(key, Err("offline fixture".to_owned()));
            }
            pane.refresh(window, cx);
        });
        cx.run_until_parked();

        let previous = pane.read_with(cx, |pane, _| {
            let snapshot = pane.page.as_ref().expect("read the first fixture page");
            assert_eq!((snapshot.page, snapshot.pages), (1, 2));
            photo_key(&snapshot.items[0])
        });
        click_cleanup_control(cx, "photos-select-0").expect("select a photo on the first page");
        cx.update(|window, app| pane.update(app, |pane, cx| pane.focus.focus(window, cx)));
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-right");
        cx.run_until_parked();

        let (current, review_id) = pane.read_with(cx, |pane, _| {
            let snapshot = pane.page.as_ref().expect("read the second fixture page");
            assert_eq!((snapshot.page, snapshot.items.len()), (2, 1));
            assert_eq!(pane.selection.selected.len(), 1);
            assert!(pane.selection.selected.contains_key(&previous));
            (photo_key(&snapshot.items[0]), pane.cleanup_id)
        });
        assert_ne!(current, previous);

        let actions = [
            (PhotoActionKind::Archive, "Review Archive"),
            (PhotoActionKind::Trash, "Review Trash"),
        ];
        for (_, label) in actions {
            click_cleanup_control(cx, label).expect("click the disabled review control");
            pane.read_with(cx, |pane, _| {
                assert_eq!(
                    pane.cleanup_id, review_id,
                    "{label} must not start a review"
                );
                assert!(pane.cleanup_review.is_none() && !pane.busy);
            });
        }
        assert_eq!(w2g_db::db_version_token(&db_path), version);

        click_cleanup_control(cx, "photos-select-0").expect("select the photo on the second page");
        let selected = pane.read_with(cx, |pane, _| pane.selection.selected.clone());
        assert_eq!(selected.len(), 2);
        assert!(selected.contains_key(&previous) && selected.contains_key(&current));

        for (kind, label) in actions {
            click_cleanup_control(cx, label).expect("open the selected-photo review");
            pane.read_with(cx, |pane, _| {
                let review = pane.cleanup_review.as_ref().expect("open the review");
                assert_eq!(review.kind, kind);
                assert_eq!(review.hidden, 1);
                let preview = review.result.as_ref().unwrap().as_ref().unwrap();
                assert_eq!(preview.actionable_count(), 1);
                assert_eq!(preview.items().len(), 1);
                let item = &preview.items()[0];
                assert_eq!(item.uid.as_deref(), Some(current.0.as_str()));
                assert_eq!(item.pid.as_deref(), Some(current.1.as_str()));
            });
            click_cleanup_control(cx, "cleanup-cancel").expect("cancel the review");
            pane.read_with(cx, |pane, _| {
                assert!(pane.cleanup_review.is_none() && !pane.busy);
                assert_eq!(pane.selection.selected, selected);
            });
            assert_eq!(w2g_db::db_version_token(&db_path), version);
        }
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn cleanup_review_counts_shared_remote_items_and_blocks_hidden_aliases(
        cx: &mut TestAppContext,
    ) {
        use crate::desktop::gpui_ui::{
            locale,
            preferences::{Language, Style},
            theme,
        };
        use gpui::{px, size};

        let _locale = locale::lock_component_locale_for_test();
        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let db_path = temp.path().join("state.sqlite3");
        let keys = seed_cleanup_aliases(&db_path).expect("seed two owners of one remote photo");
        let version = w2g_db::db_version_token(&db_path);
        let runtime = offline_runtime(DesktopRuntime::with_credential_store(
            temp.path().to_path_buf(),
            temp.path().join("config.toml"),
            db_path.clone(),
            Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        ));
        cx.update(gpui_component::init);
        let (pane, cx) = mount_photos(cx, |window, cx| {
            let mut pane = PhotosPane::new(runtime, window, cx);
            for key in &keys {
                pane.thumbnails
                    .insert(key.clone(), Err("offline fixture thumbnail".to_owned()));
            }
            pane
        })
        .expect("mount Photos in Kit Root");
        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| {
            let mut style = Style::current(cx);
            style.language = Language::En;
            theme::update(cx, style, window.appearance());
        });
        cx.run_until_parked();

        click_cleanup_control(cx, "photos-select-0").expect("select the first tracked entry");
        click_cleanup_control(cx, "photos-select-1").expect("select the second tracked entry");
        let selection = pane.read_with(cx, |pane, _| pane.selection.selected.clone());
        assert_eq!(selection.len(), 2);
        assert!(keys.iter().all(|key| selection.contains_key(key)));

        // The hidden entry stays selected globally, but cannot authorize a shared item.
        for (choice, all_visible) in [
            ("photos-picker-choice-Album A", false),
            ("photos-picker-all", true),
        ] {
            click_cleanup_control(cx, "photos-album").expect("open the live album filter");
            click_cleanup_control(cx, choice).expect("change the visible album filter");
            pane.read_with(cx, |pane, _| {
                assert_eq!(pane.selection.selected, selection);
                assert_eq!(pane.page_items().len(), 1 + usize::from(all_visible));
                if !all_visible {
                    assert_eq!(photo_key(&pane.page_items()[0]), keys[0]);
                }
            });
            for (kind, label) in [
                (PhotoActionKind::Archive, "Review Archive"),
                (PhotoActionKind::Trash, "Review Trash"),
            ] {
                click_cleanup_control(cx, label).expect("open the selected-photo review");
                pane.read_with(cx, |pane, _| {
                    let review = pane.cleanup_review.as_ref().expect("review open");
                    assert_eq!(review.kind, kind);
                    assert_eq!(review.hidden, usize::from(!all_visible));
                    let preview = review.result.as_ref().unwrap().as_ref().unwrap();
                    assert_eq!(preview.actionable_count(), usize::from(all_visible));
                    assert_eq!(preview.items().len(), 1 + usize::from(all_visible));
                });
                let tree = cx
                    .update(|window, app| {
                        window.refresh();
                        window.draw(app).clear(app);
                        window.debug_a11y_tree_json()
                    })
                    .expect("capture the actual cleanup review text");
                assert_reviewed_alias_text(&tree, all_visible);
                let action = if kind == PhotoActionKind::Archive {
                    "Archive photos"
                } else {
                    "Move to Trash"
                };
                assert_eq!(review_action_available(&tree, action), Some(all_visible));
                if !all_visible {
                    click_cleanup_control(cx, "cleanup-apply").expect("try the disabled Apply");
                    pane.read_with(cx, |pane, _| {
                        assert!(pane.cleanup_review.is_some() && !pane.busy);
                    });
                }
                click_cleanup_control(cx, "cleanup-cancel").expect("cancel without applying");
                pane.read_with(cx, |pane, _| {
                    assert!(pane.cleanup_review.is_none() && !pane.busy);
                    assert_eq!(pane.selection.selected, selection);
                });
                assert_eq!(w2g_db::db_version_token(&db_path), version);
            }
        }
    }

    #[cfg(debug_assertions)]
    fn assert_reviewed_alias_text(tree: &str, all_visible: bool) {
        if all_visible {
            assert!(tree.contains("1 distinct Google Photos item can be changed."));
            assert!(tree.contains("Album A · 100:alias-a · Ready"));
            assert!(tree.contains("Album B · 200:alias-b · Ready"));
            assert!(!tree.contains("Excluded by filters or on other pages"));
        } else {
            assert!(tree.contains("0 distinct Google Photos items can be changed."));
            assert!(tree.contains("Excluded by filters or on other pages · 1"));
            assert!(tree.contains(
                "Album A · 100:alias-a · Shared with unselected tracked photos in: Album B."
            ));
            assert!(!tree.contains("Album B · 200:alias-b ·"));
        }
    }

    #[cfg(debug_assertions)]
    fn review_action_available(tree: &str, label: &str) -> Option<bool> {
        let tree: serde_json::Value = serde_json::from_str(tree).ok()?;
        let mut matching = tree["nodes"]
            .as_object()?
            .values()
            .map(|node| &node["aria"])
            .filter(|aria| {
                aria["role"].as_str() == Some("Button") && aria["label"].as_str() == Some(label)
            });
        let action = matching.next()?;
        if matching.next().is_some() {
            return None;
        }
        Some(action["on_action"].as_array().is_some_and(|actions| {
            actions
                .iter()
                .any(|action| action.as_str() == Some("Click"))
        }))
    }

    #[cfg(debug_assertions)]
    #[test]
    fn cleanup_review_action_requires_unique_accessible_button() {
        use serde_json::json;

        let label = "Archive photos";
        let mut tree = json!({"nodes": {
            "00-disabled": {"aria": {"role": "Button", "label": label, "on_action": []}},
            "01-other-role": {"aria": {"role": "Text", "label": label, "on_action": ["Click"]}},
            "02-other-label": {"aria": {"role": "Button", "label": "Move to Trash", "on_action": ["Click"]}}
        }});
        assert_eq!(
            review_action_available(&tree.to_string(), label),
            Some(false)
        );
        assert_eq!(review_action_available(&tree.to_string(), "Missing"), None);

        // An enabled duplicate must not be mistaken for an unavailable action.
        tree["nodes"]["99-enabled"] =
            json!({"aria": {"role": "Button", "label": label, "on_action": ["Click"]}});
        assert_eq!(review_action_available(&tree.to_string(), label), None);
        tree["nodes"]
            .as_object_mut()
            .expect("node map")
            .remove("00-disabled");
        assert_eq!(
            review_action_available(&tree.to_string(), label),
            Some(true)
        );
    }

    #[cfg(debug_assertions)]
    fn seed_cleanup_aliases(path: &std::path::Path) -> Result<[PhotoKey; 2], w2g_db::DbError> {
        use w2g_core::config_profiles::AlbumEntry;
        use w2g_core::models::PhotoStatus;
        use w2g_db::records::{PhotoRecord, PostRecord};

        let db = w2g_db::SyncDatabase::open(path)?;
        let entries = [("100", "alias-a", "Album A"), ("200", "alias-b", "Album B")];
        for (uid, pid, album) in entries {
            db.albums
                .upsert_album_entry(None, AlbumEntry::new(album, vec![uid.to_owned()]))?;
            db.albums.set_album_id(album, &format!("saved-{uid}"))?;
            let mut photo = PhotoRecord::new(pid, pid, PhotoStatus::Uploaded);
            photo.taken_ts = Some(1_700_000_000.);
            photo.dedup_key = Some("shared-dedup-fixture".to_owned());
            photo.media_key = Some("shared-media-fixture".to_owned());
            db.photos.record_batch_sync(
                uid,
                1,
                &[pid],
                &[photo],
                Some(album),
                &[PostRecord::new(pid)],
            )?;
        }
        Ok(entries.map(|(uid, pid, _)| (uid.to_owned(), pid.to_owned())))
    }

    pub(super) fn make_cleanup_fixture(
        path: &std::path::Path,
    ) -> Result<PhotoItem, Box<dyn std::error::Error>> {
        make_cleanup_detail_fixture(path).map(|detail| detail.item)
    }

    fn make_cleanup_detail_fixture(
        path: &std::path::Path,
    ) -> Result<PhotoDetail, Box<dyn std::error::Error>> {
        use w2g_core::config_profiles::AlbumEntry;
        use w2g_core::models::PhotoStatus;
        use w2g_db::records::{PhotoRecord, PostRecord};

        let db = w2g_db::SyncDatabase::open(path)?;
        db.albums
            .upsert_album_entry(None, AlbumEntry::new("Album A", vec!["100".to_owned()]))?;
        db.albums.set_album_id("Album A", "saved-fixture")?;
        let mut photo = PhotoRecord::new("current-page", "post", PhotoStatus::Uploaded);
        photo.dedup_key = Some("dedup-fixture".to_owned());
        photo.media_key = Some("media-fixture".to_owned());
        db.photos.record_batch_sync(
            "100",
            1,
            &["post"],
            &[photo],
            Some("Album A"),
            &[PostRecord::new("post")],
        )?;
        // This fixture is installed directly as a loaded page to avoid fetching thumbnails.
        let detail = w2g_db::ReadOnlyDb::open(path)?
            .query_photo_detail("100", "current-page")?
            .ok_or("missing current-page fixture photo")?;
        Ok(detail)
    }

    fn photo_text_values(
        cx: &mut gpui::VisualTestContext,
        language: crate::desktop::gpui_ui::preferences::Language,
        preview_heading: Option<&str>,
    ) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        use crate::desktop::gpui_ui::{preferences::Style, theme};

        let text = cx
            .update(|window, app| {
                let mut style = Style::current(app);
                style.language = language;
                theme::update(app, style, window.appearance());
                window.refresh();
                window.draw(app).clear(app);
                window.debug_a11y_tree_json()
            })
            .ok_or("render Photos accessibility tree")?;
        let tree: serde_json::Value = serde_json::from_str(&text)
            .map_err(|err| format!("parse accessibility tree: {err}"))?;
        let nodes = tree["nodes"].as_object().ok_or("accessibility node map")?;
        if let Some(heading) = preview_heading
            && !nodes
                .values()
                .any(|node| node["aria"]["role"] == "Heading" && node["aria"]["label"] == heading)
        {
            return Err(format!("missing accessible preview heading: {heading}").into());
        }
        Ok(nodes
            .values()
            .filter_map(|node| node["aria"]["value"].as_str().map(str::to_owned))
            .collect())
    }

    fn localized_photo_detail(
        path: &std::path::Path,
    ) -> Result<PhotoDetail, Box<dyn std::error::Error>> {
        let mut detail = make_cleanup_detail_fixture(path)?;
        "shared-pid".clone_into(&mut detail.item.pid);
        detail.item.filename = Some("synthetic-preview.jpg".to_owned());
        detail.item.album_name = Some("Album Alpha".to_owned());
        "no_face".clone_into(&mut detail.item.status);
        detail.screen_name = None;
        "applied".clone_into(&mut detail.item.caption_status);
        detail.caption_attempts = 1;
        Ok(detail)
    }

    fn assert_localized_tile_text(values: &[String], known: &str) {
        assert!(
            values.iter().any(|value| value == "Album Alpha"),
            "{values:?}"
        );
        assert!(
            values.iter().any(|value| value == "Album Beta"),
            "{values:?}"
        );
        assert!(
            values.iter().any(|value| value.starts_with(known)),
            "{values:?}"
        );
        assert!(
            values
                .iter()
                .any(|value| value.starts_with("future status · ")),
            "{values:?}"
        );
        assert!(
            !values.iter().any(|value| value.starts_with("no face · ")),
            "{values:?}"
        );
    }

    #[gpui::test]
    fn photos_tiles_and_loupe_localize_status_without_changing_photo_keys(cx: &mut TestAppContext) {
        use crate::desktop::gpui_ui::{locale, preferences::Language};
        use gpui::{px, size};
        use image::{Frame, Rgba, RgbaImage};

        // These are user/provider values, not templates: interpolation must not rescan them.
        const ALBUM_CANARY: &str = "Đặng %{detail} {}";
        const PROVIDER_CANARY: &str = "sample %{album}";

        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let db_path = temp.path().join("empty.sqlite3");
        drop(w2g_db::SyncDatabase::open(&db_path).expect("create empty db"));
        let detail = localized_photo_detail(&temp.path().join("fixture.sqlite3"))
            .expect("seed an offline photo");
        let runtime = offline_runtime(DesktopRuntime::with_credential_store(
            temp.path().to_path_buf(),
            temp.path().join("config.toml"),
            db_path,
            Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        ));
        let _locale = locale::lock_component_locale_for_test();
        cx.update(gpui_component::init);
        let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx))
            .expect("mount Photos in Kit Root");
        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.simulate_accessibility_activation();
        cx.run_until_parked();

        pane.update(cx, |pane, cx| {
            let first = detail.item.clone();
            let mut second = first.clone();
            second.uid = "200".to_owned();
            second.album_name = Some("Album Beta".to_owned());
            second.status = "future_status".to_owned();
            for item in [&first, &second] {
                let image = RgbaImage::from_pixel(32, 32, Rgba([60, 90, 130, 255]));
                pane.thumbnails.insert(
                    photo_key(item),
                    Ok(Arc::new(RenderImage::new([Frame::new(image)]))),
                );
            }
            pane.page = Some(PhotosPage {
                items: vec![first, second],
                total: 2,
                page: 1,
                per_page: pane.filters.per_page,
                pages: 1,
            });
            cx.notify();
        });
        cx.run_until_parked();

        let languages = [
            (Language::En, "No face · "),
            (Language::Vi, "Không thấy khuôn mặt · "),
        ];
        for (language, known) in languages {
            let values =
                photo_text_values(cx, language, None).expect("read rendered Photos tile text");
            assert_localized_tile_text(&values, known);
        }

        // Render the loaded Loupe without starting a network preview.
        cx.update(|window, app| {
            pane.update(app, |pane, cx| {
                pane.loupe.target = Some(photo_key(&detail.item));
                pane.loupe.detail = Some(detail);
                pane.open_loupe_dialog(window, cx);
                // One completed asynchronous result, painted in both locales.
                pane.loupe.cover_result = Some(CoverPickResult::ApplyFailed {
                    album: ALBUM_CANARY.to_owned(),
                    detail: PROVIDER_CANARY.to_owned(),
                });
                cx.notify();
            });
        });
        for (language, known) in languages {
            let values = photo_text_values(cx, language, Some("synthetic-preview.jpg"))
                .expect("read rendered Loupe text");
            let expected = format!("{known}Album Alpha · 100");
            assert!(values.contains(&expected), "{values:?}");
            let (cover, label, caption) = if language == Language::Vi {
                (
                    format!(
                        "Đã chọn ảnh bìa cho {ALBUM_CANARY}; không thể bắt đầu áp dụng: {PROVIDER_CANARY}"
                    ),
                    "Chú thích",
                    "Đã áp dụng (1 lần thử)",
                )
            } else {
                (
                    format!(
                        "Cover picked for {ALBUM_CANARY}; apply could not start: {PROVIDER_CANARY}"
                    ),
                    "Caption",
                    "Applied (1 attempt)",
                )
            };
            assert!(values.contains(&cover), "{values:?}");
            assert!(values.iter().any(|value| value == label), "{values:?}");
            assert!(values.iter().any(|value| value == caption), "{values:?}");
        }

        pane.read_with(cx, |pane, _| {
            let items = pane.page_items();
            assert_eq!(
                (items[0].status.as_str(), items[1].status.as_str()),
                ("no_face", "future_status")
            );
        });
    }

    #[gpui::test]
    fn thumbnail_cache_evicts_off_page_entries_at_the_limit(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let runtime = offline_runtime(DesktopRuntime::with_credential_store(
            temp.path().to_path_buf(),
            temp.path().join("config.toml"),
            temp.path().join("state.sqlite3"),
            Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        ));
        cx.update(gpui_component::init);
        let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx))
            .expect("mount Photos in Kit Root");
        cx.run_until_parked();
        pane.update(cx, |pane, cx| {
            assert!(pane.page_items().is_empty());
            for n in 0..MAX_THUMB_CACHE - 1 {
                pane.thumbnails.insert(
                    ("fixture-uid".to_owned(), n.to_string()),
                    Err("fixture".to_owned()),
                );
            }
            pane.prepare_thumbnails(cx);
            assert_eq!(pane.thumbnails.len(), MAX_THUMB_CACHE - 1);
            pane.thumbnails.insert(
                ("fixture-uid".to_owned(), "at-limit".to_owned()),
                Err("fixture".to_owned()),
            );
            pane.prepare_thumbnails(cx);
            assert!(pane.thumbnails.is_empty());
            assert!(pane.queue.is_empty());
            assert!(pane.fetching.is_empty());
        });
    }

    #[gpui::test]
    fn pressing_enter_in_note_search_submits_immediately_without_debounce(cx: &mut TestAppContext) {
        use gpui::Focusable as _;

        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let runtime = offline_runtime(DesktopRuntime::with_credential_store(
            temp.path().to_path_buf(),
            temp.path().join("config.toml"),
            temp.path().join("state.sqlite3"),
            Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        ));
        cx.update(gpui_component::init);
        let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx))
            .expect("mount Photos in Kit Root");
        cx.run_until_parked();
        let initial_query_id = pane.read_with(cx, |pane, _| pane.query_id);
        cx.update(|window, app| {
            pane.read(app)
                .note
                .read(app)
                .focus_handle(app)
                .focus(window, app);
        });
        cx.simulate_input("urgent");
        pane.read_with(cx, |pane, _| {
            assert!(
                pane.filters.note.is_empty(),
                "debounce must hold the note filter before Enter"
            );
            assert_eq!(pane.query_id, initial_query_id);
        });
        cx.simulate_keystrokes("enter");
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.filters.note, "urgent");
            assert!(pane.query_id > initial_query_id);
        });
        cx.run_until_parked();
    }
}
