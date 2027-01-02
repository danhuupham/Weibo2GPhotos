use crate::{Filters, PhotoDialogChanged, PhotoKey, PhotosPane, ThumbResult, photo_key};
use gpui::{
    AppContext as _, Context, FocusHandle, RenderImage, ScrollHandle, Subscription,
    WeakFocusHandle, Window,
};
use gpui_component::WindowExt as _;
use gpui_component::dialog::DialogId;
use std::cell::{OnceCell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use w2g_db::queries::PhotoDetail;
use w2g_db::records::CoverSlotSnapshot;
use w2g_studio_core::locale::{cover_apply_failed, message, tr};
use w2g_sync::maint::set_covers::ExactCoverScope;

/// Local lookup errors remain semantic until paint so they follow the window locale.
#[derive(Debug)]
#[doc(hidden)]
pub enum LoupeDetailError {
    Missing,
    LibraryUnavailable,
    Read(String),
}

impl LoupeDetailError {
    pub(super) fn text(&self) -> &str {
        match self {
            Self::Missing => tr("No record of this photo in the library database."),
            Self::LibraryUnavailable => tr("Library database is unavailable."),
            Self::Read(error) => error,
        }
    }
}

struct DetailRequest {
    version: u64,
    key: PhotoKey,
}

#[derive(Default)]
pub(super) struct LoupeReads {
    running: bool,
    pending: Option<DetailRequest>,
    #[cfg(test)]
    pub(super) gate: Option<async_channel::Receiver<()>>,
    #[cfg(test)]
    pub(super) started: usize,
}

pub(super) enum LoupeStep {
    Photo(PhotoKey),
    Page(i64),
}

#[doc(hidden)]
pub struct LoupeDetailsScroll {
    pub(super) album: FocusHandle,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub handle: ScrollHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(super) handle: ScrollHandle,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub actions: [FocusHandle; 3],
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(super) actions: [FocusHandle; 3],
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub copies: [FocusHandle; 3],
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(super) copies: [FocusHandle; 3],
}

impl std::fmt::Debug for LoupeDetailsScroll {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoupeDetailsScroll").finish_non_exhaustive()
    }
}

impl LoupeDetailsScroll {
    // Direct scroll children: heading, summary, actions, basic metadata, post,
    // disclosure, technical metadata, then the three copy rows.
    const ACTIONS_ROW: usize = 2;
    const TECHNICAL_ROW: usize = 5;
    const FIRST_COPY_ROW: usize = 7;

    pub(super) fn new(
        window: &mut Window,
        cx: &mut Context<'_, PhotosPane>,
        subscriptions: &mut Vec<Subscription>,
    ) -> Self {
        let actions = std::array::from_fn(|_| cx.focus_handle().tab_stop(true));
        let copies = std::array::from_fn(|_| cx.focus_handle().tab_stop(true));
        for (index, handle) in actions.iter().enumerate() {
            subscriptions.push(cx.on_focus(handle, window, move |pane, window, cx| {
                let row = if index == 2 {
                    Self::TECHNICAL_ROW
                } else {
                    Self::ACTIONS_ROW
                };
                pane.reveal_loupe_details_row(row, window, cx);
            }));
        }
        for (index, handle) in copies.iter().enumerate() {
            subscriptions.push(cx.on_focus(handle, window, move |pane, window, cx| {
                pane.reveal_loupe_details_row(Self::FIRST_COPY_ROW + index, window, cx);
            }));
        }
        Self {
            album: cx.focus_handle().tab_stop(true),
            handle: ScrollHandle::new(),
            actions,
            copies,
        }
    }
}

/// Keep the result semantic until paint: a worker has no window locale, and the
/// user can change languages while the result is still visible.
pub(super) enum CoverPickResult {
    Moved,
    NoDestination(String),
    NoMatch(String),
    Applying(String),
    ApplyFailed { album: String, detail: String },
    PickFailed(String),
}

impl CoverPickResult {
    pub(super) fn text(&self) -> String {
        match self {
            Self::Moved => {
                tr("The photo moved to another album. No Google Photos cover update was started.")
                    .to_owned()
            }
            Self::NoDestination(album) => message(
                "Saved cover selection for {}. No Google Photos destination was saved when the photo was opened.",
                &[album],
            ),
            Self::NoMatch(album) => message(
                "Saved cover selection for {}. No saved match key for this photo on Google Photos.",
                &[album],
            ),
            Self::Applying(album) => message(
                "Saved cover selection for {}. Google Photos cover update started.",
                &[album],
            ),
            Self::ApplyFailed { album, detail } => cover_apply_failed(album, detail),
            Self::PickFailed(detail) => message("Could not save cover selection: {}", &[detail]),
        }
    }
}

/// The leaving dialog owns the whole former photo, including detail, preview and version.
pub(super) struct LoupeSnapshot {
    pub(super) photo: Loupe,
    pub(super) thumbnail: Option<Arc<RenderImage>>,
    pub(super) scroll: ScrollHandle,
}

#[doc(hidden)]
pub struct LoupeSurface {
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub id: DialogId,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(super) id: DialogId,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub host_focus: Option<FocusHandle>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(super) host_focus: Option<FocusHandle>,
    _host_redirect: Option<Subscription>,
    exit_snapshot: Weak<RefCell<Option<LoupeSnapshot>>>,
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
    pub(super) target: Option<PhotoKey>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub detail: Option<PhotoDetail>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(super) detail: Option<PhotoDetail>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub cover_slot: Option<CoverSlotSnapshot>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(super) cover_slot: Option<CoverSlotSnapshot>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub preview: Option<ThumbResult>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(super) preview: Option<ThumbResult>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub error: Option<LoupeDetailError>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(super) error: Option<LoupeDetailError>,
    tile_album: Option<String>,
    tile_dimensions: Option<(u32, u32)>,
    pub(super) detail_refreshing: bool,
    pub(super) action_revision: u64,
    pub(super) technical_expanded: bool,
    pub(super) media_scroll: ScrollHandle,
    pub(super) fade_preview: bool,
    pub(super) gif_preview: Option<Arc<RenderImage>>,
    pub(super) gif_requested: bool,
    pub(super) gif_failed: bool,
    pub(super) cover_result: Option<CoverPickResult>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub cover_busy: bool,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(super) cover_busy: bool,
    // A turn belongs to this Loupe version, not to any one gallery read.
    pub(super) pending_offset: Option<i64>,
    pub(super) turn_origin: Option<Filters>,
    pub(super) turn_failed: bool,
    pub(super) version: u64,
    pub(super) step_epoch: u64,
    pub(super) step_direction: i8,
}

impl Loupe {
    pub(super) fn album_name(&self) -> Option<&str> {
        match &self.detail {
            Some(detail) => detail.item.album_name.as_deref(),
            None => self.tile_album.as_deref(),
        }
        .filter(|name| !name.trim().is_empty())
    }

    pub(super) fn recorded_dimensions(&self) -> Option<(u32, u32)> {
        self.detail.as_ref().map_or(self.tile_dimensions, |detail| {
            recorded_dimensions(&detail.item)
        })
    }
}

fn recorded_dimensions(photo: &w2g_db::queries::PhotoItem) -> Option<(u32, u32)> {
    let width = u32::try_from(photo.width?).ok()?;
    let height = u32::try_from(photo.height?).ok()?;
    (width > 0 && height > 0).then_some((width, height))
}

impl std::fmt::Debug for Loupe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Loupe")
            .field("target", &self.target)
            .field("cover_busy", &self.cover_busy)
            .finish_non_exhaustive()
    }
}

impl PhotosPane {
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
        self.loupe_is_open() || self.cleanup_dialog.is_some()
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
        self.dismiss_cleanup(window, cx);
        // A first-entry deep link also needs a gallery behind its dialog.
        if self.query_id == 0 {
            self.refresh(window, cx);
        }
        self.loupe_opener = None;
        self.loupe.step_epoch = 0;
        self.loupe.step_direction = 0;
        self.load_loupe_photo(uid, pid, cx);
        self.open_loupe_dialog(window, cx);
    }

    pub(super) fn open_loupe_dialog(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        // An Inspect action can open and close before an in-flight pointer
        // releases. Never let that old gesture commit through the dialog.
        if self.marquee.cancel() {
            cx.notify();
        }
        if self.loupe_surface.is_none() {
            self.loupe_details_scroll.handle = ScrollHandle::new();
            let pane = cx.weak_entity();
            let previous_focus = window.focused(cx);
            let dialog_id = Rc::new(OnceCell::<DialogId>::new());
            let builder_id = Rc::clone(&dialog_id);
            let exit_snapshot = Rc::new(RefCell::new(None::<LoupeSnapshot>));
            let snapshot_handle = Rc::downgrade(&exit_snapshot);
            // Kit's on_close runs at dismissal, not after FadeSlide. The builder is
            // released at actual unmount, including a reversed or instant exit.
            let snapshot_owner = cx.new(|cx| {
                cx.on_release(|snapshot: &mut Rc<RefCell<Option<LoupeSnapshot>>>, cx| {
                    if let Some(snapshot) = snapshot.borrow_mut().take()
                        && let Some(Ok(image)) = snapshot.photo.preview
                    {
                        cx.drop_image(image, None);
                    }
                })
                .detach();
                exit_snapshot
            });
            let id = window.open_dialog(cx, move |dialog, window, app| {
                let (Some(pane), Some(&id)) = (pane.upgrade(), builder_id.get()) else {
                    return dialog;
                };
                let snapshot = Rc::clone(snapshot_owner.read(app));
                pane.update(app, |pane, cx| {
                    pane.loupe_dialog(dialog, id, snapshot, window, cx)
                })
            });
            let _ = dialog_id.set(id);
            // Kit can focus its native host on open or a title-bar click.
            // Keep the Loupe's arrow-key context live when that exact host has
            // focus, without affecting other stacked dialogs or their controls.
            let host_focus = window
                .focused(cx)
                .filter(|host| Some(host) != previous_focus.as_ref());
            let host_redirect = host_focus.as_ref().map(|host| {
                let focus = host.clone();
                cx.on_focus(host, window, move |pane, window, cx| {
                    if window.active_dialog(cx) == Some(id)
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
                exit_snapshot: snapshot_handle,
            });
            cx.emit(PhotoDialogChanged);
        }
        self.loupe_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn toggle_technical_details(&mut self, cx: &mut Context<'_, Self>) {
        self.loupe.technical_expanded = !self.loupe.technical_expanded;
        if self.loupe.technical_expanded {
            // Keep the disclosure in view even when the fields exceed the viewport.
            self.loupe_details_scroll
                .handle
                .scroll_to_top_of_item(LoupeDetailsScroll::TECHNICAL_ROW);
        }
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

    pub(super) fn open_photo_from_tile(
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

    pub(super) fn loupe_is_active(&self, window: &mut Window, cx: &mut gpui::App) -> bool {
        self.loupe_surface
            .as_ref()
            .is_some_and(|surface| window.active_dialog(cx) == Some(surface.id))
    }

    pub(super) fn step_loupe(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.loupe_is_active(window, cx) {
            return;
        }
        if let Some(step) = self.neighbour(delta) {
            self.loupe.turn_failed = false;
            self.loupe.step_epoch = self.loupe.step_epoch.wrapping_add(1);
            self.loupe.step_direction = if delta < 0 { -1 } else { 1 };
            // The loaded controls unmount while the detail changes. Keep the key
            // dispatch path in the modal without disturbing the persistent header.
            if matches!(step, LoupeStep::Page(_))
                || self
                    .loupe_details_scroll
                    .actions
                    .iter()
                    .chain(&self.loupe_details_scroll.copies)
                    .any(|handle| handle.is_focused(window))
            {
                self.loupe_focus.focus(window, cx);
            }
            match step {
                LoupeStep::Photo((uid, pid)) => self.load_loupe_photo(uid, pid, cx),
                LoupeStep::Page(page) => {
                    let Some(displayed) = &self.page else {
                        return;
                    };
                    // The displayed page can have the old batch size after a
                    // failed resize refresh. Resolve its absolute neighbor,
                    // then read that row using the current viewport batch size.
                    let offset = if delta > 0 {
                        (page - 1) * displayed.per_page
                    } else {
                        page * displayed.per_page - 1
                    };
                    self.loupe.pending_offset = Some(offset);
                    self.loupe.turn_origin = Some(self.filters.clone());
                    self.filters.resize_anchor = offset;
                    self.filters.page = offset / self.filters.per_page.max(1) + 1;
                    // Do not reset the old gallery scroll until the new page and
                    // requested photo are both available.
                    self.load(false, window, cx);
                }
            }
        }
    }

    pub(super) fn load_loupe_photo(
        &mut self,
        uid: String,
        pid: String,
        cx: &mut Context<'_, Self>,
    ) {
        let previous = self.take_loupe_photo(cx);
        if let Some(Ok(image)) = previous.preview {
            cx.drop_image(image, None);
        }
        self.loupe.step_epoch = previous.step_epoch;
        self.loupe.step_direction = previous.step_direction;
        if let Some((album, dimensions)) = self
            .page_items()
            .iter()
            .find(|item| item.uid == uid && item.pid == pid)
            .map(|item| (item.album_name.clone(), recorded_dimensions(item)))
        {
            self.loupe.tile_album = album;
            self.loupe.tile_dimensions = dimensions;
        }
        self.loupe.target = Some((uid, pid));
        self.retained_loupe_refresh |= self.retaining_refresh;
        self.loupe.technical_expanded = previous.technical_expanded;
        self.loupe_details_scroll
            .handle
            .set_offset(gpui::Point::default());
        self.refresh_loupe_detail(cx);
        cx.notify();
    }

    pub(super) fn refresh_loupe_detail(&mut self, cx: &mut Context<'_, Self>) {
        let Some(key) = self.loupe.target.clone() else {
            return;
        };
        self.loupe.detail_refreshing = self.loupe.detail.is_some();
        self.loupe_reads.pending = Some(DetailRequest {
            version: self.loupe.version,
            key,
        });
        self.start_loupe_read(cx);
    }

    fn start_loupe_read(&mut self, cx: &mut Context<'_, Self>) {
        if self.loupe_reads.running {
            return;
        }
        let Some(request) = self.loupe_reads.pending.take() else {
            return;
        };
        self.loupe_reads.running = true;
        let reader = self.loupe_reader.clone();
        let db_path = self.runtime.db_path().to_path_buf();
        let version = request.version;
        let (uid, pid) = request.key;
        #[cfg(test)]
        let gate = {
            self.loupe_reads.started += 1;
            self.loupe_reads.gate.take()
        };
        let task = cx.background_spawn(async move {
            #[cfg(test)]
            if let Some(gate) = gate
                && gate.recv().await.is_err()
            {
                return Err(LoupeDetailError::Read(
                    "Fixture detail read failed".to_owned(),
                ));
            }
            if uid.is_empty() || pid.is_empty() {
                return Err(LoupeDetailError::Missing);
            }
            if !db_path
                .try_exists()
                .map_err(|err| LoupeDetailError::Read(err.to_string()))?
            {
                return Err(LoupeDetailError::LibraryUnavailable);
            }
            reader
                .query_photo_detail_with_cover_slot(&uid, &pid)
                .map_err(|err| LoupeDetailError::Read(err.to_string()))?
                .ok_or(LoupeDetailError::Missing)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.loupe_reads.running = false;
                // A replaced request never paints, and only the newest pending
                // selection may start another blocking SQLite read.
                if this.loupe.version == version && this.loupe_reads.pending.is_none() {
                    match result {
                        Ok((detail, cover_slot)) => {
                            // Retire only action identities when their exact data
                            // changes. The image version and scroll stay stable.
                            if this.loupe.cover_slot != cover_slot
                                || this.loupe.detail.as_ref().is_none_or(|previous| {
                                    previous.item.album_name != detail.item.album_name
                                        || previous.item.post_id != detail.item.post_id
                                        || previous.bid != detail.bid
                                        || previous.media_key != detail.media_key
                                        || previous.dedup_key != detail.dedup_key
                                })
                            {
                                this.loupe.action_revision =
                                    this.loupe.action_revision.wrapping_add(1);
                                this.loupe.cover_result = None;
                            }
                            if this.loupe.detail.as_ref().is_some_and(|previous| {
                                crate::previews::preview_key(&previous.item)
                                    != crate::previews::preview_key(&detail.item)
                            }) {
                                this.previews.cancel_selected_gif();
                                if let Some(image) = this.loupe.gif_preview.take() {
                                    cx.drop_image(image, None);
                                }
                                if let Some(Ok(image)) = this.loupe.preview.take() {
                                    cx.drop_image(image, None);
                                }
                                this.loupe.version = this.loupe.version.wrapping_add(1);
                                this.loupe.media_scroll = ScrollHandle::new();
                                this.loupe.gif_requested = false;
                                this.loupe.gif_failed = false;
                                this.loupe.fade_preview = false;
                                this.previews.pending_failures.clear();
                            }
                            this.loupe.detail = Some(detail);
                            this.loupe.cover_slot = cover_slot;
                            this.loupe.error = None;
                            this.queue_nearby_previews(cx);
                        }
                        Err(error) => {
                            // Keep previously displayed information and media,
                            // but disable the cover action until details are current.
                            this.loupe.action_revision = this.loupe.action_revision.wrapping_add(1);
                            this.loupe.cover_slot = None;
                            this.loupe.cover_result = None;
                            this.loupe.error = Some(error);
                        }
                    }
                    // A newly inspected photo can finish its own read before
                    // the retained gallery refresh. Its final detail still
                    // needs reconciliation before the cover action is current.
                    this.loupe.detail_refreshing =
                        this.retained_loupe_refresh && this.loupe.detail.is_some();
                    cx.notify();
                }
                this.start_loupe_read(cx);
            });
        })
        .detach();
    }

    fn take_loupe_photo(&mut self, cx: &mut Context<'_, Self>) -> Loupe {
        self.loupe_reads.pending = None;
        self.previews.cancel_selected_gif();
        // A leaving dialog carries only the still; stop animating and release every atlas frame.
        if let Some(animated) = self.loupe.gif_preview.take() {
            cx.drop_image(animated, None);
        }
        self.previews.nearby.clear();
        self.previews.pending_failures.clear();
        let version = self.loupe.version.wrapping_add(1);
        let action_revision = self.loupe.action_revision.wrapping_add(1);
        std::mem::replace(
            &mut self.loupe,
            Loupe {
                version,
                action_revision,
                ..Loupe::default()
            },
        )
    }

    pub(super) fn loupe_thumbnail(&self) -> Option<&Arc<RenderImage>> {
        self.thumbnails
            .get(self.loupe.target.as_ref()?)?
            .as_ref()
            .ok()
    }

    pub(super) fn dismiss_loupe(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(surface) = self.loupe_surface.take() else {
            return;
        };
        if let Some(origin) = self.loupe.turn_origin.take() {
            self.filters = origin;
            self.query_id = self.query_id.wrapping_add(1);
            self.loading = false;
            self.retaining_refresh = false;
            self.retained_loupe_refresh = false;
            self.prefetched_query = None;
            self.prepare_thumbnails(cx);
        }
        let opener = self.loupe_opener.take();
        let owned_focus = window.active_dialog(cx) == Some(surface.id)
            && (self.loupe_focus.contains_focused(window, cx)
                || surface
                    .host_focus
                    .as_ref()
                    .is_some_and(|host| host.is_focused(window)));
        let id = surface.id;
        let thumbnail = self.loupe_thumbnail().cloned();
        let photo = self.take_loupe_photo(cx);
        if let Some(snapshot) = surface.exit_snapshot.upgrade() {
            *snapshot.borrow_mut() = Some(LoupeSnapshot {
                photo,
                thumbnail,
                scroll: self.loupe_details_scroll.handle.clone(),
            });
        } else if let Some(Ok(image)) = photo.preview {
            cx.drop_image(image, None);
        }
        drop(surface);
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

    pub(super) fn neighbour(&self, delta: isize) -> Option<LoupeStep> {
        let key = self.loupe.target.as_ref()?;
        let page = self.page.as_ref()?;
        if self.loading && !self.retaining_refresh {
            return None;
        }
        let index = page
            .items
            .iter()
            .position(|photo| photo.uid == key.0 && photo.pid == key.1)?;
        if let Some(photo) = index
            .checked_add_signed(delta)
            .and_then(|i| page.items.get(i))
        {
            return Some(LoupeStep::Photo(photo_key(photo)));
        }
        let next = if delta > 0 {
            crate::feed::last_page(page).checked_add(1)?
        } else {
            page.page.checked_sub(1)?
        };
        (1..=page.pages)
            .contains(&next)
            .then_some(LoupeStep::Page(next))
    }

    pub(super) fn pick_cover(&mut self, cx: &mut Context<'_, Self>) {
        let (Some(detail), Some(expected_slot)) =
            (self.loupe.detail.as_ref(), self.loupe.cover_slot.clone())
        else {
            return;
        };
        let Some(expected_album) = detail.item.album_name.clone() else {
            return;
        };
        if self.cover_in_flight
            || self.loupe.cover_busy
            || self.loupe.detail_refreshing
            || self.loupe.error.is_some()
            || self.loupe.pending_offset.is_some()
        {
            return;
        }
        self.cover_in_flight = true;
        self.loupe.cover_busy = true;
        self.loupe.cover_result = None;
        let revision = self.loupe.action_revision;
        let (uid, pid) = photo_key(&detail.item);
        let runtime = self.runtime.clone();
        #[cfg(test)]
        let gate = self.cover_gate.take();
        let task = cx.background_spawn(async move {
            #[cfg(test)]
            if let Some(gate) = gate {
                let _ = gate.recv().await;
            }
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
                this.cover_in_flight = false;
                this.loupe.cover_busy = false;
                if this.loupe.action_revision == revision {
                    this.loupe.cover_result = Some(result);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
