//! Dashboard summary cards, upload activity, and photo status breakdown.

use std::cmp::Reverse;
use std::f32::consts::{FRAC_PI_2, TAU};

use egui::{
    Align, Align2, Color32, FontId, Layout, Rect, RichText, ScrollArea, Sense, Shape, Stroke,
    StrokeKind, Ui, UiBuilder, pos2, vec2,
};
use w2g_db::queries::OverviewPayload;

use super::fonts::icons::regular as icon;
use super::formatters::{
    KNOWN_PHOTO_STATUSES, Tone, format_bytes_i64, format_daily_pace, format_eta_days, format_int,
    format_job_kind, format_job_phase, format_stamp, status_meta,
};
use super::pulse_chart::{ThroughputChartState, render_throughput_chart};
use super::state::{PendingNavAction, WorkspaceEvent, WorkspaceTab};
use super::theme::{
    Palette, card_frame, display_font, elide_to_width, focus_ring, interactive_row_rect,
    subtle_frame,
};
use crate::desktop::types::{AppStateDto, JobKind};

#[derive(Debug, Default)]
pub(crate) struct DashboardViewState {
    pub(crate) chart: ThroughputChartState,
}

pub(crate) fn render_dashboard_workspace(
    ui: &mut Ui,
    state: &mut DashboardViewState,
    overview: Option<&OverviewPayload>,
    app_state: Option<&AppStateDto>,
    loading: bool,
) -> Option<WorkspaceEvent> {
    let pal = Palette::for_ui(ui);
    let mut out = None;
    // A single scroll surface keeps all controls reachable even with a long config warning.
    let height = ui.available_height();
    ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(14.0, 14.0);
            let top = ui.next_widget_position().y;
            render_banners(ui, &pal, app_state);
            if let Some(nav) = render_kpi_cards(ui, &pal, overview, app_state, height < 560.0) {
                out = Some(WorkspaceEvent::Navigate(nav));
            }
            let rows = collect_status_rows(overview);
            let remaining = height - (ui.next_widget_position().y - top);
            let row_h = remaining.max(320.0).max(92.0 + 26.0 * rows.len() as f32);
            let gap = ui.spacing().item_spacing.x;
            let (area, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::hover());
            let width = (area.width() - gap) * 0.60;
            let mut pane = |rect| {
                let mut child = ui.new_child(
                    UiBuilder::new()
                        .max_rect(rect)
                        .layout(Layout::top_down(Align::Min)),
                );
                child.spacing_mut().item_spacing = vec2(8.0, 7.0);
                child
            };
            let mut chart = pane(Rect::from_min_size(area.min, vec2(width, row_h)));
            let mut status = pane(Rect::from_min_max(
                area.min + vec2(width + gap, 0.0),
                area.max,
            ));
            let buckets = overview.map_or(&[][..], |o| o.series.uploads_per_day.as_slice());
            if render_throughput_chart(&mut chart, &pal, buckets, &mut state.chart, loading, row_h)
                .is_some()
            {
                out = Some(WorkspaceEvent::ChangeRange);
            }
            if let Some(key) = render_status_breakdown(&mut status, &pal, &rows, row_h) {
                out = Some(WorkspaceEvent::Navigate(
                    PendingNavAction::OpenPhotosStatus(key),
                ));
            }
        });
    out
}

/// Shared status banners for the Dashboard and Issues workspaces.
pub(crate) fn render_banners(ui: &mut Ui, pal: &Palette, app_state: Option<&AppStateDto>) {
    if let Some(err) = app_state.and_then(|s| s.config_error.as_deref()) {
        card_frame(pal)
            .fill(pal.danger_soft)
            .stroke(Stroke::new(1.0, pal.danger.gamma_multiply(0.5)))
            .show(ui, |ui| {
                ui.label(
                    RichText::new("Configuration parse warning")
                        .strong()
                        .color(pal.danger),
                );
                ui.label(RichText::new(err).monospace().size(11.5).color(pal.danger));
            });
        ui.add_space(8.0);
    }
    if let Some(s) = app_state
        && !s.db_exists
    {
        subtle_frame(pal).show(ui, |ui| {
            ui.label(
                RichText::new(format!(
                    "New workspace: {} has not been created yet. Add albums in Albums and click Sync Now when ready.",
                    s.db_path
                ))
                .color(pal.ink),
            );
        });
        ui.add_space(8.0);
    }
}

struct Metric {
    label: &'static str,
    icon: &'static str,
    tone: Tone,
    badge: String,
    value: String,
    detail: String,
    extra: String,
    action: &'static str,
    target: PendingNavAction,
}

fn render_kpi_cards(
    ui: &mut Ui,
    pal: &Palette,
    overview: Option<&OverviewPayload>,
    app_state: Option<&AppStateDto>,
    compact: bool,
) -> Option<PendingNavAction> {
    let summary = overview.map(|o| &o.summary);
    let count = |key: &str| {
        summary
            .and_then(|s| s.photos_by_status.get(key))
            .copied()
            .unwrap_or(0)
    };
    let failed = count("failed");
    let filtered = summary.map_or(0, |s| {
        s.photos_by_status
            .iter()
            .filter(|(k, _)| !matches!(k.as_str(), "uploaded" | "pending" | "trashed"))
            .map(|(_, v)| v)
            .sum()
    });
    let value = |n| {
        if summary.is_some() {
            format_int(n)
        } else {
            "—".to_owned()
        }
    };
    let metrics = [
        Metric {
            label: "Uploaded",
            icon: icon::CLOUD_ARROW_UP,
            tone: Tone::Ok,
            badge: format_bytes_i64(summary.map(|s| s.uploaded_bytes)),
            value: value(count("uploaded")),
            detail: summary.map_or_else(String::new, |s| {
                format!(
                    "{} favorites · {}/{} live",
                    format_int(s.favorites),
                    format_int(s.live.embedded),
                    format_int(s.live.clips)
                )
            }),
            extra: String::new(),
            action: "View uploaded photos",
            target: PendingNavAction::OpenPhotosStatus("uploaded".to_owned()),
        },
        Metric {
            label: "Pending",
            icon: icon::CLOCK,
            tone: Tone::Warn,
            badge: format!(
                "ETA {}",
                format_eta_days(summary.and_then(|s| s.backlog.eta_days))
            ),
            value: value(count("pending")),
            detail: summary.map_or_else(String::new, |s| {
                format!(
                    "{}/day · {} retrying",
                    format_daily_pace(s.backlog.rate_per_day),
                    format_int(s.pending.stuck)
                )
            }),
            extra: summary
                .filter(|s| s.pending.worst_attempts > 0)
                .map_or_else(String::new, |s| {
                    format!(" (max {}x)", s.pending.worst_attempts)
                }),
            action: "View pending photos · Daily pace over the past 7 days",
            target: PendingNavAction::OpenPhotosStatus("pending".to_owned()),
        },
        Metric {
            label: "Filtered & errors",
            icon: icon::FUNNEL,
            tone: if failed > 0 { Tone::Danger } else { Tone::Info },
            badge: format!("{} failed", value(failed)),
            value: value(filtered),
            detail: summary.map_or_else(String::new, |s| {
                format!(
                    "{} captioned · {} missing",
                    format_int(s.captions.applied),
                    format_int(s.captions.missing)
                )
            }),
            extra: summary.map_or_else(String::new, |s| {
                format!(" · {} errors", format_int(s.captions.failed))
            }),
            action: "Review retrying and failed photos",
            target: PendingNavAction::SwitchWorkspace(WorkspaceTab::Issues),
        },
        library_metric(overview, app_state),
    ];
    let mut nav = None;
    ui.columns(metrics.len(), |cols| {
        for (col, metric) in cols.iter_mut().zip(metrics) {
            if metric_card(col, pal, &metric, compact) {
                nav = Some(metric.target);
            }
        }
    });
    nav
}

fn metric_card(ui: &mut Ui, pal: &Palette, metric: &Metric, compact: bool) -> bool {
    let height = if compact { 108.0 } else { 134.0 };
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    let full_detail = format!("{}{}", metric.detail, metric.extra);
    let hint = format!(
        "{} · {} · {}\n{}\n{}",
        metric.label, metric.value, metric.badge, full_detail, metric.action
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &hint));
    let resp = response
        .on_hover_text(hint)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let p = ui.painter_at(rect);
    let (fg, bg) = pal.tone_colors(metric.tone);
    p.rect(
        rect,
        13,
        pal.surface,
        Stroke::new(1.0, if resp.hovered() { fg } else { pal.line }),
        StrokeKind::Inside,
    );
    focus_ring(ui, pal, &resp);
    let inner = rect.shrink(if compact { 12.0 } else { 16.0 });
    let icon_center = inner.min + vec2(14.0, 14.0);
    p.rect_filled(Rect::from_center_size(icon_center, vec2(28.0, 28.0)), 8, bg);
    p.text(
        icon_center,
        Align2::CENTER_CENTER,
        metric.icon,
        FontId::proportional(18.0),
        fg,
    );
    p.text(
        icon_center + vec2(24.0, 0.0),
        Align2::LEFT_CENTER,
        metric.label,
        FontId::proportional(14.0),
        pal.ink_2,
    );
    p.text(
        pos2(inner.right() - 7.0, icon_center.y),
        Align2::CENTER_CENTER,
        icon::ARROW_UP_RIGHT,
        FontId::proportional(15.0),
        if resp.hovered() { fg } else { pal.ink_3 },
    );
    let middle = inner.center().y + 5.0;
    let font = display_font(if compact || inner.width() < 190.0 {
        24.0
    } else {
        30.0
    });
    let value = elide_to_width(&p, &metric.value, &font, inner.width());
    let value_rect = p.text(
        pos2(inner.left(), middle),
        Align2::LEFT_CENTER,
        value,
        font,
        pal.ink,
    );
    let space = inner.right() - value_rect.right() - 10.0;
    if space >= 48.0 {
        let font = FontId::proportional(11.5);
        let badge = elide_to_width(&p, &metric.badge, &font, space - 14.0);
        let text = p.layout_no_wrap(badge, font, fg);
        let size = vec2(text.size().x + 14.0, 22.0);
        let bounds = Rect::from_center_size(pos2(inner.right() - size.x * 0.5, middle), size);
        p.rect_filled(bounds, 7, bg);
        p.galley(bounds.center() - text.size() * 0.5, text, fg);
    }
    let font = FontId::proportional(if inner.width() < 210.0 { 11.5 } else { 12.0 });
    let detail = if inner.width() < 210.0 {
        &metric.detail
    } else {
        &full_detail
    };
    let detail = elide_to_width(&p, detail, &font, inner.width());
    p.text(
        inner.left_bottom(),
        Align2::LEFT_BOTTOM,
        detail,
        font,
        pal.ink_3,
    );
    resp.clicked()
}

fn library_metric(overview: Option<&OverviewPayload>, app_state: Option<&AppStateDto>) -> Metric {
    let (badge_tone, badge_label) = if let Some(job) = app_state.and_then(|s| s.active_job.as_ref())
    {
        let lbl = if job.stop_requested {
            "Stopping"
        } else if job.kind == JobKind::Sync {
            format_job_phase(job.progress.phase)
        } else {
            format_job_kind(job.kind)
        };
        (Tone::Accent, lbl)
    } else if let Some(out) = app_state.and_then(|s| s.last_outcome.as_ref()) {
        (
            if out.ok { Tone::Ok } else { Tone::Danger },
            format_job_kind(out.kind),
        )
    } else {
        (Tone::Accent, "Idle")
    };

    let albums_tot = overview.map_or_else(
        || app_state.map_or(0, |s| s.album_count as i64),
        |o| o.summary.albums_total,
    );
    let uids_tot = overview.map_or(0, |o| o.summary.users_total);
    let next_sync = if let Some(watch) = app_state.map(|s| &s.live_watch).filter(|w| w.enabled) {
        match watch.next_check_at.as_deref() {
            Some(ts) => format!(
                "Live Watch ({}m) · Next {}",
                watch.interval_minutes,
                format_stamp(Some(ts))
            ),
            None => format!(
                "Live Watch ({}m) · {}",
                watch.interval_minutes,
                watch.state.display_label()
            ),
        }
    } else {
        app_state
            .and_then(|s| s.schedule.next_sync_at.as_deref())
            .map_or_else(
                || "Manual sync".to_owned(),
                |ts| format!("Next {}", format_stamp(Some(ts))),
            )
    };
    Metric {
        label: "Library",
        icon: icon::FOLDERS,
        tone: badge_tone,
        badge: badge_label.to_owned(),
        value: format!("{} albums", format_int(albums_tot)),
        detail: format!("{} accounts · {next_sync}", format_int(uids_tot)),
        extra: String::new(),
        action: "Open albums",
        target: PendingNavAction::SwitchWorkspace(WorkspaceTab::Albums),
    }
}

struct StatusRow {
    key: String,
    count: i64,
    share: f32,
}

fn collect_status_rows(overview: Option<&OverviewPayload>) -> Vec<StatusRow> {
    let mut keys: Vec<String> = KNOWN_PHOTO_STATUSES
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    if let Some(ov) = overview {
        for k in ov.summary.photos_by_status.keys() {
            if !keys.contains(k) {
                keys.push(k.clone());
            }
        }
    }
    let total = overview.map_or(0, |o| o.summary.photos_total).max(1) as f32;
    let mut rows: Vec<_> = keys
        .into_iter()
        .filter_map(|key| {
            let count = overview
                .and_then(|o| o.summary.photos_by_status.get(&key))
                .copied()
                .unwrap_or(0);
            (count > 0 || matches!(key.as_str(), "uploaded" | "pending" | "failed")).then_some(
                StatusRow {
                    key,
                    count,
                    share: count as f32 / total,
                },
            )
        })
        .collect();
    rows.sort_by_key(|row| Reverse(row.count));
    rows
}

fn status_color(pal: &Palette, key: &str) -> Color32 {
    match key {
        "no_face" => pal.accent,
        "multi_face" => pal.info,
        "duplicate" if pal.dark => Color32::from_rgb(240, 154, 220),
        "duplicate" => Color32::from_rgb(178, 74, 148),
        "invalid_ratio" if pal.dark => Color32::from_rgb(249, 155, 108),
        "invalid_ratio" => Color32::from_rgb(188, 81, 22),
        "trashed" => pal.line_strong,
        "gif" => pal.ink_3,
        _ => pal.tone_colors(status_meta(key).tone).0,
    }
}

fn render_status_breakdown(
    ui: &mut Ui,
    pal: &Palette,
    rows: &[StatusRow],
    target_height: f32,
) -> Option<String> {
    let mut clicked = None;
    let frame = card_frame(pal);
    frame.show(ui, |ui| {
        let inner_h = target_height - frame.total_margin().sum().y;
        ui.set_min_height(inner_h);
        ui.set_max_height(inner_h);
        ui.spacing_mut().item_spacing.y = 0.0;
        let total = format_int(rows.iter().map(|r| r.count).sum());
        let n = rows.len() as f32;
        let space = inner_h - 44.0;
        let draw_ring = space - n * 28.0 >= 146.0;
        let (header, _) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
        ui.painter().text(
            header.left_center() + vec2(4.0, 0.0),
            Align2::LEFT_CENTER,
            "Photo status",
            display_font(18.0),
            pal.ink,
        );
        if !draw_ring {
            ui.painter().text(
                header.right_center() - vec2(4.0, 0.0),
                Align2::RIGHT_CENTER,
                format!("{total} photos"),
                FontId::proportional(13.0),
                pal.ink_2,
            );
        }
        let graphic_h = if draw_ring {
            (space - n * 32.0).clamp(146.0, 232.0)
        } else {
            16.0
        };
        let (graphic, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), graphic_h), Sense::hover());
        ui.add_space(10.0);
        let row_h = ((space - graphic_h) / n).clamp(24.0, 48.0);
        let mut hovered = None;
        for row in rows {
            let response = status_row(ui, pal, row, row_h);
            if response.hovered() || response.has_focus() {
                hovered = Some(row);
            }
            if response.clicked() {
                clicked = Some(row.key.clone());
            }
        }
        paint_distribution(ui, pal, rows, graphic, hovered, &total);
    });
    clicked
}

fn paint_distribution(
    ui: &Ui,
    pal: &Palette,
    rows: &[StatusRow],
    rect: Rect,
    hovered: Option<&StatusRow>,
    total: &str,
) {
    let painter = ui.painter_at(rect);
    let ring = rect.height() > 100.0;
    let radius = rect.height().min(rect.width()) * 0.5 - 17.0;
    let center = rect.center();
    let track = rect.shrink2(vec2(5.0, 4.0));
    if ring {
        painter.circle_stroke(center, radius, Stroke::new(15.0, pal.surface_2));
    } else {
        painter.rect_filled(track, 4, pal.surface_2);
    }
    let mut offset = 0.0;
    for row in rows.iter().filter(|r| r.count > 0) {
        let next = offset + row.share;
        let color = status_color(pal, &row.key);
        if ring {
            let start = offset * TAU - FRAC_PI_2;
            let span = row.share * TAU;
            let gap = if row.share < 1.0 {
                0.026_f32.min(span * 0.25)
            } else {
                0.0
            };
            let steps = (row.share * 144.0).ceil() as usize;
            let points = (0..=steps)
                .map(|step| {
                    let angle = start + gap * 0.5 + (span - gap) * step as f32 / steps as f32;
                    center + egui::Vec2::angled(angle) * radius
                })
                .collect();
            let width = if hovered.is_some_and(|r| r.key == row.key) {
                20.0
            } else {
                16.0
            };
            painter.add(Shape::line(points, Stroke::new(width, color)));
        } else {
            let segment = Rect::from_min_max(
                pos2(track.left() + offset * track.width(), track.top()),
                pos2(track.left() + next * track.width(), track.bottom()),
            );
            painter.rect_filled(segment, 2, color);
        }
        offset = next;
    }
    if ring {
        let (value, label) = hovered.map_or_else(
            || (total.to_owned(), "Total photos".to_owned()),
            |r| (format_int(r.count), status_meta(&r.key).label),
        );
        let width = radius * 2.0 - 24.0;
        let font = display_font((width / (value.len() as f32 * 0.62)).clamp(12.0, 26.0));
        painter.text(
            center - vec2(0.0, 8.0),
            Align2::CENTER_CENTER,
            value,
            font,
            pal.ink,
        );
        let font = FontId::proportional(12.0);
        let label = elide_to_width(&painter, &label, &font, width);
        painter.text(
            center + vec2(0.0, 15.0),
            Align2::CENTER_CENTER,
            label,
            font,
            pal.ink_3,
        );
    }
}

fn status_row(ui: &mut Ui, pal: &Palette, row: &StatusRow, height: f32) -> egui::Response {
    let meta = status_meta(&row.key);
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    let count = format_int(row.count);
    let share = if row.count > 0 && row.share < 0.001 {
        "<0.1%".to_owned()
    } else {
        format!("{:.1}%", row.share * 100.0)
    };
    let hint = format!("View {} photos · {count} ({share})", meta.label);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &hint));
    let resp = resp
        .on_hover_text(hint)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    interactive_row_rect(ui, pal, rect, false, resp.hovered());
    focus_ring(ui, pal, &resp);
    let p = ui.painter_at(rect);
    let left = rect.left_center();
    let right = rect.right_center();
    p.circle_filled(left + vec2(10.0, 0.0), 4.0, status_color(pal, &row.key));
    p.text(
        right - vec2(9.0, 0.0),
        Align2::CENTER_CENTER,
        icon::CARET_RIGHT,
        FontId::proportional(13.0),
        pal.ink_3,
    );
    p.text(
        right - vec2(28.0, 0.0),
        Align2::RIGHT_CENTER,
        share,
        FontId::monospace(12.0),
        pal.ink_3,
    );
    let count_rect = p.text(
        right - vec2(88.0, 0.0),
        Align2::RIGHT_CENTER,
        count,
        FontId::monospace(13.0),
        pal.ink,
    );
    let font = FontId::proportional(13.5);
    let label = elide_to_width(&p, &meta.label, &font, count_rect.left() - left.x - 32.0);
    p.text(
        left + vec2(24.0, 0.0),
        Align2::LEFT_CENTER,
        label,
        font,
        pal.ink_2,
    );
    resp
}
