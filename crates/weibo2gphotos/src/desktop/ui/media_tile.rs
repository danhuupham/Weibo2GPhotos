//! Shared media-tile frame and texture-slot painting for Studio workspaces.

use egui::emath::GuiRounding;
use egui::{
    Align2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Stroke, StrokeKind, TextureHandle,
    vec2,
};

use crate::desktop::ui::texture_cache::{StudioTextureCache, TextureSlot};
use crate::desktop::ui::theme::Palette;
use crate::desktop::ui::thumb_loader::{ThumbJobSource, ThumbRequest};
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
    pub(super) fn square_size(self, available: egui::Vec2, pixels_per_point: f32) -> egui::Vec2 {
        let counts = vec2(self.cols as f32, self.rows as f32);
        let gap = egui::Vec2::splat(TILE_GAP).round_to_pixels(pixels_per_point);
        let pitch = ((available + gap) / counts).min_elem();
        let pitch_px = (pitch * pixels_per_point).floor();
        counts * (pitch_px / pixels_per_point) - gap
    }

    /// Round absolute edges so fractional cell sizes never accumulate across a row.
    pub(super) fn tile(self, area: Rect, index: usize, pixels_per_point: f32) -> Rect {
        let gap = egui::Vec2::splat(TILE_GAP).round_to_pixels(pixels_per_point);
        let step = (area.size() + gap) / vec2(self.cols as f32, self.rows as f32);
        let corner = |col, row| {
            (area.min + vec2(col as f32, row as f32) * step).round_to_pixels(pixels_per_point)
        };
        let (col, row) = (index % self.cols, index / self.cols);
        Rect::from_min_max(corner(col, row), corner(col + 1, row + 1) - gap)
    }
}

/// Inputs for painting one cached thumbnail slot inside a media tile.
pub(crate) struct TextureSlotCtx<'a> {
    pub(crate) painter: &'a Painter,
    pub(crate) draw_rect: Rect,
    pub(crate) tex_key: String,
    pub(crate) loading: (&'a str, FontId, Color32),
    pub(crate) failed: (&'a str, FontId, Color32),
    pub(crate) textures: &'a mut StudioTextureCache,
    pub(crate) worker: &'a StudioWorker,
    /// Fill the slot and center-crop the overflow instead of letterboxing the whole image.
    pub(crate) cover_crop: bool,
}

pub(super) fn media_image_rect(rect: Rect, footer_h: f32) -> Rect {
    Rect::from_min_max(rect.min + vec2(3.0, 3.0), rect.max - vec2(3.0, footer_h))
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
    painter.rect_filled(
        img_rect,
        CornerRadius::same(7),
        Color32::from_rgb(13, 14, 17),
    );
    img_rect
}

pub(crate) fn render_texture_slot(
    ctx: TextureSlotCtx<'_>,
    source: impl FnOnce() -> ThumbJobSource,
) {
    let TextureSlotCtx {
        painter,
        draw_rect,
        tex_key,
        loading,
        failed,
        textures,
        worker,
        cover_crop,
    } = ctx;
    match textures.probe(&tex_key) {
        TextureSlot::Ready(tex) if cover_crop => paint_cover_texture(painter, draw_rect, &tex),
        TextureSlot::Ready(tex) => paint_fitted_texture(painter, draw_rect, &tex),
        TextureSlot::Loading => {
            painter.text(
                draw_rect.center(),
                Align2::CENTER_CENTER,
                loading.0,
                loading.1,
                loading.2,
            );
        }
        TextureSlot::Failed => {
            painter.text(
                draw_rect.center(),
                Align2::CENTER_CENTER,
                failed.0,
                failed.1,
                failed.2,
            );
        }
        TextureSlot::Missing => {
            if textures.mark_loading(&tex_key) {
                worker.request_thumb(ThumbRequest {
                    key: tex_key,
                    source: source(),
                });
            }
        }
    }
}

/// Fill `bounds` with `tex`, center-cropping the overflowing axis without stretching.
pub(crate) fn paint_cover_texture(painter: &Painter, bounds: Rect, tex: &TextureHandle) {
    let [tw, th] = tex.resolution();
    if tw == 0 || th == 0 {
        return;
    }
    let scale = (bounds.width() / (tw as f32)).max(bounds.height() / (th as f32));
    let visible_w = (bounds.width() / (tw as f32 * scale)).clamp(0.0, 1.0);
    let visible_h = (bounds.height() / (th as f32 * scale)).clamp(0.0, 1.0);
    let u0 = (1.0 - visible_w) / 2.0;
    let v0 = (1.0 - visible_h) / 2.0;
    let uv = Rect::from_min_max(Pos2::new(u0, v0), Pos2::new(1.0 - u0, 1.0 - v0));
    painter.image(tex.id(), bounds, uv, Color32::WHITE);
}

pub(crate) fn paint_fitted_texture(painter: &Painter, bounds: Rect, tex: &TextureHandle) {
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
