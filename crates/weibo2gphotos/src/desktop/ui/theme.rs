//! Color tokens, semantic badges, uniform-height Studio components, and dark/light visuals.

use egui::text::{LayoutJob, TextWrapping};
use egui::{
    Button, Color32, Context, CornerRadius, FontId, Frame, Margin, Painter, Pos2, Rect, RichText,
    Sense, Shadow, Stroke, StrokeKind, Ui, Visuals, vec2,
};

use crate::desktop::ui::fonts::display_family;
use crate::desktop::ui::formatters::Tone;

/// Standard desktop interactive control height across top bar, toolbars, and forms.
pub const CONTROL_H: f32 = 30.0;
/// Content height for a stroked frame whose outer height must stay at [`CONTROL_H`].
pub const FRAME_CONTENT_H: f32 = CONTROL_H - 2.0;
/// Inner pill height inside a [`segmented_track`].
pub const SEG_TAB_H: f32 = 24.0;

/// Semantic palette resolved from whether `egui` is currently rendering in dark or light mode.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub canvas: Color32,
    pub surface: Color32,
    pub surface_2: Color32,
    pub surface_hover: Color32,
    pub line: Color32,
    pub line_strong: Color32,
    pub ink: Color32,
    pub ink_2: Color32,
    pub ink_3: Color32,
    pub accent: Color32,
    pub on_accent: Color32,
    pub accent_soft: Color32,
    pub shutter: Color32,
    pub on_shutter: Color32,
    pub ok: Color32,
    pub ok_soft: Color32,
    pub on_ok: Color32,
    pub warn: Color32,
    pub warn_soft: Color32,
    pub danger: Color32,
    pub danger_fill: Color32,
    pub danger_soft: Color32,
    pub info: Color32,
    pub info_soft: Color32,
}

impl Palette {
    #[must_use]
    pub fn for_ui(ui: &Ui) -> Self {
        if ui.visuals().dark_mode {
            Self::dark()
        } else {
            Self::light()
        }
    }

    #[must_use]
    pub const fn dark() -> Self {
        Self {
            dark: true,
            canvas: Color32::from_rgb(14, 18, 28),
            surface: Color32::from_rgb(23, 29, 43),
            surface_2: Color32::from_rgb(33, 41, 59),
            surface_hover: Color32::from_rgb(44, 54, 78),
            line: Color32::from_rgb(43, 52, 71),
            line_strong: Color32::from_rgb(115, 129, 156),
            ink: Color32::from_rgb(244, 246, 255),
            ink_2: Color32::from_rgb(197, 206, 224),
            ink_3: Color32::from_rgb(160, 174, 198),
            accent: Color32::from_rgb(177, 165, 255),
            on_accent: Color32::from_rgb(25, 20, 49),
            accent_soft: Color32::from_rgb(49, 46, 81),
            shutter: Color32::from_rgb(172, 154, 255),
            on_shutter: Color32::from_rgb(25, 20, 49),
            ok: Color32::from_rgb(86, 220, 183),
            ok_soft: Color32::from_rgb(23, 60, 57),
            on_ok: Color32::from_rgb(14, 35, 29),
            warn: Color32::from_rgb(255, 196, 112),
            warn_soft: Color32::from_rgb(66, 50, 32),
            danger: Color32::from_rgb(255, 142, 152),
            danger_fill: Color32::from_rgb(197, 46, 72),
            danger_soft: Color32::from_rgb(70, 36, 50),
            info: Color32::from_rgb(124, 197, 255),
            info_soft: Color32::from_rgb(28, 53, 82),
        }
    }

    #[must_use]
    pub const fn light() -> Self {
        Self {
            dark: false,
            canvas: Color32::from_rgb(243, 245, 250),
            surface: Color32::from_rgb(255, 255, 255),
            surface_2: Color32::from_rgb(237, 240, 247),
            surface_hover: Color32::from_rgb(227, 232, 242),
            line: Color32::from_rgb(220, 226, 238),
            line_strong: Color32::from_rgb(120, 132, 155),
            ink: Color32::from_rgb(24, 32, 55),
            ink_2: Color32::from_rgb(57, 71, 98),
            ink_3: Color32::from_rgb(88, 103, 126),
            accent: Color32::from_rgb(86, 65, 191),
            on_accent: Color32::from_rgb(255, 255, 255),
            accent_soft: Color32::from_rgb(236, 233, 255),
            shutter: Color32::from_rgb(98, 73, 206),
            on_shutter: Color32::from_rgb(255, 255, 255),
            ok: Color32::from_rgb(4, 116, 94),
            ok_soft: Color32::from_rgb(217, 246, 236),
            on_ok: Color32::from_rgb(255, 255, 255),
            warn: Color32::from_rgb(144, 83, 0),
            warn_soft: Color32::from_rgb(255, 241, 215),
            danger: Color32::from_rgb(177, 44, 70),
            danger_fill: Color32::from_rgb(188, 40, 68),
            danger_soft: Color32::from_rgb(255, 230, 236),
            info: Color32::from_rgb(21, 95, 165),
            info_soft: Color32::from_rgb(225, 240, 255),
        }
    }

    #[must_use]
    pub const fn tone_colors(self, tone: Tone) -> (Color32, Color32) {
        match tone {
            Tone::Neutral => (self.ink_2, self.surface_2),
            Tone::Accent => (self.accent, self.accent_soft),
            Tone::Ok => (self.ok, self.ok_soft),
            Tone::Warn => (self.warn, self.warn_soft),
            Tone::Danger => (self.danger, self.danger_soft),
            Tone::Info => (self.info, self.info_soft),
        }
    }
}

fn build_visuals(pal: Palette, mut vis: Visuals) -> Visuals {
    let radius = CornerRadius::same(7);
    vis.panel_fill = pal.canvas;
    vis.window_fill = pal.surface;
    vis.window_stroke = Stroke::new(1.0, pal.line_strong);
    vis.window_corner_radius = CornerRadius::same(12);
    vis.window_shadow = Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: Color32::from_black_alpha(if pal.dark { 120 } else { 32 }),
    };
    vis.popup_shadow = Shadow {
        offset: [0, 4],
        blur: 14,
        spread: 0,
        color: Color32::from_black_alpha(if pal.dark { 96 } else { 24 }),
    };
    vis.extreme_bg_color = if pal.dark { pal.canvas } else { pal.surface };
    vis.faint_bg_color = pal.surface_2;
    vis.override_text_color = Some(pal.ink);
    vis.hyperlink_color = pal.accent;

    vis.widgets.noninteractive.bg_fill = pal.surface;
    vis.widgets.noninteractive.weak_bg_fill = pal.surface;
    vis.widgets.noninteractive.bg_stroke = Stroke::new(1.0, pal.line);
    vis.widgets.noninteractive.fg_stroke = Stroke::new(1.0, pal.ink);
    vis.widgets.noninteractive.corner_radius = radius;

    vis.widgets.inactive.bg_fill = pal.surface_2;
    vis.widgets.inactive.weak_bg_fill = pal.surface_2;
    vis.widgets.inactive.bg_stroke = Stroke::new(1.0, pal.line_strong);
    vis.widgets.inactive.fg_stroke = Stroke::new(1.0, pal.ink);
    vis.widgets.inactive.corner_radius = radius;

    vis.widgets.hovered.bg_fill = pal.surface_hover;
    vis.widgets.hovered.weak_bg_fill = pal.surface_hover;
    vis.widgets.hovered.bg_stroke = Stroke::new(1.0, pal.line_strong);
    vis.widgets.hovered.fg_stroke = Stroke::new(1.0, pal.ink);
    vis.widgets.hovered.corner_radius = radius;
    vis.widgets.hovered.expansion = 0.0;

    vis.widgets.active.bg_fill = pal.accent_soft;
    vis.widgets.active.weak_bg_fill = pal.accent_soft;
    vis.widgets.active.bg_stroke = Stroke::new(1.0, pal.accent);
    vis.widgets.active.fg_stroke = Stroke::new(1.0, pal.ink);
    vis.widgets.active.corner_radius = radius;
    vis.widgets.active.expansion = 0.0;

    vis.widgets.open.bg_fill = pal.surface_hover;
    vis.widgets.open.weak_bg_fill = pal.surface_hover;
    vis.widgets.open.bg_stroke = Stroke::new(1.0, pal.accent);
    vis.widgets.open.fg_stroke = Stroke::new(1.0, pal.ink);
    vis.widgets.open.corner_radius = radius;

    vis.selection.bg_fill = pal.accent_soft;
    vis.selection.stroke = Stroke::new(1.0, pal.accent);
    vis
}

/// Apply refined editorial dark and light theme visuals with uniform 30px desktop controls.
pub fn configure_studio_style(ctx: &Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.set_visuals_of(
        egui::Theme::Dark,
        build_visuals(Palette::dark(), Visuals::dark()),
    );
    ctx.set_visuals_of(
        egui::Theme::Light,
        build_visuals(Palette::light(), Visuals::light()),
    );

    ctx.all_styles_mut(|style| {
        // Reduced motion: zero every egui animation/kinetic-scroll timing.
        style.animation_time = 0.0;
        style.scroll_animation = egui::style::ScrollAnimation::none();
        style.spacing.scroll.kinetic.decay_time = 0.0;
        style.spacing.item_spacing = vec2(8.0, 7.0);
        style.spacing.button_padding = vec2(11.0, 5.0);
        style.spacing.interact_size.y = CONTROL_H;
        style.spacing.combo_height = 360.0;
        style.spacing.combo_width = 165.0;
        style.spacing.window_margin = Margin::same(16);
    });
}

/// Standard elevated Studio card container frame.
pub fn card_frame(pal: &Palette) -> Frame {
    let mut frame = Frame::new()
        .fill(pal.surface)
        .stroke(Stroke::new(1.0, pal.line))
        .corner_radius(CornerRadius::same(13))
        .inner_margin(Margin::same(14));
    if !pal.dark {
        frame = frame.shadow(Shadow {
            offset: [0, 1],
            blur: 4,
            spread: 0,
            color: Color32::from_black_alpha(12),
        });
    }
    frame
}

/// Compact card frame for filter bars and dense toolbars.
pub fn toolbar_card_frame(pal: &Palette) -> Frame {
    Frame::new()
        .fill(pal.surface)
        .stroke(Stroke::new(1.0, pal.line))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 9))
}

/// Subtle inset container frame for nested list items and readouts.
pub fn subtle_frame(pal: &Palette) -> Frame {
    Frame::new()
        .fill(pal.surface_2)
        .stroke(Stroke::new(1.0, pal.line))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 8))
}

/// Top command bar aligned with the workspace content.
pub fn top_bar_frame(pal: &Palette) -> Frame {
    Frame::new()
        .fill(pal.canvas)
        .inner_margin(Margin::symmetric(20, 14))
}

/// Standard neutral button locked to the uniform [`CONTROL_H`] height.
pub fn std_button<'a>(label: impl Into<String>) -> Button<'a> {
    Button::new(label.into()).min_size(vec2(0.0, CONTROL_H))
}

/// Primary accent button with guaranteed accessible foreground contrast and uniform height.
pub fn primary_button<'a>(pal: &Palette, label: impl Into<String>) -> Button<'a> {
    Button::new(RichText::new(label.into()).strong().color(pal.on_accent))
        .fill(pal.accent)
        .stroke(Stroke::new(1.0, pal.accent))
        .corner_radius(CornerRadius::same(7))
        .min_size(vec2(0.0, CONTROL_H))
}

/// High-contrast action button for primary Sync triggers.
pub fn shutter_button<'a>(pal: &Palette, label: impl Into<String>) -> Button<'a> {
    Button::new(RichText::new(label.into()).strong().color(pal.on_shutter))
        .fill(pal.shutter)
        .stroke(Stroke::new(1.0, pal.shutter))
        .corner_radius(CornerRadius::same(7))
        .min_size(vec2(0.0, CONTROL_H))
}

/// Destructive solid action button with high-contrast white label.
pub fn danger_button<'a>(pal: &Palette, label: impl Into<String>) -> Button<'a> {
    Button::new(RichText::new(label.into()).strong().color(Color32::WHITE))
        .fill(pal.danger_fill)
        .stroke(Stroke::new(1.0, pal.danger_fill))
        .corner_radius(CornerRadius::same(7))
        .min_size(vec2(0.0, CONTROL_H))
}

/// Soft-tinted destructive button for secondary delete/wipe actions.
pub fn ghost_danger_button<'a>(pal: &Palette, label: impl Into<String>) -> Button<'a> {
    Button::new(RichText::new(label.into()).color(pal.danger).strong())
        .fill(pal.danger_soft)
        .stroke(Stroke::new(1.0, pal.danger.gamma_multiply(0.45)))
        .corner_radius(CornerRadius::same(7))
        .min_size(vec2(0.0, CONTROL_H))
}

/// Soft-tinted warning button for graceful stop actions.
pub fn warn_button<'a>(pal: &Palette, label: impl Into<String>) -> Button<'a> {
    Button::new(RichText::new(label.into()).color(pal.warn).strong())
        .fill(pal.warn_soft)
        .stroke(Stroke::new(1.0, pal.warn.gamma_multiply(0.45)))
        .corner_radius(CornerRadius::same(7))
        .min_size(vec2(0.0, CONTROL_H))
}

/// Render a compact pill badge with semantic tone colors.
pub fn tone_badge(ui: &mut Ui, pal: &Palette, tone: Tone, text: &str) {
    let (fg, bg) = pal.tone_colors(tone);
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0, fg.gamma_multiply(0.35)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.0).color(fg).strong());
        });
}

/// Paint a crisp anti-aliased status circle dot without relying on font glyphs.
pub fn paint_status_dot(ui: &mut Ui, color: Color32, radius: f32) {
    let size = (radius * 2.0 + 2.0).max(8.0);
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    ui.painter().circle_filled(rect.center(), radius, color);
}

/// Non-repeating `command`+key press this frame; IME composition frames never count (uncommitted text must not trigger an action).
#[must_use]
pub fn command_key_pressed(ctx: &Context, key: egui::Key) -> bool {
    let pressed = ctx.input(|i| {
        if i.events.iter().any(|e| matches!(e, egui::Event::Ime(_))) {
            return false;
        }
        i.events.iter().any(|e| {
            matches!(
                e,
                egui::Event::Key {
                    key: pressed_key,
                    pressed: true,
                    repeat: false,
                    modifiers,
                    ..
                } if *pressed_key == key && modifiers.command && !modifiers.alt
            )
        })
    });
    // Consume so a handled accelerator (e.g. Ctrl+arrows page flip) does not also reach focused widgets such as scroll areas.
    if pressed {
        ctx.input_mut(|i| {
            i.consume_key(egui::Modifiers::COMMAND, key);
        });
    }
    pressed
}

/// Render a rounded segmented-control track container with exact [`CONTROL_H`] outer height.
pub fn segmented_track(ui: &mut Ui, pal: &Palette, add_contents: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(pal.surface_2)
        .stroke(Stroke::new(1.0, pal.line))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(2, 0))
        .show(ui, |ui| {
            ui.set_min_height(FRAME_CONTENT_H);
            ui.spacing_mut().interact_size.y = FRAME_CONTENT_H;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                add_contents(ui);
            });
        });
}

/// Render a single uniform-height pill tab inside a [`segmented_track`]; returns `true` when clicked.
#[must_use]
pub fn segmented_tab(ui: &mut Ui, pal: &Palette, active: bool, label: &str) -> bool {
    let btn = if active {
        Button::new(
            RichText::new(label)
                .strong()
                .size(12.5)
                .color(pal.on_accent),
        )
        .fill(pal.accent)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(6))
        .min_size(vec2(0.0, SEG_TAB_H))
    } else {
        Button::new(RichText::new(label).size(12.5).color(pal.ink_2))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(6))
            .min_size(vec2(0.0, SEG_TAB_H))
    };
    ui.add(btn).clicked()
}

/// Render a subtle uppercase section eyebrow label.
pub fn eyebrow_label(ui: &mut Ui, pal: &Palette, text: &str) {
    ui.label(RichText::new(text).size(10.5).strong().color(pal.ink_3));
}

/// Render a consistent form field label above an input control.
pub fn field_label(ui: &mut Ui, pal: &Palette, text: &str) {
    ui.label(RichText::new(text).size(12.0).color(pal.ink_2).strong());
}

/// Display font (IBM Plex Serif) for editorial headings and KPI hero values.
#[must_use]
pub fn display_font(size: f32) -> FontId {
    FontId::new(size, display_family())
}

/// Render a clean card section header with optional muted subtitle stacked vertically.
pub fn card_header(ui: &mut Ui, pal: &Palette, title: &str, subtitle: Option<&str>) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.label(RichText::new(title).font(display_font(16.0)).color(pal.ink));
        if let Some(sub) = subtitle {
            ui.label(RichText::new(sub).size(12.0).color(pal.ink_3));
        }
    });
}

/// Paint a hairline divider with consistent vertical breathing room.
pub fn subtle_divider(ui: &mut Ui, pal: &Palette) {
    ui.add_space(4.0);
    let (rect, _) =
        ui.allocate_exact_size(vec2(ui.available_width().max(16.0), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, pal.line);
    ui.add_space(4.0);
}

/// Visible keyboard focus for custom painted controls.
pub(super) fn focus_ring(ui: &Ui, pal: &Palette, response: &egui::Response) {
    if response.has_focus() {
        ui.painter().rect_stroke(
            response.rect,
            7,
            Stroke::new(2.0, pal.accent),
            StrokeKind::Inside,
        );
    }
}

/// Render an interactive row container that highlights subtly on hover without heavy borders.
pub fn interactive_row_rect(ui: &mut Ui, pal: &Palette, rect: Rect, active: bool, hovered: bool) {
    if active {
        ui.painter().rect(
            rect,
            CornerRadius::same(7),
            pal.accent_soft,
            Stroke::new(1.0, pal.accent.gamma_multiply(0.5)),
            StrokeKind::Inside,
        );
        let bar = Rect::from_min_max(
            egui::pos2(rect.left() + 1.0, rect.top() + 6.0),
            egui::pos2(rect.left() + 4.0, rect.bottom() - 6.0),
        );
        ui.painter().rect_filled(bar, 2.0, pal.accent);
    } else if hovered {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(7), pal.surface_hover);
    }
}

/// Truncate `text` with a trailing `…` so its single-line rendered width fits within `max_width`.
#[must_use]
pub fn elide_to_width(painter: &Painter, text: &str, font: &FontId, max_width: f32) -> String {
    if text.is_empty() {
        return String::new();
    }
    let full_width = painter
        .layout_no_wrap(text.to_owned(), font.clone(), Color32::WHITE)
        .size()
        .x;
    if full_width <= max_width {
        return text.to_owned();
    }
    let mut job = LayoutJob::simple(text.to_owned(), font.clone(), Color32::WHITE, max_width);
    job.wrap = TextWrapping::truncate_at_width(max_width);
    let galley = painter.layout_job(job);
    if galley.elided
        && let Some(row) = galley.rows.first()
    {
        let row_text = row.row.text();
        // At tiny widths layout may elide to a bare '…', and its width
        // tolerance can let the row exceed max_width; verify before taking
        // the fast path, else fall through to the search below.
        if row_text.chars().count() > 1 {
            let row_width = painter
                .layout_no_wrap(row_text.clone(), font.clone(), Color32::WHITE)
                .size()
                .x;
            if row_width <= max_width {
                return row_text;
            }
        }
    }
    // Fallback (binary search): largest char prefix whose width with '…'
    // fits. Covers unelided overflow and bare-'…' tiny widths in O(log n)
    // measurements.
    let prefix_ends: Vec<usize> = text.char_indices().skip(1).map(|(idx, _)| idx).collect();
    if prefix_ends.is_empty() {
        return format!("{text}…");
    }
    let mut lo = 1_usize;
    let mut hi = prefix_ends.len();
    let mut best = 1_usize;
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let prefix = text.get(..prefix_ends[mid - 1]).unwrap_or(text);
        let candidate = format!("{prefix}…");
        let fits = painter
            .layout_no_wrap(candidate, font.clone(), Color32::WHITE)
            .size()
            .x
            <= max_width;
        if fits {
            best = mid;
            lo = mid + 1;
        } else if mid == 1 {
            break;
        } else {
            hi = mid - 1;
        }
    }
    let prefix = text.get(..prefix_ends[best - 1]).unwrap_or(text);
    format!("{prefix}…")
}

/// Render a centered empty-state message with optional subtitle and trailing action slot.
pub fn render_empty_state(
    ui: &mut Ui,
    pal: &Palette,
    top_space: f32,
    icon: &str,
    title: &str,
    subtitle: Option<&str>,
    action: impl FnOnce(&mut Ui),
) {
    ui.add_space(top_space);
    ui.vertical_centered(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(52.0, 52.0), Sense::hover());
        ui.painter().rect_filled(rect, 16, pal.accent_soft);
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            icon,
            FontId::proportional(28.0),
            pal.accent,
        );
        ui.add_space(4.0);
        ui.label(RichText::new(title).font(display_font(16.0)).color(pal.ink));
        if let Some(sub) = subtitle {
            ui.label(RichText::new(sub).size(12.5).color(pal.ink_3));
        }
        action(ui);
    });
}

/// Paint a rounded horizontal progress track with optional filled bar fraction.
pub fn paint_progress_track(
    painter: &Painter,
    pal: &Palette,
    rect: Rect,
    radius: u8,
    fraction: Option<f32>,
    fill_color: Color32,
) {
    painter.rect_filled(rect, CornerRadius::same(radius), pal.surface_2);
    if let Some(frac) = fraction {
        let clamped = frac.clamp(0.015, 1.0);
        let filled = Rect::from_min_max(
            rect.min,
            Pos2::new(rect.left() + rect.width() * clamped, rect.bottom()),
        );
        painter.rect_filled(filled, CornerRadius::same(radius), fill_color);
    }
}

/// Action emitted by [`render_save_revert_bar`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveRevertAction {
    None,
    Save,
    Revert,
}

/// Render a Save + optional Revert/Cancel action pair with consistent disabled-while-saving behavior.
#[must_use]
pub fn render_save_revert_bar(
    ui: &mut Ui,
    pal: &Palette,
    saving: bool,
    save_label: &str,
    revert_label: Option<&str>,
) -> SaveRevertAction {
    let mut action = SaveRevertAction::None;
    let lbl = if saving { "Saving..." } else { save_label };
    let save_resp = ui
        .add_enabled(!saving, primary_button(pal, lbl))
        .accessible_name(format!("{lbl} (Ctrl+S)"));
    if save_resp.on_hover_text(format!("{lbl} (Ctrl+S)")).clicked() {
        action = SaveRevertAction::Save;
    }
    if let Some(rev_lbl) = revert_label
        && ui.button(rev_lbl).clicked()
    {
        action = SaveRevertAction::Revert;
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relative_luminance(color: Color32) -> f32 {
        let linear = |channel: u8| {
            let s = f32::from(channel) / 255.0;
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(color.r()) + 0.7152 * linear(color.g()) + 0.0722 * linear(color.b())
    }

    fn contrast_ratio(a: Color32, b: Color32) -> f32 {
        let (la, lb) = (relative_luminance(a), relative_luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn text_contrast_in_both_themes() {
        const MIN: f32 = 4.5;
        for p in [Palette::dark(), Palette::light()] {
            for tone in [
                Tone::Accent,
                Tone::Ok,
                Tone::Warn,
                Tone::Danger,
                Tone::Info,
                Tone::Neutral,
            ] {
                let (text, bg) = p.tone_colors(tone);
                assert!(contrast_ratio(text, bg) >= MIN, "{tone:?} on badge");
                assert!(contrast_ratio(text, p.surface) >= MIN, "{tone:?} on panel");
            }
            for (text, bg) in [
                (p.ink_3, p.surface_2),
                (p.ink_3, p.surface),
                (p.ink_3, p.canvas),
                (p.on_accent, p.accent),
                (p.on_shutter, p.shutter),
                (Color32::WHITE, p.danger_fill),
            ] {
                assert!(contrast_ratio(text, bg) >= MIN, "{text:?} on {bg:?}");
            }
        }
    }

    #[test]
    fn line_strong_meets_wcag_non_text_contrast() {
        const MIN: f32 = 3.0;
        let dark = Palette::dark();
        assert!(contrast_ratio(dark.line_strong, dark.surface) >= MIN);
        assert!(contrast_ratio(dark.line_strong, dark.surface_2) >= MIN);
        let light = Palette::light();
        assert!(contrast_ratio(light.line_strong, light.surface) >= MIN);
        assert!(contrast_ratio(light.line_strong, light.surface_2) >= MIN);
    }

    #[test]
    fn elide_to_width_handles_ascii_vietnamese_cjk_and_tiny_widths() {
        let ctx = Context::default();
        let font = FontId::monospace(11.0);
        let cursor =
            "1000000001:1000000000000001_1000000000000001|1034:1000000000000001_20220114_-1";
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.painter();

            // Generous width returns the original string untouched.
            assert_eq!(elide_to_width(painter, "Album A", &font, 500.0), "Album A");

            // Long 78-char cursor truncates to fit within 180px and rejects one extra char.
            let elided = elide_to_width(painter, cursor, &font, 180.0);
            assert!(elided.ends_with('…'), "elided={elided}");
            assert!(elided.len() < cursor.len());
            let w = painter
                .layout_no_wrap(elided.clone(), font.clone(), Color32::WHITE)
                .size()
                .x;
            assert!(w <= 180.0, "expected <= 180px, got {w}");
            let kept_chars = elided.chars().count() - 1;
            let one_more: String = cursor.chars().take(kept_chars + 1).collect();
            let w_more = painter
                .layout_no_wrap(format!("{one_more}…"), font.clone(), Color32::WHITE)
                .size()
                .x;
            assert!(
                w_more > 180.0,
                "expected > 180px with +1 char, got {w_more}"
            );

            // Multi-byte Vietnamese and CJK strings truncate cleanly on char boundaries.
            let vn = elide_to_width(painter, "Album Mẫu", &FontId::proportional(11.5), 45.0);
            assert!(vn.ends_with('…'));
            assert!(vn.chars().count() >= 2);
            let cjk = elide_to_width(painter, "示例艺人工作室", &FontId::proportional(11.5), 40.0);
            assert!(cjk.ends_with('…'));
            assert!(cjk.chars().count() >= 2);

            // Tiny width falls back to the first character + ellipsis.
            assert_eq!(elide_to_width(painter, "Album", &font, 0.0), "A…");
            assert_eq!(elide_to_width(painter, "X", &font, 0.0), "X…");
        });
        out.textures_delta.clear();
    }

    #[test]
    fn command_key_pressed_rejects_repeats_and_ime_frames() {
        let key_event = |repeat: bool| egui::Event::Key {
            physical_key: Some(egui::Key::S),
            key: egui::Key::S,
            pressed: true,
            repeat,
            modifiers: egui::Modifiers::COMMAND,
        };
        let run_frame = |ctx: &Context, events: Vec<egui::Event>| {
            let mut pressed = false;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    pressed = command_key_pressed(ui.ctx(), egui::Key::S);
                },
            );
            out.textures_delta.clear();
            pressed
        };
        // egui derives `repeat` from keys already down, so a held key needs a second frame to show it.
        let ctx = Context::default();
        assert!(run_frame(&ctx, vec![key_event(false)]));
        assert!(!run_frame(&ctx, vec![key_event(false)]));
        let ctx = Context::default();
        assert!(!run_frame(
            &ctx,
            vec![
                key_event(false),
                egui::Event::Ime(egui::ImeEvent::Preedit {
                    text: "x".to_owned(),
                    active_range_chars: None,
                }),
            ]
        ));
    }
}
