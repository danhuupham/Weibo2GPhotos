//! Shared media-tile frame and texture-slot painting for Studio workspaces.

use std::time::Duration;

use egui::emath::GuiRounding;
use egui::{
    Align2, Color32, CornerRadius, Painter, Pos2, Rect, Stroke, StrokeKind, TextureHandle, Ui,
    Vec2, vec2,
};

use crate::desktop::ui::fonts;
use crate::desktop::ui::texture_cache::{StudioTextureCache, TextureSlot};
use crate::desktop::ui::theme::Palette;
use crate::desktop::ui::thumb_loader::{ThumbJobSource, ThumbPriority, ThumbRequest};
use crate::desktop::ui::worker::StudioWorker;

pub(super) const TILE_GAP: f32 = 10.0;

/// Rows and columns in one viewport. Cover sheets can scroll past the last visible row.
#[derive(Clone, Copy, Debug)]
pub(super) struct TileGrid {
    pub cols: usize,
    pub rows: usize,
}

impl TileGrid {
    pub(super) fn capacity(self) -> usize {
        self.cols * self.rows
    }

    /// Use one whole-pixel pitch on both axes to keep every preview square at any DPI.
    pub(super) fn square_size(self, available: Vec2, pixels_per_point: f32) -> Vec2 {
        let counts = vec2(self.cols as f32, self.rows as f32);
        let gap = Vec2::splat(TILE_GAP).round_to_pixels(pixels_per_point);
        let pitch = ((available + gap) / counts).min_elem();
        let pitch_px = (pitch * pixels_per_point).floor();
        counts * (pitch_px / pixels_per_point) - gap
    }

    /// Round absolute edges so fractional cell sizes never accumulate across a row.
    pub(super) fn tile(self, area: Rect, index: usize, pixels_per_point: f32) -> Rect {
        let gap = Vec2::splat(TILE_GAP).round_to_pixels(pixels_per_point);
        let step = (area.size() + gap) / vec2(self.cols as f32, self.rows as f32);
        let corner = |col, row| {
            (area.min + vec2(col as f32, row as f32) * step).round_to_pixels(pixels_per_point)
        };
        let (col, row) = (index % self.cols, index / self.cols);
        Rect::from_min_max(corner(col, row), corner(col + 1, row + 1) - gap)
    }
}

pub(crate) enum TextureMode {
    Loupe {
        grid_key: String,
    },
    /// Fill the slot around a normalized focal point, or the image center when absent.
    Cover(Option<Pos2>),
}

/// Inputs for painting one cached thumbnail slot inside a media tile.
pub(crate) struct TextureSlotCtx<'a> {
    pub(crate) painter: &'a Painter,
    pub(crate) draw_rect: Rect,
    pub(crate) tex_key: String,
    pub(super) priority: ThumbPriority,
    pub(super) pal: &'a Palette,
    pub(crate) failed: &'a str,
    pub(crate) textures: &'a mut StudioTextureCache,
    pub(crate) worker: &'a StudioWorker,
    pub(crate) mode: TextureMode,
}

pub(super) fn media_image_rect(rect: Rect, footer_h: f32) -> Rect {
    Rect::from_min_max(rect.min + vec2(3.0, 3.0), rect.max - vec2(3.0, footer_h))
}

pub(super) fn paint_skeleton(painter: &Painter, pal: &Palette, rect: Rect) {
    if !rect.is_positive() || !rect.intersects(painter.clip_rect()) {
        return;
    }
    let ctx = painter.ctx();
    let mut fill = pal.surface_2;
    if ctx.global_style().animation_time > 0.0 {
        let phase = ctx.input(|i| i.time * 3.0) - f64::from(rect.left() + rect.top()) * 0.003;
        fill = fill.lerp_to_gamma(pal.line, (0.5 + 0.5 * phase.sin()) as f32);
        ctx.request_repaint_after(Duration::from_millis(66));
    }
    painter.rect_filled(rect, CornerRadius::same(7), fill);
}

pub(super) fn paint_grid_skeleton(
    ui: &Ui,
    pal: &Palette,
    grid: TileGrid,
    area: Rect,
    footer_h: f32,
) {
    for index in 0..grid.capacity() {
        let tile = grid.tile(area, index, ui.pixels_per_point());
        let image = media_image_rect(tile, footer_h);
        paint_skeleton(ui.painter(), pal, image);
        if footer_h > 3.0 {
            let caption = Rect::from_min_size(
                image.left_bottom() + vec2(5.0, 9.0),
                vec2(image.width() * 0.55, 9.0),
            );
            paint_skeleton(ui.painter(), pal, caption);
        }
    }
}

pub(crate) fn paint_media_tile_frame(
    painter: &Painter,
    pal: &Palette,
    rect: Rect,
    border: Stroke,
    footer_h: f32,
) -> Rect {
    painter.rect(
        rect,
        CornerRadius::same(10),
        pal.surface,
        border,
        StrokeKind::Inside,
    );
    let img_rect = media_image_rect(rect, footer_h);
    painter.rect_filled(img_rect, CornerRadius::same(7), Palette::dark().canvas);
    img_rect
}

pub(super) fn prefetch_thumbnails(
    requests: impl Iterator<Item = ThumbRequest>,
    textures: &mut StudioTextureCache,
    worker: &StudioWorker,
) {
    let missing = requests
        .filter(|req| textures.mark_loading(&req.key))
        .collect();
    for key in worker.replace_thumb_prefetch(missing) {
        textures.clear_in_flight(&key);
    }
}

pub(crate) fn render_texture_slot(
    ctx: TextureSlotCtx<'_>,
    source: impl FnOnce() -> ThumbJobSource,
) {
    let TextureSlotCtx {
        painter,
        draw_rect,
        tex_key,
        pal,
        priority,
        failed,
        textures,
        worker,
        mode,
    } = ctx;
    let slot = textures.probe(&tex_key);
    if let TextureSlot::Ready(tex) = slot {
        match mode {
            TextureMode::Cover(focal) => paint_cover_texture(painter, draw_rect, &tex, focal),
            TextureMode::Loupe { .. } => paint_fitted_texture(painter, draw_rect, &tex),
        }
        return;
    }
    if matches!(slot, TextureSlot::Missing) && textures.mark_loading(&tex_key) {
        worker.request_thumb(ThumbRequest {
            priority,
            key: tex_key,
            source: source(),
        });
    }
    if let TextureMode::Loupe { grid_key } = &mode
        && let TextureSlot::Ready(thumb) = textures.probe(grid_key)
    {
        paint_fitted_texture(painter, draw_rect, &thumb);
        if matches!(slot, TextureSlot::Failed) {
            let label =
                painter.layout_no_wrap("Thumbnail only".to_owned(), fonts::CAPTION, Color32::WHITE);
            let pos = draw_rect.left_bottom() + vec2(9.0, -label.size().y - 9.0);
            painter.rect_filled(
                Rect::from_min_size(pos, label.size()).expand(4.0),
                4,
                Color32::from_black_alpha(205),
            );
            painter.galley(pos, label, Color32::WHITE);
        }
    } else if matches!(slot, TextureSlot::Failed) {
        painter.text(
            draw_rect.center(),
            Align2::CENTER_CENTER,
            failed,
            fonts::CAPTION,
            match mode {
                TextureMode::Cover(_) => Palette::dark().ink_3,
                TextureMode::Loupe { .. } => pal.ink_3,
            },
        );
    } else {
        paint_skeleton(painter, pal, draw_rect);
    }
}

fn cover_uv(visible: Vec2, focal: Option<Pos2>) -> Rect {
    let overflow = Vec2::splat(1.0) - visible;
    if let Some(center) = focal {
        let origin = (center - visible * 0.5).clamp(Pos2::ZERO, overflow.to_pos2());
        Rect::from_min_size(origin, visible)
    } else {
        let inset = overflow * 0.5;
        Rect::from_min_max(inset.to_pos2(), Pos2::new(1.0, 1.0) - inset)
    }
}

fn paint_cover_texture(painter: &Painter, bounds: Rect, tex: &TextureHandle, focal: Option<Pos2>) {
    let [tw, th] = tex.resolution();
    if tw == 0 || th == 0 || !bounds.is_positive() {
        return;
    }
    let scale = (bounds.width() / (tw as f32)).max(bounds.height() / (th as f32));
    let visible_w = (bounds.width() / (tw as f32 * scale)).clamp(0.0, 1.0);
    let visible_h = (bounds.height() / (th as f32 * scale)).clamp(0.0, 1.0);
    let uv = cover_uv(vec2(visible_w, visible_h), focal);
    painter.image(tex.id(), bounds, uv, Color32::WHITE);
}

fn paint_fitted_texture(painter: &Painter, bounds: Rect, tex: &TextureHandle) {
    let [tw, th] = tex.resolution();
    if tw == 0 || th == 0 {
        return;
    }
    let scale = (bounds.width() / (tw as f32)).min(bounds.height() / (th as f32));
    let draw_w = (tw as f32) * scale;
    let draw_h = (th as f32) * scale;
    let target = Rect::from_center_size(bounds.center(), vec2(draw_w, draw_h));
    let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    painter.image(tex.id(), target, uv, Color32::WHITE);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skeletons_reserve_the_image_slots_with_captions_only_on_photos() {
        use crate::desktop::ui::{fonts, theme};

        let grid = TileGrid { cols: 2, rows: 1 };
        for (pal, footer, count) in [(Palette::light(), 28.0, 4), (Palette::dark(), 3.0, 2)] {
            let area = Rect::from_min_size(Pos2::ZERO, vec2(222.0, 103.0 + footer));
            let harness = egui_kittest::Harness::builder()
                .with_size(vec2(250.0, 160.0))
                .with_context_setup(|ctx| {
                    fonts::install_windows_fonts(ctx);
                    theme::configure_studio_style(ctx);
                    ctx.global_style_mut(|s| s.animation_time = 0.0);
                })
                .build_ui(|ui| paint_grid_skeleton(ui, &pal, grid, area, footer));
            let rects: Vec<_> = harness
                .output()
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Rect(r) if r.fill == pal.surface_2 => Some(r.rect),
                    _ => None,
                })
                .collect();
            assert_eq!(rects.len(), count);
            for index in 0..grid.capacity() {
                assert!(rects.contains(&media_image_rect(grid.tile(area, index, 1.0), footer)));
            }
        }
    }

    #[test]
    fn cover_window_clamps_to_image_edges_without_changing_scale() {
        let top_left = Pos2::new(0.05, 0.05);
        let bottom_right = Pos2::new(0.95, 0.95);
        for visible in [vec2(1.0, 0.5), vec2(0.5, 1.0), Vec2::splat(1.0)] {
            assert_eq!(
                cover_uv(visible, Some(top_left)),
                Rect::from_min_size(Pos2::ZERO, visible)
            );
            let end = Pos2::new(1.0, 1.0);
            assert_eq!(
                cover_uv(visible, Some(bottom_right)),
                Rect::from_min_max(end - visible, end)
            );
        }
        let wide_face = Rect::from_min_max(Pos2::new(0.25, 0.1), Pos2::new(1.0, 0.9));
        let crop = cover_uv(vec2(0.5, 1.0), Some(wide_face.center()));
        assert_eq!(
            crop,
            Rect::from_min_max(Pos2::new(0.375, 0.0), Pos2::new(0.875, 1.0))
        );
    }

    #[test]
    fn cover_without_a_face_preserves_the_center_crop() {
        let visible = vec2(1.0, 0.37);
        let v0 = (1.0 - visible.y) / 2.0;
        let crop = cover_uv(visible, None);
        assert_eq!(
            crop,
            Rect::from_min_max(Pos2::new(0.0, v0), Pos2::new(1.0, 1.0 - v0))
        );
        assert_eq!(crop.center(), Pos2::new(0.5, 0.5));
    }
}
