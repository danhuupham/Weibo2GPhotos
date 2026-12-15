//! Native `egui::Painter` stacked upload activity bar chart (`12h`..`72d`) filling card height.

use egui::{Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, Ui, vec2};
use w2g_db::queries::UploadBucket;

use crate::desktop::ui::fonts::SMALL_MONO;
use crate::desktop::ui::formatters::{
    Tone, compute_nice_y_axis, format_int, format_short_bucket_label, format_y_axis_tick,
};
use crate::desktop::ui::state::ChartRange;
use crate::desktop::ui::theme::{
    Palette, card_frame, display_font, focus_ring, render_empty_state, segmented_tab,
    segmented_track, tone_badge,
};

/// Interactive display state for the Dashboard upload activity chart.
#[derive(Debug)]
pub(crate) struct ThroughputChartState {
    pub(crate) range: ChartRange,
    pub(crate) show_uploaded: bool,
    pub(crate) show_filtered: bool,
    pub(crate) hovered_idx: Option<usize>,
}

impl Default for ThroughputChartState {
    fn default() -> Self {
        Self {
            range: ChartRange::D3,
            show_uploaded: true,
            show_filtered: true,
            hovered_idx: None,
        }
    }
}

struct ComputedBar {
    day: String,
    short_label: String,
    uploaded: i64,
    filtered: i64,
    stack_val: i64,
}

struct ChartRollup {
    bars: Vec<ComputedBar>,
    total_uploaded: i64,
    total_processed: i64,
    max_bar: i64,
    avg_per_slot: f64,
    peak: Option<(String, i64)>,
    active_slots: usize,
}

fn summarize_buckets(
    buckets: &[UploadBucket],
    show_uploaded: bool,
    show_filtered: bool,
) -> ChartRollup {
    let mut total_uploaded = 0_i64;
    let mut total_processed = 0_i64;
    let mut max_bar = 0_i64;
    let mut sum_stack = 0_i64;
    let mut active_slots = 0_usize;
    let mut peak: Option<(String, i64)> = None;
    let mut bars = Vec::with_capacity(buckets.len());

    for b in buckets {
        let uploaded = b.count.max(0);
        let filtered = (b.processed - b.count).max(0);
        let processed = b.processed.max(b.count).max(0);
        total_uploaded += uploaded;
        total_processed += processed;
        let stack_val =
            (if show_uploaded { uploaded } else { 0 }) + (if show_filtered { filtered } else { 0 });
        sum_stack += stack_val;
        if stack_val > 0 {
            active_slots += 1;
        }
        if stack_val > max_bar {
            max_bar = stack_val;
            peak = Some((b.day.clone(), stack_val));
        }
        bars.push(ComputedBar {
            day: b.day.clone(),
            short_label: format_short_bucket_label(&b.day),
            uploaded,
            filtered,
            stack_val,
        });
    }

    let avg_per_slot = if bars.is_empty() {
        0.0
    } else {
        (sum_stack as f64) / (bars.len() as f64)
    };
    ChartRollup {
        bars,
        total_uploaded,
        total_processed,
        max_bar,
        avg_per_slot,
        peak,
        active_slots,
    }
}

/// Render Upload activity with separate rows for range selection and series visibility.
pub(crate) fn render_throughput_chart(
    ui: &mut Ui,
    pal: &Palette,
    buckets: &[UploadBucket],
    state: &mut ThroughputChartState,
    loading: bool,
    target_height: f32,
) -> Option<ChartRange> {
    let mut changed = None;
    let frame = card_frame(pal);
    frame.show(ui, |ui| {
        let inner_h = target_height - frame.total_margin().sum().y;
        ui.set_min_height(inner_h);
        ui.set_max_height(inner_h);
        let compact = inner_h < 400.0;
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Upload activity")
                    .font(display_font(18.0))
                    .color(pal.ink),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().button_padding.x = if ui.available_width() < 340.0 {
                    7.0
                } else {
                    11.0
                };
                segmented_track(ui, pal, |ui| {
                    // The range picker is right-aligned, so egui lays out its buttons from the right.
                    for r in ChartRange::ALL.into_iter().rev() {
                        if segmented_tab(ui, pal, state.range == r, r.label()) && state.range != r {
                            state.range = r;
                            state.hovered_idx = None;
                            changed = Some(r);
                        }
                    }
                });
            });
        });
        if !compact {
            ui.add_space(6.0);
        }
        ui.horizontal(|ui| {
            legend_toggle(ui, pal, "Uploaded", pal.ok, &mut state.show_uploaded);
            legend_toggle(ui, pal, "Filtered", pal.accent, &mut state.show_filtered);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if loading {
                    ui.label(RichText::new("Updating…").size(12.0).color(pal.ink_3));
                } else if let Some(b) = state.hovered_idx.and_then(|i| buckets.get(i)) {
                    ui.label(
                        RichText::new(&b.day)
                            .monospace()
                            .size(12.0)
                            .color(pal.ink_3),
                    );
                } else if let (Some(first), Some(last)) = (buckets.first(), buckets.last()) {
                    let period = format!(
                        "{}  –  {}",
                        format_short_bucket_label(&first.day),
                        format_short_bucket_label(&last.day)
                    );
                    ui.label(RichText::new(period).font(SMALL_MONO).color(pal.ink_3));
                }
            });
        });
        let rollup = summarize_buckets(buckets, state.show_uploaded, state.show_filtered);
        if rollup.max_bar == 0 {
            state.hovered_idx = None;
            empty_chart(ui, pal, &rollup, state, loading);
            return;
        }
        chart_summary(ui, pal, &rollup, state.hovered_idx);
        let footer_h = if compact { 46.0 } else { 74.0 };
        let canvas_h = (ui.available_height() - footer_h).max(80.0);
        paint_bars_canvas(ui, pal, &rollup, state, canvas_h);
        render_chart_footer(ui, pal, &rollup, compact);
    });
    changed
}

fn legend_toggle(ui: &mut Ui, pal: &Palette, label: &str, color: Color32, active: &mut bool) {
    let (rect, resp) = ui.allocate_exact_size(vec2(88.0, 28.0), Sense::click());
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), *active, label)
    });
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() {
        *active = !*active;
    }
    if resp.hovered() {
        ui.painter().rect_filled(rect, 6, pal.surface_hover);
    }
    focus_ring(ui, pal, &resp);
    let swatch = Rect::from_center_size(rect.left_center() + vec2(10.0, 0.0), vec2(11.0, 11.0));
    if *active {
        ui.painter().rect_filled(swatch, 3, color);
    } else {
        ui.painter().rect_stroke(
            swatch,
            3,
            Stroke::new(1.0, pal.line_strong),
            egui::StrokeKind::Inside,
        );
    }
    ui.painter().text(
        rect.left_center() + vec2(22.0, 0.0),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(13.0),
        if *active { pal.ink_2 } else { pal.ink_3 },
    );
}

fn empty_chart(
    ui: &mut Ui,
    pal: &Palette,
    rollup: &ChartRollup,
    state: &ThroughputChartState,
    loading: bool,
) {
    let (title, detail) = if loading {
        ("Loading activity", "Checking the selected period…")
    } else if rollup.total_processed == 0 {
        (
            "No activity in this period",
            "Choose a longer range or start a sync.",
        )
    } else {
        (
            "No visible activity",
            "Select Uploaded or Filtered above to show that series.",
        )
    };
    render_empty_state(
        ui,
        pal,
        ((ui.available_height() - 110.0) * 0.45).max(0.0),
        super::fonts::icons::regular::CHART_BAR,
        title,
        Some(detail),
        |ui| {
            if !loading && rollup.total_processed > 0 {
                ui.label(
                    RichText::new(format!(
                        "{} processed in {}",
                        format_int(rollup.total_processed),
                        state.range.label()
                    ))
                    .color(pal.ink_2),
                );
            }
        },
    );
}

fn chart_summary(ui: &mut Ui, pal: &Palette, rollup: &ChartRollup, hovered: Option<usize>) {
    let (uploaded, screened) = hovered
        .and_then(|i| rollup.bars.get(i))
        .map_or((rollup.total_uploaded, rollup.total_processed), |bar| {
            (bar.uploaded, bar.uploaded + bar.filtered)
        });
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("{} uploaded", format_int(uploaded)))
                .size(14.0)
                .color(pal.ink),
        );
        ui.label(
            RichText::new(format!("of {} screened", format_int(screened)))
                .size(13.0)
                .color(pal.ink_3),
        );
        if screened > 0 {
            let rate = uploaded as f64 / screened as f64 * 100.0;
            tone_badge(ui, pal, Tone::Ok, &format!("{rate:.1}% kept"));
        }
    });
}

fn paint_grid_and_average(
    painter: &egui::Painter,
    pal: &Palette,
    plot_rect: Rect,
    y_max: i64,
    ticks: &[i64],
    avg_per_slot: f64,
) {
    let grid_col = pal.line.gamma_multiply(0.65);
    for &tick_val in ticks {
        let ratio = (tick_val as f32) / (y_max.max(1) as f32);
        let y = plot_rect.bottom() - ratio * plot_rect.height();
        painter.line_segment(
            [
                Pos2::new(plot_rect.left(), y),
                Pos2::new(plot_rect.right(), y),
            ],
            Stroke::new(1.0, grid_col),
        );
        painter.text(
            Pos2::new(plot_rect.left() - 8.0, y),
            Align2::RIGHT_CENTER,
            format_y_axis_tick(tick_val, y_max),
            SMALL_MONO,
            pal.ink_3,
        );
    }

    if avg_per_slot > 0.0 {
        let avg_ratio = (avg_per_slot as f32) / (y_max.max(1) as f32);
        let avg_y = plot_rect.bottom() - avg_ratio * plot_rect.height();
        let dash_col = pal.ink_2.gamma_multiply(0.5);
        let mut x = plot_rect.left();
        while x < plot_rect.right() {
            let x_end = (x + 5.0).min(plot_rect.right());
            painter.line_segment(
                [Pos2::new(x, avg_y), Pos2::new(x_end, avg_y)],
                Stroke::new(1.0, dash_col),
            );
            x += 9.0;
        }
    }
}

fn paint_bars_canvas(
    ui: &mut Ui,
    pal: &Palette,
    rollup: &ChartRollup,
    state: &mut ThroughputChartState,
    desired_h: f32,
) {
    let desired_w = ui.available_width().max(240.0);
    let (rect, response) = ui.allocate_exact_size(vec2(desired_w, desired_h), Sense::hover());
    let painter = ui.painter_at(rect);

    let (y_max, ticks) = compute_nice_y_axis(rollup.max_bar);
    let plot_rect = Rect::from_min_max(
        Pos2::new(rect.left() + 50.0, rect.top() + 12.0),
        Pos2::new(rect.right() - 10.0, rect.bottom() - 26.0),
    );
    if plot_rect.width() <= 20.0 || plot_rect.height() <= 20.0 {
        return;
    }

    paint_grid_and_average(&painter, pal, plot_rect, y_max, &ticks, rollup.avg_per_slot);

    let count = rollup.bars.len().max(1);
    let slot_w = plot_rect.width() / (count as f32);
    let bar_w = (slot_w * 0.66).clamp(3.0, 34.0);
    let pointer_pos = response.hover_pos();
    let mut new_hover = None;
    let label_stride = ((96.0 / slot_w.max(1.0)).ceil() as usize).max(1);
    let top_cap = CornerRadius {
        nw: 3,
        ne: 3,
        sw: 0,
        se: 0,
    };

    let mut last_label_right = f32::NEG_INFINITY;
    for (idx, bar) in rollup.bars.iter().enumerate() {
        let x0 = plot_rect.left() + (idx as f32) * slot_w;
        let cx = x0 + slot_w * 0.5;
        let slot_rect = Rect::from_min_max(
            Pos2::new(x0, plot_rect.top()),
            Pos2::new(x0 + slot_w, plot_rect.bottom()),
        );
        let is_hov = pointer_pos.is_some_and(|p| slot_rect.contains(p));
        if is_hov {
            new_hover = Some(idx);
            painter.rect_filled(
                slot_rect,
                CornerRadius::same(4),
                pal.accent_soft.gamma_multiply(0.65),
            );
        }

        let up_val = if state.show_uploaded { bar.uploaded } else { 0 };
        let flt_val = if state.show_filtered { bar.filtered } else { 0 };
        let up_h = ((up_val as f32) / (y_max.max(1) as f32)) * plot_rect.height();
        let flt_h = ((flt_val as f32) / (y_max.max(1) as f32)) * plot_rect.height();
        let bx = cx - bar_w * 0.5;

        if flt_h > 0.5 {
            let top_y = plot_rect.bottom() - up_h - flt_h;
            let flt_rect = Rect::from_min_max(
                Pos2::new(bx, top_y),
                Pos2::new(bx + bar_w, plot_rect.bottom() - up_h),
            );
            painter.rect_filled(flt_rect, top_cap, pal.accent);
        }
        if up_h > 0.5 {
            let up_rect = Rect::from_min_max(
                Pos2::new(bx, plot_rect.bottom() - up_h),
                Pos2::new(bx + bar_w, plot_rect.bottom()),
            );
            let r = if flt_h > 0.5 {
                CornerRadius::ZERO
            } else {
                top_cap
            };
            let fill = if is_hov {
                pal.ok
            } else {
                pal.ok.gamma_multiply(0.89)
            };
            painter.rect_filled(up_rect, r, fill);
        }

        let is_last = idx + 1 == count;
        if idx == 0 || is_last || idx % label_stride == 0 {
            paint_x_axis_label(
                &painter,
                pal,
                XAxisTickCtx {
                    plot_rect,
                    bottom_y: rect.bottom(),
                    cx,
                    is_first: idx == 0,
                    is_last,
                    label: bar.short_label.as_str(),
                    last_label_right: &mut last_label_right,
                },
            );
        }
    }

    if state.hovered_idx != new_hover {
        state.hovered_idx = new_hover;
        ui.ctx().request_repaint();
    }
    if let Some(idx) = new_hover
        && let Some(bar) = rollup.bars.get(idx)
    {
        response.on_hover_ui_at_pointer(|ui| {
            ui.label(RichText::new(&bar.day).monospace().strong().color(pal.ink));
            ui.label(
                RichText::new(format!("Uploaded: {}", format_int(bar.uploaded)))
                    .monospace()
                    .color(pal.ok),
            );
            ui.label(
                RichText::new(format!("Filtered: {}", format_int(bar.filtered)))
                    .monospace()
                    .color(pal.ink_2),
            );
            ui.label(
                RichText::new(format!("Total: {}", format_int(bar.stack_val)))
                    .monospace()
                    .color(pal.ink_3),
            );
        });
    }
}

/// Geometry and label for one x-axis tick.
struct XAxisTickCtx<'a> {
    plot_rect: Rect,
    bottom_y: f32,
    cx: f32,
    is_first: bool,
    is_last: bool,
    label: &'a str,
    last_label_right: &'a mut f32,
}

fn paint_x_axis_label(painter: &egui::Painter, pal: &Palette, tick: XAxisTickCtx<'_>) {
    let XAxisTickCtx {
        plot_rect,
        bottom_y,
        cx,
        is_first,
        is_last,
        label,
        last_label_right,
    } = tick;
    let approx_w = painter
        .layout_no_wrap(label.to_owned(), SMALL_MONO, pal.ink_3)
        .size()
        .x;
    let (lx, align, left_edge, right_edge) = if is_first {
        (
            plot_rect.left(),
            Align2::LEFT_BOTTOM,
            plot_rect.left(),
            plot_rect.left() + approx_w,
        )
    } else if is_last {
        (
            plot_rect.right(),
            Align2::RIGHT_BOTTOM,
            plot_rect.right() - approx_w,
            plot_rect.right(),
        )
    } else {
        (
            cx,
            Align2::CENTER_BOTTOM,
            cx - approx_w * 0.5,
            cx + approx_w * 0.5,
        )
    };
    let clear_prev = left_edge > *last_label_right + 10.0;
    let clear_last = is_last || (right_edge + 10.0 < plot_rect.right() - approx_w);
    if is_first || (clear_prev && clear_last) {
        painter.text(
            Pos2::new(lx, bottom_y - 4.0),
            align,
            label,
            SMALL_MONO,
            pal.ink_3,
        );
        *last_label_right = right_edge;
    }
}

fn render_chart_footer(ui: &mut Ui, pal: &Palette, rollup: &ChartRollup, compact: bool) {
    let Some((day, peak)) = &rollup.peak else {
        return;
    };
    let (rect, resp) = ui.allocate_exact_size(
        vec2(ui.available_width(), ui.available_height()),
        Sense::hover(),
    );
    let p = ui.painter();
    p.hline(rect.x_range(), rect.top(), Stroke::new(1.0, pal.line));
    let values = [
        ("Average", format!("{:.1}", rollup.avg_per_slot)),
        ("Peak", format_int(*peak)),
        (
            "Active slots",
            format!("{} / {}", rollup.active_slots, rollup.bars.len()),
        ),
    ];
    let column = rect.width() / 3.0;
    for (i, (label, value)) in values.into_iter().enumerate() {
        let center = rect.left_center() + vec2(column * (i as f32 + 0.5), 2.0);
        if i > 0 {
            p.vline(
                center.x - column * 0.5,
                rect.y_range().shrink(8.0),
                Stroke::new(1.0, pal.line),
            );
        }
        if compact {
            p.text(
                center,
                Align2::CENTER_CENTER,
                format!("{label}  {value}"),
                FontId::proportional(12.5),
                pal.ink_2,
            );
        } else {
            p.text(
                center - vec2(0.0, 10.0),
                Align2::CENTER_CENTER,
                label,
                FontId::proportional(12.0),
                pal.ink_3,
            );
            p.text(
                center + vec2(0.0, 10.0),
                Align2::CENTER_CENTER,
                value,
                display_font(17.0),
                pal.ink,
            );
        }
    }
    resp.on_hover_text(format!(
        "Visible series · Peak on {day} · Average per time slot"
    ));
}
