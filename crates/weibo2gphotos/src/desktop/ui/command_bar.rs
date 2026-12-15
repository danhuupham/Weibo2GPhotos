//! Studio navigation, workspace actions, job controls, and notifications.

use std::time::{Duration, Instant};

use crate::desktop::types::{ActiveJobDto, AppStateDto, JobKind, SyncStartReq, SyncStopReq};
use egui::{
    Align, Align2, Area, Context, CornerRadius, FontId, Frame, Id, Label, Layout, Margin, Order,
    Panel, Rect, RichText, Sense, Stroke, StrokeKind, Ui, vec2,
};

use super::fonts::{STOP, X, icons::regular as icon};
use super::quick_launcher::QuickLauncherState;
use super::sidebar::render_sidebar;
use crate::desktop::ui::formatters::{Tone, format_job_kind, format_job_phase};
use crate::desktop::ui::state::{
    ConfirmAction, ConfirmDialog, PendingNavAction, ThemeChoice, WorkspaceTab,
};
use crate::desktop::ui::theme::{
    Palette, danger_button, display_font, focus_ring, paint_status_dot, shutter_button, std_button,
    tone_badge, top_bar_frame, warn_button,
};
use crate::desktop::ui::worker::{DataCommand, StudioWorker};

const TOAST_TTL: Duration = Duration::from_secs(5);
const MAX_TOASTS: usize = 4;

/// Mutable state for floating, auto-dismissing toast messages.
#[derive(Debug, Default)]
pub(crate) struct CommandBarState {
    pub(crate) banners: Vec<ToastMessage>,
}

#[derive(Debug)]
pub(crate) struct ToastMessage {
    pub(crate) tone: Tone,
    pub(crate) message: String,
    expires_at: Option<Instant>,
}

impl CommandBarState {
    pub(crate) fn push_banner(&mut self, tone: Tone, message: String) {
        self.banners.push(ToastMessage {
            tone,
            message,
            expires_at: (tone != Tone::Danger).then(|| Instant::now() + TOAST_TTL),
        });
        if self.banners.len() > MAX_TOASTS {
            self.banners.remove(0);
        }
    }

    fn prune_expired(&mut self, now: Instant) -> Option<Duration> {
        self.banners
            .retain(|toast| toast.expires_at.is_none_or(|exp| exp > now));
        self.banners
            .iter()
            .filter_map(|t| t.expires_at)
            .min()
            .map(|next| next.saturating_duration_since(now))
    }
}

/// Render active toasts as a floating stack at the top-right, auto-dismissing non-errors after [`TOAST_TTL`].
pub(crate) fn render_toasts(ctx: &Context, state: &mut CommandBarState) {
    if let Some(wait) = state.prune_expired(Instant::now()) {
        ctx.request_repaint_after(wait);
    }
    if state.banners.is_empty() {
        return;
    }

    let toast_w = (ctx.content_rect().width() - 32.0).clamp(240.0, 400.0);
    Area::new(Id::unique("studio_toasts"))
        .anchor(Align2::RIGHT_TOP, vec2(-20.0, 70.0))
        .order(Order::Foreground)
        .movable(false)
        .show(ctx, |ui| {
            let pal = Palette::for_ui(ui);
            ui.set_max_width(toast_w);
            let mut dismissed = None;
            for (idx, toast) in state.banners.iter().enumerate() {
                let (fg, bg) = pal.tone_colors(toast.tone);
                Frame::new()
                    .fill(bg)
                    .stroke(Stroke::new(1.0, fg.gamma_multiply(0.55)))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(12, 6))
                    .show(ui, |ui| {
                        ui.set_width((toast_w - 24.0).max(160.0));
                        ui.horizontal(|ui| {
                            paint_status_dot(ui, fg, 3.5);
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add(std_button(format!("{X} Dismiss")))
                                    .on_hover_text("Dismiss this message")
                                    .clicked()
                                {
                                    dismissed = Some(idx);
                                }
                                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                                    ui.add(
                                        Label::new(
                                            RichText::new(&toast.message)
                                                .color(fg)
                                                .strong()
                                                .size(12.0),
                                        )
                                        .wrap(),
                                    );
                                });
                            });
                        });
                    });
                ui.add_space(4.0);
            }
            if let Some(idx) = dismissed {
                state.banners.remove(idx);
            }
        });
}

/// Parameters required to render the top Command Bar on a single frame.
pub(crate) struct CommandBarProps<'a> {
    pub(crate) workspace: WorkspaceTab,
    pub(crate) is_dirty: bool,
    pub(crate) theme: &'a mut ThemeChoice,
    pub(crate) refreshing: &'a mut bool,
    pub(crate) launcher: &'a mut QuickLauncherState,
    pub(crate) app_state: Option<&'a AppStateDto>,
    pub(crate) db_size_bytes: Option<u64>,
    pub(crate) covers_remaining: usize,
    pub(crate) health_issues: i64,
    pub(crate) confirm: &'a mut Option<ConfirmDialog>,
    pub(crate) worker: &'a StudioWorker,
}

/// Keep workspace navigation separate from the active workspace's actions.
pub(crate) fn render_command_bar(
    ui: &mut Ui,
    props: &mut CommandBarProps<'_>,
) -> Option<PendingNavAction> {
    let pal = Palette::for_ui(ui);
    let nav = render_sidebar(ui, props);
    Panel::top("studio_top_command_bar")
        .show_separator_line(false)
        .frame(top_bar_frame(&pal))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                ui.label(
                    RichText::new(props.workspace.label())
                        .font(display_font(26.0))
                        .color(pal.ink),
                );
                if props.is_dirty {
                    tone_badge(ui, &pal, Tone::Warn, "Unsaved");
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    render_shutter_controls(ui, &pal, props.app_state, props.confirm, props.worker);
                    render_utilities(ui, &pal, props);
                });
            });
            if let Some(holder) = props
                .app_state
                .and_then(|s| s.external_lock_holder.as_deref())
            {
                tone_badge(ui, &pal, Tone::Warn, &format!("Library locked by {holder}"));
            }
        });
    nav
}

fn render_utilities(ui: &mut Ui, pal: &Palette, props: &mut CommandBarProps<'_>) {
    let icon_button = |glyph: &str| {
        egui::Button::new(RichText::new(glyph).size(19.0).color(pal.ink_2))
            .frame_when_inactive(false)
            .min_size(vec2(36.0, 36.0))
    };
    if ui
        .add_enabled(!*props.refreshing, icon_button(icon::ARROW_CLOCKWISE))
        .accessible_name("Refresh (Ctrl+R)")
        .on_hover_text("Refresh library and settings (Ctrl+R)")
        .on_disabled_hover_text("Refreshing…")
        .clicked()
    {
        *props.refreshing = true;
    }
    let glyph = match *props.theme {
        ThemeChoice::Dark => icon::MOON,
        ThemeChoice::Light => icon::SUN,
        ThemeChoice::System => icon::MONITOR,
    };
    let theme_hint = format!(
        "{} theme · Switch to {}",
        props.theme.label(),
        props.theme.cycle().label()
    );
    if ui
        .add(icon_button(glyph))
        .accessible_name(&theme_hint)
        .on_hover_text(theme_hint)
        .clicked()
    {
        *props.theme = props.theme.cycle();
        ui.ctx().set_theme(props.theme.to_egui());
    }
    if search_button(ui, pal) {
        props.launcher.toggle();
    }
}

fn search_button(ui: &mut Ui, pal: &Palette) -> bool {
    let width = (ui.available_width() - 8.0).clamp(36.0, 230.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 36.0), Sense::click());
    resp.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), "Quick Search (Ctrl+K)")
    });
    let resp = resp
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("Search albums and commands (Ctrl+K)");
    let p = ui.painter_at(rect);
    p.rect(
        rect,
        9,
        if resp.hovered() {
            pal.surface_hover
        } else {
            pal.surface
        },
        Stroke::new(
            1.0,
            if resp.hovered() {
                pal.accent
            } else {
                pal.line_strong
            },
        ),
        StrokeKind::Inside,
    );
    focus_ring(ui, pal, &resp);
    p.text(
        rect.left_center() + vec2(18.0, 0.0),
        Align2::CENTER_CENTER,
        icon::MAGNIFYING_GLASS,
        FontId::proportional(17.0),
        pal.ink_2,
    );
    if width >= 130.0 {
        p.text(
            rect.left_center() + vec2(35.0, 0.0),
            Align2::LEFT_CENTER,
            "Quick Search",
            FontId::proportional(13.5),
            pal.ink_2,
        );
    }
    if width >= 190.0 {
        let key = Rect::from_center_size(rect.right_center() - vec2(34.0, 0.0), vec2(50.0, 22.0));
        p.rect_filled(key, 5, pal.surface_2);
        p.text(
            key.center(),
            Align2::CENTER_CENTER,
            "Ctrl+K",
            FontId::monospace(11.0),
            pal.ink_2,
        );
    }
    resp.clicked()
}

fn render_shutter_controls(
    ui: &mut Ui,
    pal: &Palette,
    app_state: Option<&AppStateDto>,
    confirm: &mut Option<ConfirmDialog>,
    worker: &StudioWorker,
) {
    let sync_job = app_state
        .and_then(|s| s.active_job.as_ref())
        .filter(|j| j.kind == JobKind::Sync);
    let maint_job = app_state.and_then(|s| {
        s.maintenance_job
            .as_ref()
            .or_else(|| s.active_job.as_ref().filter(|j| j.kind != JobKind::Sync))
    });

    if let Some(mj) = maint_job {
        render_stop_control(ui, pal, mj, confirm, worker, "maintenance", false);
    }
    if let Some(sj) = sync_job {
        render_stop_control(ui, pal, sj, confirm, worker, "sync", true);
        return;
    }

    let ext_locked = app_state
        .and_then(|s| s.external_lock_holder.as_ref())
        .is_some();
    let vacuum_busy = maint_job.is_some_and(|j| j.kind == JobKind::Vacuum);
    let enabled = !ext_locked && !vacuum_busy;

    if ui
        .add_enabled(
            enabled,
            shutter_button(pal, format!("{}  Sync Now", icon::ARROWS_CLOCKWISE))
                .min_size(vec2(114.0, 36.0)),
        )
        .on_hover_text("Start full Weibo discovery and Google Photos upload sync")
        .on_disabled_hover_text(if ext_locked {
            "The library is locked"
        } else {
            "Database maintenance is running"
        })
        .clicked()
    {
        worker.send(DataCommand::StartSync(SyncStartReq::default()));
    }
}

fn render_stop_control(
    ui: &mut Ui,
    pal: &Palette,
    job: &ActiveJobDto,
    confirm: &mut Option<ConfirmDialog>,
    worker: &StudioWorker,
    kind: &str,
    force_capable: bool,
) {
    let phase = format_job_phase(job.progress.phase);
    let label = if force_capable {
        "Sync"
    } else {
        format_job_kind(job.kind)
    };
    let progress = format!("{label} · {phase}\n{}", job.progress.message);
    if job.stop_requested && force_capable {
        if ui
            .add(danger_button(pal, "Force Stop"))
            .on_hover_text(format!("{progress}\nAbort the {kind} job immediately"))
            .clicked()
        {
            *confirm = Some(ConfirmDialog {
                title: format!("Force stop this {kind} job?"),
                description: "The in-flight batch is aborted and its photos stay unuploaded. Use Stop to finish the batch safely.".to_owned(),
                confirm_label: "Force Stop".to_owned(),
                destructive: true,
                action: ConfirmAction::StopJob(SyncStopReq {
                    force: true,
                    job_id: Some(job.id),
                }),
            });
        }
    } else {
        let label = if job.stop_requested {
            format!("Stopping {label}…")
        } else {
            format!("{STOP} Stop {label}")
        };
        if ui
            .add_enabled(!job.stop_requested, warn_button(pal, label))
            .on_hover_text(format!(
                "{progress}\nFinish the current {kind} batch and stop gracefully"
            ))
            .clicked()
        {
            worker.send(DataCommand::StopJob(SyncStopReq {
                force: false,
                job_id: Some(job.id),
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{CommandBarState, MAX_TOASTS, TOAST_TTL};
    use crate::desktop::ui::formatters::Tone;

    #[test]
    fn dismiss_button_clears_a_persistent_error() {
        use egui_kittest::Harness;
        use egui_kittest::kittest::Queryable;

        let mut state = CommandBarState::default();
        state.push_banner(Tone::Danger, "Failed to load preview".to_owned());
        let mut harness = Harness::builder()
            .with_context_setup(crate::desktop::ui::fonts::install_windows_fonts)
            .build_ui_state(|ui, state| super::render_toasts(ui.ctx(), state), state);
        let label = format!("{} Dismiss", super::X);
        harness.get_by_label(&label).click();
        harness.run();
        assert!(harness.state().banners.is_empty());
        assert!(harness.query_by_label(&label).is_none());
    }

    #[test]
    fn toasts_are_capped_and_only_non_errors_expire_after_the_ttl() {
        let mut state = CommandBarState::default();
        for i in 0..(MAX_TOASTS + 2) {
            state.push_banner(Tone::Info, format!("message {i}"));
        }
        assert_eq!(state.banners.len(), MAX_TOASTS);
        assert!(
            state.banners[0]
                .expires_at
                .is_some_and(|exp| exp > Instant::now() + TOAST_TTL / 2)
        );

        state.push_banner(Tone::Danger, "persistent error".to_owned());
        assert_eq!(state.banners.len(), MAX_TOASTS);
        assert!(state.banners.iter().any(|t| t.tone == Tone::Danger));

        let after_ttl = Instant::now() + TOAST_TTL + Duration::from_secs(1);
        assert!(state.prune_expired(after_ttl).is_none());
        assert_eq!(state.banners.len(), 1);
        assert_eq!(state.banners[0].tone, Tone::Danger);
        assert_eq!(state.banners[0].message, "persistent error");
    }
}
