//! Workspace 5 (`Settings`): OS keyring credentials, schedule, and startup preferences.

use std::fmt;

use crate::desktop::types::{
    AppStateDto, AuthStatusDto, ConnectionStatus, CredentialSource, CredentialsUpdateReq,
    LiveWatchState, LiveWatchStatusDto, ScheduleDto, ScheduledCleanup,
};
use egui::{
    CornerRadius, DragValue, Frame, Grid, Margin, RichText, ScrollArea, Stroke, TextEdit, Ui,
};
use w2g_core::config_profiles::{
    MAX_INTERVAL_HOURS, MAX_WATCH_INTERVAL_MINUTES, MIN_WATCH_INTERVAL_MINUTES,
};

use crate::desktop::ui::fonts;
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

const SETTINGS_SPACING_X: f32 = 14.0;

/// Render Workspace 5 (`Settings`).
pub(crate) fn render_settings_workspace(
    ui: &mut Ui,
    state: &mut SettingsViewState,
    app_state: Option<&AppStateDto>,
    worker: &StudioWorker,
) {
    let pal = Palette::for_ui(ui);
    ui.spacing_mut().item_spacing.x = SETTINGS_SPACING_X;

    ui.horizontal(|ui| {
        ui.set_min_height(CONTROL_H);
        ui.label(RichText::new("Configuration file").strong().color(pal.ink));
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
                            let font = fonts::MONO;
                            let path_max = ui.available_width().max(48.0);
                            let short_path =
                                elide_to_width(ui.painter(), cfg_path, &font, path_max);
                            ui.label(RichText::new(short_path).monospace().color(pal.ink_3))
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
    status: ConnectionStatus,
    detail: &'a str,
    source: CredentialSource,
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
        CredentialSource::CredentialFile | CredentialSource::Explicit | CredentialSource::Unset => {
            Tone::Neutral
        }
    }
}

// Leave room for the wider "Show" label and Studio's button padding.
const CRED_TOGGLE_W: f32 = 64.0;

fn render_credential_editor_box(
    ui: &mut Ui,
    pal: &Palette,
    cfg: &mut CredentialEditorBox<'_>,
) -> CredentialBoxAction {
    let mut action = CredentialBoxAction::None;
    subtle_frame(pal).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            paint_status_dot(ui, pal.tone_colors(cfg.status.tone()).0, 4.0);
            ui.label(RichText::new(cfg.title).strong().color(pal.ink));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                tone_badge(ui, pal, cfg.status.tone(), cfg.status.label());
                if cfg.source != CredentialSource::Unset {
                    tone_badge(ui, pal, source_badge_tone(cfg.source), cfg.source.label());
                }
            });
        });
        ui.add_space(3.0);
        ui.label(RichText::new(cfg.detail).small().color(pal.ink_2));

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let input_w =
                (ui.available_width() - CRED_TOGGLE_W - ui.spacing().item_spacing.x).max(120.0);
            let edit = TextEdit::singleline(cfg.input)
                .id_salt(cfg.id_salt)
                .password(!*cfg.reveal)
                .hint_text(cfg.hint)
                .desired_width(input_w);
            ui.add_enabled(!cfg.saving, edit);
            let toggle = std_button(if *cfg.reveal { "Hide" } else { "Show" })
                .min_size(egui::vec2(CRED_TOGGLE_W, CONTROL_H));
            if ui.add_enabled(!cfg.saving, toggle).clicked() {
                *cfg.reveal = !*cfg.reveal;
            }
        });
        ui.add_space(3.0);
        ui.label(RichText::new(cfg.helper_note).small().color(pal.ink_3));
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
    let saving = creds.saving;
    match render_credential_editor_box(
        ui,
        pal,
        &mut CredentialEditorBox {
            id_salt: "settings_weibo_cookie_input",
            title: "Weibo",
            status: auth.map_or(ConnectionStatus::Checking, |s| s.weibo_status),
            detail: auth.map_or("Checking local settings", |s| &s.weibo_detail),
            source: auth.map_or(CredentialSource::Unset, |s| s.weibo_source),
            keyring_configured: auth.is_some_and(|s| s.weibo_keyring_configured),
            hint: "Paste Cookie header or bare SUB token",
            helper_note: "Required for Live Feed Watch and weibo-follow. The keyring saves persistent updates from Weibo automatically.",
            save_label: if saving { "Saving..." } else { "Save Cookie" },
            clear_hover: "Remove WEIBO_COOKIE from the OS keyring.",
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
    auth: Option<&AuthStatusDto>,
) -> Option<CredentialsUpdateReq> {
    let saving = creds.saving;
    match render_credential_editor_box(
        ui,
        pal,
        &mut CredentialEditorBox {
            id_salt: "settings_gp_auth_input",
            title: "Google Photos",
            status: auth.map_or(ConnectionStatus::Checking, |s| s.gp_auth_status),
            detail: auth.map_or("Checking local settings", |s| &s.gp_auth_detail),
            source: auth.map_or(CredentialSource::Unset, |s| s.gp_auth_source),
            keyring_configured: auth.is_some_and(|s| s.gp_auth_keyring_configured),
            hint: "Paste GP_AUTH_DATA query string (androidId=...&Token=...)",
            helper_note: "Required for live uploads and maintenance. Retains only the 11 required auth fields.",
            save_label: if saving { "Saving..." } else { "Save Token" },
            clear_hover: "Remove GP_AUTH_DATA from the OS keyring.",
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
        let subtitle = format!("{backend} · Local checks");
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
                if let Some(req) = render_gp_credential_box(
                    ui,
                    pal,
                    &mut state.credentials,
                    app_state.map(|s| &s.auth),
                ) && pending_req.is_none()
                {
                    pending_req = Some(req);
                }

                if let Some(ref err) = state.credentials.error {
                    ui.add_space(6.0);
                    ui.label(RichText::new(err).color(pal.danger).small());
                }

                if let Some(s) = app_state {
                    ui.add_space(10.0);
                    eyebrow_label(ui, pal, "LOCAL DATABASE");
                    ui.label(RichText::new(&s.db_path).monospace().color(pal.ink_2));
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
                        title: "Scheduled Cleanup",
                        hint: "03:00",
                        badge_tone: Tone::Info,
                        next_at: app_state.and_then(|s| s.schedule.next_trash_at.as_deref()),
                        enabled: &mut state.schedule.draft.auto_trash_enabled,
                        times_text: &mut state.schedule.draft.trash_times_text,
                        interval_hours: &mut state.schedule.draft.auto_trash_interval_hours,
                    },
                );
                render_cleanup_scope(ui, pal, app_state);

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
                    ui.label(RichText::new(err).color(pal.danger).small());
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

fn cleanup_mode_label(mode: ScheduledCleanup) -> &'static str {
    match mode {
        ScheduledCleanup::SearchAndTrash => "Search & Trash",
        ScheduledCleanup::ArchiveToTrash => "Archive to Trash",
        ScheduledCleanup::Both => "Search & Trash + Archive to Trash",
    }
}

fn render_cleanup_scope(ui: &mut Ui, pal: &Palette, app: Option<&AppStateDto>) {
    let Some(app) = app else {
        ui.label(
            RichText::new("Checking saved cleanup scope…")
                .small()
                .color(pal.ink_3),
        );
        return;
    };
    let Some(scope) = app.schedule.cleanup_scope else {
        let message = if app.config_error.is_some() {
            "Cleanup blocked: fix the errors in config.toml."
        } else {
            "The saved cleanup scope is not available."
        };
        ui.label(RichText::new(message).small().color(pal.warn));
        return;
    };
    let mode = cleanup_mode_label(scope.configured_mode);
    ui.label(
        RichText::new(format!("Saved mode: {mode} (config.toml)"))
            .small()
            .color(pal.ink_2),
    );

    if !app.schedule.auto_trash_enabled {
        ui.label(
            RichText::new("Saved schedule: Off")
                .small()
                .color(pal.ink_3),
        );
    } else if !app.db_exists {
        ui.label(
            RichText::new("Cleanup blocked: no local library database.")
                .small()
                .color(pal.warn),
        );
    } else if let Some(allowed) = scope.allowed_mode {
        if allowed != scope.configured_mode {
            let label = cleanup_mode_label(allowed);
            ui.label(
                RichText::new(format!(
                    "Effective scope: {label} only. No Search & Trash source has an allowed album scope."
                ))
                .small()
                .color(pal.warn),
            );
        } else if allowed.includes_search() {
            ui.label(
                RichText::new("Search & Trash uses the sources and album scopes in config.toml.")
                    .small()
                    .color(pal.ink_3),
            );
        }
    } else {
        ui.label(RichText::new("Cleanup blocked: configure a keyword or collection with an allowed album scope in config.toml.").small().color(pal.warn));
    }

    if scope.configured_mode.includes_archive() {
        ui.label(RichText::new("Archive to Trash covers all tracked uploads in Archive, including ones you archived manually. Search album exclusions do not limit it.").small().color(pal.warn));
    }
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
            ui.label(RichText::new("Poll every (min)").small().color(pal.ink_2));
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
                ui.label(RichText::new(err).small().color(pal.warn));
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
                    .small()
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
                ui.label(RichText::new("Times (HH:MM)").small().color(pal.ink_2));
                ui.add_sized(
                    [145.0, 26.0],
                    TextEdit::singleline(times_text).hint_text(hint),
                );
                ui.label(RichText::new("Interval (h)").small().color(pal.ink_2));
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
    fn connections_distinguish_configuration_visitor_and_loading() {
        let auth = AuthStatusDto {
            weibo_status: ConnectionStatus::Configured,
            weibo_ok: true,
            weibo_personal: true,
            weibo_source: CredentialSource::Keyring,
            ..Default::default()
        };
        let mut harness = Harness::builder()
            .with_size(egui::vec2(430.0, 800.0))
            .with_context_setup(|ctx| {
                fonts::install_windows_fonts(ctx);
                crate::desktop::ui::theme::configure_studio_style(ctx);
            })
            .build_ui_state(
                |ui, auth| {
                    let pal = Palette::for_ui(ui);
                    ui.spacing_mut().item_spacing.x = 14.0;
                    render_weibo_credential_box(
                        ui,
                        &pal,
                        &mut CredentialsFormState::default(),
                        Some(auth),
                    );
                    render_gp_credential_box(ui, &pal, &mut CredentialsFormState::default(), None);
                },
                auth,
            );
        harness.run();
        assert!(harness.query_by_label("Configured").is_some());
        assert!(harness.query_by_label("Checking").is_some());
        assert!(harness.query_by_label("Missing").is_none());
        harness.state_mut().weibo_status = ConnectionStatus::Visitor;
        harness.run();
        assert!(harness.query_by_label("Visitor").is_some());
    }

    #[test]
    fn credential_rows_stay_aligned_when_toggled_independently() {
        use crate::desktop::ui::{fonts, tests::test_studio_app, theme};
        use egui::accesskit::Role;

        let (_tmp, mut app, runtime) = test_studio_app();
        let snapshot = AppStateDto {
            auth: AuthStatusDto {
                weibo_ok: true,
                weibo_personal: true,
                weibo_source: CredentialSource::Keyring,
                weibo_detail: "A long local status that wraps across several lines. ".repeat(3),
                gp_auth_ok: true,
                gp_auth_source: CredentialSource::Keyring,
                gp_auth_detail: "Token configured".into(),
                ..Default::default()
            },
            active_job: None,
            maintenance_job: None,
            last_outcome: None,
            external_lock_holder: None,
            db_exists: true,
            db_path: "state.sqlite3".into(),
            config_path: "config.toml".into(),
            config_error: None,
            schedule: ScheduleDto::default(),
            live_watch: LiveWatchStatusDto::default(),
            album_count: 0,
            rev: 0,
            db_version: String::new(),
        };
        for (width, scale) in [(430.0, 1.0), (674.0, 1.25), (430.0, 1.5)] {
            let mut state = SettingsViewState::default();
            state.credentials.gp_input = "synthetic draft ".repeat(12);
            let mut harness = Harness::builder()
                .with_size(egui::vec2(width, 860.0))
                .with_pixels_per_point(scale)
                .with_context_setup(|ctx| {
                    fonts::install_windows_fonts(ctx);
                    theme::configure_studio_style(ctx);
                })
                .build_ui_state(
                    |ui, state| {
                        ui.spacing_mut().item_spacing.x = SETTINGS_SPACING_X;
                        let pal = Palette::for_ui(ui);
                        render_credentials_card(
                            ui,
                            &pal,
                            state,
                            Some(&snapshot),
                            600.0,
                            &app.worker,
                        );
                    },
                    state,
                );
            let inputs: Vec<_> = harness
                .get_all_by_role(Role::PasswordInput)
                .map(|n| n.rect())
                .collect();
            let toggles: Vec<_> = harness.get_all_by_label("Show").map(|n| n.rect()).collect();
            assert_eq!(inputs.len(), 2);
            assert_eq!(toggles.len(), 2);
            assert_eq!(inputs[0].x_range(), inputs[1].x_range());
            assert_eq!(toggles[0].x_range(), toggles[1].x_range());
            assert!((toggles[0].width() - CRED_TOGGLE_W).abs() < 0.01);
            assert!((toggles[0].left() - inputs[0].right() - SETTINGS_SPACING_X).abs() < 0.01);
            // The outer margins can round to different pixels at fractional display scales.
            let right_margin = width - toggles[0].right();
            assert!((right_margin - inputs[0].left()).abs() <= 1.0);

            for (label, shown) in [
                ("Show", [true, false]),
                ("Show", [true, true]),
                ("Hide", [false, true]),
                ("Hide", [false, false]),
            ] {
                harness.get_all_by_label(label).next().unwrap().click();
                harness.run();
                let creds = &harness.state().credentials;
                assert_eq!([creds.show_weibo, creds.show_gp], shown);
                for (i, revealed) in shown.into_iter().enumerate() {
                    let (label, role) = if revealed {
                        ("Hide", Role::TextInput)
                    } else {
                        ("Show", Role::PasswordInput)
                    };
                    assert!(
                        harness
                            .query_all_by_label(label)
                            .any(|n| n.rect() == toggles[i])
                    );
                    assert!(
                        harness
                            .query_all_by_role(role)
                            .any(|n| n.rect() == inputs[i])
                    );
                }
            }
        }
        app.shutdown();
        runtime.shutdown_blocking();
    }
}
