//! Workspace 5 (`Settings`): credentials, schedule, and startup preferences.

use crate::desktop::types::{AppStateDto, LiveWatchState, LiveWatchStatusDto, ScheduleDto};
use egui::{
    CornerRadius, DragValue, FontId, Frame, Grid, Margin, RichText, ScrollArea, Stroke, TextEdit,
    Ui,
};
use w2g_core::config_profiles::{
    MAX_INTERVAL_HOURS, MAX_WATCH_INTERVAL_MINUTES, MIN_WATCH_INTERVAL_MINUTES,
};

use crate::desktop::ui::formatters::{Tone, format_stamp};
use crate::desktop::ui::state::ScheduleDraft;
use crate::desktop::ui::theme::{
    CONTROL_H, Palette, SaveRevertAction, card_frame, card_header, elide_to_width, eyebrow_label,
    paint_status_dot, render_save_revert_bar, std_button, subtle_divider, subtle_frame, tone_badge,
};
use crate::desktop::ui::worker::{DataCommand, StudioWorker};

#[derive(Debug, Default)]
pub(crate) struct ScheduleFormState {
    pub(crate) baseline: ScheduleDraft,
    pub(crate) draft: ScheduleDraft,
    pub(crate) hydrated: bool,
    pub(crate) saving: bool,
    pub(crate) error: Option<String>,
    /// Set by `Ctrl+S`; consumed by the schedule save bar.
    pub(crate) save_requested: bool,
}

/// Interactive state for Workspace 5 (`Settings`).
#[derive(Debug, Default)]
pub(crate) struct SettingsViewState {
    pub(crate) schedule: ScheduleFormState,
}

impl SettingsViewState {
    #[must_use]
    pub(crate) fn is_dirty(&self) -> bool {
        self.schedule.hydrated && self.schedule.draft != self.schedule.baseline
    }

    pub(crate) fn revert(&mut self) {
        self.schedule.draft = self.schedule.baseline.clone();
        self.schedule.error = None;
    }

    pub(crate) fn bind_schedule(&mut self, dto: &ScheduleDto, force: bool) {
        let next = ScheduleDraft::from_dto(dto);
        if force || !self.schedule.hydrated || !self.is_dirty() {
            self.schedule.baseline = next.clone();
            self.schedule.draft = next;
            self.schedule.hydrated = true;
            self.schedule.error = None;
        } else {
            self.schedule.baseline = next;
        }
    }
}

/// Render Workspace 5 (`Settings`).
pub(crate) fn render_settings_workspace(
    ui: &mut Ui,
    state: &mut SettingsViewState,
    app_state: Option<&AppStateDto>,
    worker: &StudioWorker,
) {
    let pal = Palette::for_ui(ui);
    ui.spacing_mut().item_spacing.x = 14.0;

    ui.horizontal(|ui| {
        ui.set_min_height(CONTROL_H);
        ui.label(
            RichText::new("Configuration file")
                .strong()
                .size(13.0)
                .color(pal.ink),
        );
        if let Some(cfg_path) = app_state.map(|s| s.config_path.as_str()) {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                Frame::new()
                    .fill(pal.surface_2)
                    .stroke(Stroke::new(1.0, pal.line))
                    .corner_radius(CornerRadius::same(7))
                    .inner_margin(Margin::symmetric(10, 0))
                    .show(ui, |ui| {
                        ui.set_min_height(CONTROL_H - 2.0);
                        ui.set_max_height(CONTROL_H - 2.0);
                        ui.horizontal(|ui| {
                            let font = FontId::monospace(11.0);
                            let path_max = ui.available_width().max(48.0);
                            let short_path =
                                elide_to_width(ui.painter(), cfg_path, &font, path_max);
                            ui.label(
                                RichText::new(short_path)
                                    .monospace()
                                    .size(11.0)
                                    .color(pal.ink_3),
                            )
                            .on_hover_text(cfg_path);
                        });
                    });
            });
        }
    });
    subtle_divider(ui, &pal);

    let stage_h = ui.available_height().max(360.0);
    let card_h = (stage_h - 30.0).max(320.0);
    ui.columns(2, |cols| {
        render_credentials_card(&mut cols[0], &pal, app_state, card_h);
        render_schedule_card(&mut cols[1], &pal, state, app_state, card_h, worker);
    });
}

fn render_credentials_card(
    ui: &mut Ui,
    pal: &Palette,
    app_state: Option<&AppStateDto>,
    min_inner_h: f32,
) {
    card_frame(pal).show(ui, |ui| {
        ui.set_min_height(min_inner_h);
        card_header(
            ui,
            pal,
            "Connections",
            Some("Weibo, Google Photos and local storage"),
        );
        subtle_divider(ui, pal);

        let weibo_ok = app_state.is_some_and(|s| s.auth.weibo_ok);
        let weibo_detail = app_state
            .map(|s| s.auth.weibo_detail.as_str())
            .filter(|d| !d.is_empty())
            .unwrap_or("Visitor mode ready (auto-minted on demand)");
        render_auth_status_box(
            ui,
            pal,
            "Weibo",
            weibo_ok,
            "Ready",
            "Invalid Cookie",
            weibo_detail,
        );

        ui.add_space(8.0);
        let gp_ok = app_state.is_some_and(|s| s.auth.gp_auth_ok);
        let gp_detail = app_state
            .map(|s| s.auth.gp_auth_detail.as_str())
            .filter(|d| !d.is_empty())
            .unwrap_or("Check GP_AUTH_DATA in .env");
        render_auth_status_box(
            ui,
            pal,
            "Google Photos",
            gp_ok,
            "Configured",
            "Missing",
            gp_detail,
        );

        if let Some(s) = app_state {
            ui.add_space(10.0);
            eyebrow_label(ui, pal, "LOCAL DATABASE");
            ui.label(
                RichText::new(&s.db_path)
                    .monospace()
                    .size(11.5)
                    .color(pal.ink_2),
            );
        }
    });
}

fn render_auth_status_box(
    ui: &mut Ui,
    pal: &Palette,
    title: &str,
    ok: bool,
    ok_label: &str,
    err_label: &str,
    detail: &str,
) {
    subtle_frame(pal).show(ui, |ui| {
        ui.horizontal(|ui| {
            paint_status_dot(ui, if ok { pal.ok } else { pal.danger }, 4.0);
            ui.label(RichText::new(title).strong().color(pal.ink));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                tone_badge(
                    ui,
                    pal,
                    if ok { Tone::Ok } else { Tone::Danger },
                    if ok { ok_label } else { err_label },
                );
            });
        });
        ui.add_space(3.0);
        ui.label(RichText::new(detail).size(11.5).color(pal.ink_2));
    });
}

fn render_schedule_card(
    ui: &mut Ui,
    pal: &Palette,
    state: &mut SettingsViewState,
    app_state: Option<&AppStateDto>,
    min_inner_h: f32,
    worker: &StudioWorker,
) {
    card_frame(pal).show(ui, |ui| {
        ui.set_min_height(min_inner_h);
        let dirty = state.is_dirty();
        let save_requested = state.schedule.save_requested;
        state.schedule.save_requested = false;
        card_header(
            ui,
            pal,
            "Schedule & startup",
            Some("Recurring jobs and Windows tray preferences"),
        );
        subtle_divider(ui, pal);

        ScrollArea::vertical()
            .id_salt("settings_schedule_scroll")
            .max_height((ui.available_height() - 56.0).max(140.0))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                render_live_watch_box(
                    ui,
                    pal,
                    app_state.map(|s| &s.live_watch),
                    &mut state.schedule.draft.live_watch_enabled,
                    &mut state.schedule.draft.live_watch_interval_minutes,
                    worker,
                );

                ui.add_space(8.0);
                render_schedule_rule_box(
                    ui,
                    pal,
                    ScheduleRuleBox {
                        grid_id: "sys_sched_sync_grid",
                        title: "Scheduled Sync",
                        hint: "08:30, 21:00",
                        badge_tone: Tone::Accent,
                        next_at: app_state.and_then(|s| s.schedule.next_sync_at.as_deref()),
                        enabled: &mut state.schedule.draft.auto_sync_enabled,
                        times_text: &mut state.schedule.draft.sync_times_text,
                        interval_hours: &mut state.schedule.draft.auto_sync_interval_hours,
                    },
                );

                ui.add_space(8.0);
                render_schedule_rule_box(
                    ui,
                    pal,
                    ScheduleRuleBox {
                        grid_id: "sys_sched_trash_grid",
                        title: "Scheduled Search & Trash",
                        hint: "03:00",
                        badge_tone: Tone::Info,
                        next_at: app_state.and_then(|s| s.schedule.next_trash_at.as_deref()),
                        enabled: &mut state.schedule.draft.auto_trash_enabled,
                        times_text: &mut state.schedule.draft.trash_times_text,
                        interval_hours: &mut state.schedule.draft.auto_trash_interval_hours,
                    },
                );

                ui.add_space(8.0);
                ui.checkbox(
                    &mut state.schedule.draft.run_at_login,
                    "Start in the tray when I sign in to Windows",
                );
                ui.checkbox(
                    &mut state.schedule.draft.close_to_tray,
                    "Keep Studio in the tray when I close the window",
                );

                if let Some(ref err) = state.schedule.error {
                    ui.add_space(4.0);
                    ui.label(RichText::new(err).color(pal.danger).size(11.5));
                }
            });
        subtle_divider(ui, pal);
        ui.horizontal(|ui| {
            let bar_action = render_save_revert_bar(
                ui,
                pal,
                state.schedule.saving,
                "Save Schedule",
                dirty.then_some("Revert"),
            );
            let action = if save_requested && dirty && !state.schedule.saving {
                SaveRevertAction::Save
            } else {
                bar_action
            };
            match action {
                SaveRevertAction::Save => match state.schedule.draft.to_update_req() {
                    Ok(req) => {
                        state.schedule.saving = true;
                        state.schedule.error = None;
                        worker.send(DataCommand::SaveSchedule(req));
                    }
                    Err(msg) => state.schedule.error = Some(msg),
                },
                SaveRevertAction::Revert => state.revert(),
                SaveRevertAction::None => {}
            }
        });
    });
}

fn watch_badge_tone(state: LiveWatchState) -> Tone {
    match state {
        LiveWatchState::Disabled => Tone::Neutral,
        LiveWatchState::Watching | LiveWatchState::Polling => Tone::Info,
        LiveWatchState::Syncing => Tone::Ok,
        LiveWatchState::Backoff
        | LiveWatchState::NeedsCookie
        | LiveWatchState::WaitingForLibrary => Tone::Warn,
        LiveWatchState::AuthExpired => Tone::Danger,
    }
}

fn render_live_watch_box(
    ui: &mut Ui,
    pal: &Palette,
    live_watch: Option<&LiveWatchStatusDto>,
    enabled: &mut bool,
    interval_minutes: &mut u32,
    worker: &StudioWorker,
) {
    subtle_frame(pal).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.checkbox(enabled, "Live Feed Watch");
            if let Some(lw) = live_watch {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    tone_badge(
                        ui,
                        pal,
                        watch_badge_tone(lw.state),
                        lw.state.display_label(),
                    );
                });
            }
        });
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Poll every (min)")
                    .size(11.5)
                    .color(pal.ink_2),
            );
            ui.add(
                DragValue::new(interval_minutes)
                    .range(MIN_WATCH_INTERVAL_MINUTES..=MAX_WATCH_INTERVAL_MINUTES),
            );
            let can_check_now =
                live_watch.is_some_and(|w| w.enabled && w.state != LiveWatchState::Polling);
            if ui
                .add_enabled(can_check_now, std_button("Check Now"))
                .on_hover_text("Poll 最新微博 immediately for newly published photos")
                .clicked()
            {
                worker.send(DataCommand::TriggerWatchCheck);
            }
        });
        if let Some(lw) = live_watch {
            if let Some(ref err) = lw.last_error {
                ui.add_space(2.0);
                ui.label(RichText::new(err).size(11.0).color(pal.warn));
            } else if lw.enabled {
                let last = lw
                    .last_check_at
                    .as_deref()
                    .map_or_else(|| "pending".to_owned(), |ts| format_stamp(Some(ts)));
                let next = lw
                    .next_check_at
                    .as_deref()
                    .map_or_else(|| "—".to_owned(), |ts| format_stamp(Some(ts)));
                ui.add_space(2.0);
                ui.label(
                    RichText::new(format!(
                        "Last {last} · Next {next} · {} new post(s) this session",
                        lw.total_new_posts
                    ))
                    .size(11.0)
                    .color(pal.ink_3),
                );
            }
        }
    });
}

/// Copy, badge tone, and bound draft fields for one schedule rule box.
struct ScheduleRuleBox<'a> {
    grid_id: &'a str,
    title: &'a str,
    hint: &'a str,
    badge_tone: Tone,
    next_at: Option<&'a str>,
    enabled: &'a mut bool,
    times_text: &'a mut String,
    interval_hours: &'a mut u32,
}

fn render_schedule_rule_box(ui: &mut Ui, pal: &Palette, rule: ScheduleRuleBox<'_>) {
    let ScheduleRuleBox {
        grid_id,
        title,
        hint,
        badge_tone,
        next_at,
        enabled,
        times_text,
        interval_hours,
    } = rule;
    subtle_frame(pal).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.checkbox(enabled, title);
            if let Some(next_ts) = next_at {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    tone_badge(
                        ui,
                        pal,
                        badge_tone,
                        &format!("Next {}", format_stamp(Some(next_ts))),
                    );
                });
            }
        });
        Grid::new(grid_id)
            .num_columns(4)
            .spacing([8.0, 6.0])
            .show(ui, |ui| {
                ui.label(RichText::new("Times (HH:MM)").size(11.5).color(pal.ink_2));
                ui.add_sized(
                    [145.0, 26.0],
                    TextEdit::singleline(times_text).hint_text(hint),
                );
                ui.label(RichText::new("Interval (h)").size(11.5).color(pal.ink_2));
                ui.add(DragValue::new(interval_hours).range(0..=MAX_INTERVAL_HOURS));
                ui.end_row();
            });
    });
}
