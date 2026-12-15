//! Workspace navigation and account readiness at full and compact widths.

use std::fmt::Write as _;

use egui::{Align2, FontId, Frame, Id, Margin, Panel, Rect, Sense, Stroke, Ui, pos2, vec2};

use super::command_bar::CommandBarProps;
use super::fonts::{SMALL_MONO, icons::regular as icon};
use super::formatters::{Tone, format_bytes, format_int};
use super::state::{PendingNavAction, WorkspaceTab};
use super::theme::{Palette, display_font, focus_ring, interactive_row_rect};
use crate::desktop::shell::tray::render_window_rgba;
use crate::desktop::types::ConnectionStatus;

pub(super) fn render_sidebar(ui: &mut Ui, props: &CommandBarProps<'_>) -> Option<PendingNavAction> {
    let pal = Palette::for_ui(ui);
    let compact = ui.available_width() < 1200.0;
    let mut target = None;
    Panel::left("studio_sidebar")
        .exact_size(if compact { 68.0 } else { 212.0 })
        .resizable(false)
        .show_separator_line(false)
        .frame(
            Frame::new()
                .fill(pal.surface)
                .inner_margin(Margin::same(12)),
        )
        .show(ui, |ui| {
            let edge = ui.max_rect().right() + 11.5;
            ui.painter().vline(
                edge,
                ui.max_rect().y_range().expand(12.0),
                Stroke::new(1.0, pal.line),
            );
            render_brand(ui, &pal, compact);
            ui.add_space(22.0);
            if !compact {
                section_label(ui, &pal, "WORKSPACE");
            }
            for tab in WorkspaceTab::ALL {
                if navigation_item(ui, &pal, props, tab, compact) {
                    target = Some(tab);
                }
            }
            let status_h = if compact { 48.0 } else { 138.0 };
            ui.add_space((ui.available_height() - status_h).max(0.0));
            if readiness(ui, &pal, props, compact) {
                target = Some(WorkspaceTab::Settings);
            }
        });
    target.map(PendingNavAction::SwitchWorkspace)
}

fn render_brand(ui: &mut Ui, pal: &Palette, compact: bool) {
    let key = Id::unique("studio_logo");
    let logo = ui
        .ctx()
        .data(|data| data.get_temp::<egui::TextureHandle>(key))
        .unwrap_or_else(|| {
            let image = egui::ColorImage::from_rgba_unmultiplied([64, 64], &render_window_rgba());
            let handle = ui
                .ctx()
                .load_texture("studio_logo", image, egui::TextureOptions::LINEAR);
            ui.ctx()
                .data_mut(|data| data.insert_temp(key, handle.clone()));
            handle
        });
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::hover());
    let center = rect.left_center() + vec2(22.0, 0.0);
    let painter = ui.painter();
    painter.image(
        logo.id(),
        Rect::from_center_size(center, vec2(42.0, 42.0)),
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        egui::Color32::WHITE,
    );
    if !compact {
        painter.text(
            center + vec2(28.0, -8.0),
            Align2::LEFT_CENTER,
            "Weibo2GPhotos",
            display_font(16.0),
            pal.ink,
        );
        painter.text(
            center + vec2(29.0, 12.0),
            Align2::LEFT_CENTER,
            "S T U D I O",
            FontId::monospace(10.5),
            pal.accent,
        );
    }
}

fn section_label(ui: &mut Ui, pal: &Palette, label: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
    ui.painter().text(
        rect.left_center() + vec2(12.0, 0.0),
        Align2::LEFT_CENTER,
        label,
        SMALL_MONO,
        pal.ink_3,
    );
}

pub(super) const fn workspace_icon(tab: WorkspaceTab) -> &'static str {
    match tab {
        WorkspaceTab::Dashboard => icon::SQUARES_FOUR,
        WorkspaceTab::Issues => icon::WARNING_CIRCLE,
        WorkspaceTab::Photos => icon::IMAGES,
        WorkspaceTab::Albums => icon::FOLDERS,
        WorkspaceTab::Settings => icon::GEAR_SIX,
    }
}

fn navigation_item(
    ui: &mut Ui,
    pal: &Palette,
    props: &CommandBarProps<'_>,
    tab: WorkspaceTab,
    compact: bool,
) -> bool {
    let active = props.workspace == tab;
    let dirty = active && props.is_dirty;
    let badge = match tab {
        WorkspaceTab::Issues if props.health_issues > 0 => Some((
            Tone::Warn,
            format_int(props.health_issues),
            "retrying or failed photos",
        )),
        WorkspaceTab::Albums if props.covers_remaining > 0 => Some((
            Tone::Accent,
            props.covers_remaining.to_string(),
            "albums needing covers",
        )),
        _ => None,
    };
    let mut hint = format!("{}  ({})", tab.label(), tab.hotkey_label());
    if let Some((_, count, detail)) = &badge {
        let _ = write!(hint, "\n{count} {detail}");
    }
    if dirty {
        hint.push_str("\nUnsaved changes");
    }
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 42.0), Sense::click());
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), active, &hint)
    });
    let resp = resp
        .on_hover_text(hint)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    interactive_row_rect(ui, pal, rect, active, resp.hovered());
    focus_ring(ui, pal, &resp);
    let p = ui.painter_at(rect);
    let ink = if active { pal.accent } else { pal.ink_2 };
    p.text(
        rect.left_center() + vec2(22.0, 0.0),
        Align2::CENTER_CENTER,
        workspace_icon(tab),
        FontId::proportional(21.0),
        ink,
    );
    if !compact {
        p.text(
            rect.left_center() + vec2(43.0, 0.0),
            Align2::LEFT_CENTER,
            tab.label(),
            FontId::proportional(14.5),
            ink,
        );
    }
    let end = rect.right_center() - vec2(12.0, 0.0);
    if dirty {
        p.circle_filled(
            if compact {
                rect.right_top() + vec2(-6.0, 6.0)
            } else {
                end - vec2(4.0, 0.0)
            },
            3.5,
            pal.warn,
        );
    } else if let Some((tone, count, _)) = badge {
        let (fg, bg) = pal.tone_colors(tone);
        if compact {
            p.circle_filled(rect.right_top() + vec2(-6.0, 6.0), 3.0, fg);
        } else {
            let value = if count.len() > 4 { "999+" } else { &count };
            let size = vec2(14.0 + 7.0 * value.len() as f32, 20.0);
            let badge_rect = Rect::from_center_size(end - vec2(size.x * 0.5, 0.0), size);
            p.rect_filled(badge_rect, 10, bg);
            p.text(
                badge_rect.center(),
                Align2::CENTER_CENTER,
                value,
                SMALL_MONO,
                fg,
            );
        }
    } else if !compact {
        p.text(
            end - vec2(7.0, 0.0),
            Align2::CENTER_CENTER,
            tab.hotkey_label(),
            SMALL_MONO,
            pal.ink_3,
        );
    }
    resp.clicked()
}

fn readiness(ui: &mut Ui, pal: &Palette, props: &CommandBarProps<'_>, compact: bool) -> bool {
    let state = props.app_state;
    let service = |status: ConnectionStatus| (status.label(), pal.tone_colors(status.tone()).0);
    let weibo = service(state.map_or(ConnectionStatus::Checking, |s| s.auth.weibo_status));
    let photos = service(state.map_or(ConnectionStatus::Checking, |s| s.auth.gp_auth_status));
    let size = if state.is_some_and(|s| !s.db_exists) {
        "New".to_owned()
    } else {
        format_bytes(props.db_size_bytes)
    };
    let hint = format!(
        "Weibo · {}\nGoogle Photos · {}\nDatabase · {size}\nOpen Settings",
        weibo.0, photos.0
    );
    if !compact {
        section_label(ui, pal, "CONNECTIONS");
    }
    let h = if compact { 44.0 } else { 102.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &hint));
    let resp = resp
        .on_hover_text(hint)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    interactive_row_rect(ui, pal, rect, false, resp.hovered());
    focus_ring(ui, pal, &resp);
    let p = ui.painter();
    if compact {
        p.text(
            rect.center(),
            Align2::CENTER_CENTER,
            icon::DATABASE,
            FontId::proportional(21.0),
            pal.ink_2,
        );
        p.circle_filled(
            rect.right_top() + vec2(-7.0, 7.0),
            3.5,
            if weibo.1 == pal.danger || photos.1 == pal.danger {
                pal.danger
            } else if photos.1 == pal.warn {
                pal.warn
            } else {
                weibo.1
            },
        );
    } else {
        for (i, (name, (value, color))) in [
            ("Weibo", weibo),
            ("Google Photos", photos),
            ("Database", (size.as_str(), pal.ink_2)),
        ]
        .into_iter()
        .enumerate()
        {
            let y = rect.top() + 17.0 + i as f32 * 34.0;
            let status_rect = p.text(
                pos2(rect.right() - 12.0, y),
                Align2::RIGHT_CENTER,
                value,
                FontId::proportional(12.5),
                color,
            );
            let font = FontId::proportional(13.0);
            let available = status_rect.left() - rect.left() - 28.0;
            let label = if name == "Google Photos"
                && p.layout_no_wrap(name.to_owned(), font.clone(), pal.ink_2)
                    .size()
                    .x
                    > available
            {
                "Photos"
            } else {
                name
            };
            p.text(
                pos2(rect.left() + 12.0, y),
                Align2::LEFT_CENTER,
                label,
                font,
                pal.ink_2,
            );
            if i < 2 && state.is_some() {
                p.circle_filled(pos2(status_rect.left() - 9.0, y), 3.0, color);
            }
        }
    }
    resp.clicked()
}
