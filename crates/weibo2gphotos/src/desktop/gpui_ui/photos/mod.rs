//! GPUI Photos workspace, backed by the existing versioned DB cache and desktop action service.

mod faces;
mod state;
mod view;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AppContext as _, Context, Entity, FocusHandle, Focusable as _, RenderImage, Subscription,
    Window,
};
use w2g_core::net::sina_cdn::ThumbSize;
use w2g_core::shutdown::StopEvent;
use w2g_db::ReadOnlyPool;
use w2g_db::queries::{AlbumRow, PhotoDetail, PhotoItem, PhotosPage, UserRow};
use w2g_db::records::CoverSlotSnapshot;
use w2g_sync::maint::photo_actions::{
    PhotoActionKind, PhotoActionOutcome, PhotoActionSummary, PhotoCleanupPreview,
    preview_photo_cleanup,
};
use w2g_sync::maint::set_covers::ExactCoverScope;

use super::input::{Input, InputChanged};
use super::thumbnails::{cdn_fetcher, load_thumbnail};
use crate::desktop::dashboard_cache::DashboardState;
use crate::desktop::runtime::DesktopRuntime;
use state::{Filters, PhotoKey, Selection, photo_key};

const THUMB_WORKERS: usize = 4;
const MAX_THUMB_CACHE: usize = 256;

type ThumbResult = Result<Arc<RenderImage>, String>;

struct CleanupReview {
    id: u64,
    kind: PhotoActionKind,
    hidden: usize,
    result: Option<Result<PhotoCleanupPreview, String>>,
}

#[derive(Default)]
struct Loupe {
    target: Option<PhotoKey>,
    detail: Option<PhotoDetail>,
    cover_slot: Option<CoverSlotSnapshot>,
    preview: Option<ThumbResult>,
    error: Option<String>,
    cover_result: Option<String>,
    cover_busy: bool,
    version: u64,
}

pub(crate) struct PhotosPane {
    runtime: DesktopRuntime,
    data: Arc<DashboardState>,
    loupe_reader: ReadOnlyPool,
    filters: Filters,
    page: Option<PhotosPage>,
    loading: bool,
    error: Option<String>,
    query_id: u64,
    search_id: u64,
    visible_columns: usize,
    prefetched_query: Option<(u64, usize)>,
    albums: Vec<AlbumRow>,
    users: Vec<UserRow>,
    note: Entity<Input>,
    picker_search: Entity<Input>,
    jump: Entity<Input>,
    picker: Option<view::Picker>,
    selection: Selection,
    cleanup_review: Option<CleanupReview>,
    cleanup_id: u64,
    busy: bool,
    outcome: Option<String>,
    loupe: Loupe,
    preview_active: bool,
    preview_pending: Option<(String, String, u64)>,
    focus: FocusHandle,
    focus_loupe: bool,
    fields_disabled: bool,
    thumbnails: HashMap<PhotoKey, ThumbResult>,
    queue: VecDeque<(PhotoKey, String)>,
    fetching: HashSet<PhotoKey>,
    face_attempted: HashSet<PhotoKey>,
    face_busy: bool,
    stop: Arc<StopEvent>,
    _subscriptions: Vec<Subscription>,
}

impl PhotosPane {
    pub(crate) fn new(
        runtime: DesktopRuntime,
        _window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let note = cx.new(|cx| Input::new("", "Find by note…", false, cx));
        let picker_search = cx.new(|cx| Input::new("", "Filter choices…", false, cx));
        let jump = cx.new(|cx| Input::new("1", "Page", false, cx));
        let subscriptions = vec![
            cx.subscribe(&note, |this, field, _: &InputChanged, cx| {
                this.note_changed(&field, cx);
            }),
            cx.subscribe(&picker_search, |_, _, _: &InputChanged, cx| cx.notify()),
        ];
        let data = Arc::new(DashboardState::new(
            runtime.db_path().to_path_buf(),
            cdn_fetcher(),
        ));
        let loupe_reader = ReadOnlyPool::with_actor(runtime.db_path(), "studio-loupe");
        let mut photos = Self {
            runtime,
            data,
            loupe_reader,
            filters: Filters::default(),
            page: None,
            loading: false,
            error: None,
            query_id: 0,
            search_id: 0,
            visible_columns: 0,
            prefetched_query: None,
            albums: Vec::new(),
            users: Vec::new(),
            note,
            picker_search,
            jump,
            picker: None,
            selection: Selection::default(),
            cleanup_review: None,
            cleanup_id: 0,
            busy: false,
            outcome: None,
            loupe: Loupe::default(),
            preview_active: false,
            preview_pending: None,
            focus: cx.focus_handle(),
            focus_loupe: false,
            fields_disabled: false,
            thumbnails: HashMap::new(),
            queue: VecDeque::new(),
            fetching: HashSet::new(),
            face_attempted: HashSet::new(),
            face_busy: false,
            stop: Arc::new(StopEvent::new()),
            _subscriptions: subscriptions,
        };
        photos.refresh(cx);
        photos
    }

    pub(crate) fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        if !self.loading {
            self.load(true, cx);
        }
    }

    pub(crate) fn show_album(&mut self, name: String, cx: &mut Context<'_, Self>) {
        self.reset(cx);
        self.filters.album = name;
        self.load(true, cx);
    }

    pub(crate) fn show_status(&mut self, status: String, cx: &mut Context<'_, Self>) {
        self.reset(cx);
        self.filters.status = status;
        self.load(true, cx);
    }

    fn reset(&mut self, cx: &mut Context<'_, Self>) {
        self.filters = Filters {
            per_page: self.filters.per_page,
            ..Filters::default()
        };
        self.note.update(cx, |input, cx| input.set_text("", cx));
        self.search_id = self.search_id.wrapping_add(1);
        self.selection.clear();
        self.picker = None;
        self.cleanup_review = None;
        self.close_loupe(cx);
    }

    fn note_changed(&mut self, field: &Entity<Input>, cx: &mut Context<'_, Self>) {
        self.search_id = self.search_id.wrapping_add(1);
        let id = self.search_id;
        let text = field.read(cx).text().to_owned();
        let timer = cx.background_executor().timer(Duration::from_millis(250));
        cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |this, cx| {
                if this.search_id == id && this.filters.note != text {
                    this.filters.note = text;
                    this.change_filter(cx);
                }
            });
        })
        .detach();
    }

    fn change_filter(&mut self, cx: &mut Context<'_, Self>) {
        self.filters.page = 1;
        self.filters.resize_anchor = 0;
        self.load(false, cx);
    }

    fn load(&mut self, refresh_choices: bool, cx: &mut Context<'_, Self>) {
        self.cleanup_review = None;
        self.query_id = self.query_id.wrapping_add(1);
        let query_id = self.query_id;
        self.loading = true;
        self.error = None;
        self.jump.update(cx, |input, cx| {
            input.set_text(&self.filters.page.to_string(), cx);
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
                    data.users_blocking(false).ok().map(|v| v.as_ref().clone()),
                )
            });
            (result, choices)
        });
        cx.spawn(async move |this, cx| {
            let (result, choices) = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.query_id != query_id {
                    return;
                }
                if let Some((albums, users)) = choices {
                    if let Some(albums) = albums {
                        this.albums = albums;
                    }
                    if let Some(users) = users {
                        this.users = users;
                    }
                }
                this.loading = false;
                match result {
                    Ok(page) => {
                        this.filters.page = page.page;
                        this.jump
                            .update(cx, |input, cx| input.set_text(&page.page.to_string(), cx));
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

    fn set_page(&mut self, page: i64, cx: &mut Context<'_, Self>) {
        let pages = self.page.as_ref().map_or(1, |data| data.pages.max(1));
        let chosen = page.clamp(1, pages);
        if chosen != self.filters.page {
            self.filters.page = chosen;
            self.load(false, cx);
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
                    return Err("Thumbnail request cancelled".to_owned());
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
        if self.loading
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
        if self.face_busy || self.loading {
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

    pub(crate) fn open_photo(&mut self, uid: String, pid: String, cx: &mut Context<'_, Self>) {
        self.close_loupe(cx);
        self.loupe.target = Some((uid.clone(), pid.clone()));
        self.focus_loupe = true;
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
                        this.loupe.error = Some("Photo not found in local state.".to_owned());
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

    fn close_loupe(&mut self, cx: &mut Context<'_, Self>) {
        self.preview_pending = None;
        if let Some(Ok(image)) = self.loupe.preview.take() {
            cx.drop_image(image, None);
        }
        self.loupe = Loupe {
            version: self.loupe.version.wrapping_add(1),
            ..Loupe::default()
        };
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
            let (target, _) = runtime
                .picker()
                .pick_cover_target_if_current_blocking(&uid, &pid, expected_slot.key)
                .map_err(|err| err.to_string())?;
            if target.logical_album != expected_album {
                return Ok(
                    "The photo moved to another album. No remote cover change was started."
                        .to_owned(),
                );
            }
            let album = target.title;
            if expected_slot.album_id.trim().is_empty() {
                return Ok(format!(
                    "Cover picked for {album}; no Google Photos destination was saved when opened."
                ));
            }
            if target
                .record
                .dedup_key
                .as_deref()
                .is_none_or(|key| key.trim().is_empty())
            {
                return Ok(format!(
                    "Cover picked for {album}; the photo has no saved Google Photos match key."
                ));
            }
            let scope = ExactCoverScope::Pinned {
                name: target.logical_album,
                title: album.clone(),
                album_id: expected_slot.album_id,
                pick: Box::new(target.record),
            };
            let apply = runtime.start_exact_cover_job(scope, false, false);
            Ok::<_, String>(match apply {
                Ok(_) => format!("Cover picked for {album}; applying"),
                Err(err) => format!(
                    "Cover picked for {album}; apply could not start: {}",
                    err.message
                ),
            })
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.loupe.version == version {
                    this.loupe.cover_busy = false;
                    this.loupe.cover_result = Some(result.unwrap_or_else(|err| err));
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn request_action(&mut self, kind: PhotoActionKind, cx: &mut Context<'_, Self>) {
        if self.busy || self.loading || self.loupe.target.is_some() || self.cleanup_review.is_some()
        {
            return;
        }
        if matches!(kind, PhotoActionKind::Archive | PhotoActionKind::Trash) {
            self.request_cleanup_review(kind, cx);
            return;
        }
        let targets = self.selection.targets(kind);
        if targets.is_empty() {
            return;
        }
        self.run_action(kind, cx, move |runtime, stop| {
            runtime
                .apply_photo_action_sync(kind, targets, Some(stop))
                .map_err(|err| err.message)
        });
    }

    fn request_cleanup_review(&mut self, kind: PhotoActionKind, cx: &mut Context<'_, Self>) {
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
            result: empty.then(|| Err("No selected photos are on this page.".to_owned())),
        });
        self.focus_loupe = true;
        cx.notify();
        if empty {
            return;
        }
        let db_path = self.runtime.db_path().to_path_buf();
        let task = cx.background_spawn(async move {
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

    fn confirm_cleanup(&mut self, id: u64, cx: &mut Context<'_, Self>) {
        if self.busy || self.loading || self.cleanup_review.as_ref().is_none_or(|review| {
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
        self.run_action(kind, cx, move |runtime, stop| {
            runtime
                .apply_photo_cleanup_sync(preview, Some(stop))
                .map_err(|err| err.message)
        });
    }

    fn run_action(
        &mut self,
        kind: PhotoActionKind,
        cx: &mut Context<'_, Self>,
        work: impl FnOnce(DesktopRuntime, &StopEvent) -> Result<PhotoActionSummary, String>
        + Send
        + 'static,
    ) {
        self.busy = true;
        self.outcome = None;
        let runtime = self.runtime.clone();
        let stop = Arc::clone(&self.stop);
        let task = cx.background_spawn(async move { work(runtime, &stop) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| this.action_done(kind, result, cx));
        })
        .detach();
        cx.notify();
    }

    fn action_done(
        &mut self,
        kind: PhotoActionKind,
        result: Result<PhotoActionSummary, String>,
        cx: &mut Context<'_, Self>,
    ) {
        self.busy = false;
        self.outcome = Some(match result {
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
                format!(
                    "{}: {} applied, {} skipped, {} failed{}",
                    kind.display_label(),
                    summary.applied,
                    summary.skipped,
                    summary.failed,
                    detail.map_or_else(String::new, |error| format!(" • {error}"))
                )
            }
            Err(error) => error,
        });
        self.load(true, cx);
    }

    fn sync_field_availability(&mut self, cx: &mut Context<'_, Self>) {
        let disabled = self.loupe.target.is_some() || self.cleanup_review.is_some();
        if disabled != self.fields_disabled {
            self.fields_disabled = disabled;
            for field in [&self.note, &self.picker_search, &self.jump] {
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

#[cfg(all(test, feature = "gpui-ui-test"))]
mod gpui_tests {
    use gpui::TestAppContext;
    use w2g_sync::maint::photo_actions::PhotoActionKind;

    use super::*;

    #[gpui::test]
    fn cleanup_review_excludes_other_pages_and_escape_leaves_selection_unmodified(
        cx: &mut TestAppContext,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("state.sqlite3");
        let runtime = DesktopRuntime::with_credential_store(
            temp.path().to_path_buf(),
            temp.path().join("config.toml"),
            db_path.clone(),
            Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        let (pane, cx) = cx.add_window_view(|window, cx| PhotosPane::new(runtime, window, cx));
        cx.run_until_parked();
        let item = make_cleanup_fixture(&db_path);
        let version = w2g_db::db_version_token(&db_path);

        for kind in [PhotoActionKind::Archive, PhotoActionKind::Trash] {
            pane.update(cx, |pane, cx| {
                assert!(!pane.loading);
                pane.page = Some(PhotosPage {
                    items: vec![item.clone()],
                    total: 1,
                    page: 1,
                    per_page: pane.filters.per_page,
                    pages: 1,
                });
                pane.selection
                    .selected
                    .insert(photo_key(&item), "uploaded".to_owned());
                pane.selection.selected.insert(
                    ("200".to_owned(), "off-page".to_owned()),
                    "uploaded".to_owned(),
                );
                pane.request_action(kind, cx);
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

    fn make_cleanup_fixture(path: &std::path::Path) -> PhotoItem {
        use w2g_core::config_profiles::AlbumEntry;
        use w2g_core::models::PhotoStatus;
        use w2g_db::records::{PhotoRecord, PostRecord};

        let db = w2g_db::SyncDatabase::open(path).unwrap();
        db.albums
            .upsert_album_entry(None, AlbumEntry::new("Album A", vec!["100".to_owned()]))
            .unwrap();
        db.albums.set_album_id("Album A", "saved-fixture").unwrap();
        let mut photo = PhotoRecord::new("current-page", "post", PhotoStatus::Uploaded);
        photo.dedup_key = Some("dedup-fixture".to_owned());
        photo.media_key = Some("media-fixture".to_owned());
        db.photos
            .record_batch_sync(
                "100",
                1,
                &["post"],
                &[photo],
                Some("Album A"),
                &[PostRecord::new("post")],
            )
            .unwrap();
        // This fixture is installed directly as a loaded page to avoid fetching thumbnails.
        w2g_db::ReadOnlyDb::open(path)
            .unwrap()
            .query_photo_detail("100", "current-page")
            .unwrap()
            .unwrap()
            .item
    }

    #[gpui::test]
    fn thumbnail_cache_evicts_off_page_entries_at_the_limit(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().expect("create an isolated Studio home");
        let runtime = DesktopRuntime::with_credential_store(
            temp.path().to_path_buf(),
            temp.path().join("config.toml"),
            temp.path().join("state.sqlite3"),
            Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        let (pane, cx) = cx.add_window_view(|window, cx| PhotosPane::new(runtime, window, cx));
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
}
