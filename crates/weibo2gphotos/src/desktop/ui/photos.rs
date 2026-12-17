//! Workspace 3 (`Photos`): unified filter bar, responsive photo grid, and pagination.
//!
//! Key items: `PhotosViewState`, `render_photos_workspace`, `PhotosEvent`.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use egui::{
    Align2, Button, Color32, ComboBox, CornerRadius, Key, Layout, Modifiers, Popup,
    PopupCloseBehavior, Pos2, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, TextEdit, Ui,
    vec2,
};
use w2g_core::net::sina_cdn::ThumbSize;
use w2g_core::text::{vietnamese_fold, vietnamese_sort_key};
use w2g_db::queries::{AlbumRow, PhotoItem, PhotosPage, UserRow};
use w2g_sync::maint::photo_actions::PhotoActionKind;

use crate::desktop::types::AlbumConfigDto;
use crate::desktop::ui::fonts::{self, CARET_LEFT, CARET_RIGHT, CHECK, SKIP_BACK, SKIP_FORWARD};
use crate::desktop::ui::formatters::{KNOWN_PHOTO_STATUSES, format_int, status_meta};
use crate::desktop::ui::media_tile::{
    TILE_GAP, TextureMode, TextureSlotCtx, TileGrid, media_image_rect, paint_grid_skeleton,
    paint_media_tile_frame, paint_skeleton, prefetch_thumbnails, render_texture_slot,
};
use crate::desktop::ui::state::{ContactFilters, ContactSort};
use crate::desktop::ui::texture_cache::{StudioTextureCache, TextureSlot, grid_key};
use crate::desktop::ui::theme::{
    CONTROL_H, Palette, danger_button, elide_to_width, primary_button, render_empty_state,
    std_button, subtle_divider, toolbar_card_frame,
};
use crate::desktop::ui::thumb_loader::{ThumbJobSource, ThumbPriority, ThumbRequest};
use crate::desktop::ui::worker::{GridPreview, StudioWorker};

const SEARCH_DEBOUNCE: Duration = Duration::from_millis(260);
const TILE_FOOTER_H: f32 = 28.0;
const PAGINATION_H: f32 = 59.0;
const FACE_BATCH_SIZE: usize = 8;

fn photo_grid(width: f32, height: f32) -> TileGrid {
    // Target a 178-point preview plus the frame and caption. Stay within MAX_PER_PAGE.
    let target_w = 178.0 + 6.0 + TILE_GAP;
    let target_h = 178.0 + 3.0 + TILE_FOOTER_H + TILE_GAP;
    TileGrid {
        cols: (((width + TILE_GAP) / target_w).round() as usize).clamp(5, 20),
        rows: (((height + TILE_GAP) / target_h).round() as usize).clamp(2, 10),
    }
}

/// Interactive state for the `Photos` workspace.
#[derive(Debug)]
pub(crate) struct PhotosViewState {
    pub(crate) filters: ContactFilters,
    pub(super) loaded_filters: ContactFilters,
    grid_cols: usize,
    pub(crate) search_draft: String,
    pub(crate) search_edited_at: Option<Instant>,
    /// Set by `Ctrl+F`; consumed by the note search field to take keyboard focus.
    pub(crate) focus_search: bool,
    pub(crate) album_draft: String,
    pub(crate) album_picker_open: bool,
    pub(crate) uid_draft: String,
    pub(crate) uid_picker_open: bool,
    pub(crate) page_jump_input: String,
    pub(super) prefetched_cols: Option<usize>,
    /// Keep the same photo in view across successive resize thresholds.
    resize_anchor: i64,
    pub(crate) selected: BTreeMap<(String, String), String>,
    pub(crate) last_selected: Option<(String, String)>,
    pub(crate) action_busy: bool,
    pub(super) backfill_busy: bool,
    pub(crate) cached_album_options: Vec<ContactOption>,
    pub(crate) cached_account_options: Vec<ContactOption>,
    pub(crate) cached_account_album: Option<String>,
}

impl Default for PhotosViewState {
    fn default() -> Self {
        Self {
            filters: ContactFilters::default(),
            loaded_filters: ContactFilters::default(),
            grid_cols: 0,
            search_draft: String::new(),
            search_edited_at: None,
            focus_search: false,
            album_draft: "All Albums".to_owned(),
            album_picker_open: false,
            uid_draft: "All Accounts".to_owned(),
            uid_picker_open: false,
            page_jump_input: "1".to_owned(),
            prefetched_cols: None,
            resize_anchor: 0,
            selected: BTreeMap::new(),
            last_selected: None,
            action_busy: false,
            backfill_busy: false,
            cached_album_options: Vec::new(),
            cached_account_options: Vec::new(),
            cached_account_album: None,
        }
    }
}

impl PhotosViewState {
    pub(super) fn cancel_grid(&mut self, textures: &mut StudioTextureCache, worker: &StudioWorker) {
        for key in worker.cancel_queued(ThumbSize::Grid) {
            textures.clear_in_flight(&key);
        }
        self.prefetched_cols = None;
    }

    fn fit_page(&mut self, grid: TileGrid) -> bool {
        let filters = &mut self.filters;
        if self.resize_anchor / filters.per_page + 1 != filters.page {
            self.resize_anchor = (filters.page - 1).saturating_mul(filters.per_page);
        }
        let per_page = grid.capacity() as i64;
        if filters.per_page == per_page {
            return false;
        }
        filters.per_page = per_page;
        filters.page = self.resize_anchor / per_page + 1;
        self.page_jump_input = filters.page.to_string();
        true
    }

    /// Rebuild cached sorted album and account picker options when DB slices refresh.
    pub(crate) fn sync_picker_options(&mut self, db_albums: &[AlbumRow], users: &[UserRow]) {
        self.cached_album_options = album_options(db_albums);
        self.scope_account_options(users, false);
    }

    /// Rebuild account options for the selected album; `clear_invalid` drops an account filter outside it.
    fn scope_account_options(&mut self, users: &[UserRow], clear_invalid: bool) {
        self.cached_account_options = account_options(users, &self.filters.album);
        self.cached_account_album = Some(self.filters.album.clone());
        if clear_invalid
            && !self.filters.uid.is_empty()
            && !self
                .cached_account_options
                .iter()
                .any(|o| o.value == self.filters.uid)
        {
            self.filters.uid.clear();
            self.uid_draft.clear();
        }
    }

    /// Reset all photo filters, search/picker drafts, selection, and pagination back to defaults.
    pub(crate) fn reset_filters(&mut self) {
        self.filters.reset();
        self.resize_anchor = 0;
        self.search_draft.clear();
        self.search_edited_at = None;
        self.album_draft.clear();
        self.album_picker_open = false;
        self.uid_draft.clear();
        self.uid_picker_open = false;
        self.cached_account_options.clear();
        self.cached_account_album = None;
        "1".clone_into(&mut self.page_jump_input);
        self.clear_selection();
    }

    /// Clear all selected photos and the range anchor.
    pub(crate) fn clear_selection(&mut self) {
        self.selected.clear();
        self.last_selected = None;
    }

    /// Toggle selection of a single `(uid, pid)` item.
    pub(crate) fn toggle_select(&mut self, uid: String, pid: String, status: String) {
        let key = (uid, pid);
        if self.selected.remove(&key).is_some() {
            if self.last_selected.as_ref() == Some(&key) {
                self.last_selected = None;
            }
        } else {
            self.last_selected = Some(key.clone());
            self.selected.insert(key, status);
        }
    }

    /// Select an inclusive range on the current page from `last_selected` to `(account_uid, photo_id)`.
    pub(crate) fn select_range_on_page(
        &mut self,
        displayed: &[PhotoItem],
        account_uid: &str,
        photo_id: &str,
    ) {
        let Some(end_idx) = displayed
            .iter()
            .position(|p| p.uid == account_uid && p.pid == photo_id)
        else {
            return;
        };
        let start_idx = self
            .last_selected
            .as_ref()
            .and_then(|(u, p)| displayed.iter().position(|it| it.uid == *u && it.pid == *p))
            .unwrap_or(end_idx);
        let (lo, hi) = (start_idx.min(end_idx), start_idx.max(end_idx));
        for item in &displayed[lo..=hi] {
            self.selected
                .insert((item.uid.clone(), item.pid.clone()), item.status.clone());
        }
        self.last_selected = Some((account_uid.to_owned(), photo_id.to_owned()));
    }

    /// Select all photos on the current page, or deselect them if every item on the page is already selected.
    pub(crate) fn toggle_select_page(&mut self, displayed: &[PhotoItem]) {
        if displayed.is_empty() {
            return;
        }
        let all_selected = displayed
            .iter()
            .all(|p| self.selected.contains_key(&(p.uid.clone(), p.pid.clone())));
        if all_selected {
            for p in displayed {
                self.selected.remove(&(p.uid.clone(), p.pid.clone()));
            }
            if self.selected.is_empty() {
                self.last_selected = None;
            }
        } else {
            for p in displayed {
                self.selected
                    .insert((p.uid.clone(), p.pid.clone()), p.status.clone());
            }
            if let Some(last) = displayed.last() {
                self.last_selected = Some((last.uid.clone(), last.pid.clone()));
            }
        }
    }

    /// Refresh stored statuses of selected items from newly loaded page rows.
    pub(crate) fn sync_selected_statuses(&mut self, items: &[PhotoItem]) {
        for item in items {
            let key = (item.uid.clone(), item.pid.clone());
            if let Some(slot) = self.selected.get_mut(&key) {
                slot.clone_from(&item.status);
            }
        }
    }

    /// Return `(uploaded_count, trashed_count)` among currently selected items.
    #[must_use]
    pub(crate) fn selected_counts(&self) -> (usize, usize) {
        let mut uploaded = 0_usize;
        let mut trashed = 0_usize;
        for st in self.selected.values() {
            if st == "uploaded" {
                uploaded += 1;
            } else if st == "trashed" {
                trashed += 1;
            }
        }
        (uploaded, trashed)
    }

    /// Collect `(uid, pid)` targets from the current selection eligible for `action`.
    #[must_use]
    pub(crate) fn selected_targets_for(&self, action: PhotoActionKind) -> Vec<(String, String)> {
        let want_status = match action {
            PhotoActionKind::Trash | PhotoActionKind::Archive | PhotoActionKind::Unarchive => {
                "uploaded"
            }
            PhotoActionKind::Restore => "trashed",
        };
        self.selected
            .iter()
            .filter(|(_, st)| *st == want_status)
            .map(|((u, p), _)| (u.clone(), p.clone()))
            .collect()
    }
}

/// One selectable value/label pair in the album and account pickers.
#[derive(Debug, Clone)]
pub(crate) struct ContactOption {
    value: String,
    label: String,
}

fn album_options(db_albums: &[AlbumRow]) -> Vec<ContactOption> {
    let mut options: Vec<ContactOption> = db_albums
        .iter()
        .map(|a| ContactOption {
            value: a.album_name.clone(),
            label: format!("{} ({})", a.album_name, format_int(a.uploaded)),
        })
        .collect();
    options.sort_by_key(|a| vietnamese_sort_key(&a.value));
    options
}

fn account_options(users: &[UserRow], album: &str) -> Vec<ContactOption> {
    let mut options: Vec<ContactOption> = users
        .iter()
        .filter(|u| album.is_empty() || u.albums.as_deref() == Some(album))
        .map(|u| ContactOption {
            value: u.uid.clone(),
            label: u
                .screen_name
                .as_deref()
                .filter(|n| !n.is_empty())
                .map_or_else(|| u.uid.clone(), |n| format!("{n} ({})", u.uid)),
        })
        .collect();
    options.sort_by_key(|a| vietnamese_sort_key(&a.label));
    options
}

fn contact_label(selected: &str, options: &[ContactOption], all_label: &str) -> String {
    if selected.is_empty() {
        return all_label.to_owned();
    }
    options
        .iter()
        .find(|o| o.value == selected)
        .map_or_else(|| selected.to_owned(), |o| o.label.clone())
}

fn matching_contact_options<'a>(
    options: &'a [ContactOption],
    raw_query: &str,
) -> Vec<&'a ContactOption> {
    let query = vietnamese_fold(raw_query.trim());
    options
        .iter()
        .filter(|o| {
            query.is_empty()
                || vietnamese_fold(&o.label).contains(&query)
                || vietnamese_fold(&o.value).contains(&query)
        })
        .collect()
}

/// Fixed picker context shared by both album and account type-ahead pickers.
#[derive(Clone, Copy)]
struct ContactPickerCtx<'a> {
    pal: &'a Palette,
    options: &'a [ContactOption],
    all_label: &'a str,
    width: f32,
}

/// Type-ahead picker: focus clears the draft, typing narrows the A-Z options, click or Enter selects.
fn render_contact_picker(
    ui: &mut Ui,
    ctx: ContactPickerCtx<'_>,
    draft: &mut String,
    selected: &mut String,
    open: &mut bool,
) -> bool {
    let ContactPickerCtx {
        pal,
        options,
        all_label,
        width,
    } = ctx;
    if !*open {
        *draft = contact_label(selected, options, all_label);
    }

    let resp = ui.add_sized(
        [width, CONTROL_H],
        TextEdit::singleline(draft).hint_text(all_label),
    );
    if resp.gained_focus() {
        draft.clear();
        *open = true;
    }
    if resp.changed() {
        *open = true;
    }
    if *open && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
        *open = false;
        resp.surrender_focus();
    }
    if *open && resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Tab)) {
        *open = false;
    }
    let enter_pressed = *open && resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));

    let mut picked: Option<ContactOption> = None;
    let mut first_match: Option<ContactOption> = None;
    Popup::from_response(&resp)
        .open_bool(open)
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .frame(toolbar_card_frame(pal))
        .width(width)
        .show(|ui| {
            let query = draft.trim();
            let all = ContactOption {
                value: String::new(),
                label: all_label.to_owned(),
            };
            let matches = matching_contact_options(options, query);
            let list_max_height = (ui.ctx().content_rect().height() * 0.5).max(260.0);
            ScrollArea::vertical()
                .id_salt(("contact_picker_scroll", all_label))
                .max_height(list_max_height)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let mut any_shown = false;
                    for opt in std::iter::once(&all)
                        .filter(|_| query.is_empty())
                        .chain(matches)
                    {
                        any_shown = true;
                        if first_match.is_none() {
                            first_match = Some((*opt).clone());
                        }
                        if ui
                            .selectable_label(selected == &opt.value, &opt.label)
                            .clicked()
                        {
                            picked = Some((*opt).clone());
                        }
                    }
                    if !any_shown {
                        ui.label(RichText::new("No matches").small().color(pal.ink_3));
                    }
                });
        });

    if resp.clicked() {
        *open = true;
    }
    if picked.is_none() && enter_pressed {
        picked = first_match;
        *open = false;
    }
    if let Some(opt) = picked {
        let changed = selected != &opt.value;
        selected.clone_from(&opt.value);
        draft.clone_from(&opt.label);
        *open = false;
        return changed;
    }
    if !*open {
        *draft = contact_label(selected, options, all_label);
    }
    false
}

/// Side-effect returned from rendering `Photos`.
#[derive(Debug)]
pub(crate) enum PhotosEvent {
    ReloadPhotos,
    PrefetchRow(usize),
    OpenLoupe {
        uid: String,
        pid: String,
    },
    RequestPhotoAction {
        action: PhotoActionKind,
        targets: Vec<(String, String)>,
    },
    ConfirmPhotoTrash {
        targets: Vec<(String, String)>,
    },
}

/// Cached photo page data plus shared render services for the `Photos` workspace.
pub(crate) struct PhotosWorkspaceCtx<'a> {
    pub(crate) photos: Option<&'a PhotosPage>,
    pub(crate) backfill: Option<&'a [AlbumConfigDto]>,
    pub(crate) db_albums: &'a [AlbumRow],
    pub(crate) users: &'a [UserRow],
    pub(crate) loading: bool,
    pub(crate) textures: &'a mut StudioTextureCache,
    pub(crate) worker: &'a StudioWorker,
}

/// Fit whole rows above the page controls without scrolling.
pub(crate) fn render_photos_workspace(
    ui: &mut Ui,
    state: &mut PhotosViewState,
    ctx: PhotosWorkspaceCtx<'_>,
) -> Vec<PhotosEvent> {
    let PhotosWorkspaceCtx {
        photos,
        backfill,
        db_albums,
        users,
        loading,
        textures,
        worker,
    } = ctx;
    let pal = Palette::for_ui(ui);
    let mut needs_reload = false;
    let mut events = Vec::new();

    if let Some(edited_at) = state.search_edited_at {
        if edited_at.elapsed() >= SEARCH_DEBOUNCE {
            state.search_edited_at = None;
            if state.filters.q != state.search_draft {
                state.filters.q.clone_from(&state.search_draft);
                state.filters.page = 1;
                needs_reload = true;
            }
        } else {
            ui.ctx().request_repaint_after(SEARCH_DEBOUNCE);
        }
    }

    if render_filter_strip(ui, &pal, state, db_albums, users) {
        needs_reload = true;
    }

    // Measure before selection controls so checking a tile never repaginates the results.
    let grid = photo_grid(
        ui.available_width(),
        ui.available_height() - TILE_GAP - PAGINATION_H,
    );
    if needs_reload {
        state.resize_anchor = 0;
    }
    let resized = state.fit_page(grid);
    // A 6x3 to 9x2 resize changes the first row without changing the database page.
    if !resized && state.grid_cols != 0 && state.grid_cols != grid.cols {
        state.cancel_grid(textures, worker);
    }
    state.grid_cols = grid.cols;
    needs_reload |= resized;
    let loading = loading || resized;
    let total = photos.map_or(0, |p| p.total);
    let photos = photos.filter(|page| page.per_page == state.filters.per_page);
    let pages = photos.map_or(1, |p| p.pages.max(1));
    let displayed = photos
        .filter(|_| state.loaded_filters == state.filters)
        .map_or(&[][..], |p| p.items.as_slice());

    if !state.selected.is_empty() {
        ui.add_space(6.0);
        if let Some(ev) = render_selection_bar(ui, &pal, state, displayed) {
            events.push(ev);
        }
    }

    ui.add_space(TILE_GAP);

    let grid_h = (ui.available_height() - PAGINATION_H).max(0.0);
    let grid_w = ui.available_width();

    ui.allocate_ui(vec2(grid_w, grid_h), |ui| {
        ui.set_min_height(grid_h);
        if displayed.is_empty() && !loading && !needs_reload {
            render_empty_contact_state(ui, &pal, state, grid_h, &mut needs_reload);
        } else if let Some(ev) = render_photo_grid(
            ui,
            state,
            PhotoGridCtx {
                pal: &pal,
                items: displayed,
                loading: loading || needs_reload,
                backfill: backfill.filter(|_| !loading && !needs_reload),
                grid,
                textures,
                worker,
            },
        ) {
            events.push(ev);
        }
    });

    subtle_divider(ui, &pal);
    if render_pagination_footer(ui, &pal, state, total, pages, loading) {
        needs_reload = true;
    }

    if needs_reload {
        events.insert(0, PhotosEvent::ReloadPhotos);
    } else if !loading
        && state.prefetched_cols != Some(grid.cols)
        && photos.is_some_and(|p| p.page < p.pages && !p.items.is_empty())
        && displayed
            .iter()
            .all(|item| textures.is_settled(&grid_key(&item.uid, &item.pid)))
    {
        state.prefetched_cols = Some(grid.cols);
        events.push(PhotosEvent::PrefetchRow(grid.cols));
    }
    events
}

fn render_selection_bar(
    ui: &mut Ui,
    pal: &Palette,
    state: &mut PhotosViewState,
    displayed: &[PhotoItem],
) -> Option<PhotosEvent> {
    let mut event_out: Option<PhotosEvent> = None;
    let total_sel = state.selected.len();
    let (uploaded_count, trashed_count) = state.selected_counts();
    let busy = state.action_busy;
    let all_page_selected = !displayed.is_empty()
        && displayed
            .iter()
            .all(|p| state.selected.contains_key(&(p.uid.clone(), p.pid.clone())));

    toolbar_card_frame(pal).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.set_min_height(CONTROL_H);
            ui.label(
                RichText::new(format!("{total_sel} selected"))
                    .strong()
                    .color(pal.accent),
            );
            let page_btn_label = if all_page_selected {
                "Deselect Page"
            } else {
                "Select Page"
            };
            if ui
                .add_enabled(!busy && !displayed.is_empty(), std_button(page_btn_label))
                .clicked()
            {
                state.toggle_select_page(displayed);
            }
            if ui.add_enabled(!busy, std_button("Clear (Esc)")).clicked() {
                state.clear_selection();
            }

            ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                let trash_lbl = if uploaded_count > 0 {
                    format!("Trash ({uploaded_count})")
                } else {
                    "Trash".to_owned()
                };
                if ui
                    .add_enabled(!busy && uploaded_count > 0, danger_button(pal, trash_lbl))
                    .on_hover_text("Move selected uploaded photos to Google Photos Trash")
                    .clicked()
                {
                    let targets = state.selected_targets_for(PhotoActionKind::Trash);
                    if !targets.is_empty() {
                        event_out = Some(PhotosEvent::ConfirmPhotoTrash { targets });
                    }
                }

                if ui
                    .add_enabled(!busy && uploaded_count > 0, std_button("Archive"))
                    .on_hover_text("Move selected uploaded photos to Google Photos Archive")
                    .clicked()
                {
                    let targets = state.selected_targets_for(PhotoActionKind::Archive);
                    if !targets.is_empty() {
                        event_out = Some(PhotosEvent::RequestPhotoAction {
                            action: PhotoActionKind::Archive,
                            targets,
                        });
                    }
                }

                if ui
                    .add_enabled(!busy && uploaded_count > 0, std_button("Unarchive"))
                    .on_hover_text("Remove selected uploaded photos from Google Photos Archive")
                    .clicked()
                {
                    let targets = state.selected_targets_for(PhotoActionKind::Unarchive);
                    if !targets.is_empty() {
                        event_out = Some(PhotosEvent::RequestPhotoAction {
                            action: PhotoActionKind::Unarchive,
                            targets,
                        });
                    }
                }

                if trashed_count > 0 {
                    let restore_lbl = format!("Restore ({trashed_count})");
                    if ui
                        .add_enabled(!busy, primary_button(pal, restore_lbl))
                        .on_hover_text("Restore selected trashed photos from Google Photos Bin")
                        .clicked()
                    {
                        let targets = state.selected_targets_for(PhotoActionKind::Restore);
                        if !targets.is_empty() {
                            event_out = Some(PhotosEvent::RequestPhotoAction {
                                action: PhotoActionKind::Restore,
                                targets,
                            });
                        }
                    }
                }

                if busy {
                    ui.label(RichText::new("Working...").small().color(pal.accent));
                }
            });
        });
    });

    event_out
}

fn render_filter_strip(
    ui: &mut Ui,
    pal: &Palette,
    state: &mut PhotosViewState,
    db_albums: &[AlbumRow],
    users: &[UserRow],
) -> bool {
    let mut changed = false;
    toolbar_card_frame(pal).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let has_filters = state.filters.has_active_filters();
        let fields_w = ui.available_width() - 175.0 - if has_filters { 145.0 } else { 36.0 };
        let picker_w = (fields_w * 0.3).clamp(135.0, 260.0);
        ui.horizontal_wrapped(|ui| {
            ui.set_min_height(CONTROL_H);
            let search_resp = ui.add_sized(
                [(fields_w - 2.0 * picker_w).max(140.0), CONTROL_H],
                TextEdit::singleline(&mut state.search_draft).hint_text("Search notes  ·  Ctrl+F"),
            );
            let search_resp =
                search_resp.accessible_name("Search notes (Ctrl+F to focus, Enter to apply)");
            let search_resp =
                search_resp.on_hover_text("Search notes (Ctrl+F to focus, Enter to apply)");
            if state.focus_search {
                search_resp.request_focus();
                state.focus_search = false;
            }
            if search_resp.changed() {
                state.search_edited_at = Some(Instant::now());
            }
            if search_resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                state.search_edited_at = None;
                state.filters.q.clone_from(&state.search_draft);
                state.filters.page = 1;
                changed = true;
            }

            if state.cached_album_options.is_empty() && !db_albums.is_empty() {
                state.cached_album_options = album_options(db_albums);
            }
            if render_contact_picker(
                ui,
                ContactPickerCtx {
                    pal,
                    options: &state.cached_album_options,
                    all_label: "All Albums",
                    width: picker_w,
                },
                &mut state.album_draft,
                &mut state.filters.album,
                &mut state.album_picker_open,
            ) {
                state.scope_account_options(users, true);
                state.filters.page = 1;
                changed = true;
            }

            if state.cached_account_album.as_deref() != Some(state.filters.album.as_str())
                && !users.is_empty()
            {
                state.scope_account_options(users, false);
            }
            if render_contact_picker(
                ui,
                ContactPickerCtx {
                    pal,
                    options: &state.cached_account_options,
                    all_label: "All Accounts",
                    width: picker_w,
                },
                &mut state.uid_draft,
                &mut state.filters.uid,
                &mut state.uid_picker_open,
            ) {
                state.filters.page = 1;
                changed = true;
            }

            ComboBox::from_id_salt("contact_sort_order")
                .selected_text(state.filters.sort.label())
                .width(175.0)
                .show_ui(ui, |ui| {
                    for s in ContactSort::ALL {
                        let prev_db = state.filters.sort.db_order();
                        if ui
                            .selectable_value(&mut state.filters.sort, s, s.label())
                            .changed()
                            && s.db_order() != prev_db
                        {
                            state.filters.page = 1;
                            changed = true;
                        }
                    }
                })
                .response
                .accessible_name("Sort photos");

            if has_filters && ui.add(std_button("Clear Filters")).clicked() {
                state.reset_filters();
                changed = true;
            }
        });

        ui.add_space(6.0);
        if render_status_chips_row(ui, pal, state) {
            changed = true;
        }
    });
    changed
}

fn render_status_chips_row(ui: &mut Ui, pal: &Palette, state: &mut PhotosViewState) -> bool {
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let all_active = state.filters.status.is_empty();
        if status_chip_button(ui, pal, "All", all_active, pal.accent, pal.accent_soft)
            && !all_active
        {
            state.filters.status.clear();
            state.filters.page = 1;
            changed = true;
        }
        for &st in KNOWN_PHOTO_STATUSES {
            let meta = status_meta(st);
            let active = state.filters.status == st;
            let (fg, bg) = pal.tone_colors(meta.tone);
            if status_chip_button(ui, pal, &meta.label, active, fg, bg) && !active {
                st.clone_into(&mut state.filters.status);
                state.filters.page = 1;
                changed = true;
            }
        }
    });
    changed
}

fn status_chip_button(
    ui: &mut Ui,
    pal: &Palette,
    label: &str,
    active: bool,
    fg: Color32,
    bg: Color32,
) -> bool {
    let btn = if active {
        Button::new(RichText::new(label).small().strong().color(fg))
            .fill(bg)
            .stroke(Stroke::new(1.0, fg.gamma_multiply(0.55)))
            .corner_radius(CornerRadius::same(13))
            .min_size(vec2(0.0, 26.0))
    } else {
        Button::new(RichText::new(label).small().color(pal.ink_2))
            .fill(pal.surface_2)
            .stroke(Stroke::new(1.0, pal.line))
            .corner_radius(CornerRadius::same(13))
            .min_size(vec2(0.0, 26.0))
    };
    ui.add(btn).clicked()
}

fn render_empty_contact_state(
    ui: &mut Ui,
    pal: &Palette,
    state: &mut PhotosViewState,
    grid_h: f32,
    needs_reload: &mut bool,
) {
    let filtered = state.filters.has_active_filters();
    let (title, hint) = if filtered {
        (
            "No matching photos",
            "Choose a different status or clear your filters.",
        )
    } else {
        (
            "No photos yet",
            "Add an album and run a sync to see your photos here.",
        )
    };
    render_empty_state(
        ui,
        pal,
        ((grid_h - 145.0) * 0.45).max(0.0),
        fonts::icons::regular::IMAGES,
        title,
        Some(hint),
        |ui| {
            if state.filters.has_active_filters() && ui.add(std_button("Clear Filters")).clicked() {
                state.reset_filters();
                *needs_reload = true;
            }
        },
    );
}

enum TileClickAction {
    OpenLoupe,
    ToggleSelect,
    RangeSelect,
}

fn grid_source(item: &PhotoItem) -> ThumbJobSource {
    ThumbJobSource {
        size: ThumbSize::Grid,
        pid: item.pid.clone(),
        ext: Some(item.ext.clone()),
    }
}

pub(super) fn prefetch_row(
    items: &[PhotoItem],
    textures: &mut StudioTextureCache,
    worker: &StudioWorker,
) {
    let requests = items.iter().map(|item| ThumbRequest {
        priority: ThumbPriority::Prefetch,
        key: grid_key(&item.uid, &item.pid),
        source: grid_source(item),
    });
    prefetch_thumbnails(requests, textures, worker);
}

/// Grid geometry plus the shared thumb cache/worker for one photo page.
struct PhotoGridCtx<'a> {
    pal: &'a Palette,
    items: &'a [PhotoItem],
    loading: bool,
    backfill: Option<&'a [AlbumConfigDto]>,
    grid: TileGrid,
    textures: &'a mut StudioTextureCache,
    worker: &'a StudioWorker,
}

fn render_photo_grid(
    ui: &mut Ui,
    state: &mut PhotosViewState,
    ctx: PhotoGridCtx<'_>,
) -> Option<PhotosEvent> {
    let PhotoGridCtx {
        pal,
        items,
        loading,
        backfill,
        grid,
        textures,
        worker,
    } = ctx;
    let available = ui.available_rect_before_wrap();
    // A caption replaces the frame's bottom inset in each row.
    let captions = vec2(0.0, (TILE_FOOTER_H - 3.0) * grid.rows as f32);
    let size = grid.square_size(available.size() - captions, ui.pixels_per_point()) + captions;
    let area = Rect::from_center_size(available.center(), size);
    if loading && items.is_empty() {
        paint_grid_skeleton(ui, pal, grid, area, TILE_FOOTER_H);
        return None;
    }
    let any_selected = !state.selected.is_empty();
    let mut clicked = None;
    let mut previews = Vec::new();

    for (index, item) in items.iter().enumerate() {
        let rect = grid.tile(area, index, ui.pixels_per_point());
        let tex_key = grid_key(&item.uid, &item.pid);
        // The previous page stays on screen while the new query runs.
        if loading && matches!(textures.probe(&tex_key), TextureSlot::Missing) {
            paint_skeleton(ui.painter(), pal, media_image_rect(rect, TILE_FOOTER_H));
            continue;
        }
        if !item.has_faces || item.face_box_norm.is_some() {
            textures.take_grid_image(&tex_key);
        } else if let Some(albums) = backfill
            && !state.backfill_busy
            && previews.len() < FACE_BATCH_SIZE
            && ui.is_rect_visible(rect)
            && let Some(image) = textures.take_grid_image(&tex_key)
        {
            previews.push(GridPreview {
                uid: item.uid.clone(),
                pid: item.pid.clone(),
                overrides: albums
                    .iter()
                    .find(|album| item.album_name.as_deref() == Some(&album.name))
                    .map_or_default(|album| album.overrides.clone()),
                image,
            });
        }
        let is_selected = state
            .selected
            .contains_key(&(item.uid.clone(), item.pid.clone()));
        if let Some(action) = render_photo_tile(
            ui,
            PhotoTileLayout {
                pal,
                item,
                rect,
                is_selected,
                any_selected,
                first_row: index < grid.cols,
            },
            tex_key,
            textures,
            worker,
        ) {
            clicked = Some((item.clone(), action));
        }
    }

    if !previews.is_empty() {
        state.backfill_busy = worker.backfill_faces(previews);
    }
    let (item, action) = clicked?;
    match action {
        TileClickAction::OpenLoupe => Some(PhotosEvent::OpenLoupe {
            uid: item.uid,
            pid: item.pid,
        }),
        TileClickAction::ToggleSelect => {
            state.toggle_select(item.uid, item.pid, item.status);
            None
        }
        TileClickAction::RangeSelect => {
            state.select_range_on_page(items, &item.uid, &item.pid);
            None
        }
    }
}

/// Per-tile layout and selection flags shared by the photo grid.
#[derive(Clone, Copy)]
struct PhotoTileLayout<'a> {
    pal: &'a Palette,
    item: &'a PhotoItem,
    rect: Rect,
    is_selected: bool,
    any_selected: bool,
    first_row: bool,
}

fn render_photo_tile(
    ui: &mut Ui,
    layout: PhotoTileLayout<'_>,
    tex_key: String,
    textures: &mut StudioTextureCache,
    worker: &StudioWorker,
) -> Option<TileClickAction> {
    let PhotoTileLayout {
        pal,
        item,
        rect,
        is_selected,
        any_selected,
        first_row,
    } = layout;
    let img_rect = media_image_rect(rect, TILE_FOOTER_H);
    let cb_rect = Rect::from_min_size(
        Pos2::new(img_rect.left() + 5.0, img_rect.bottom() - 29.0),
        vec2(24.0, 24.0),
    );
    let tile_resp = ui.interact(
        rect,
        ui.scope_id().with(("photo_tile", &item.uid, &item.pid)),
        Sense::click(),
    );
    let cb_resp = ui.interact(
        cb_rect,
        ui.scope_id().with(("photo_cb", &item.uid, &item.pid)),
        Sense::click(),
    );
    let hovered = tile_resp.hovered() || cb_resp.hovered() || tile_resp.has_focus();
    let tile_resp = tile_resp
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_ui(|ui| {
            ui.label(item.album_name.as_deref().unwrap_or(&item.uid));
            ui.label(status_meta(&item.status).label);
        });

    let painter = ui.painter_at(rect);
    let border = if is_selected || hovered {
        Stroke::new(2.0, pal.accent)
    } else {
        Stroke::new(1.0, pal.line)
    };
    let _ = paint_media_tile_frame(&painter, pal, rect, border, TILE_FOOTER_H);

    render_texture_slot(
        TextureSlotCtx {
            painter: &painter,
            draw_rect: img_rect,
            tex_key,
            pal,
            priority: if first_row {
                ThumbPriority::FirstRow
            } else {
                ThumbPriority::Tile
            },
            failed: "No preview",
            textures,
            worker,
            mode: TextureMode::Cover(
                item.face_box_norm
                    .map(|(x, y, w, h)| Pos2::new((x + w * 0.5) as f32, (y + h * 0.5) as f32)),
            ),
        },
        || grid_source(item),
    );

    paint_tile_overlays(&painter, img_rect, item);
    if is_selected || any_selected || hovered {
        paint_tile_checkbox(&painter, pal, cb_rect, is_selected, cb_resp.hovered());
    }
    paint_tile_footer(&painter, pal, rect, img_rect.bottom(), item);

    let (shift, cmd) = ui.input(|i| (i.modifiers.shift, i.modifiers.command));
    if cb_resp.clicked() {
        Some(if shift {
            TileClickAction::RangeSelect
        } else {
            TileClickAction::ToggleSelect
        })
    } else if tile_resp.clicked() {
        Some(if shift {
            TileClickAction::RangeSelect
        } else if cmd {
            TileClickAction::ToggleSelect
        } else {
            TileClickAction::OpenLoupe
        })
    } else {
        None
    }
}

fn paint_tile_checkbox(
    painter: &egui::Painter,
    pal: &Palette,
    cb_rect: Rect,
    selected: bool,
    hovered: bool,
) {
    let fill = if selected {
        pal.accent
    } else if hovered {
        Color32::from_black_alpha(220)
    } else {
        Color32::from_black_alpha(170)
    };
    let stroke = if selected {
        Stroke::new(1.5, pal.accent)
    } else if hovered {
        Stroke::new(1.5, Color32::WHITE)
    } else {
        Stroke::new(1.2, Color32::from_white_alpha(200))
    };
    painter.rect(
        cb_rect,
        CornerRadius::same(6),
        fill,
        stroke,
        StrokeKind::Inside,
    );
    if selected {
        painter.text(
            cb_rect.center(),
            Align2::CENTER_CENTER,
            CHECK,
            fonts::BODY,
            pal.on_accent,
        );
    }
}

fn paint_tile_overlays(painter: &egui::Painter, img_rect: Rect, item: &PhotoItem) {
    // The chips sit on a dark scrim in either theme.
    let pal = Palette::dark();
    let meta = status_meta(&item.status);
    let (badge_fg, _) = pal.tone_colors(meta.tone);
    let font = fonts::CAPTION;
    let star_w = if item.is_favorite == 1 { 27.0 } else { 0.0 };
    let label = elide_to_width(
        painter,
        &meta.label,
        &font,
        (img_rect.width() - 24.0 - star_w).max(1.0),
    );
    let galley = painter.layout_no_wrap(label, font, badge_fg);
    let pill_w = galley.size().x + 14.0;
    let badge_rect = Rect::from_min_size(img_rect.min + vec2(5.0, 5.0), vec2(pill_w, 21.0));
    painter.rect_filled(
        badge_rect,
        CornerRadius::same(6),
        Color32::from_black_alpha(200),
    );
    painter.galley(
        Pos2::new(
            badge_rect.center().x - galley.size().x * 0.5,
            badge_rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        badge_fg,
    );

    if item.live_video_url.is_some() {
        // Keep the middle clear for the missing-preview label on compact tiles.
        let chip =
            Rect::from_center_size(img_rect.right_bottom() - vec2(26.0, 17.0), vec2(42.0, 21.0));
        painter.rect_filled(chip, CornerRadius::same(6), Color32::from_black_alpha(200));
        painter.text(
            chip.center(),
            Align2::CENTER_CENTER,
            "LIVE",
            fonts::MONO,
            pal.info,
        );
    }
    if item.is_favorite == 1 {
        let chip = Rect::from_center_size(
            Pos2::new(img_rect.right() - 16.0, badge_rect.center().y),
            vec2(22.0, 21.0),
        );
        painter.rect_filled(chip, CornerRadius::same(6), Color32::from_black_alpha(200));
        // Filled star drawn as shapes: the outline Phosphor star is too weak at this size on the dark chip.
        paint_star(painter, chip.center(), 6.5, pal.accent);
    }
}

/// Star outline points alternating outer/inner radius, starting straight up.
fn star_outline_points(center: Pos2, outer_radius: f32, inner_radius: f32) -> Vec<Pos2> {
    (0..10)
        .map(|i| {
            let angle = -std::f32::consts::FRAC_PI_2 + (i as f32) * std::f32::consts::PI / 5.0;
            let radius = if i % 2 == 0 {
                outer_radius
            } else {
                inner_radius
            };
            Pos2::new(
                center.x + angle.cos() * radius,
                center.y + angle.sin() * radius,
            )
        })
        .collect()
}

/// Filled star as inner pentagon plus five spike triangles: every piece is convex, unlike the concave 10-point outline `convex_polygon` would fan-fill into a blob.
fn paint_star(painter: &egui::Painter, center: Pos2, outer_radius: f32, color: Color32) {
    let points = star_outline_points(center, outer_radius, outer_radius * 0.43);
    let pentagon: Vec<Pos2> = (0..5).map(|k| points[2 * k + 1]).collect();
    painter.add(egui::Shape::convex_polygon(pentagon, color, Stroke::NONE));
    for k in 0..5 {
        let spike = vec![points[2 * k], points[2 * k + 1], points[(2 * k + 9) % 10]];
        painter.add(egui::Shape::convex_polygon(spike, color, Stroke::NONE));
    }
}

fn paint_tile_footer(
    painter: &egui::Painter,
    pal: &Palette,
    rect: Rect,
    img_bottom: f32,
    item: &PhotoItem,
) {
    let footer_y = img_bottom + TILE_FOOTER_H * 0.5;
    let score_txt = if item.photo_score > 0.0 {
        format!("{:.0}", item.photo_score)
    } else {
        "—".to_owned()
    };
    let score_font = fonts::MONO;
    let score_w = painter
        .layout_no_wrap(score_txt.clone(), score_font.clone(), pal.ink_3)
        .size()
        .x;
    let title_font = fonts::BODY;
    let title_max = (rect.width() - 28.0 - score_w).max(24.0);
    let title = item.album_name.as_deref().unwrap_or(&item.uid);
    let short_title = elide_to_width(painter, title, &title_font, title_max);
    painter.text(
        Pos2::new(rect.left() + 10.0, footer_y),
        Align2::LEFT_CENTER,
        short_title,
        title_font,
        pal.ink,
    );
    painter.text(
        Pos2::new(rect.right() - 10.0, footer_y),
        Align2::RIGHT_CENTER,
        score_txt,
        score_font,
        if item.photo_score >= 80.0 {
            pal.accent
        } else {
            pal.ink_3
        },
    );
}

fn set_photo_page(state: &mut PhotosViewState, page: i64, pages: i64) {
    state.filters.page = page.clamp(1, pages.max(1));
    state.page_jump_input = state.filters.page.to_string();
}

fn render_pagination_footer(
    ui: &mut Ui,
    pal: &Palette,
    state: &mut PhotosViewState,
    total: i64,
    pages: i64,
    loading: bool,
) -> bool {
    let mut changed = false;
    let cur_page = state.filters.page.clamp(1, pages.max(1));

    ui.horizontal(|ui| {
        ui.set_min_height(CONTROL_H);
        ui.label(
            RichText::new(format!("{} photos", format_int(total)))
                .monospace()
                .strong()
                .color(pal.ink_2),
        );
        if loading {
            ui.label(RichText::new("Loading...").small().color(pal.accent));
        }

        ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add_enabled(cur_page < pages, std_button(format!("Last {SKIP_FORWARD}")))
                .clicked()
            {
                set_photo_page(state, pages, pages);
                changed = true;
            }
            if ui
                .add_enabled(cur_page < pages, std_button(format!("Next {CARET_RIGHT}")))
                .on_hover_text("Next page (Ctrl+→)")
                .clicked()
            {
                set_photo_page(state, cur_page + 1, pages);
                changed = true;
            }
            if ui
                .add_enabled(cur_page > 1, std_button(format!("{CARET_LEFT} Prev")))
                .on_hover_text("Previous page (Ctrl+←)")
                .clicked()
            {
                set_photo_page(state, cur_page - 1, pages);
                changed = true;
            }
            if ui
                .add_enabled(cur_page > 1, std_button(format!("{SKIP_BACK} First")))
                .clicked()
            {
                set_photo_page(state, 1, pages);
                changed = true;
            }

            ui.label(
                RichText::new(format!("/ {}", format_int(pages)))
                    .monospace()
                    .color(pal.ink_2),
            );
            let jump_edit = ui.add_enabled(
                pages > 1,
                TextEdit::singleline(&mut state.page_jump_input).desired_width(60.0),
            );
            if jump_edit.lost_focus() {
                if let Ok(parsed) = state.page_jump_input.trim().parse::<i64>() {
                    let clamped = parsed.clamp(1, pages.max(1));
                    state.page_jump_input = clamped.to_string();
                    if clamped != state.filters.page {
                        state.filters.page = clamped;
                        changed = true;
                    }
                } else {
                    state.page_jump_input = cur_page.to_string();
                }
            }
            let label = ui.label(RichText::new("Page").small().color(pal.ink_3));
            jump_edit.labelled_by(label.id);
        });
    });

    changed
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    use w2g_db::queries::{AlbumRow, UserRow};
    use w2g_sync::ports::{FaceAnalysis, FaceAnalyzer, FacePolicy};

    use egui::Pos2;

    use super::{
        ContactOption, PhotosViewState, TILE_FOOTER_H, TILE_GAP, account_options, album_options,
        matching_contact_options, media_image_rect, photo_grid, set_photo_page,
        star_outline_points,
    };

    const BOUNDS: (f64, f64, f64, f64) = (0.25, 0.1, 0.4, 0.3);
    struct Detector(AtomicUsize);

    impl FaceAnalyzer for Detector {
        fn analyze_rgb(
            &self,
            rgb: &[u8],
            orig_w: u32,
            orig_h: u32,
            policy: FacePolicy,
        ) -> FaceAnalysis {
            assert_eq!((orig_w, orig_h), (2, 4));
            assert_eq!(policy.min_face_ratio, 0.125);
            self.0.fetch_add(1, Ordering::Relaxed);
            FaceAnalysis {
                best_box_norm: (rgb == [10, 20, 30].repeat(8)).then_some(BOUNDS),
                ..FaceAnalysis::default()
            }
        }
    }

    #[test]
    fn visible_legacy_tiles_backfill_once_and_apply_only_saved_crops() {
        use crate::desktop::shell::window::INITIAL_SIZE;
        use crate::desktop::ui::{
            WorkspaceTab, fonts,
            tests::{render_frame, test_studio_app},
            theme,
        };
        use egui::{Color32, ColorImage};
        use std::sync::Arc;
        use std::time::Duration;
        use w2g_core::{
            config_profiles::AlbumEntry, models::PhotoStatus, paths::YUNET_DEFAULT_REL_PATH,
        };
        use w2g_db::{PhotoFilterParams, PhotoRecord, PostRecord, ReadOnlyPool, SyncDatabase};
        let (tmp, mut app, runtime) = test_studio_app();
        assert!(runtime.preview_face_filter().unwrap().is_none());
        let model = tmp.path().join(YUNET_DEFAULT_REL_PATH);
        std::fs::create_dir_all(model.parent().unwrap()).unwrap();
        std::fs::write(model, b"mock").unwrap();
        let detector = Arc::new(Detector(AtomicUsize::new(0)));
        runtime.set_test_face_filter(Arc::<Detector>::clone(&detector));
        let db = SyncDatabase::open_existing(runtime.db_path()).unwrap();
        let mut album = AlbumEntry::new("Album", vec!["u".to_owned()]);
        album.overrides.min_face_ratio = Some(0.125);
        db.albums.upsert_album_entry(None, album).unwrap();
        let mut old = PhotoRecord::new("old", "p", PhotoStatus::Uploaded);
        old.face_count = Some(1);
        let mut missed = old.clone();
        missed.pid = "missed".to_owned();
        let mut known = old.clone();
        known.pid = "known".to_owned();
        known.face_box_norm = Some((0.4, 0.3, 0.1, 0.2));
        let empty = PhotoRecord::new("empty", "p", PhotoStatus::NoFace);
        db.photos
            .record_batch_sync(
                "u",
                1,
                &["p"],
                &[old, missed, known, empty],
                Some("Album"),
                &[PostRecord::new("p")],
            )
            .unwrap();
        app.config_view = Some(runtime.get_config_sync());
        app.workspace = WorkspaceTab::Photos;
        app.photos_view.filters.per_page = 21;
        let page = || {
            ReadOnlyPool::new(runtime.db_path())
                .query_photos(&PhotoFilterParams {
                    per_page: 21,
                    ..PhotoFilterParams::default()
                })
                .unwrap()
        };
        let ctx = egui::Context::default();
        fonts::install_windows_fonts(&ctx);
        theme::configure_studio_style(&ctx);
        let first = page();
        for item in &first.items {
            let color = if item.pid == "old" {
                Color32::from_rgb(10, 20, 30)
            } else {
                Color32::BLACK
            };
            app.textures.store_decoded(
                &ctx,
                format!("small:u:{}", item.pid),
                ColorImage::filled([2, 4], color),
            );
        }
        app.handle_photos(0, Ok(first.clone()));
        render_frame(&mut app, &ctx, INITIAL_SIZE.into(), vec![]);
        assert!(!app.photos_view.backfill_busy);
        app.window_visible = true;
        render_frame(&mut app, &ctx, INITIAL_SIZE.into(), vec![]);
        assert!(app.photos_view.backfill_busy);
        let event = app
            .worker
            .event_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        app.apply_worker_event(&ctx, event);
        let check = |page: &super::PhotosPage| {
            let bounds = |pid| {
                page.items
                    .iter()
                    .find(|i| i.pid == pid)
                    .unwrap()
                    .face_box_norm
            };
            assert_eq!(bounds("old"), Some(BOUNDS));
            assert_eq!(bounds("known"), Some((0.4, 0.3, 0.1, 0.2)));
            assert_eq!(bounds("missed"), None);
        };
        check(app.photos.as_ref().unwrap());
        check(&page());
        // A refresh can have read the same page just before the worker committed.
        app.handle_photos(0, Ok(first));
        check(app.photos.as_ref().unwrap());
        render_frame(&mut app, &ctx, INITIAL_SIZE.into(), vec![]);
        assert!(!app.photos_view.backfill_busy);
        assert_eq!(detector.0.load(Ordering::Relaxed), 2);
        app.shutdown();
        runtime.shutdown_blocking();
    }

    #[test]
    fn loupe_shows_full_thumbnail_before_metadata_then_replaces_it_in_place() {
        use crate::desktop::ui::{
            fonts, photo_loupe::render_photo_loupe, tests::test_studio_app,
            texture_cache::TextureSlot, theme,
        };
        use egui::{Color32, ColorImage, Context, Rect, Shape, TextureId, vec2};

        let (_tmp, mut app, runtime) = test_studio_app();
        let ctx = Context::default();
        fonts::install_windows_fonts(&ctx);
        theme::configure_studio_style(&ctx);
        let mut item = mock_photo_item("u", "portrait", "uploaded");
        item.width = Some(400);
        item.height = Some(800);
        let items = [item];
        app.loupe
            .open_photo("u".to_owned(), "portrait".to_owned(), &app.worker);
        let preview = "preview:u:portrait";
        assert!(app.textures.mark_loading(preview));
        let render = |app: &mut crate::desktop::ui::StudioUiApp| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1366.0, 768.0))),
                    ..Default::default()
                },
                |ui| {
                    render_photo_loupe(
                        ui.ctx(),
                        &mut app.loupe,
                        &items,
                        &mut app.textures,
                        &app.worker,
                    );
                },
            );
            output.textures_delta.clear();
            output
        };
        let store = |textures: &mut super::StudioTextureCache, key: &str, size| {
            textures.store_decoded(
                &ctx,
                key.to_owned(),
                ColorImage::filled(size, Color32::WHITE),
            );
            let TextureSlot::Ready(tex) = textures.probe(key) else {
                panic!("missing texture")
            };
            tex.id()
        };
        let image = |frame: &egui::FullOutput, id: TextureId| {
            frame.shapes.iter().find_map(|shape| match &shape.shape {
                Shape::Mesh(mesh) if mesh.texture_id == id => {
                    let uv =
                        Rect::from_points(&mesh.vertices.iter().map(|v| v.uv).collect::<Vec<_>>());
                    assert_eq!(uv, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)));
                    Some(mesh.calc_bounds())
                }
                _ => None,
            })
        };
        let _ = render(&mut app);
        let skeleton = render(&mut app);
        let thumb = store(&mut app.textures, "small:u:portrait", [4, 8]);
        let low = image(&render(&mut app), thumb).unwrap();
        assert!(app.loupe.loading);
        assert!(skeleton.shapes.iter().any(|shape| matches!(&shape.shape,
            Shape::Rect(r) if r.fill != Color32::TRANSPARENT && r.rect.contains_rect(low)
                && low.expand(1.0).contains_rect(r.rect)
        )));
        app.textures
            .store_failed(preview.to_owned(), "offline".to_owned());
        let failed = render(&mut app);
        assert_eq!(image(&failed, thumb), Some(low));
        assert!(failed.shapes.iter().any(|shape| matches!(&shape.shape,
            Shape::Text(t) if t.galley.text() == "Thumbnail only"
        )));
        let high = store(&mut app.textures, preview, [16, 32]);
        let ready = render(&mut app);
        assert_eq!(image(&ready, high), Some(low));
        assert_eq!(image(&ready, thumb), None);
        app.shutdown();
        runtime.shutdown_blocking();
    }

    #[test]
    fn compact_loupe_keeps_photo_badges_clear_of_actions() {
        use crate::desktop::ui::{fonts, tests::test_studio_app, theme};
        use egui_kittest::kittest::Queryable;

        let (_tmp, mut app, runtime) = test_studio_app();
        let mut item = mock_photo_item("user", "photo", "uploaded");
        item.filename = Some("sample-photo-with-a-long-filename-01.jpg".into());
        item.album_name = Some("Album Mẫu với tên rất dài".into());
        item.is_favorite = 1;
        item.live_video_url = Some(String::new());
        app.textures
            .store_failed("preview:user:photo".into(), "offline".into());
        app.loupe.open = true;
        app.loupe.target = Some((item.uid.clone(), item.pid.clone()));
        app.loupe.detail = Some(w2g_db::queries::PhotoDetail {
            item,
            discovered_at: String::new(),
            processed_at: None,
            phash: None,
            face_count: None,
            live_bytes: None,
            screen_version: None,
            mux_version: None,
            media_key: Some("sample".into()),
            dedup_key: None,
            caption_attempts: 0,
            updated_at: String::new(),
            post_content: None,
            posted_at: None,
            bid: None,
            post_pic_count: None,
            post_live_count: None,
            post_status: None,
            screen_name: Some("Sample".into()),
        });
        let harness = egui_kittest::Harness::builder()
            .with_size(egui::vec2(960.0, 560.0))
            .with_context_setup(|ctx| {
                fonts::install_windows_fonts(ctx);
                theme::configure_studio_style(ctx);
            })
            .build_ui(|ui| app.render(ui));
        let live = harness.get_by_label("LIVE Clip").rect();
        let cover = harness.get_by_label("Set as cover").rect();
        assert!(live.right() < cover.left(), "{live:?} vs {cover:?}");
        drop(harness);
        app.shutdown();
        runtime.shutdown_blocking();
    }

    #[test]
    fn photo_grid_fills_square_tiles_with_cropped_previews() {
        use crate::desktop::ui::{fonts, tests::test_studio_app, theme};
        use egui::{Color32, ColorImage, Rect, Shape, vec2};

        let (_tmp, mut app, runtime) = test_studio_app();
        let mut portrait = mock_photo_item("u", "portrait", "uploaded");
        portrait.face_box_norm = Some((0.25, 0.125, 0.5, 0.375));
        let items = [portrait, mock_photo_item("u", "landscape", "no_face")];
        let harness = egui_kittest::Harness::builder()
            .with_size(vec2(450.0, 225.0))
            .with_context_setup(|ctx| {
                fonts::install_windows_fonts(ctx);
                theme::configure_studio_style(ctx);
            })
            .build_ui(|ui| {
                for (item, size) in items.iter().zip([[4, 8], [8, 4]]) {
                    app.textures.store_decoded(
                        ui.ctx(),
                        format!("small:{}:{}", item.uid, item.pid),
                        ColorImage::filled(size, Color32::WHITE),
                    );
                }
                super::render_photo_grid(
                    ui,
                    &mut app.photos_view,
                    super::PhotoGridCtx {
                        pal: &super::Palette::for_ui(ui),
                        items: &items,
                        loading: false,
                        backfill: Some(&[]),
                        grid: super::TileGrid { cols: 2, rows: 1 },
                        textures: &mut app.textures,
                        worker: &app.worker,
                    },
                );
            });
        let crops: Vec<_> = harness
            .output()
            .shapes
            .iter()
            .filter_map(|s| {
                let Shape::Mesh(mesh) = &s.shape else {
                    return None;
                };
                let bounds = mesh.calc_bounds();
                assert_eq!(bounds.size(), egui::Vec2::splat(178.0));
                Some(Rect::from_points(
                    &mesh.vertices.iter().map(|v| v.uv).collect::<Vec<_>>(),
                ))
            })
            .collect();
        assert_eq!(
            crops,
            [
                Rect::from_min_max(Pos2::new(0.0, 0.0625), Pos2::new(1.0, 0.5625)),
                Rect::from_min_max(Pos2::new(0.25, 0.0), Pos2::new(0.75, 1.0)),
            ]
        );
        drop(harness);
        app.shutdown();
        runtime.shutdown_blocking();
    }

    #[test]
    fn photo_tiles_fill_both_axes_at_default_compact_and_fractional_sizes() {
        for (width, height, cols, rows) in [
            (1348.0, 647.0, 7, 3),
            (852.0, 307.0, 5, 2),
            (1111.0, 515.0, 6, 2),
            (1668.0, 748.0, 9, 3),
        ] {
            let area =
                egui::Rect::from_min_size(Pos2::new(232.0, 184.0), egui::vec2(width, height));
            let grid = photo_grid(width, height);
            assert_eq!((grid.cols, grid.rows), (cols, rows));
            for scale in [1.0, 1.25, 1.5] {
                let tile = |index| grid.tile(area, index, scale);
                let gap = (TILE_GAP * scale).round() / scale;
                assert_eq!(tile(0).min, area.min);
                assert!(tile(grid.capacity() - 1).max.distance(area.max) < 0.75 / scale);
                for col in 1..cols {
                    let spacing = tile(col).left() - tile(col - 1).right();
                    assert!((spacing - gap).abs() < 0.01);
                }
                for row in 1..rows {
                    let spacing = tile(row * cols).top() - tile((row - 1) * cols).bottom();
                    assert!((spacing - gap).abs() < 0.01);
                }
            }
            if cols == 7 {
                let image = media_image_rect(grid.tile(area, 0, 1.0), TILE_FOOTER_H);
                assert_eq!(image.size(), egui::Vec2::splat(178.0));
            }
        }
    }

    #[test]
    fn resizing_keeps_the_first_photo_in_view_and_reloads_only_on_capacity_change() {
        let mut state = PhotosViewState::default();
        let default_grid = photo_grid(1348.0, 647.0);
        assert!(!state.fit_page(default_grid));
        set_photo_page(&mut state, 4, 10);
        assert!(state.fit_page(photo_grid(852.0, 307.0)));
        assert_eq!((state.filters.page, state.filters.per_page), (7, 10));
        assert_eq!(state.page_jump_input, "7");
        assert!(!state.fit_page(photo_grid(855.0, 315.0)));
        assert!(state.fit_page(default_grid));
        assert_eq!(state.filters.page, 4);
    }

    #[test]
    fn same_capacity_reflow_requeues_the_grid_and_filter_changes_hide_old_tiles() {
        use crate::desktop::ui::{
            WorkspaceTab, fonts,
            tests::{render_frame, test_studio_app},
            theme,
        };
        let (_tmp, mut app, runtime) = test_studio_app();
        let ctx = egui::Context::default();
        fonts::install_windows_fonts(&ctx);
        theme::configure_studio_style(&ctx);
        app.workspace = WorkspaceTab::Photos;
        app.photos_view.filters.per_page = 18;
        app.photos_view.filters.status = "uploaded".to_owned();
        app.textures.store_decoded(
            &ctx,
            "small:Sample:p".to_owned(),
            egui::ColorImage::filled([2, 2], egui::Color32::WHITE),
        );
        app.handle_photos(
            0,
            Ok(super::PhotosPage {
                items: vec![mock_photo_item("Sample", "p", "uploaded")],
                page: 1,
                pages: 1,
                total: 1,
                per_page: 18,
            }),
        );
        let visible = |app: &mut crate::desktop::ui::StudioUiApp, size| {
            render_frame(app, &ctx, size, vec![])
                .iter()
                .any(|(text, _)| text == "Sample")
        };
        assert!(visible(&mut app, egui::vec2(1366.0, 900.0)));
        assert_eq!(app.photos_view.grid_cols, 6);
        app.photos_view.prefetched_cols = Some(6);
        let wide = egui::vec2(1920.0, 768.0);
        assert!(visible(&mut app, wide));
        assert_eq!(app.photos_view.grid_cols, 9);
        assert_eq!(app.photos_view.prefetched_cols, None);
        assert_eq!(app.photo_seq, 0);
        app.trigger_photos_load();
        assert!(visible(&mut app, wide));
        app.photos_view.filters.status = "pending".to_owned();
        app.trigger_photos_load();
        // Hold the DB response while several frames of the new filter are drawn.
        for _ in 0..2 {
            assert!(!visible(&mut app, wide));
        }
        app.shutdown();
        runtime.shutdown_blocking();
    }

    #[test]
    fn photo_page_fits_above_navigation_with_and_without_selection() {
        use crate::desktop::shell::window::INITIAL_SIZE;
        use crate::desktop::ui::{
            WorkspaceTab, fonts,
            tests::{render_frame, test_studio_app},
            theme,
        };
        let (_tmp, mut app, runtime) = test_studio_app();
        let ctx = egui::Context::default();
        fonts::install_windows_fonts(&ctx);
        theme::configure_studio_style(&ctx);
        app.workspace = WorkspaceTab::Photos;
        for (size, cols, rows) in [
            (INITIAL_SIZE.into(), 7, 3),
            (egui::vec2(1366.0, 768.0), 6, 2),
            (egui::vec2(960.0, 560.0), 5, 2),
            (egui::vec2(1920.0, 1000.0), 9, 3),
        ] {
            app.photos_view.clear_selection();
            render_frame(&mut app, &ctx, size, vec![]);
            let per_page = (cols * rows) as i64;
            assert_eq!(app.current_photo_query().per_page, per_page);
            let items = (0..per_page)
                .map(|i| {
                    let mut item =
                        mock_photo_item(&format!("Tile {i}"), &i.to_string(), "uploaded");
                    if i == 0 {
                        item.live_video_url = Some(String::new());
                        item.is_favorite = 1;
                        app.textures
                            .store_failed("small:Tile 0:0".into(), "offline".into());
                        return item;
                    }
                    app.textures.store_decoded(
                        &ctx,
                        format!("small:Tile {i}:{i}"),
                        egui::ColorImage::filled([2, 2], egui::Color32::WHITE),
                    );
                    item
                })
                .collect();
            app.handle_photos(
                app.photo_seq,
                Ok(super::PhotosPage {
                    items,
                    page: 1,
                    pages: 2,
                    total: 2 * per_page,
                    per_page,
                }),
            );
            for selected in [false, true] {
                if selected {
                    app.photos_view.toggle_select(
                        "Tile 0".to_owned(),
                        "0".to_owned(),
                        "uploaded".to_owned(),
                    );
                }
                let frame = render_frame(&mut app, &ctx, size, vec![]);
                assert_eq!(app.current_photo_query().per_page, per_page);
                let tiles: Vec<_> = frame
                    .iter()
                    .filter(|(t, _)| t.starts_with("Tile "))
                    .map(|(_, r)| *r)
                    .collect();
                assert_eq!(tiles.len(), cols * rows);
                let page = frame.iter().find(|(t, _)| t == "Page").unwrap().1;
                let missing = frame.iter().find(|(t, _)| t == "No preview").unwrap().1;
                let live = frame.iter().find(|(t, _)| t == "LIVE").unwrap().1;
                assert!(!missing.intersects(live), "{missing:?} vs {live:?}");
                assert!(page.bottom() < size.y);
                assert!(tiles.last().unwrap().bottom() < page.top());
                for row in tiles.chunks_exact(cols) {
                    assert!(
                        row.iter()
                            .all(|r| (r.top() - row[0].top()).abs() < 0.5 && r.right() < size.x)
                    );
                }
            }
        }
        app.shutdown();
        runtime.shutdown_blocking();
    }

    #[test]
    fn album_picker_options_are_sorted_case_insensitively() {
        let rows = [
            AlbumRow {
                album_name: "Zoe".to_owned(),
                uploaded: 1,
                uids: None,
            },
            AlbumRow {
                album_name: "alpha".to_owned(),
                uploaded: 2,
                uids: None,
            },
        ];
        let options = album_options(&rows);
        assert_eq!(options[0].value, "alpha");
        assert_eq!(options[1].value, "Zoe");
    }

    #[test]
    fn account_options_follow_the_selected_album() {
        let users = [
            mock_user("1", "An", Some("Album A")),
            mock_user("2", "Binh", Some("Album B")),
            mock_user("3", "Chi", None),
        ];
        assert_eq!(account_options(&users, "").len(), 3);
        let scoped = account_options(&users, "Album A");
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0].value, "1");

        let mut state = PhotosViewState {
            cached_account_options: account_options(&users, ""),
            uid_draft: "Binh (2)".to_owned(),
            ..PhotosViewState::default()
        };
        state.filters.album = "Album A".to_owned();
        state.filters.uid = "1".to_owned();
        state.scope_account_options(&users, true);
        assert_eq!(state.cached_account_options.len(), 1);
        assert_eq!(state.filters.uid, "1");

        state.filters.uid = "2".to_owned();
        state.uid_draft = "Binh (2)".to_owned();
        state.scope_account_options(&users, false);
        assert_eq!(
            state.filters.uid, "2",
            "refresh must not silently drop a filter"
        );

        state.scope_account_options(&users, true);
        assert_eq!(state.cached_account_options.len(), 1);
        assert_eq!(state.filters.uid, "");
        assert_eq!(state.uid_draft, "");
    }

    fn mock_user(uid: &str, screen_name: &str, album: Option<&str>) -> UserRow {
        UserRow {
            uid: uid.to_owned(),
            screen_name: Some(screen_name.to_owned()),
            discovery_completed: 0,
            full_sync_completed: 0,
            discovery_cursor: None,
            batches_synced: 0,
            updated_at: String::new(),
            full_synced_at: None,
            posts_total: 0,
            posts_pending: 0,
            photos_pending: 0,
            photos_uploaded: 0,
            albums: album.map(str::to_owned),
        }
    }

    #[test]
    fn page_navigation_clamps_to_the_available_pages() {
        let mut state = PhotosViewState::default();
        set_photo_page(&mut state, 9, 3);
        assert_eq!(state.filters.page, 3);
        assert_eq!(state.page_jump_input, "3");
        set_photo_page(&mut state, 0, 3);
        assert_eq!(state.filters.page, 1);
    }

    #[test]
    fn contact_picker_filters_by_label_or_value_case_insensitively() {
        let options = [
            ContactOption {
                value: "123456".to_owned(),
                label: "Album Mẫu (123456)".to_owned(),
            },
            ContactOption {
                value: "999000".to_owned(),
                label: "Người Mẫu (999000)".to_owned(),
            },
        ];
        assert_eq!(matching_contact_options(&options, "").len(), 2);
        let by_label = matching_contact_options(&options, "  album ");
        assert_eq!(by_label.len(), 1);
        assert_eq!(by_label[0].value, "123456");
        let by_value = matching_contact_options(&options, "999");
        assert_eq!(by_value.len(), 1);
        assert_eq!(by_value[0].value, "999000");
    }

    #[test]
    fn reset_filters_clears_drafts_pickers_and_pagination() {
        let mut state = PhotosViewState {
            search_draft: "note:foo".to_owned(),
            search_edited_at: Some(Instant::now()),
            album_draft: "Album".to_owned(),
            album_picker_open: true,
            uid_draft: "123".to_owned(),
            uid_picker_open: true,
            page_jump_input: "7".to_owned(),
            cached_account_options: vec![ContactOption {
                value: "123".to_owned(),
                label: "Album Mẫu (123)".to_owned(),
            }],
            cached_account_album: Some("Album Mẫu".to_owned()),
            ..PhotosViewState::default()
        };
        state.filters.album = "Album Mẫu".to_owned();
        state.filters.uid = "123".to_owned();
        state.filters.page = 7;

        state.reset_filters();

        assert_eq!(state.filters.album, "");
        assert_eq!(state.filters.uid, "");
        assert_eq!(state.filters.page, 1);
        assert!(state.cached_account_options.is_empty());
        assert!(state.cached_account_album.is_none());
        assert_eq!(state.search_draft, "");
        assert!(state.search_edited_at.is_none());
        assert_eq!(state.album_draft, "");
        assert!(!state.album_picker_open);
        assert_eq!(state.uid_draft, "");
        assert!(!state.uid_picker_open);
        assert_eq!(state.page_jump_input, "1");
    }

    fn mock_photo_item(uid: &str, pid: &str, status: &str) -> w2g_db::queries::PhotoItem {
        w2g_db::queries::PhotoItem {
            uid: uid.to_owned(),
            pid: pid.to_owned(),
            post_id: "post1".to_owned(),
            pic_idx: 1,
            total_pics: 1,
            ext: ".jpg".to_owned(),
            status: status.to_owned(),
            taken_at: None,
            taken_ts: None,
            uploaded_at: None,
            attempts: 0,
            last_error: None,
            has_faces: false,
            face_confidence: None,
            face_box_norm: None,
            photo_score: 0.0,
            live_video_url: None,
            live_embedded: 0,
            width: None,
            height: None,
            final_bytes: None,
            filename: None,
            caption_status: "pending".to_owned(),
            is_favorite: 0,
            album_name: None,
        }
    }

    #[test]
    fn photo_selection_helpers_support_toggle_range_page_and_action_filtering() {
        use w2g_sync::maint::photo_actions::PhotoActionKind;

        let page = vec![
            mock_photo_item("u1", "p1", "uploaded"),
            mock_photo_item("u1", "p2", "trashed"),
            mock_photo_item("u1", "p3", "uploaded"),
            mock_photo_item("u1", "p4", "no_face"),
        ];
        let mut state = PhotosViewState::default();

        state.toggle_select("u1".to_owned(), "p1".to_owned(), "uploaded".to_owned());
        assert_eq!(state.selected.len(), 1);
        state.select_range_on_page(&page, "u1", "p3");
        assert_eq!(state.selected.len(), 3);
        assert_eq!(state.selected_counts(), (2, 1));
        assert_eq!(
            state.selected_targets_for(PhotoActionKind::Trash),
            vec![
                ("u1".to_owned(), "p1".to_owned()),
                ("u1".to_owned(), "p3".to_owned())
            ]
        );
        assert_eq!(
            state.selected_targets_for(PhotoActionKind::Restore),
            vec![("u1".to_owned(), "p2".to_owned())]
        );

        state.toggle_select_page(&page);
        assert_eq!(state.selected.len(), 4);
        state.toggle_select_page(&page);
        assert!(state.selected.is_empty());

        state.toggle_select("u1".to_owned(), "p1".to_owned(), "uploaded".to_owned());
        let updated_page = vec![mock_photo_item("u1", "p1", "trashed")];
        state.sync_selected_statuses(&updated_page);
        assert_eq!(state.selected_counts(), (0, 1));
    }

    #[test]
    fn star_outline_alternates_outer_and_inner_radii() {
        let center = Pos2::new(100.0, 100.0);
        let points = star_outline_points(center, 10.0, 4.3);
        assert_eq!(points.len(), 10);
        for (i, p) in points.iter().enumerate() {
            let expected = if i % 2 == 0 { 10.0 } else { 4.3 };
            assert!(
                ((*p - center).length() - expected).abs() < 1e-3,
                "point {i} radius"
            );
        }
        assert!((points[0].y - 90.0).abs() < 1e-3, "first spike points up");
    }
}
