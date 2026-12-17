//! Workspace 4 (`Albums`): searchable album roster rail and Cover Sheet picker.
//!
//! Key items: `AlbumsViewState`, `render_albums_workspace`, `AlbumsEvent`.

use std::collections::{HashMap, HashSet};

use crate::desktop::types::{AlbumConfigDto, ConfigViewDto, JobStartReq};
use egui::{
    Align2, CornerRadius, Frame, Margin, Panel, Pos2, Rect, RichText, ScrollArea, Sense, Stroke,
    TextEdit, Ui, vec2,
};
use w2g_core::text::vietnamese_fold;
use w2g_db::queries::{AlbumRow, UserRow};
use w2g_sync::maint::cover_picker::{PickerAlbum, PickerAlbumsPayload};

use crate::desktop::ui::album_diagnostics::{AlbumStatusCtx, render_album_status_table};
use crate::desktop::ui::albums_covers::render_cover_sheet_pane;
use crate::desktop::ui::curate_tools::{AlbumsToolsState, render_album_studio_pane};
use crate::desktop::ui::fonts::{self, PLAY};
use crate::desktop::ui::formatters::format_int;
use crate::desktop::ui::state::{AlbumDraft, ConfirmDialog, PendingNavAction};
use crate::desktop::ui::texture_cache::StudioTextureCache;
use crate::desktop::ui::theme::{
    CONTROL_H, Palette, elide_to_width, interactive_row_rect, paint_progress_track, primary_button,
    render_empty_state, segmented_tab, segmented_track, std_button, subtle_divider,
};
use crate::desktop::ui::worker::{DataCommand, StudioWorker};

const ROSTER_ROW_HEIGHT: f32 = 42.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum RailFilter {
    #[default]
    All,
    NeedsCover,
    Overrides,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum AlbumsStageTab {
    #[default]
    CoverSheet,
    AlbumStudio,
    Status,
}

/// Cover Sheet toolbar toggles.
#[derive(Debug, Default)]
pub(crate) struct CoverToolbarState {
    pub(crate) selected_only: bool,
    pub(crate) force: bool,
}

/// Interactive state for Workspace 4 (`Albums`).
#[derive(Debug)]
pub(crate) struct AlbumsViewState {
    pub(crate) rail_search: String,
    /// Set by `Ctrl+F`; consumed by the rail search field to take keyboard focus.
    pub(crate) focus_search: bool,
    /// Set by `Ctrl+S`; consumed by the album edit card's save bar.
    pub(crate) save_requested: bool,
    pub(crate) rail_filter: RailFilter,
    pub(crate) selected_album: Option<String>,
    pub(crate) creating_new: bool,
    pub(crate) stage_tab: AlbumsStageTab,
    pub(crate) baseline_draft: AlbumDraft,
    pub(crate) draft: AlbumDraft,
    pub(crate) draft_error: Option<String>,
    pub(crate) saving_album: bool,
    pub(crate) cover_toolbar: CoverToolbarState,
    /// Google Photos title currently shown in the Cover Sheet when an album is split into shards.
    pub(crate) cover_album: Option<String>,
    /// Advance recorded at pick time and applied only when the pick succeeds.
    pub(crate) pending_cover_advance: Option<PendingCoverAdvance>,
    pub(crate) picking_pid: Option<String>,
    /// Album whose candidate cells were last requested, so a selection change reloads them.
    pub(crate) cover_focus: Option<String>,
    pub(crate) loading_covers: bool,
    /// The same destination the next successful sheet pick would open.
    pub(crate) cover_prefetch: Option<CoverAdvanceTarget>,
    pub(crate) tools: AlbumsToolsState,
}

impl Default for AlbumsViewState {
    fn default() -> Self {
        Self {
            rail_search: String::new(),
            focus_search: false,
            save_requested: false,
            rail_filter: RailFilter::All,
            selected_album: None,
            creating_new: false,
            stage_tab: AlbumsStageTab::CoverSheet,
            baseline_draft: AlbumDraft::default(),
            draft: AlbumDraft::default(),
            draft_error: None,
            saving_album: false,
            cover_toolbar: CoverToolbarState::default(),
            cover_album: None,
            pending_cover_advance: None,
            picking_pid: None,
            cover_focus: None,
            loading_covers: false,
            cover_prefetch: None,
            tools: AlbumsToolsState::default(),
        }
    }
}

impl AlbumsViewState {
    pub(crate) fn load_cover_focus(&mut self, worker: &StudioWorker) {
        self.cover_focus.clone_from(&self.selected_album);
        self.loading_covers = true;
        worker.send(DataCommand::LoadCovers {
            focus: self.cover_focus.clone(),
        });
    }

    #[must_use]
    pub(crate) fn is_dirty(&self) -> bool {
        self.draft != self.baseline_draft
    }

    pub(crate) fn revert_draft(&mut self) {
        self.draft = self.baseline_draft.clone();
        self.draft_error = None;
    }

    /// Take the pending advance only when it belongs to the album whose pick just finished.
    pub(crate) fn take_cover_advance_for(
        &mut self,
        album_name: &str,
    ) -> Option<PendingCoverAdvance> {
        match self.pending_cover_advance.as_ref() {
            Some(pending) if pending.source_title == album_name => {
                self.pending_cover_advance.take()
            }
            _ => None,
        }
    }

    pub(crate) fn select_album_from_config(
        &mut self,
        name: Option<String>,
        albums: &[AlbumConfigDto],
    ) {
        self.creating_new = false;
        self.selected_album = name;
        let keep_cover_album = match (self.selected_album.as_deref(), self.cover_album.as_deref()) {
            (Some(selected), Some(cover)) => {
                cover == selected || parse_shard_years(selected, cover).is_some()
            }
            _ => false,
        };
        if !keep_cover_album {
            self.cover_album = None;
        }
        let cfg = self
            .selected_album
            .as_deref()
            .and_then(|sel| albums.iter().find(|a| a.name == sel));
        let fresh = AlbumDraft::from_album(cfg);
        self.baseline_draft = fresh.clone();
        self.draft = fresh;
        self.draft_error = None;
    }

    pub(crate) fn start_new_album(&mut self) {
        self.creating_new = true;
        self.stage_tab = AlbumsStageTab::AlbumStudio;
        self.baseline_draft = AlbumDraft::default();
        self.draft = AlbumDraft::default();
        self.draft_error = None;
    }

    pub(crate) fn sync_with_config(
        &mut self,
        view: &ConfigViewDto,
        covers: Option<&PickerAlbumsPayload>,
        force_rebind: bool,
    ) {
        if self.creating_new && !force_rebind {
            return;
        }
        let target = self
            .selected_album
            .clone()
            .filter(|sel| {
                view.albums.iter().any(|a| a.name == *sel)
                    || (view.albums.is_empty()
                        && covers.is_some_and(|c| c.albums.iter().any(|a| a.album_name == *sel)))
            })
            .or_else(|| view.albums.first().map(|a| a.name.clone()))
            .or_else(|| {
                covers
                    .and_then(|c| c.albums.first())
                    .map(|a| a.album_name.clone())
            });
        if force_rebind || !self.is_dirty() || self.selected_album != target {
            self.select_album_from_config(target, &view.albums);
        }
    }

    pub(crate) fn fallback_select_from_covers(
        &mut self,
        covers: &PickerAlbumsPayload,
        config_view: Option<&ConfigViewDto>,
    ) {
        if self.creating_new || self.selected_album.is_some() {
            return;
        }
        let config_albums = config_view.map_or(&[][..], |c| c.albums.as_slice());
        if !config_albums.is_empty() {
            return;
        }
        if let Some(first) = covers.albums.first() {
            self.select_album_from_config(Some(first.album_name.clone()), config_albums);
        }
    }
}

/// Parse the year range of a shard title (`<Name> <Year>` or `<Name> <Start>–<End>`).
///
/// The suffix must match `format_album_shard_title` exactly. A real album literally named
/// `<Name> <Year>` is indistinguishable from a shard in this title namespace, so the canonical
/// form is the best available pin; resolving that ambiguity needs the index to carry the source
/// album and years.
fn parse_shard_years(album_name: &str, title: &str) -> Option<(i32, i32)> {
    split_shard_title(title)
        .filter(|(parent, _)| *parent == album_name.trim())
        .map(|(_, years)| years)
}

/// Picker entries grouped by album name, with year shards attached to their parent album.
pub(super) type CoverGroups<'a> = HashMap<&'a str, Vec<&'a PickerAlbum>>;

/// A successful pick returns a fresh roster. Keep the current grid only for unchanged targets.
pub(super) fn reuse_cover_cells(roster: &mut PickerAlbumsPayload, previous: PickerAlbumsPayload) {
    for old in previous.albums.into_iter().filter(|a| !a.cells.is_empty()) {
        if let Some(target) = roster.albums.iter_mut().find(|t| {
            t.album_num == old.album_num
                && t.start_year == old.start_year
                && t.end_year == old.end_year
                && t.album_name == old.album_name
        }) {
            target.cells = old.cells;
        }
    }
}

/// Parent album and years of a canonical shard title (`<Name> <Year>` or `<Name> <Start>–<End>`).
fn split_shard_title(title: &str) -> Option<(&str, (i32, i32))> {
    w2g_core::datetime::parse_album_shard_title(title)
}

/// Build [`CoverGroups`] once per frame instead of rescanning every picker entry per album.
pub(super) fn cover_groups(albums: &[PickerAlbum]) -> CoverGroups<'_> {
    let mut seen = HashSet::new();
    let unique: Vec<&PickerAlbum> = albums
        .iter()
        .filter(|entry| seen.insert(entry.album_name.as_str()))
        .collect();
    let mut groups: CoverGroups<'_> = HashMap::new();
    for entry in &unique {
        groups
            .entry(entry.album_name.as_str())
            .or_default()
            .push(*entry);
    }
    for entry in &unique {
        if let Some((parent, _)) = split_shard_title(&entry.album_name)
            && parent != entry.album_name
        {
            groups.entry(parent).or_default().push(*entry);
        }
    }
    for (name, group) in &mut groups {
        group.sort_by_key(|entry| parse_shard_years(name, &entry.album_name));
    }
    groups
}

/// Every picker entry of one album: the main Google Photos album first, then its year shards.
pub(super) fn cover_group<'g, 'a>(
    groups: &'g CoverGroups<'a>,
    album_name: &str,
) -> &'g [&'a PickerAlbum] {
    groups.get(album_name).map_or(&[], Vec::as_slice)
}

/// Cover progress of one album across its main entry and year shards.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct CoverGroupState {
    all_picked: bool,
    any_cells: bool,
}

/// Where the Cover Sheet moves after a successful pick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CoverAdvanceTarget {
    Chip(String),
    NextAlbum(String),
}

/// Advance recorded at pick time and applied only when `CoverPicked` reports success.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingCoverAdvance {
    pub(crate) source_title: String,
    pub(crate) parent_album: Option<String>,
    pub(crate) cover_album: Option<String>,
    pub(crate) target: CoverAdvanceTarget,
}

fn cover_group_state(groups: &CoverGroups<'_>, album_name: &str) -> CoverGroupState {
    let group = cover_group(groups, album_name);
    CoverGroupState {
        all_picked: !group.is_empty() && group.iter().all(|entry| entry.picked),
        any_cells: group.iter().any(|entry| !entry.cells.is_empty()),
    }
}

/// Next unpicked entry after `current`, wrapping once so a partly done group still advances.
pub(super) fn next_unpicked_cover_target(group: &[&PickerAlbum], current: &str) -> Option<String> {
    let pos = group.iter().position(|entry| entry.album_name == current)?;
    group
        .iter()
        .skip(pos + 1)
        .chain(group.iter().take(pos))
        .find(|entry| !entry.picked && !entry.cells.is_empty())
        .map(|entry| entry.album_name.clone())
}

/// Next album in the visible roster that still has an unpicked cover entry.
fn next_album_needing_cover(
    filtered: &[(usize, &AlbumConfigDto)],
    current: Option<&str>,
    groups: &CoverGroups<'_>,
) -> Option<String> {
    let pos = current.and_then(|name| filtered.iter().position(|(_, album)| album.name == name))?;
    filtered[pos + 1..]
        .iter()
        .find(|(_, album)| !cover_group_state(groups, &album.name).all_picked)
        .map(|(_, album)| album.name.clone())
}

/// Picked and total cover entries across the configured albums (year shards included), so
/// cover entries of renamed or deleted albums never inflate the progress meter.
fn cover_progress(albums: &[AlbumConfigDto], groups: &CoverGroups<'_>) -> (usize, usize) {
    albums.iter().fold((0, 0), |(picked, total), album| {
        let group = cover_group(groups, &album.name);
        (
            picked + group.iter().filter(|entry| entry.picked).count(),
            total + group.len(),
        )
    })
}

/// Albums visible in the roster under the current search and filter, plus the next cover target.
fn filtered_roster<'a>(
    state: &AlbumsViewState,
    albums: &'a [AlbumConfigDto],
    groups: &CoverGroups<'_>,
) -> (Vec<(usize, &'a AlbumConfigDto)>, Option<String>) {
    let q = vietnamese_fold(state.rail_search.trim());
    let filtered: Vec<(usize, &AlbumConfigDto)> = albums
        .iter()
        .enumerate()
        .filter(|(_, a)| {
            if state.rail_filter == RailFilter::NeedsCover
                && cover_group_state(groups, &a.name).all_picked
            {
                return false;
            }
            if state.rail_filter == RailFilter::Overrides && !a.overrides.has_overrides() {
                return false;
            }
            q.is_empty()
                || vietnamese_fold(&a.name).contains(&q)
                || vietnamese_fold(a.han.as_deref().unwrap_or("")).contains(&q)
                || a.uids.iter().any(|u| vietnamese_fold(u).contains(&q))
        })
        .collect();
    let next = next_album_needing_cover(&filtered, state.selected_album.as_deref(), groups);
    (filtered, next)
}

/// Side-effect returned from `Albums` back to `StudioUiApp`.
#[derive(Debug)]
pub(crate) enum AlbumsEvent {
    Navigate(PendingNavAction),
    Confirm(ConfirmDialog),
}

/// Cached config, DB, cover, and worker services for the `Albums` workspace.
pub(crate) struct AlbumsWorkspaceCtx<'a> {
    pub(crate) config_view: Option<&'a ConfigViewDto>,
    pub(crate) db_albums: &'a [AlbumRow],
    pub(crate) users: &'a [UserRow],
    pub(crate) covers: Option<&'a PickerAlbumsPayload>,
    pub(crate) textures: &'a mut StudioTextureCache,
    pub(crate) worker: &'a StudioWorker,
}

/// Render Workspace 4 (`Albums`).
pub(crate) fn render_albums_workspace(
    ui: &mut Ui,
    state: &mut AlbumsViewState,
    ctx: AlbumsWorkspaceCtx<'_>,
) -> Option<AlbumsEvent> {
    let AlbumsWorkspaceCtx {
        config_view,
        db_albums,
        users,
        covers,
        textures,
        worker,
    } = ctx;
    let pal = Palette::for_ui(ui);
    if state.cover_focus != state.selected_album {
        state.load_cover_focus(worker);
    }
    let albums = config_view.map_or(&[][..], |c| c.albums.as_slice());
    let uploaded_map: HashMap<&str, i64> = db_albums
        .iter()
        .map(|r| (r.album_name.as_str(), r.uploaded))
        .collect();
    let groups = covers.map_or_else(CoverGroups::new, |c| cover_groups(&c.albums));

    let (filtered_albums, next_cover_album) = filtered_roster(state, albums, &groups);
    let (picked_covers, total_covers) = cover_progress(albums, &groups);

    let mut out_event: Option<AlbumsEvent> = None;

    ui.painter()
        .rect_filled(ui.available_rect_before_wrap(), 0, pal.canvas);
    let rail_frame = Frame::new()
        .fill(pal.surface)
        .stroke(Stroke::new(1.0, pal.line))
        .corner_radius(CornerRadius::same(13))
        .outer_margin(Margin {
            left: 20,
            right: 0,
            top: 10,
            bottom: 10,
        })
        .inner_margin(Margin::same(12));
    Panel::left("curate_album_roster_rail")
        .show_separator_line(false)
        .frame(rail_frame)
        .default_size(330.0)
        .min_size(276.0)
        .max_size(410.0)
        .show(ui, |ui| {
            if let Some(ev) = render_roster_rail(
                ui,
                &pal,
                state,
                RosterRailCtx {
                    albums,
                    uploaded_map: &uploaded_map,
                    cover_groups: &groups,
                    picked_count: picked_covers,
                    total_covers,
                },
                &filtered_albums,
            ) {
                out_event = Some(ev);
            }
        });

    let stage_frame = Frame::new()
        .fill(pal.canvas)
        .inner_margin(Margin::symmetric(18, 10));
    egui::CentralPanel::default()
        .frame(stage_frame)
        .show(ui, |ui| {
            let selected_cfg = state
                .selected_album
                .as_deref()
                .and_then(|sel| albums.iter().find(|a| a.name == sel));
            let cover_entries = state
                .selected_album
                .as_deref()
                .map_or(&[][..], |sel| cover_group(&groups, sel));
            let selected_picker = cover_entries
                .iter()
                .copied()
                .find(|entry| Some(entry.album_name.as_str()) == state.selected_album.as_deref());

            if let Some(ev) =
                render_stage_header(ui, &pal, state, selected_cfg, selected_picker, worker)
            {
                out_event = Some(ev);
            }
            subtle_divider(ui, &pal);

            let stage_h = ui.available_height().max(320.0);
            let ev = if state.creating_new {
                render_album_studio_pane(ui, &pal, state, stage_h, worker)
            } else {
                match state.stage_tab {
                    AlbumsStageTab::CoverSheet => render_cover_sheet_pane(
                        ui,
                        &pal,
                        state,
                        cover_entries,
                        next_cover_album.as_deref(),
                        textures,
                        worker,
                    ),
                    AlbumsStageTab::AlbumStudio => {
                        render_album_studio_pane(ui, &pal, state, stage_h, worker)
                    }
                    AlbumsStageTab::Status => render_album_status_table(
                        ui,
                        &pal,
                        state,
                        AlbumStatusCtx {
                            albums,
                            uploaded_map: &uploaded_map,
                            cover_groups: &groups,
                            users,
                            stage_h,
                        },
                    ),
                }
            };
            if let Some(ev) = ev {
                out_event = Some(ev);
            }
        });

    out_event
}

/// Album, upload, cover, and progress slices for the roster rail.
#[derive(Clone, Copy)]
struct RosterRailCtx<'a, 'k> {
    albums: &'a [AlbumConfigDto],
    uploaded_map: &'a HashMap<&'k str, i64>,
    cover_groups: &'a CoverGroups<'k>,
    picked_count: usize,
    total_covers: usize,
}

fn render_roster_rail(
    ui: &mut Ui,
    pal: &Palette,
    state: &mut AlbumsViewState,
    ctx: RosterRailCtx<'_, '_>,
    filtered: &[(usize, &AlbumConfigDto)],
) -> Option<AlbumsEvent> {
    let RosterRailCtx {
        albums,
        uploaded_map,
        cover_groups,
        picked_count,
        total_covers,
    } = ctx;
    let mut nav: Option<AlbumsEvent> = None;

    ui.horizontal(|ui| {
        ui.set_min_height(CONTROL_H);
        ui.label(
            RichText::new(format!("Albums ({})", albums.len()))
                .heading()
                .color(pal.ink),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.add(primary_button(pal, "+ New")).clicked() {
                nav = Some(AlbumsEvent::Navigate(PendingNavAction::StartNewAlbum));
            }
        });
    });

    render_cover_progress_meter(ui, pal, picked_count, total_covers);

    ui.add_space(6.0);
    let rail_search_resp = ui.add_sized(
        [ui.available_width(), CONTROL_H],
        TextEdit::singleline(&mut state.rail_search).hint_text("Search album, Han name, UID..."),
    );
    let rail_search_resp = rail_search_resp.accessible_name("Search albums (Ctrl+F to focus)");
    let rail_search_resp = rail_search_resp.on_hover_text("Search albums (Ctrl+F to focus)");
    if state.focus_search {
        rail_search_resp.request_focus();
        state.focus_search = false;
    }
    ui.add_space(4.0);
    segmented_track(ui, pal, |ui| {
        if segmented_tab(ui, pal, state.rail_filter == RailFilter::All, "All") {
            state.rail_filter = RailFilter::All;
        }
        if segmented_tab(
            ui,
            pal,
            state.rail_filter == RailFilter::NeedsCover,
            "Needs Cover",
        ) {
            state.rail_filter = RailFilter::NeedsCover;
        }
        if segmented_tab(
            ui,
            pal,
            state.rail_filter == RailFilter::Overrides,
            "Overrides",
        ) {
            state.rail_filter = RailFilter::Overrides;
        }
    });
    subtle_divider(ui, pal);

    let scroll = ScrollArea::vertical()
        .id_salt("curate_rail_scroll")
        .auto_shrink([false, false]);
    if filtered.is_empty() {
        scroll.show(ui, |ui| {
            let title = if albums.is_empty() {
                "No albums yet"
            } else {
                "No matching albums"
            };
            render_empty_state(
                ui,
                pal,
                24.0,
                fonts::icons::regular::FOLDERS,
                title,
                None,
                |_| {},
            );
        });
    } else {
        scroll.show_rows(ui, ROSTER_ROW_HEIGHT, filtered.len(), |ui, rows| {
            for &(idx, alb) in &filtered[rows] {
                let active = !state.creating_new
                    && state.selected_album.as_deref() == Some(alb.name.as_str());
                let uploaded = uploaded_map.get(alb.name.as_str()).copied().unwrap_or(0);
                let cover = cover_group_state(cover_groups, &alb.name);
                if render_roster_item(ui, pal, idx, alb, uploaded, cover, active) && !active {
                    nav = Some(AlbumsEvent::Navigate(PendingNavAction::SelectAlbum(
                        alb.name.clone(),
                    )));
                }
            }
        });
    }

    nav
}

fn render_cover_progress_meter(ui: &mut Ui, pal: &Palette, picked: usize, total: usize) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("Covers {picked} / {total} picked"))
                .monospace()
                .color(pal.ink_3),
        );
        if total > 0 {
            let pct = ((picked as f32) / (total as f32)) * 100.0;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new(format!("{pct:.0}%"))
                        .monospace()
                        .color(if picked == total { pal.ok } else { pal.accent }),
                );
            });
        }
    });
    let w = ui.available_width().max(40.0);
    let (bar_rect, _) = ui.allocate_exact_size(vec2(w, 4.0), Sense::hover());
    paint_progress_track(
        ui.painter(),
        pal,
        bar_rect,
        2,
        (total > 0 && picked > 0).then(|| ((picked as f32) / (total as f32)).max(0.02)),
        if picked == total { pal.ok } else { pal.accent },
    );
}

fn render_roster_item(
    ui: &mut Ui,
    pal: &Palette,
    idx: usize,
    alb: &AlbumConfigDto,
    uploaded: i64,
    cover: CoverGroupState,
    active: bool,
) -> bool {
    let avail_w = ui.available_width().max(160.0);
    let (_, rect) = ui.allocate_space(vec2(avail_w, ROSTER_ROW_HEIGHT));
    let id = ui.make_persistent_id(("album_roster_row", alb.name.as_str()));
    let resp = ui
        .interact(rect, id, Sense::click())
        .accessible_name(alb.name.as_str());
    if resp.gained_focus() {
        let keyboard = matches!(
            resp.focused_via(),
            Some(egui::FocusDirection::Next | egui::FocusDirection::Previous)
        );
        resp.scroll_to_me(keyboard.then_some(egui::Align::Center));
    }
    interactive_row_rect(ui, pal, rect, active, resp.hovered());

    let painter = ui.painter_at(rect);
    let dot_col = if cover.all_picked {
        pal.ok
    } else if cover.any_cells {
        pal.warn
    } else {
        pal.line_strong
    };
    painter.circle_filled(
        Pos2::new(rect.left() + 13.0, rect.top() + 14.5),
        3.5,
        dot_col,
    );

    let count_text = format_int(uploaded);
    let count_font = fonts::MONO;
    let count_w = painter
        .layout_no_wrap(count_text.clone(), count_font.clone(), pal.ink_3)
        .size()
        .x;
    let text_left = rect.left() + 24.0;
    let name_font = fonts::BODY;
    let name_max = (rect.right() - 16.0 - count_w - text_left).max(24.0);
    let short_name = elide_to_width(&painter, &alb.name, &name_font, name_max);
    if short_name != alb.name {
        resp.clone().on_hover_text(&alb.name);
    }
    painter.text(
        Pos2::new(text_left, rect.top() + 14.5),
        Align2::LEFT_CENTER,
        short_name,
        name_font,
        if active { pal.ink } else { pal.ink_2 },
    );

    let sub_left = match alb.han.as_deref() {
        Some(h) if !h.is_empty() => format!("#{} · {h}", idx + 1),
        _ => format!("#{}", idx + 1),
    };
    let sub_font = fonts::CAPTION;
    let sub_reserve = if alb.overrides.has_overrides() {
        40.0
    } else {
        8.0
    };
    let sub_max = (rect.right() - sub_reserve - text_left).max(24.0);
    let short_sub = elide_to_width(&painter, &sub_left, &sub_font, sub_max);
    painter.text(
        Pos2::new(text_left, rect.bottom() - 10.5),
        Align2::LEFT_CENTER,
        short_sub,
        sub_font,
        pal.ink_3,
    );

    painter.text(
        Pos2::new(rect.right() - 8.0, rect.top() + 14.5),
        Align2::RIGHT_CENTER,
        count_text,
        count_font,
        if active { pal.accent } else { pal.ink_3 },
    );
    if alb.overrides.has_overrides() {
        let ov_rect = Rect::from_min_size(
            Pos2::new(rect.right() - 36.0, rect.bottom() - 20.0),
            vec2(28.0, 18.0),
        );
        painter.rect_filled(ov_rect, CornerRadius::same(4), pal.accent_soft);
        painter.text(
            ov_rect.center(),
            Align2::CENTER_CENTER,
            "OV",
            fonts::MONO,
            pal.accent,
        );
    }

    resp.clicked()
}

fn render_stage_header(
    ui: &mut Ui,
    pal: &Palette,
    state: &mut AlbumsViewState,
    selected_cfg: Option<&AlbumConfigDto>,
    selected_picker: Option<&PickerAlbum>,
    worker: &StudioWorker,
) -> Option<AlbumsEvent> {
    let mut out_event = None;
    let selected_cfg = selected_cfg.filter(|_| !state.creating_new);
    let heading = if state.creating_new {
        "New Album"
    } else {
        selected_cfg
            .map(|a| a.name.as_str())
            .or_else(|| selected_picker.map(|p| p.album_name.as_str()))
            .unwrap_or("Select an Album")
    };
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), CONTROL_H),
        egui::Layout::right_to_left(egui::Align::Center),
        |ui| {
            if let Some(cfg) = selected_cfg {
                if ui
                    .add(primary_button(pal, format!("{PLAY} Sync Album")))
                    .clicked()
                {
                    worker.send(DataCommand::StartJob(JobStartReq::Sync {
                        album: Some(cfg.name.clone()),
                        dry_run: false,
                    }));
                }
                if ui.add(std_button("View Photos")).clicked() {
                    out_event = Some(AlbumsEvent::Navigate(PendingNavAction::OpenPhotosAlbum(
                        cfg.name.clone(),
                    )));
                }
            }
            ui.vertical(|ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.add(
                    egui::Label::new(RichText::new(heading).heading().color(pal.ink)).truncate(),
                )
                .on_hover_text(heading);
                if let Some(cfg) = selected_cfg {
                    let sub = match cfg.han.as_deref() {
                        Some(h) if !h.is_empty() => format!("{h} · {}", cfg.uids.join(", ")),
                        _ => cfg.uids.join(", "),
                    };
                    ui.add(
                        egui::Label::new(RichText::new(&sub).monospace().color(pal.ink_3))
                            .truncate(),
                    )
                    .on_hover_text(sub);
                }
            });
        },
    );
    if !state.creating_new {
        segmented_track(ui, pal, |ui| {
            if segmented_tab(
                ui,
                pal,
                state.stage_tab == AlbumsStageTab::CoverSheet,
                "Covers",
            ) {
                state.stage_tab = AlbumsStageTab::CoverSheet;
            }
            if segmented_tab(ui, pal, state.stage_tab == AlbumsStageTab::Status, "Status") {
                state.stage_tab = AlbumsStageTab::Status;
            }
            let studio_lbl = if state.is_dirty() {
                "Edit Album •"
            } else {
                "Edit Album"
            };
            if segmented_tab(
                ui,
                pal,
                state.stage_tab == AlbumsStageTab::AlbumStudio,
                studio_lbl,
            ) {
                state.stage_tab = AlbumsStageTab::AlbumStudio;
            }
        });
    }
    out_event
}

#[cfg(test)]
mod tests {
    use crate::desktop::types::AlbumOverrides;
    use w2g_sync::maint::cover_picker::PickerCell;

    use super::*;

    fn picker_entry(name: &str, picked: bool, cells: usize) -> PickerAlbum {
        PickerAlbum {
            album_num: 1,
            start_year: i32::MIN,
            end_year: i32::MAX,
            album_name: name.to_owned(),
            cells: (0..cells)
                .map(|i| PickerCell {
                    cell: i + 1,
                    uid: "u1".to_owned(),
                    pid: format!("pid{i}"),
                    ext: ".jpg".to_owned(),
                    media_key: Some(format!("mk{i}")),
                })
                .collect(),
            cover: picked.then(|| "mk0".to_owned()),
            picked,
        }
    }

    fn config_album(name: &str) -> AlbumConfigDto {
        AlbumConfigDto {
            name: name.to_owned(),
            han: None,
            uids: Vec::new(),
            overrides: AlbumOverrides::default(),
        }
    }

    #[test]
    fn pick_reuses_only_unchanged_shortlists_and_keeps_fresh_cover_state() {
        let mut shard = picker_entry("A 2020", false, 2);
        shard.start_year = 2020;
        shard.end_year = 2020;
        let previous = PickerAlbumsPayload {
            total: 2,
            picked: 0,
            albums: vec![picker_entry("A", false, 3), shard.clone()],
        };
        shard.end_year = 2021;
        shard.cells.clear();
        let mut fresh = PickerAlbumsPayload {
            total: 2,
            picked: 1,
            albums: vec![picker_entry("A", true, 0), shard],
        };
        reuse_cover_cells(&mut fresh, previous);
        assert_eq!(fresh.albums[0].cells.len(), 3);
        assert!(fresh.albums[0].picked);
        assert_eq!(fresh.albums[0].cover.as_deref(), Some("mk0"));
        assert_eq!(fresh.albums[1].cells, Vec::new());
    }

    #[test]
    fn cover_groups_attach_shards_and_advance_to_the_next_unpicked_entry() {
        assert_eq!(
            parse_shard_years("Album Mẫu", "Album Mẫu 2015–2019"),
            Some((2015, 2019))
        );
        assert_eq!(
            parse_shard_years("Album Mẫu", "Album Mẫu 2022"),
            Some((2022, 2022))
        );
        assert_eq!(parse_shard_years("Album Mẫu", "Album Mẫu Studio"), None);
        assert_eq!(parse_shard_years("Album Mẫu", "Album Mẫu 2"), None);
        assert_eq!(parse_shard_years("Album Mẫu", "Album khác 2022"), None);
        // Only the canonical form produced by `format_album_shard_title` groups.
        assert_eq!(
            parse_shard_years("Album Mẫu", "Album Mẫu 2015 – 2019"),
            None
        );
        assert_eq!(parse_shard_years("Album Mẫu", "Album Mẫu2015"), None);
        assert_eq!(parse_shard_years("Album Mẫu", "Album Mẫu 2022–2015"), None);

        let main = picker_entry("Album Mẫu", true, 2);
        let old = picker_entry("Album Mẫu 2015–2019", false, 1);
        let recent = picker_entry("Album Mẫu 2022", false, 1);
        let unrelated = picker_entry("Album Mẫu Studio", false, 1);
        let picker = [main, old, recent, unrelated];
        let groups = cover_groups(&picker);

        let group = cover_group(&groups, "Album Mẫu");
        let names: Vec<&str> = group.iter().map(|e| e.album_name.as_str()).collect();
        assert_eq!(
            names,
            ["Album Mẫu", "Album Mẫu 2015–2019", "Album Mẫu 2022"]
        );
        let state = cover_group_state(&groups, "Album Mẫu");
        assert!(!state.all_picked);
        assert!(state.any_cells);

        // Wraps past the end and skips picked entries.
        assert_eq!(
            next_unpicked_cover_target(group, "Album Mẫu 2022").as_deref(),
            Some("Album Mẫu 2015–2019")
        );
        assert_eq!(
            next_unpicked_cover_target(group, "Album Mẫu 2015–2019").as_deref(),
            Some("Album Mẫu 2022")
        );

        // Input order is irrelevant: the main entry stays first, then shards by year.
        let shuffled = [
            picker_entry("Album Mẫu 2022", false, 1),
            picker_entry("Album Mẫu", true, 2),
            picker_entry("Album Mẫu 2015–2019", false, 1),
        ];
        let shuffled_groups = cover_groups(&shuffled);
        let names: Vec<&str> = cover_group(&shuffled_groups, "Album Mẫu")
            .iter()
            .map(|e| e.album_name.as_str())
            .collect();
        assert_eq!(
            names,
            ["Album Mẫu", "Album Mẫu 2015–2019", "Album Mẫu 2022"]
        );

        // Non-canonical year suffixes never attach to the parent group.
        let odd = [
            picker_entry("Album Mẫu 2", false, 1),
            picker_entry("Album Mẫu 10000", false, 1),
            picker_entry("Album Mẫu -2022", false, 1),
            picker_entry("Album Mẫu 2022–2015", false, 1),
        ];
        let odd_groups = cover_groups(&odd);
        assert_eq!(cover_group(&odd_groups, "Album Mẫu").len(), 0);

        // A fully picked group moves the picker to the next visible album.
        let all_main = picker_entry("Album Mẫu", true, 2);
        let all_old = picker_entry("Album Mẫu 2015–2019", true, 1);
        let next = picker_entry("Tiếp Theo", false, 1);
        let all_picker = [all_main, all_old, next];
        let all_groups = cover_groups(&all_picker);
        assert!(cover_group_state(&all_groups, "Album Mẫu").all_picked);
        let albums = [
            config_album("Album Mẫu"),
            config_album("Tiếp Theo"),
            config_album("Đã Xong"),
        ];
        let filtered: Vec<(usize, &AlbumConfigDto)> = albums.iter().enumerate().collect();
        assert_eq!(
            next_album_needing_cover(&filtered, Some("Album Mẫu"), &all_groups).as_deref(),
            Some("Tiếp Theo")
        );
        assert_eq!(next_album_needing_cover(&filtered, None, &all_groups), None);
        assert_eq!(
            next_album_needing_cover(&filtered, Some("Không có"), &all_groups),
            None
        );
        assert_eq!(
            next_album_needing_cover(&filtered, Some("Đã Xong"), &all_groups),
            None
        );
        // Main + shard of Album Mẫu are picked; Tiếp Theo is not; Đã Xong has no entry.
        assert_eq!(cover_progress(&albums, &all_groups), (2, 3));
        // Orphan covers of albums outside the config never count.
        let orphan_picker = [
            picker_entry("Album Mẫu", true, 2),
            picker_entry("Album Mẫu 2015–2019", true, 1),
            picker_entry("Tiếp Theo", false, 1),
            picker_entry("Album Mẫu đã đổi tên", true, 1),
        ];
        let orphan_groups = cover_groups(&orphan_picker);
        assert_eq!(cover_progress(&albums, &orphan_groups), (2, 3));
    }

    #[test]
    fn cover_groups_pin_ambiguous_names_skip_empty_entries_and_reset_selection() {
        // A real album named `<Name> <Year>` is indistinguishable from a shard: pin the behavior.
        let parent = picker_entry("Album Mẫu", true, 1);
        let year_named = picker_entry("Album Mẫu 2022", false, 1);
        let picker = [parent, year_named];
        let groups = cover_groups(&picker);
        let names: Vec<&str> = cover_group(&groups, "Album Mẫu")
            .iter()
            .map(|e| e.album_name.as_str())
            .collect();
        assert_eq!(names, ["Album Mẫu", "Album Mẫu 2022"]);
        let names: Vec<&str> = cover_group(&groups, "Album Mẫu 2022")
            .iter()
            .map(|e| e.album_name.as_str())
            .collect();
        assert_eq!(names, ["Album Mẫu 2022"]);

        // Duplicate picker titles keep the first entry; orphan shards still group under their parent.
        let first = picker_entry("Dup", false, 2);
        let second = picker_entry("Dup", true, 0);
        let orphan = picker_entry("Orphan 2020", false, 1);
        let dup_picker = [first, second, orphan];
        let dup_groups = cover_groups(&dup_picker);
        let dup = cover_group(&dup_groups, "Dup");
        assert_eq!(dup.len(), 1);
        assert_eq!(dup[0].cells.len(), 2);
        assert_eq!(cover_group(&dup_groups, "Orphan").len(), 1);

        // An empty entry is skipped by the advance but still blocks `all_picked`.
        let main = picker_entry("A", false, 1);
        let empty = picker_entry("A 2015", false, 0);
        let shard = picker_entry("A 2016", false, 1);
        let shard_picker = [main, empty, shard];
        let shard_groups = cover_groups(&shard_picker);
        let shard_group = cover_group(&shard_groups, "A");
        assert_eq!(
            next_unpicked_cover_target(shard_group, "A").as_deref(),
            Some("A 2016")
        );
        assert!(!cover_group_state(&shard_groups, "A").all_picked);
        // A shard selection survives reselecting the same album but not a switch.
        let mut state = AlbumsViewState::default();
        let albums = [config_album("Album Mẫu"), config_album("Khác")];
        state.select_album_from_config(Some("Album Mẫu".to_owned()), &albums);
        state.cover_album = Some("Album Mẫu 2022".to_owned());
        state.select_album_from_config(Some("Album Mẫu".to_owned()), &albums);
        assert_eq!(state.cover_album.as_deref(), Some("Album Mẫu 2022"));
        state.select_album_from_config(Some("Khác".to_owned()), &albums);
        assert_eq!(state.cover_album, None);

        // A pending advance is taken only for the album whose pick finished.
        state.pending_cover_advance = Some(PendingCoverAdvance {
            source_title: "A".to_owned(),
            parent_album: Some("A".to_owned()),
            cover_album: None,
            target: CoverAdvanceTarget::Chip("A 2016".to_owned()),
        });
        assert!(state.take_cover_advance_for("B").is_none());
        assert!(state.pending_cover_advance.is_some());
        assert_eq!(
            state.take_cover_advance_for("A").map(|p| p.target),
            Some(CoverAdvanceTarget::Chip("A 2016".to_owned()))
        );
        assert!(state.pending_cover_advance.is_none());
    }
}
