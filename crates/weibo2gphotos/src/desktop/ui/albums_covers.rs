//! Cover Sheet pane: candidate grid, toolbar actions, and per-cell cover tiles.

use egui::emath::GuiRounding;
use egui::{Align2, CornerRadius, Pos2, Rect, ScrollArea, Sense, Stroke, Ui, vec2};
use w2g_core::net::sina_cdn::ThumbSize;
use w2g_sync::maint::cover_picker::{COVER_CELL_LIMIT, PickerAlbum, PickerCell};

use crate::desktop::types::JobStartReq;
use crate::desktop::ui::albums::{
    AlbumsEvent, AlbumsViewState, CoverAdvanceTarget, PendingCoverAdvance,
    next_unpicked_cover_target,
};
use crate::desktop::ui::fonts::{self, CHECK};
use crate::desktop::ui::formatters::compute_contact_grid_columns;
use crate::desktop::ui::media_tile::{
    TILE_GAP, TextureMode, TextureSlotCtx, TileGrid, paint_grid_skeleton, paint_media_tile_frame,
    prefetch_thumbnails, render_texture_slot,
};
use crate::desktop::ui::state::{ConfirmAction, ConfirmDialog};
use crate::desktop::ui::texture_cache::StudioTextureCache;
use crate::desktop::ui::theme::{Palette, primary_button, render_empty_state, toolbar_card_frame};
use crate::desktop::ui::thumb_loader::{ThumbJobSource, ThumbPriority, ThumbRequest};
use crate::desktop::ui::worker::{CoverPickOrigin, DataCommand, StudioWorker};

const PREFETCH_TILES: usize = 12;
const MIN_COVER_SIDE: f32 = 110.0;

fn cover_grid(size: egui::Vec2) -> TileGrid {
    // The full sheet fits in eight columns, or ten on wide, short viewports.
    let max_cols = if size.x > 2.0 * size.y { 10 } else { 8 };
    let cols = compute_contact_grid_columns(size.x, MIN_COVER_SIDE, TILE_GAP).min(max_cols);
    let rows = ((size.y + TILE_GAP) / (MIN_COVER_SIDE + TILE_GAP)).floor() as usize;
    TileGrid {
        cols,
        rows: rows.clamp(1, COVER_CELL_LIMIT.div_ceil(cols)),
    }
}

fn cover_source(cell: &PickerCell) -> ThumbJobSource {
    ThumbJobSource {
        size: ThumbSize::Small,
        pid: cell.pid.clone(),
        ext: Some(cell.ext.clone()),
    }
}

pub(super) fn prefetch_tiles(
    cells: &[PickerCell],
    textures: &mut StudioTextureCache,
    worker: &StudioWorker,
) {
    let requests = cells.iter().take(PREFETCH_TILES).map(|cell| ThumbRequest {
        priority: ThumbPriority::Prefetch,
        key: format!("cover:{}", cell.pid),
        source: cover_source(cell),
    });
    prefetch_thumbnails(requests, textures, worker);
}

fn cover_destination(
    group: &[&PickerAlbum],
    current: &str,
    next_album: Option<&str>,
    dirty: bool,
) -> Option<CoverAdvanceTarget> {
    next_unpicked_cover_target(group, current)
        .map(CoverAdvanceTarget::Chip)
        .or_else(|| {
            next_album
                .filter(|_| !dirty)
                .map(|name| CoverAdvanceTarget::NextAlbum(name.to_owned()))
        })
}

fn render_cover_chips(
    ui: &mut Ui,
    state: &mut AlbumsViewState,
    cover_group: &[&PickerAlbum],
) -> Option<String> {
    let parent_album = state
        .selected_album
        .clone()
        .unwrap_or_else(|| "album".to_owned());
    let mut active_name = state
        .cover_album
        .clone()
        .filter(|name| cover_group.iter().any(|p| p.album_name == *name))
        .or_else(|| {
            cover_group
                .iter()
                .find(|p| !p.cells.is_empty())
                .map(|p| p.album_name.clone())
        })
        .or_else(|| cover_group.first().map(|p| p.album_name.clone()));

    if cover_group.len() > 1 {
        let mut switch_to = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            for entry in cover_group {
                let label = cover_chip_label(&parent_album, entry);
                if ui
                    .selectable_label(
                        active_name.as_deref() == Some(entry.album_name.as_str()),
                        label,
                    )
                    .clicked()
                {
                    switch_to = Some(entry.album_name.clone());
                }
            }
        });
        if let Some(name) = switch_to {
            state.cover_album = Some(name.clone());
            active_name = Some(name);
        }
        ui.add_space(6.0);
    }

    active_name
}

pub(super) fn render_cover_sheet_pane(
    ui: &mut Ui,
    pal: &Palette,
    state: &mut AlbumsViewState,
    cover_group: &[&PickerAlbum],
    next_cover_album: Option<&str>,
    textures: &mut StudioTextureCache,
    worker: &StudioWorker,
) -> Option<AlbumsEvent> {
    let active_name = render_cover_chips(ui, state, cover_group);
    let out_event = render_cover_toolbar(ui, pal, state, worker);

    ui.add_space(10.0);
    let available = ui.available_size();
    let scale = ui.pixels_per_point();
    let grid = cover_grid(available);
    let size = grid.square_size(available.max(egui::Vec2::splat(MIN_COVER_SIDE)), scale);
    let active = active_name
        .as_deref()
        .and_then(|name| cover_group.iter().copied().find(|p| p.album_name == name));
    let Some(picker) = active.filter(|p| !p.cells.is_empty()) else {
        if state.loading_covers {
            let area = Rect::from_center_size(
                ui.available_rect_before_wrap().center_top() + vec2(0.0, size.y * 0.5),
                size,
            );
            paint_grid_skeleton(ui, pal, grid, area, 3.0);
            return out_event;
        }
        render_empty_state(
            ui,
            pal,
            48.0,
            fonts::icons::regular::IMAGES,
            "No cover candidates yet",
            Some("Uploaded photos of this album appear here, best portrait first."),
            |_ui| {},
        );
        return out_event;
    };

    let target = cover_destination(
        cover_group,
        &picker.album_name,
        next_cover_album,
        state.is_dirty(),
    );
    let changed = state.cover_prefetch != target;
    if changed {
        prefetch_tiles(&[], textures, worker);
        state.cover_prefetch.clone_from(&target);
    }
    ScrollArea::vertical()
        .max_height(size.y)
        .id_salt((
            "curate_covers_grid_scroll",
            picker.album_num,
            picker.start_year,
        ))
        .auto_shrink([false, false])
        .show_viewport(ui, |ui, viewport| {
            let inset = (viewport.width() - size.x).max(0.0) * 0.5;
            let origin = (ui.max_rect().min + vec2(inset, 0.0)).round_to_pixels(scale);
            let area = Rect::from_min_size(origin, size);
            if picker.cells.len() > grid.capacity() {
                let last = grid.tile(area, picker.cells.len() - 1, scale);
                ui.set_min_height(last.bottom() - area.top());
            }
            for (index, cell) in picker.cells.iter().enumerate() {
                if render_cover_candidate_tile(
                    ui,
                    pal,
                    CoverTileCtx {
                        picker,
                        cell,
                        rect: grid.tile(area, index, scale),
                        pick_enabled: state.picking_pid.is_none(),
                    },
                    textures,
                    worker,
                ) {
                    state.picking_pid = Some(cell.pid.clone());
                    worker.send(DataCommand::PickCover {
                        uid: cell.uid.clone(),
                        pid: cell.pid.clone(),
                        origin: CoverPickOrigin::Sheet,
                    });
                    state.pending_cover_advance =
                        target.clone().map(|target| PendingCoverAdvance {
                            source_title: picker.album_name.clone(),
                            parent_album: state.selected_album.clone(),
                            cover_album: state.cover_album.clone(),
                            target,
                        });
                }
            }
        });

    if changed {
        match target {
            Some(CoverAdvanceTarget::NextAlbum(name)) => worker.prefetch_covers(name),
            Some(CoverAdvanceTarget::Chip(name)) => {
                if let Some(next) = cover_group.iter().find(|p| p.album_name == name) {
                    prefetch_tiles(&next.cells, textures, worker);
                }
            }
            None => {}
        }
    }
    out_event
}

/// Chip label for one Google Photos album of a split album group: `Main` or its year range.
fn cover_chip_label(parent: &str, entry: &PickerAlbum) -> String {
    let base = if entry.album_name == parent {
        "Main".to_owned()
    } else {
        entry
            .album_name
            .strip_prefix(parent)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(entry.album_name.as_str())
            .to_owned()
    };
    if entry.picked {
        format!("{base} {CHECK}")
    } else {
        base
    }
}

fn render_cover_toolbar(
    ui: &mut Ui,
    pal: &Palette,
    state: &mut AlbumsViewState,
    worker: &StudioWorker,
) -> Option<AlbumsEvent> {
    let mut out_event = None;
    let target_album = state
        .cover_toolbar
        .selected_only
        .then(|| state.selected_album.clone())
        .flatten();

    toolbar_card_frame(pal).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(
                &mut state.cover_toolbar.selected_only,
                "Selected Album Only",
            );
            ui.checkbox(&mut state.cover_toolbar.force, "Force re-apply");
            if ui.button("Apply Dry-Run").clicked() {
                worker.send(DataCommand::StartJob(JobStartReq::SetCovers {
                    album: target_album.clone(),
                    dry_run: true,
                    force: state.cover_toolbar.force,
                }));
            }
            if ui.add(primary_button(pal, "Apply Covers")).clicked() {
                let title = target_album.as_ref().map_or_else(
                    || "Apply picked covers to Google Photos?".to_owned(),
                    |a| format!("Apply picked cover to {a}?"),
                );
                out_event = Some(AlbumsEvent::Confirm(ConfirmDialog {
                    title,
                    description: "Updates Google Photos album cover(s) from state.sqlite3."
                        .to_owned(),
                    confirm_label: "Apply Covers".to_owned(),
                    destructive: false,
                    action: ConfirmAction::RunJob(JobStartReq::SetCovers {
                        album: target_album,
                        dry_run: false,
                        force: state.cover_toolbar.force,
                    }),
                }));
            }
        });
    });

    out_event
}

/// One cover candidate cell plus the stage cell geometry.
#[derive(Clone, Copy)]
struct CoverTileCtx<'a> {
    picker: &'a PickerAlbum,
    cell: &'a PickerCell,
    rect: Rect,
    pick_enabled: bool,
}

fn render_cover_candidate_tile(
    ui: &mut Ui,
    pal: &Palette,
    ctx: CoverTileCtx<'_>,
    textures: &mut StudioTextureCache,
    worker: &StudioWorker,
) -> bool {
    let CoverTileCtx {
        picker,
        cell,
        rect,
        pick_enabled,
    } = ctx;
    let is_picked = picker.cover.is_some() && cell.media_key == picker.cover;
    let can_pick = pick_enabled && cell.media_key.as_deref().is_some_and(|k| !k.is_empty());
    let resp = ui.interact(
        rect,
        ui.scope_id().with(("cover_tile", &cell.uid, &cell.pid)),
        if can_pick {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if !ui.is_rect_visible(rect) {
        return false;
    }
    let painter = ui.painter_at(rect);
    let border = if is_picked {
        Stroke::new(2.5, pal.ok)
    } else if resp.hovered() && can_pick {
        Stroke::new(2.0, pal.accent)
    } else {
        Stroke::new(1.0, pal.line)
    };
    let img_rect = paint_media_tile_frame(&painter, pal, rect, border, 3.0);

    let key = format!("cover:{}", cell.pid);
    render_texture_slot(
        TextureSlotCtx {
            painter: &painter,
            draw_rect: img_rect,
            tex_key: key,
            pal,
            priority: ThumbPriority::Tile,
            failed: "Missing",
            textures,
            worker,
            mode: TextureMode::Cover(None),
        },
        || cover_source(cell),
    );

    if is_picked {
        let tag_rect = Rect::from_min_size(
            Pos2::new(img_rect.right() - 70.0, img_rect.top() + 6.0),
            vec2(64.0, 22.0),
        );
        painter.rect_filled(tag_rect, CornerRadius::same(6), pal.ok);
        painter.text(
            tag_rect.center(),
            Align2::CENTER_CENTER,
            format!("{CHECK} Picked"),
            fonts::CAPTION,
            pal.on_ok,
        );
    }

    can_pick && resp.clicked()
}

#[cfg(test)]
mod tests {
    use super::{COVER_CELL_LIMIT, PickerAlbum, PickerCell, cover_grid};
    use crate::desktop::shell::window::INITIAL_SIZE;
    use crate::desktop::types::{AlbumConfigDto, AlbumOverrides, ConfigViewDto};
    use crate::desktop::ui::tests::{render_frame, test_studio_app};
    use crate::desktop::ui::texture_cache::TextureSlot;
    use crate::desktop::ui::{PickerAlbumsPayload, WorkspaceTab, fonts, theme};

    #[test]
    fn square_cover_tiles_fit_at_fractional_scales_and_scroll_in_short_windows() {
        for (width, height, cols, rows) in [
            (1022.0, 649.0, 8, 5),
            (1022.0, 605.0, 8, 5),
            (526.0, 309.0, 4, 2),
            (788.0, 517.0, 6, 4),
            (1342.0, 749.0, 8, 5),
            (1342.0, 600.0, 10, 4),
        ] {
            let available = egui::vec2(width, height);
            let grid = cover_grid(available);
            assert_eq!((grid.cols, grid.rows), (cols, rows));
            for scale in [1.0, 1.25, 1.5] {
                let size = grid.square_size(available, scale);
                assert!(size.x <= width + 0.01 && size.y <= height + 0.01);
                let area = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
                for index in 0..COVER_CELL_LIMIT {
                    let tile = grid.tile(area, index, scale);
                    assert!((tile.width() - tile.height()).abs() < 0.01);
                    assert!(tile.right() <= width + 0.01);
                    assert_eq!(tile.bottom() <= height + 0.01, index < grid.capacity());
                }
            }
        }
    }

    #[test]
    fn default_window_shows_the_whole_cover_sheet_with_square_crops() {
        let (_tmp, mut app, runtime) = test_studio_app();
        let ctx = egui::Context::default();
        fonts::install_windows_fonts(&ctx);
        theme::configure_studio_style(&ctx);
        app.workspace = WorkspaceTab::Albums;
        let name = "Album Mẫu với tên rất dài · Lưu trữ".to_owned();
        app.config_view = Some(ConfigViewDto {
            config_path: String::new(),
            error: None,
            albums: vec![AlbumConfigDto {
                name: name.clone(),
                han: None,
                uids: vec!["1".to_owned()],
                overrides: AlbumOverrides::default(),
            }],
        });
        app.albums.selected_album = Some(name.clone());
        app.albums
            .cover_focus
            .clone_from(&app.albums.selected_album);
        let mut thumbnails = std::collections::HashSet::new();
        let cells = (1..=COVER_CELL_LIMIT)
            .map(|cell| {
                let key = format!("cover:{cell}");
                let dimensions = if cell % 2 == 0 { [4, 8] } else { [8, 4] };
                app.textures.store_decoded(
                    &ctx,
                    key.clone(),
                    egui::ColorImage::filled(dimensions, egui::Color32::WHITE),
                );
                if let TextureSlot::Ready(texture) = app.textures.probe(&key) {
                    thumbnails.insert(texture.id());
                }
                PickerCell {
                    cell,
                    uid: "1".to_owned(),
                    pid: cell.to_string(),
                    ext: "jpg".to_owned(),
                    media_key: None,
                }
            })
            .collect();
        app.covers = Some(PickerAlbumsPayload {
            albums: vec![PickerAlbum {
                album_num: 1,
                start_year: i32::MIN,
                end_year: i32::MAX,
                album_name: name,
                cells,
                cover: None,
                picked: false,
            }],
            total: 1,
            picked: 0,
        });
        let size = INITIAL_SIZE.into();
        let labels = render_frame(&mut app, &ctx, egui::vec2(960.0, 560.0), vec![]);
        let view = labels.iter().find(|(s, _)| s == "View Photos").unwrap().1;
        let title = labels
            .iter()
            .find(|(s, r)| s.starts_with("Album Mẫu") && r.top() < view.bottom())
            .unwrap()
            .1;
        let spacing = &ctx.global_style().spacing;
        let button_left = view.left() - spacing.button_padding.x;
        assert!(
            title.right() + spacing.item_spacing.x <= button_left,
            "{title:?} vs {view:?}"
        );
        render_frame(&mut app, &ctx, size, vec![]);
        let mut frame = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                ..Default::default()
            },
            |ui| app.render(ui),
        );
        frame.textures_delta.clear();
        let tiles: Vec<_> = frame
            .shapes
            .iter()
            .filter(|s| thumbnails.contains(&s.shape.texture_id()))
            .map(|s| {
                let rect = s.shape.visual_bounding_rect();
                assert!(s.clip_rect.contains_rect(rect));
                assert_eq!(rect.size(), egui::Vec2::splat(113.0));
                rect
            })
            .collect();
        assert_eq!(tiles.len(), COVER_CELL_LIMIT);
        for row in tiles.as_chunks::<8>().0 {
            assert!(row.iter().all(|r| (r.top() - row[0].top()).abs() < 0.5
                && r.right() < size.x
                && r.bottom() < size.y));
        }
        app.shutdown();
        runtime.shutdown_blocking();
    }
}
