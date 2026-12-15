//! Workspace 5 (`Settings`): OS keyring credentials, schedule, and startup preferences.

use std::fmt;

use crate::desktop::types::{
    AppStateDto, AuthStatusDto, CredentialSource, CredentialsUpdateReq, LiveWatchState,
    LiveWatchStatusDto, ScheduleDto,
};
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
    paint_status_dot, primary_button, render_save_revert_bar, std_button, subtle_divider,
    subtle_frame, tone_badge,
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

/// Interactive draft state for OS keyring credentials in Workspace 5 (`Settings`).
#[derive(Default)]
pub(crate) struct CredentialsFormState {
    pub(crate) weibo_input: String,
    pub(crate) show_weibo: bool,
    pub(crate) gp_input: String,
    pub(crate) show_gp: bool,
    pub(crate) saving: bool,
    pub(crate) error: Option<String>,
    /// Set by `Ctrl+S`; consumed by the connections card.
    pub(crate) save_requested: bool,
}

impl fmt::Debug for CredentialsFormState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialsFormState")
            .field("has_weibo_draft", &!self.weibo_input.trim().is_empty())
            .field("has_gp_draft", &!self.gp_input.trim().is_empty())
            .field("saving", &self.saving)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl CredentialsFormState {
    #[must_use]
    pub(crate) fn is_dirty(&self) -> bool {
        !self.weibo_input.trim().is_empty() || !self.gp_input.trim().is_empty()
    }

    pub(crate) fn revert(&mut self) {
        self.weibo_input.clear();
        self.show_weibo = false;
        self.gp_input.clear();
        self.show_gp = false;
        self.error = None;
    }
}

/// Interactive state for Workspace 5 (`Settings`).
#[derive(Debug, Default)]
pub(crate) struct SettingsViewState {
    pub(crate) schedule: ScheduleFormState,
    pub(crate) credentials: CredentialsFormState,
}

impl SettingsViewState {
    #[must_use]
    pub(crate) fn schedule_is_dirty(&self) -> bool {
        self.schedule.hydrated && self.schedule.draft != self.schedule.baseline
    }

    #[must_use]
    pub(crate) fn is_dirty(&self) -> bool {
        self.schedule_is_dirty() || self.credentials.is_dirty()
    }

    pub(crate) fn revert(&mut self) {
        self.schedule.draft = self.schedule.baseline.clone();
        self.schedule.error = None;
        self.credentials.revert();
    }

    pub(crate) fn bind_schedule(&mut self, dto: &ScheduleDto, force: bool) {
        let next = ScheduleDraft::from_dto(dto);
        if force || !self.schedule.hydrated || !self.schedule_is_dirty() {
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
        render_credentials_card(&mut cols[0], &pal, state, app_state, card_h, worker);
        render_schedule_card(&mut cols[1], &pal, state, app_state, card_h, worker);
    });
}

enum CredentialBoxAction {
    None,
    Save,
    Clear,
}

struct CredentialEditorBox<'a> {
    id_salt: &'a str,
    title: &'a str,
    status: (&'a str, Tone),
    detail: &'a str,
    source: CredentialSource,
    env_var_name: &'a str,
    keyring_configured: bool,
    hint: &'a str,
    helper_note: &'a str,
    save_label: &'a str,
    clear_hover: &'a str,
    saving: bool,
    input: &'a mut String,
    reveal: &'a mut bool,
}

fn source_badge_tone(source: CredentialSource) -> Tone {
    match source {
        CredentialSource::Keyring => Tone::Info,
        CredentialSource::ProcessEnv => Tone::Warn,
        CredentialSource::Unset => Tone::Neutral,
    }
}

/// Fixed width reserved for the credential Show/Hide toggle button, so the
/// label flip (`Show` = 52.16pt, `Hide` = 46.5pt at the default font) cannot
/// resize the button or shift the row layout.
const CRED_TOGGLE_W: f32 = 54.0;

fn render_credential_editor_box(
    ui: &mut Ui,
    pal: &Palette,
    cfg: &mut CredentialEditorBox<'_>,
) -> CredentialBoxAction {
    let mut action = CredentialBoxAction::None;
    subtle_frame(pal).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            paint_status_dot(ui, pal.tone_colors(cfg.status.1).0, 4.0);
            ui.label(RichText::new(cfg.title).strong().color(pal.ink));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                tone_badge(ui, pal, cfg.status.1, cfg.status.0);
                if cfg.source != CredentialSource::Unset {
                    tone_badge(ui, pal, source_badge_tone(cfg.source), cfg.source.label());
                }
            });
        });
        ui.add_space(3.0);
        ui.label(RichText::new(cfg.detail).size(11.5).color(pal.ink_2));
        if cfg.source == CredentialSource::ProcessEnv {
            ui.add_space(2.0);
            ui.label(
                RichText::new(format!(
                    "{} environment variable overrides the OS keyring in this session.",
                    cfg.env_var_name
                ))
                .size(11.0)
                .color(pal.warn),
            );
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            // Use the real item spacing (workspace sets it to 14) instead of a
            // hardcoded 8.0, otherwise the row overflows the frame by the
            // difference and the next box inherits a wider available width.
            let spacing_w = ui.spacing().item_spacing.x;
            let input_w = (ui.available_width() - CRED_TOGGLE_W - spacing_w).max(120.0);
            let edit = TextEdit::singleline(cfg.input)
                .id_salt(cfg.id_salt)
                .password(!*cfg.reveal)
                .hint_text(cfg.hint)
                .desired_width(input_w);
            ui.add_enabled(!cfg.saving, edit);
            let toggle_label = if *cfg.reveal { "Hide" } else { "Show" };
            if ui
                .add_enabled_ui(!cfg.saving, |ui| {
                    ui.add_sized([CRED_TOGGLE_W, CONTROL_H], std_button(toggle_label))
                })
                .inner
                .clicked()
            {
                *cfg.reveal = !*cfg.reveal;
            }
        });
        ui.add_space(3.0);
        ui.label(RichText::new(cfg.helper_note).size(10.5).color(pal.ink_3));
        ui.add_space(5.0);
        ui.horizontal(|ui| {
            let can_save = !cfg.saving && !cfg.input.trim().is_empty();
            if ui
                .add_enabled(can_save, primary_button(pal, cfg.save_label))
                .clicked()
            {
                action = CredentialBoxAction::Save;
            }
            let can_clear = !cfg.saving && cfg.keyring_configured;
            if ui
                .add_enabled(can_clear, std_button("Clear"))
                .on_hover_text(cfg.clear_hover)
                .clicked()
            {
                action = CredentialBoxAction::Clear;
            }
        });
    });
    action
}

fn dispatch_credential_update(
    creds: &mut CredentialsFormState,
    req: CredentialsUpdateReq,
    worker: &StudioWorker,
) {
    creds.saving = true;
    creds.error = None;
    worker.send(DataCommand::SaveCredentials(req));
}

fn render_weibo_credential_box(
    ui: &mut Ui,
    pal: &Palette,
    creds: &mut CredentialsFormState,
    auth: Option<&AuthStatusDto>,
) -> Option<CredentialsUpdateReq> {
    let status = auth.map_or(("Checking", Tone::Neutral), |s| {
        let tone = if !s.weibo_ok {
            Tone::Danger
        } else if s.weibo_personal {
            Tone::Info
        } else {
            Tone::Ok
        };
        (s.weibo_label(), tone)
    });
    let saving = creds.saving;
    match render_credential_editor_box(
        ui,
        pal,
        &mut CredentialEditorBox {
            id_salt: "settings_weibo_cookie_input",
            title: "Weibo",
            status,
            detail: auth.map_or("Checking local settings", |s| &s.weibo_detail),
            source: auth.map_or(CredentialSource::Unset, |s| s.weibo_source),
            env_var_name: "WEIBO_COOKIE",
            keyring_configured: auth.is_some_and(|s| s.weibo_keyring_configured),
            hint: "Paste Cookie header or bare SUB token",
            helper_note: "Required for Live Feed Watch and weibo-follow. The keyring saves persistent updates from Weibo automatically.",
            save_label: if saving { "Saving..." } else { "Save Cookie" },
            clear_hover: "Remove WEIBO_COOKIE from OS keyring and return to Visitor mode",
            saving,
            input: &mut creds.weibo_input,
            reveal: &mut creds.show_weibo,
        },
    ) {
        CredentialBoxAction::Save => Some(CredentialsUpdateReq {
            gp_auth_data: None,
            weibo_cookie: Some(creds.weibo_input.clone()),
        }),
        CredentialBoxAction::Clear => Some(CredentialsUpdateReq {
            gp_auth_data: None,
            weibo_cookie: Some(String::new()),
        }),
        CredentialBoxAction::None => None,
    }
}

fn render_gp_credential_box(
    ui: &mut Ui,
    pal: &Palette,
    creds: &mut CredentialsFormState,
    app_state: Option<&AppStateDto>,
) -> Option<CredentialsUpdateReq> {
    let gp_ok = app_state.is_some_and(|s| s.auth.gp_auth_ok);
    let gp_source = app_state.map_or(CredentialSource::Unset, |s| s.auth.gp_auth_source);
    let gp_keyring_configured = app_state.is_some_and(|s| s.auth.gp_auth_keyring_configured);
    let gp_detail = app_state
        .map(|s| s.auth.gp_auth_detail.as_str())
        .filter(|d| !d.is_empty())
        .unwrap_or("GP_AUTH_DATA not configured in OS keyring or environment");
    let saving = creds.saving;
    match render_credential_editor_box(
        ui,
        pal,
        &mut CredentialEditorBox {
            id_salt: "settings_gp_auth_input",
            title: "Google Photos",
            status: if gp_ok {
                ("Configured", Tone::Ok)
            } else {
                ("Missing", Tone::Danger)
            },
            detail: gp_detail,
            source: gp_source,
            env_var_name: "GP_AUTH_DATA",
            keyring_configured: gp_keyring_configured,
            hint: "Paste GP_AUTH_DATA query string (androidId=...&Token=...)",
            helper_note: "Required for live uploads and maintenance. Retains only the 11 required auth fields.",
            save_label: if saving { "Saving..." } else { "Save Token" },
            clear_hover: "Remove GP_AUTH_DATA from OS keyring",
            saving,
            input: &mut creds.gp_input,
            reveal: &mut creds.show_gp,
        },
    ) {
        CredentialBoxAction::Save => Some(CredentialsUpdateReq {
            gp_auth_data: Some(creds.gp_input.clone()),
            weibo_cookie: None,
        }),
        CredentialBoxAction::Clear => Some(CredentialsUpdateReq {
            gp_auth_data: Some(String::new()),
            weibo_cookie: None,
        }),
        CredentialBoxAction::None => None,
    }
}

fn render_credentials_card(
    ui: &mut Ui,
    pal: &Palette,
    state: &mut SettingsViewState,
    app_state: Option<&AppStateDto>,
    min_inner_h: f32,
    worker: &StudioWorker,
) {
    card_frame(pal).show(ui, |ui| {
        ui.set_min_height(min_inner_h);
        let save_requested = state.credentials.save_requested;
        state.credentials.save_requested = false;

        let backend = app_state
            .map(|s| s.auth.keyring_backend.as_str())
            .filter(|b| !b.is_empty())
            .unwrap_or("OS keyring");
        let subtitle = format!("Stored in {backend} · local storage");
        card_header(ui, pal, "Connections", Some(&subtitle));
        subtle_divider(ui, pal);

        let mut pending_req: Option<CredentialsUpdateReq> = None;

        ScrollArea::vertical()
            .id_salt("settings_connections_scroll")
            .max_height((ui.available_height() - 8.0).max(160.0))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if let Some(req) = render_weibo_credential_box(
                    ui,
                    pal,
                    &mut state.credentials,
                    app_state.map(|s| &s.auth),
                ) {
                    pending_req = Some(req);
                }

                ui.add_space(8.0);
                if let Some(req) =
                    render_gp_credential_box(ui, pal, &mut state.credentials, app_state)
                    && pending_req.is_none()
                {
                    pending_req = Some(req);
                }

                if let Some(ref err) = state.credentials.error {
                    ui.add_space(6.0);
                    ui.label(RichText::new(err).color(pal.danger).size(11.5));
                }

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

        if pending_req.is_none()
            && save_requested
            && !state.credentials.saving
            && state.credentials.is_dirty()
        {
            pending_req = Some(CredentialsUpdateReq {
                gp_auth_data: (!state.credentials.gp_input.trim().is_empty())
                    .then(|| state.credentials.gp_input.clone()),
                weibo_cookie: (!state.credentials.weibo_input.trim().is_empty())
                    .then(|| state.credentials.weibo_input.clone()),
            });
        }
        if let Some(req) = pending_req {
            dispatch_credential_update(&mut state.credentials, req, worker);
        }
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
        let dirty = state.schedule_is_dirty();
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
                SaveRevertAction::Revert => {
                    state.schedule.draft = state.schedule.baseline.clone();
                    state.schedule.error = None;
                }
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

#[cfg(test)]
mod tests {
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    use super::*;

    #[test]
    fn connections_reserves_ready_for_visitor_mode() {
        let auth = AuthStatusDto {
            weibo_ok: true,
            weibo_personal: true,
            weibo_source: CredentialSource::Keyring,
            ..Default::default()
        };
        let mut harness = Harness::builder()
            .with_context_setup(crate::desktop::ui::fonts::install_windows_fonts)
            .build_ui_state(
                |ui, auth| {
                    let pal = Palette::for_ui(ui);
                    render_weibo_credential_box(
                        ui,
                        &pal,
                        &mut CredentialsFormState::default(),
                        Some(auth),
                    );
                },
                auth,
            );
        harness.run();
        assert!(harness.query_by_label("Unverified").is_some());
        assert!(harness.query_by_label("Ready").is_none());
        harness.state_mut().weibo_personal = false;
        harness.run();
        assert!(harness.query_by_label("Ready").is_some());
    }

    #[test]
    fn credential_toggle_button_keeps_fixed_width_in_both_reveal_states() {
        struct ToggleState {
            creds: CredentialsFormState,
        }
        let mut harness = Harness::builder()
            .with_size(egui::vec2(560.0, 700.0))
            .with_context_setup(crate::desktop::ui::fonts::install_windows_fonts)
            .build_ui_state(
                |ui, state| {
                    let pal = Palette::for_ui(ui);
                    card_frame(&pal).show(ui, |ui| {
                        ScrollArea::vertical()
                            .id_salt("settings_connections_scroll")
                            .max_height((ui.available_height() - 8.0).max(160.0))
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                render_weibo_credential_box(ui, &pal, &mut state.creds, None);
                                ui.add_space(8.0);
                                render_gp_credential_box(ui, &pal, &mut state.creds, None);
                            });
                    });
                },
                ToggleState {
                    creds: CredentialsFormState::default(),
                },
            );
        harness.run();
        harness.run();
        let widths_by_label = |harness: &Harness<'_, ToggleState>, label: &str| {
            let mut rects: Vec<(f32, f32)> = harness
                .query_all_by_label(label)
                .map(|node| {
                    let rect = node.rect();
                    (rect.min.y, rect.width())
                })
                .collect();
            rects.sort_by(|a, b| a.0.total_cmp(&b.0));
            rects
                .into_iter()
                .map(|(_, width)| width)
                .collect::<Vec<_>>()
        };
        let widths_by_role = |harness: &Harness<'_, ToggleState>, role: egui::accesskit::Role| {
            let mut rects: Vec<(f32, f32)> = harness
                .query_all_by_role(role)
                .map(|node| {
                    let rect = node.rect();
                    (rect.min.y, rect.width())
                })
                .collect();
            rects.sort_by(|a, b| a.0.total_cmp(&b.0));
            rects
                .into_iter()
                .map(|(_, width)| width)
                .collect::<Vec<_>>()
        };
        let assert_toggle_widths = |widths: &[f32]| {
            assert_eq!(widths.len(), 2, "expected both credential toggle buttons");
            for width in widths {
                assert!(
                    (width - CRED_TOGGLE_W).abs() < 0.01,
                    "toggle button width {width} != reserved {CRED_TOGGLE_W}"
                );
            }
        };
        assert_toggle_widths(&widths_by_label(&harness, "Show"));
        let show_inputs = widths_by_role(&harness, egui::accesskit::Role::PasswordInput);
        assert_eq!(show_inputs.len(), 2, "expected both credential inputs");
        assert!(
            (show_inputs[0] - show_inputs[1]).abs() < 0.01,
            "credential inputs differ between boxes: {show_inputs:?}"
        );

        harness.state_mut().creds.show_weibo = true;
        harness.state_mut().creds.show_gp = true;
        harness.run();

        assert_toggle_widths(&widths_by_label(&harness, "Hide"));
        let hide_inputs = widths_by_role(&harness, egui::accesskit::Role::TextInput);
        assert_eq!(hide_inputs.len(), 2, "expected both credential inputs");
        assert!(
            (hide_inputs[0] - hide_inputs[1]).abs() < 0.01,
            "credential inputs differ between boxes: {hide_inputs:?}"
        );
        assert!(
            (hide_inputs[0] - show_inputs[0]).abs() < 0.01,
            "input width changed on toggle: {show_inputs:?} -> {hide_inputs:?}"
        );
    }

    struct CredBoxState {
        w_input: String,
        w_reveal: bool,
        g_input: String,
        g_reveal: bool,
    }

    impl CredBoxState {
        fn weibo_box(&mut self) -> CredentialEditorBox<'_> {
            CredentialEditorBox {
                id_salt: "cred_diag_weibo",
                title: "Weibo",
                status: ("Unverified", Tone::Info),
                detail: "Personal session (SUB, SUBP, XSRF-TOKEN, WBPSESS). Local checks only. Expiry has been reported after about 7 days. If prompted to log in, copy a fresh cookie from your browser.",
                source: CredentialSource::Keyring,
                env_var_name: "WEIBO_COOKIE",
                keyring_configured: true,
                hint: "Paste Cookie header or bare SUB token",
                helper_note: "Required for Live Feed Watch and weibo-follow. The keyring saves persistent updates from Weibo automatically.",
                save_label: "Save Cookie",
                clear_hover: "clear",
                saving: false,
                input: &mut self.w_input,
                reveal: &mut self.w_reveal,
            }
        }

        fn gp_box(&mut self) -> CredentialEditorBox<'_> {
            CredentialEditorBox {
                id_salt: "cred_diag_gp",
                title: "Google Photos",
                status: ("Configured", Tone::Ok),
                detail: "Token configured (synthetic@example.com)",
                source: CredentialSource::Keyring,
                env_var_name: "GP_AUTH_DATA",
                keyring_configured: true,
                hint: "Paste GP_AUTH_DATA query string (androidId=...&Token=...)",
                helper_note: "Required for live uploads and maintenance. Retains only the 11 required auth fields.",
                save_label: "Save Token",
                clear_hover: "clear",
                saving: false,
                input: &mut self.g_input,
                reveal: &mut self.g_reveal,
            }
        }
    }

    #[test]
    fn credential_inputs_align_at_workspace_spacing() {
        let mut harness = Harness::builder()
            .with_size(egui::vec2(560.0, 700.0))
            .with_context_setup(crate::desktop::ui::fonts::install_windows_fonts)
            .build_ui_state(
                |ui, state| {
                    ui.spacing_mut().item_spacing.x = 14.0;
                    let pal = Palette::for_ui(ui);
                    card_frame(&pal).show(ui, |ui| {
                        ScrollArea::vertical()
                            .id_salt("settings_connections_scroll")
                            .max_height((ui.available_height() - 8.0).max(160.0))
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                render_credential_editor_box(ui, &pal, &mut state.weibo_box());
                                ui.add_space(8.0);
                                render_credential_editor_box(ui, &pal, &mut state.gp_box());
                            });
                    });
                },
                CredBoxState {
                    w_input: String::new(),
                    w_reveal: false,
                    g_input: String::new(),
                    g_reveal: false,
                },
            );
        harness.run();
        harness.run();
        harness.run();
        let rects_label = |harness: &Harness<'_, CredBoxState>, label: &str| {
            let mut v: Vec<(f32, f32, f32, f32)> = harness
                .query_all_by_label(label)
                .map(|n| {
                    let r = n.rect();
                    (r.min.y, r.min.x, r.max.x, r.width())
                })
                .collect();
            v.sort_by(|a, b| a.0.total_cmp(&b.0));
            v
        };
        let rects_role = |harness: &Harness<'_, CredBoxState>, role: egui::accesskit::Role| {
            let mut v: Vec<(f32, f32, f32, f32)> = harness
                .query_all_by_role(role)
                .map(|n| {
                    let r = n.rect();
                    (r.min.y, r.min.x, r.max.x, r.width())
                })
                .collect();
            v.sort_by(|a, b| a.0.total_cmp(&b.0));
            v
        };
        // Tuples are (min_y, min_x, max_x, width), sorted top-to-bottom:
        // index 0 is the Weibo box, index 1 the Google Photos box.
        let inputs = rects_role(&harness, egui::accesskit::Role::PasswordInput);
        assert_eq!(inputs.len(), 2, "expected both credential inputs");
        assert!(
            (inputs[0].3 - inputs[1].3).abs() < 0.5,
            "credential input widths differ: {inputs:?}"
        );
        let buttons = rects_label(&harness, "Show");
        assert_eq!(buttons.len(), 2, "expected both toggle buttons");
        assert!(
            (buttons[0].3 - buttons[1].3).abs() < 0.5 && (buttons[0].1 - buttons[1].1).abs() < 0.5,
            "toggle buttons differ in width or position: {buttons:?}"
        );
    }
}
