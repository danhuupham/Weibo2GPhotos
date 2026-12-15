//! Workspace 2 (`Issues`): retrying/failed photos and recent sync history.

use std::collections::HashSet;

use crate::desktop::types::{ActiveJobDto, AppStateDto, JobKind};
use egui::text::{LayoutJob, TextFormat};
use egui::{
    Align, Color32, CornerRadius, CursorIcon, FontId, Layout, Pos2, Rect, RichText, ScrollArea,
    Sense, Ui, vec2,
};
use w2g_db::queries::{FailuresPayload, OverviewPayload, SyncRunRow};

use crate::desktop::ui::dashboard::render_banners;
use crate::desktop::ui::fonts::{CARET_DOWN, CARET_RIGHT, icons::regular as icon};
use crate::desktop::ui::formatters::{
    Tone, format_db_stamp, format_duration, format_int, format_job_phase,
};
use crate::desktop::ui::state::WorkspaceEvent;
use crate::desktop::ui::theme::{
    Palette, card_frame, card_header, render_empty_state, subtle_divider, subtle_frame, tone_badge,
};

/// Chars of a run error shown collapsed; full text on hover/expand.
const RUN_ERROR_PREVIEW_CHARS: usize = 120;

/// Interactive state for the `Issues` workspace.
#[derive(Debug)]
pub(crate) struct IssuesViewState {
    pub(crate) expanded_classes: HashSet<String>,
    pub(crate) expanded_run_errors: HashSet<i64>,
    /// Share of the width given to the failures pane; Sync History gets the rest.
    pub(crate) split_fraction: f32,
}

impl Default for IssuesViewState {
    fn default() -> Self {
        Self {
            expanded_classes: HashSet::new(),
            expanded_run_errors: HashSet::new(),
            split_fraction: 0.4,
        }
    }
}

/// Render the `Issues` workspace without outer page scrolling.
pub(crate) fn render_issues_workspace(
    ui: &mut Ui,
    state: &mut IssuesViewState,
    overview: Option<&OverviewPayload>,
    app_state: Option<&AppStateDto>,
    failures: Option<&FailuresPayload>,
) -> Option<WorkspaceEvent> {
    let pal = Palette::for_ui(ui);
    let mut out: Option<WorkspaceEvent> = None;

    render_banners(ui, &pal, app_state);
    let pane_h = ui.available_height();
    let gap = 16.0;
    let full = ui.available_rect_before_wrap();
    let available = (full.width() - gap).max(240.0);
    let min_pane = 240.0;
    let max_left = (available - min_pane).max(min_pane);
    let left_w = (available * state.split_fraction).clamp(min_pane, max_left);

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.allocate_ui_with_layout(vec2(left_w, pane_h), Layout::top_down(Align::Min), |ui| {
            if let Some(ev) = render_failures_pane(ui, &pal, state, failures, pane_h) {
                out = Some(ev);
            }
        });

        let (div_rect, div_resp) = ui.allocate_exact_size(vec2(gap, pane_h), Sense::drag());
        if div_resp.dragged()
            && let Some(pos) = div_resp.interact_pointer_pos()
        {
            state.split_fraction =
                ((pos.x - full.left() - gap * 0.5) / available).clamp(0.25, 0.75);
        }
        let mid_x = div_rect.center().x;
        ui.painter().rect_filled(
            Rect::from_min_max(
                Pos2::new(mid_x - 1.0, div_rect.top() + 10.0),
                Pos2::new(mid_x + 1.0, div_rect.bottom() - 10.0),
            ),
            CornerRadius::same(1),
            pal.line_strong,
        );
        if div_resp.hovered() || div_resp.dragged() {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
        }

        ui.allocate_ui_with_layout(
            vec2(available - left_w, pane_h),
            Layout::top_down(Align::Min),
            |ui| {
                render_recent_runs_pane(ui, &pal, state, overview, app_state, pane_h);
            },
        );
    });

    out
}

fn render_failures_pane(
    ui: &mut Ui,
    pal: &Palette,
    state: &mut IssuesViewState,
    failures: Option<&FailuresPayload>,
    pane_h: f32,
) -> Option<WorkspaceEvent> {
    let mut out: Option<WorkspaceEvent> = None;

    card_frame(pal).show(ui, |ui| {
        ui.set_min_height((pane_h - 30.0).max(120.0));
        card_header(
            ui,
            pal,
            "Photos needing attention",
            Some("Expand a group to inspect individual photos."),
        );
        subtle_divider(ui, pal);

        let Some(f) = failures.filter(|f| !f.classes.is_empty()) else {
            let title = if failures.is_some() {
                "No retrying or failed photos"
            } else {
                "Checking for issues…"
            };
            render_empty_state(
                ui,
                pal,
                (pane_h - 220.0).max(0.0) * 0.36,
                icon::CHECK_CIRCLE,
                title,
                None,
                |_| {},
            );
            return;
        };

        let scroll_h = (pane_h - 90.0).max(120.0);
        ScrollArea::vertical()
            .id_salt("pulse_failures_scroll")
            .max_height(scroll_h)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if f.truncated {
                    ui.label(
                        RichText::new(format!(
                            "Showing sample ({} retrying, {} failed total).",
                            format_int(f.retrying_total),
                            format_int(f.dead_total)
                        ))
                        .size(11.5)
                        .color(pal.warn),
                    );
                    ui.add_space(4.0);
                }
                for cls in &f.classes {
                    let expanded = state.expanded_classes.contains(&cls.class);
                    subtle_frame(pal).show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            let arrow = if expanded { CARET_DOWN } else { CARET_RIGHT };
                            if ui
                                .link(
                                    RichText::new(format!("{arrow} {}", cls.class))
                                        .monospace()
                                        .strong()
                                        .size(12.5)
                                        .color(pal.ink),
                                )
                                .clicked()
                            {
                                if expanded {
                                    state.expanded_classes.remove(&cls.class);
                                } else {
                                    state.expanded_classes.insert(cls.class.clone());
                                }
                            }
                            if cls.retrying > 0 {
                                tone_badge(
                                    ui,
                                    pal,
                                    Tone::Warn,
                                    &format!("{} retrying", cls.retrying),
                                );
                            }
                            if cls.dead > 0 {
                                tone_badge(ui, pal, Tone::Danger, &format!("{} failed", cls.dead));
                            }
                        });
                        if expanded {
                            ui.add_space(6.0);
                            for ex in &cls.examples {
                                let label = format!(
                                    "{} ({}x) · {}",
                                    ex.filename.as_deref().unwrap_or(&ex.pid),
                                    ex.attempts,
                                    format_db_stamp(Some(&ex.updated_at))
                                );
                                if ui
                                    .link(
                                        RichText::new(label)
                                            .monospace()
                                            .size(11.5)
                                            .color(pal.accent),
                                    )
                                    .clicked()
                                {
                                    out = Some(WorkspaceEvent::OpenLoupe {
                                        uid: ex.uid.clone(),
                                        pid: ex.pid.clone(),
                                    });
                                }
                                if let Some(ref err_txt) = ex.last_error {
                                    ui.label(
                                        RichText::new(err_txt)
                                            .monospace()
                                            .size(11.0)
                                            .color(pal.ink_2),
                                    );
                                }
                            }
                        }
                    });
                    ui.add_space(6.0);
                }
            });
    });

    out
}

fn render_recent_runs_pane(
    ui: &mut Ui,
    pal: &Palette,
    state: &mut IssuesViewState,
    overview: Option<&OverviewPayload>,
    app_state: Option<&AppStateDto>,
    pane_h: f32,
) {
    let active_sync: Option<&ActiveJobDto> = app_state
        .and_then(|s| s.active_job.as_ref())
        .filter(|j| j.kind == JobKind::Sync);

    card_frame(pal).show(ui, |ui| {
        ui.set_min_height((pane_h - 30.0).max(120.0));
        let runs: &[SyncRunRow] = overview.map_or(&[], |o| o.summary.recent_runs.as_slice());
        ui.horizontal(|ui| {
            card_header(
                ui,
                pal,
                "Sync history",
                Some("Uploads, filters and errors from recent runs."),
            );
            ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                if !runs.is_empty() {
                    tone_badge(ui, pal, Tone::Neutral, &format!("Last {}", runs.len()));
                }
            });
        });
        subtle_divider(ui, pal);

        if runs.is_empty() {
            render_empty_state(
                ui,
                pal,
                (pane_h - 220.0).max(0.0) * 0.36,
                icon::CLOCK,
                "No sync history yet",
                None,
                |_| {},
            );
            return;
        }

        let scroll_h = (pane_h - 90.0).max(120.0);
        ScrollArea::vertical()
            .id_salt("pulse_runs_scroll")
            .max_height(scroll_h)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (idx, run) in runs.iter().enumerate() {
                    render_single_run_row(ui, pal, state, idx, run, active_sync);
                    ui.add_space(6.0);
                }
            });
    });
}

fn render_single_run_row(
    ui: &mut Ui,
    pal: &Palette,
    state: &mut IssuesViewState,
    idx: usize,
    run: &SyncRunRow,
    active_sync: Option<&ActiveJobDto>,
) {
    let is_running = run.status.as_deref().is_none_or(|s| s == "running");
    let live = (is_running && idx == 0).then_some(active_sync).flatten();
    let tone = match run.status.as_deref() {
        Some("completed") => Tone::Ok,
        Some("failed") => Tone::Danger,
        _ if live.is_some() => Tone::Accent,
        _ => Tone::Warn,
    };
    let (accent_fg, _) = pal.tone_colors(tone);
    let up = run.photos_uploaded;
    let rej = live.map_or(run.photos_rejected, |j| {
        run.photos_rejected.max(j.progress.photos_rejected as i64)
    });
    let fail = live.map_or(run.photos_failed, |j| {
        run.photos_failed.max(j.progress.photos_failed as i64)
    });

    let frame_resp = subtle_frame(pal).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("Run #{}", run.run_id))
                    .monospace()
                    .strong()
                    .size(12.5)
                    .color(pal.ink),
            );
            let status_txt = live.map_or_else(
                || run.status.as_deref().unwrap_or("running"),
                |j| {
                    if j.stop_requested {
                        "stopping"
                    } else {
                        format_job_phase(j.progress.phase)
                    }
                },
            );
            tone_badge(ui, pal, tone, status_txt);

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let dur = if run.duration_sec.is_some() {
                    format_duration(run.duration_sec)
                } else if is_running {
                    "Live".to_owned()
                } else {
                    "—".to_owned()
                };
                ui.label(
                    RichText::new(dur)
                        .monospace()
                        .strong()
                        .size(12.0)
                        .color(pal.ink_2),
                );
            });
        });

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            render_run_stat(ui, pal, &format!("+{}", format_int(up)), "uploaded", pal.ok);
            render_run_stat(ui, pal, &format_int(rej), "filtered", pal.ink);
            render_run_stat(
                ui,
                pal,
                &format_int(fail),
                "errors",
                if fail > 0 { pal.danger } else { pal.ink_3 },
            );
            if let Some(ref mode) = run.mode {
                ui.label(RichText::new(mode).monospace().size(11.5).color(pal.ink_3));
            }
            ui.label(
                RichText::new(format_db_stamp(Some(&run.started_at)))
                    .monospace()
                    .size(11.5)
                    .color(pal.ink_3),
            );
        });

        if let Some(ref err_msg) = run.error_message {
            ui.add_space(4.0);
            let open = state.expanded_run_errors.contains(&run.run_id);
            let preview: String = if open {
                format!("{CARET_DOWN} {err_msg}")
            } else {
                let short: String = err_msg.chars().take(RUN_ERROR_PREVIEW_CHARS).collect();
                format!("{CARET_RIGHT} {short}")
            };
            if ui
                .link(
                    RichText::new(preview)
                        .monospace()
                        .size(11.5)
                        .color(pal.danger),
                )
                .on_hover_text(err_msg)
                .clicked()
            {
                if open {
                    state.expanded_run_errors.remove(&run.run_id);
                } else {
                    state.expanded_run_errors.insert(run.run_id);
                }
            }
        }
    });

    let rect = frame_resp.response.rect;
    let strip = Rect::from_min_max(
        Pos2::new(rect.left() + 1.0, rect.top() + 5.0),
        Pos2::new(rect.left() + 3.5, rect.bottom() - 5.0),
    );
    ui.painter()
        .rect_filled(strip, CornerRadius::same(2), accent_fg);
}

/// One counter on the stats line: value + muted caption (e.g. `+19 uploaded`) as a
/// single label so the wrapped row below moves the whole counter to the next line.
fn render_run_stat(ui: &mut Ui, pal: &Palette, value: &str, caption: &str, color: Color32) {
    let mut job = LayoutJob::default();
    job.append(
        value,
        0.0,
        TextFormat {
            font_id: FontId::monospace(12.0),
            color,
            ..Default::default()
        },
    );
    job.append(
        caption,
        4.0,
        TextFormat {
            font_id: FontId::proportional(11.5),
            color: pal.ink_3,
            ..Default::default()
        },
    );
    ui.add(egui::Label::new(job).extend());
}
