use crate::{PhotoDialogChanged, PhotoKey, PhotosPane, ThumbResult, photo_key};
use gpui::{
    AppContext as _, Context, FocusHandle, RenderImage, ScrollHandle, SharedString, Subscription,
    WeakFocusHandle, Window,
};
use gpui_component::WindowExt as _;
use gpui_component::dialog::DialogId;
use std::cell::{OnceCell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use w2g_core::net::sina_cdn::ThumbSize;
use w2g_db::queries::{PhotoDetail, PhotoItem};
use w2g_db::records::CoverSlotSnapshot;
use w2g_studio_core::locale::{cover_apply_failed, message, tr};
use w2g_studio_core::thumbnails::load_thumbnail;
use w2g_sync::maint::set_covers::ExactCoverScope;

pub(super) enum LoupeStep {
    Photo(PhotoKey),
    Page(i64),
}

#[doc(hidden)]
pub struct LoupeDetailsScroll {
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub handle: ScrollHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(super) handle: ScrollHandle,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub actions: [FocusHandle; 2],
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(super) actions: [FocusHandle; 2],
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
    // The detail panel's children are heading, summary, actions, metadata, then copy rows.
    const ACTIONS_ROW: usize = 2;
    const FIRST_COPY_ROW: usize = 4;

    pub(super) fn new(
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
    pub(super) title: SharedString,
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
    pub error: Option<String>,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(super) error: Option<String>,
    pub(super) cover_result: Option<CoverPickResult>,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub cover_busy: bool,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    pub(super) cover_busy: bool,
    // A turn belongs to this Loupe version, not to any one gallery read.
    pub(super) pending_offset: Option<i64>,
    pub(super) version: u64,
    pub(super) step_epoch: u64,
    pub(super) step_direction: i8,
}

impl Loupe {
    pub(super) fn title(&self) -> SharedString {
        if let Some(filename) = self
            .detail
            .as_ref()
            .and_then(|detail| detail.item.filename.as_deref())
            .filter(|filename| !filename.trim().is_empty())
        {
            filename.to_owned().into()
        } else if let Some((uid, pid)) = &self.target {
            format!("{uid} / {pid}").into()
        } else {
            tr("Photo preview").into()
        }
    }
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
        self.loupe_is_open()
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
        self.loupe_opener = None;
        self.loupe.step_epoch = 0;
        self.loupe.step_direction = 0;
        self.load_loupe_photo(uid, pid, cx);
        self.open_loupe_dialog(window, cx);
    }

    pub(super) fn open_loupe_dialog(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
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
                    let offset = if delta > 0 {
                        (page - 1) * self.filters.per_page
                    } else {
                        page * self.filters.per_page - 1
                    };
                    self.loupe.pending_offset = Some(offset);
                    self.filters.resize_anchor = offset;
                    self.set_page(page, window, cx);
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
        let previous = self.take_loupe_photo();
        if let Some(Ok(image)) = previous.preview {
            cx.drop_image(image, None);
        }
        self.loupe.step_epoch = previous.step_epoch;
        self.loupe.step_direction = previous.step_direction;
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
                        this.loupe.error =
                            Some(tr("No record of this photo in the library database.").to_owned());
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

    fn take_loupe_photo(&mut self) -> Loupe {
        self.preview_pending = None;
        let version = self.loupe.version.wrapping_add(1);
        std::mem::replace(
            &mut self.loupe,
            Loupe {
                version,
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
        let opener = self.loupe_opener.take();
        let owned_focus = window.active_dialog(cx) == Some(surface.id)
            && (self.loupe_focus.contains_focused(window, cx)
                || surface
                    .host_focus
                    .as_ref()
                    .is_some_and(|host| host.is_focused(window)));
        let id = surface.id;
        let thumbnail = self.loupe_thumbnail().cloned();
        let photo = self.take_loupe_photo();
        if let Some(snapshot) = surface.exit_snapshot.upgrade() {
            *snapshot.borrow_mut() = Some(LoupeSnapshot {
                title: photo.title(),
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
        let next = page.page.checked_add(delta as i64)?;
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
}
