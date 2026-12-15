//! `Ctrl+K` Quick Launcher modal for jumping to workspaces/albums, sync control, and `hv:` lookup.

use std::time::{Duration, Instant};

use crate::desktop::types::{
    AlbumConfigDto, HanMode, SinoLookupReq, SinoLookupRespDto, SyncStartReq, SyncStopReq,
};
use egui::{
    Color32, Context, FontId, Frame, Id, Key, Modal, Modifiers, RichText, ScrollArea, Sense,
    TextEdit, Ui, vec2,
};
use w2g_core::text::vietnamese_fold;

use crate::desktop::ui::fonts::{PLAY, STOP, X};
use crate::desktop::ui::state::{PendingNavAction, ThemeChoice, WorkspaceTab};
use crate::desktop::ui::theme::{
    Palette, display_font, eyebrow_label, focus_ring, interactive_row_rect, subtle_divider,
    subtle_frame,
};
use crate::desktop::ui::worker::{DataCommand, SinoTarget, StudioWorker};

/// Wait for typing to settle before spending a 15s-timeout Sino lookup request.
const HV_LOOKUP_DEBOUNCE: Duration = Duration::from_millis(275);
/// Han candidates sampled per syllable in the `hv:` summary line.
const HAN_CANDIDATE_SUMMARY_SAMPLE: usize = 4;
/// Albums suggested before typing; search results may list more.
const LAUNCHER_IDLE_ALBUM_LIMIT: usize = 6;
const LAUNCHER_SEARCH_ALBUM_LIMIT: usize = 100;

/// Persistent UI state for the `Ctrl+K` Quick Launcher modal.
#[derive(Debug, Default)]
pub(crate) struct QuickLauncherState {
    pub(crate) open: bool,
    pub(crate) just_opened: bool,
    pub(crate) query: String,
    pub(crate) selected: usize,
    pub(crate) last_hv_dispatched: String,
    pub(crate) hv_dirty_since: Option<Instant>,
    pub(crate) hv_seq: u64,
    pub(crate) hv_loading: bool,
    pub(crate) hv_summary: Option<String>,
    pub(crate) hv_error: Option<String>,
}

impl QuickLauncherState {
    pub(crate) fn toggle(&mut self) {
        self.open = !self.open;
        if self.open {
            self.just_opened = true;
        } else {
            self.reset();
        }
    }

    pub(crate) fn close(&mut self) {
        self.open = false;
        self.reset();
    }

    fn reset(&mut self) {
        self.query.clear();
        self.selected = 0;
        self.last_hv_dispatched.clear();
        self.hv_dirty_since = None;
        self.hv_loading = false;
        self.hv_summary = None;
        self.hv_error = None;
    }

    pub(crate) fn apply_sino_result(&mut self, seq: u64, res: Result<SinoLookupRespDto, String>) {
        if seq != self.hv_seq {
            return;
        }
        self.hv_loading = false;
        match res {
            Ok(SinoLookupRespDto::Forward(fwd)) => {
                if fwd.text.trim().is_empty() {
                    self.hv_summary = Some("No reading found".to_owned());
                } else {
                    self.hv_summary = Some(fwd.text);
                }
                self.hv_error = None;
            }
            Ok(SinoLookupRespDto::Reverse(rev)) => {
                let parts: Vec<String> = rev
                    .result
                    .iter()
                    .map(|t| {
                        let sample: Vec<&str> = t
                            .candidates
                            .iter()
                            .take(HAN_CANDIDATE_SUMMARY_SAMPLE)
                            .map(String::as_str)
                            .collect();
                        format!("{}: {}", t.syllable, sample.join("/"))
                    })
                    .collect();
                self.hv_summary = Some(if parts.is_empty() {
                    "No Han candidates found".to_owned()
                } else {
                    parts.join(" · ")
                });
                self.hv_error = None;
            }
            Err(err) => {
                self.hv_summary = None;
                self.hv_error = Some(err);
            }
        }
    }
}

fn contains_cjk(text: &str) -> bool {
    text.chars()
        .any(|c| ('\u{3400}'..='\u{9fff}').contains(&c) || ('\u{f900}'..='\u{faff}').contains(&c))
}

/// Render the Quick Launcher modal if open, returning any deferred workspace/album navigation.
pub(crate) fn render_quick_launcher(
    ctx: &Context,
    state: &mut QuickLauncherState,
    albums: &[AlbumConfigDto],
    sync_active: bool,
    theme: &mut ThemeChoice,
    worker: &StudioWorker,
) -> Option<PendingNavAction> {
    if !state.open {
        return None;
    }
    let down = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown));
    let up = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp));
    let mut nav = LauncherNav {
        selected: if down {
            state.selected.saturating_add(1)
        } else if up {
            state.selected.saturating_sub(1)
        } else {
            state.selected
        },
        reveal: down || up || state.just_opened,
        row: 0,
        enter: ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)),
    };

    let mut nav_action: Option<PendingNavAction> = None;
    let mut should_close = false;

    let modal_resp = Modal::new(Id::unique("studio_quick_launcher")).show(ctx, |ui| {
        let pal = Palette::for_ui(ui);
        ui.set_width(580.0);
        ui.spacing_mut().item_spacing.y = 5.0;
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Quick Search")
                    .font(display_font(20.0))
                    .color(pal.ink),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(format!("{X} Close (Esc)")).clicked() {
                    should_close = true;
                }
            });
        });
        ui.add_space(6.0);

        let prior_query = state.query.clone();
        let edit = ui.add(
            TextEdit::singleline(&mut state.query)
                .font(FontId::proportional(14.0))
                .hint_text("Find a workspace, album or action. Use hv: for a name lookup.")
                .desired_width(f32::INFINITY),
        );
        if state.just_opened {
            edit.request_focus();
            state.just_opened = false;
        }
        if state.query != prior_query {
            nav.selected = 0;
            nav.reveal = true;
            state.hv_dirty_since = Some(Instant::now());
        }

        maybe_dispatch_hv_lookup(ctx, state, worker);
        render_hv_strip(ui, &pal, state);

        subtle_divider(ui, &pal);
        ScrollArea::vertical()
            .max_height((ctx.content_rect().height() - 200.0).clamp(160.0, 420.0))
            .show(ui, |ui| {
                let q_lower = vietnamese_fold(state.query.trim());
                let is_hv = q_lower.starts_with("hv:");
                if !is_hv {
                    render_launcher_commands(
                        ui,
                        &pal,
                        LauncherCommandsCtx {
                            q: &q_lower,
                            sync_active,
                            theme,
                            worker,
                            nav_action: &mut nav_action,
                            should_close: &mut should_close,
                            nav: &mut nav,
                        },
                    );
                    render_launcher_albums(
                        ui,
                        &pal,
                        &q_lower,
                        albums,
                        &mut nav_action,
                        &mut should_close,
                        &mut nav,
                    );
                }
            });
        ui.add_space(6.0);
        ui.label(
            RichText::new("↑↓ Navigate · ↵ Open · Esc Close")
                .size(11.0)
                .color(pal.ink_3),
        );
    });

    state.selected = nav.selected.min(nav.row.saturating_sub(1));
    if modal_resp.backdrop_response.clicked() || should_close {
        state.close();
    }
    nav_action
}

struct LauncherNav {
    selected: usize,
    row: usize,
    enter: bool,
    reveal: bool,
}

fn launcher_row(
    ui: &mut Ui,
    pal: &Palette,
    title: &str,
    hint: Option<&str>,
    nav: &mut LauncherNav,
) -> bool {
    let idx = nav.row;
    nav.row += 1;
    let selected = idx == nav.selected;
    let w = ui.available_width().max(200.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 32.0), Sense::click());
    if selected && nav.reveal {
        resp.scroll_to_me(None);
    }
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), selected, title)
    });
    interactive_row_rect(ui, pal, rect, selected, resp.hovered());
    focus_ring(ui, pal, &resp);
    let painter = ui.painter_at(rect);
    painter.text(
        egui::pos2(rect.left() + 10.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        title,
        FontId::proportional(12.5),
        pal.ink,
    );
    if let Some(h) = hint {
        painter.text(
            egui::pos2(rect.right() - 10.0, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            h,
            FontId::monospace(10.5),
            pal.ink_3,
        );
    }
    resp.clicked() || (selected && nav.enter)
}

/// Time left before a dirty `hv:` query may be dispatched (`None` means nothing pending).
fn hv_debounce_remaining(dirty_since: Option<Instant>, now: Instant) -> Option<Duration> {
    dirty_since
        .and_then(|since| now.checked_duration_since(since))
        .map(|elapsed| HV_LOOKUP_DEBOUNCE.saturating_sub(elapsed))
}

fn maybe_dispatch_hv_lookup(ctx: &Context, state: &mut QuickLauncherState, worker: &StudioWorker) {
    let trimmed = state.query.trim();
    let Some(rest) = trimmed
        .strip_prefix("hv:")
        .or_else(|| trimmed.strip_prefix("HV:"))
    else {
        state.last_hv_dispatched.clear();
        state.hv_dirty_since = None;
        return;
    };
    let hv_q = rest.trim();
    if hv_q.is_empty() || hv_q == state.last_hv_dispatched {
        state.hv_dirty_since = None;
        return;
    }
    let Some(remaining) = hv_debounce_remaining(state.hv_dirty_since, Instant::now()) else {
        state.hv_dirty_since = Some(Instant::now());
        ctx.request_repaint_after(HV_LOOKUP_DEBOUNCE);
        return;
    };
    if !remaining.is_zero() {
        ctx.request_repaint_after(remaining);
        return;
    }
    state.hv_dirty_since = None;
    state.last_hv_dispatched = hv_q.to_owned();
    state.hv_seq = state.hv_seq.wrapping_add(1);
    state.hv_loading = true;
    state.hv_error = None;
    let has_han = contains_cjk(hv_q);
    worker.lookup_sino(
        state.hv_seq,
        SinoTarget::QuickLauncher,
        SinoLookupReq {
            text: hv_q.to_owned(),
            reverse: !has_han,
            hanmode: Some(HanMode::Simp),
        },
    );
}

fn render_hv_strip(ui: &mut Ui, pal: &Palette, state: &QuickLauncherState) {
    let trimmed = state.query.trim();
    if !trimmed.to_ascii_lowercase().starts_with("hv:") {
        return;
    }
    ui.add_space(6.0);
    subtle_frame(pal).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Hán-Việt").strong().color(pal.accent));
            if state.hv_loading {
                ui.label(RichText::new("Translating...").color(pal.ink_3));
            } else if let Some(ref err) = state.hv_error {
                ui.label(RichText::new(format!("Error: {err}")).color(pal.danger));
            } else if let Some(ref summary) = state.hv_summary {
                ui.label(RichText::new(summary).monospace().color(pal.ink));
                if ui.small_button("Copy").clicked() {
                    ui.ctx().copy_text(summary.clone());
                }
            } else {
                ui.label(
                    RichText::new("Type Han characters or Vietnamese syllables...")
                        .color(pal.ink_3),
                );
            }
        });
    });
}

/// Query, sync state, and mutable launcher targets for the command group.
struct LauncherCommandsCtx<'a> {
    q: &'a str,
    sync_active: bool,
    theme: &'a mut ThemeChoice,
    worker: &'a StudioWorker,
    nav_action: &'a mut Option<PendingNavAction>,
    should_close: &'a mut bool,
    nav: &'a mut LauncherNav,
}

fn render_launcher_commands(ui: &mut Ui, pal: &Palette, ctx: LauncherCommandsCtx<'_>) {
    let LauncherCommandsCtx {
        q,
        sync_active,
        theme,
        worker,
        nav_action,
        should_close,
        nav,
    } = ctx;
    let matches_q = |haystack: &str| q.is_empty() || vietnamese_fold(haystack).contains(q);

    eyebrow_label(ui, pal, "WORKSPACES");
    let ws_items = [
        (
            WorkspaceTab::Dashboard,
            "Dashboard — Summary, Accounts & Upload Activity",
            "1",
        ),
        (
            WorkspaceTab::Issues,
            "Issues — Errors, Stuck & Failed Photos, Sync History",
            "2",
        ),
        (WorkspaceTab::Photos, "Photos — Photo Library & Viewer", "3"),
        (
            WorkspaceTab::Albums,
            "Albums — Covers & Album Settings",
            "4",
        ),
        (
            WorkspaceTab::Settings,
            "Settings — Auth, Schedule & Startup",
            "5",
        ),
    ];
    for (ws, title, key) in ws_items {
        let label = format!("{}   {title}", super::sidebar::workspace_icon(ws));
        if matches_q(title) && launcher_row(ui, pal, &label, Some(key), nav) {
            *nav_action = Some(PendingNavAction::SwitchWorkspace(ws));
            *should_close = true;
        }
    }

    ui.add_space(6.0);
    eyebrow_label(ui, pal, "ACTIONS");
    if sync_active {
        if matches_q("stop active sync gracefully")
            && launcher_row(
                ui,
                pal,
                &format!("{STOP} Stop Sync Gracefully"),
                Some("Sync"),
                nav,
            )
        {
            worker.send(DataCommand::StopJob(SyncStopReq {
                force: false,
                job_id: None,
            }));
            *should_close = true;
        }
    } else if matches_q("run start full sync")
        && launcher_row(ui, pal, &format!("{PLAY} Run Full Sync"), Some("Sync"), nav)
    {
        worker.send(DataCommand::StartSync(SyncStartReq::default()));
        *should_close = true;
    }

    if matches_q("cycle theme dark light system")
        && launcher_row(ui, pal, "Cycle Appearance Theme", Some(theme.label()), nav)
    {
        *theme = theme.cycle();
        ui.ctx().set_theme(theme.to_egui());
        *should_close = true;
    }
}

fn render_launcher_albums(
    ui: &mut Ui,
    pal: &Palette,
    q: &str,
    albums: &[AlbumConfigDto],
    nav_action: &mut Option<PendingNavAction>,
    should_close: &mut bool,
    nav: &mut LauncherNav,
) {
    if albums.is_empty() {
        return;
    }
    let filtered: Vec<&AlbumConfigDto> = albums
        .iter()
        .filter(|a| {
            if q.is_empty() {
                return true;
            }
            vietnamese_fold(&a.name).contains(q)
                || vietnamese_fold(a.han.as_deref().unwrap_or("")).contains(q)
                || a.uids.iter().any(|u| vietnamese_fold(u).contains(q))
        })
        .take(if q.is_empty() {
            LAUNCHER_IDLE_ALBUM_LIMIT
        } else {
            LAUNCHER_SEARCH_ALBUM_LIMIT
        })
        .collect();

    if filtered.is_empty() {
        return;
    }

    ui.add_space(6.0);
    eyebrow_label(ui, pal, &format!("ALBUMS ({})", albums.len()));
    for alb in filtered {
        let idx = nav.row;
        nav.row += 1;
        let selected = idx == nav.selected;
        let display = match alb.han.as_deref() {
            Some(h) if !h.is_empty() => format!("{} ({h})", alb.name),
            _ => alb.name.clone(),
        };
        let entry = Frame::new()
            .fill(if selected {
                pal.surface_hover
            } else {
                Color32::TRANSPARENT
            })
            .corner_radius(egui::CornerRadius::same(6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let name = super::theme::elide_to_width(
                        ui.painter(),
                        &display,
                        &FontId::proportional(12.5),
                        ui.available_width() - 170.0,
                    );
                    ui.label(RichText::new(name).size(12.5).color(pal.ink))
                        .on_hover_text(display);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Photos").clicked() {
                            *nav_action = Some(PendingNavAction::OpenPhotosAlbum(alb.name.clone()));
                            *should_close = true;
                        }
                        if ui.button("Albums").clicked() {
                            *nav_action = Some(PendingNavAction::SelectAlbum(alb.name.clone()));
                            *should_close = true;
                        }
                    });
                });
            });
        if selected && nav.reveal {
            entry.response.scroll_to_me(None);
        }
        if selected && nav.enter {
            *nav_action = Some(PendingNavAction::OpenPhotosAlbum(alb.name.clone()));
            *should_close = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hv_debounce_waits_for_typing_to_settle() {
        let now = Instant::now();
        assert_eq!(hv_debounce_remaining(None, now), None);
        assert_eq!(
            hv_debounce_remaining(Some(now), now),
            Some(HV_LOOKUP_DEBOUNCE)
        );
        let recent = now.checked_sub(Duration::from_millis(100)).unwrap_or(now);
        let left = hv_debounce_remaining(Some(recent), now).expect("pending query");
        assert!(left > Duration::ZERO && left < HV_LOOKUP_DEBOUNCE);
        let old = now.checked_sub(HV_LOOKUP_DEBOUNCE).unwrap_or(now);
        assert_eq!(hv_debounce_remaining(Some(old), now), Some(Duration::ZERO));
    }

    #[test]
    fn quick_launcher_reset_clears_pending_hv_state() {
        let mut state = QuickLauncherState {
            open: true,
            query: "hv:你好".to_owned(),
            hv_dirty_since: Some(Instant::now()),
            hv_loading: true,
            ..QuickLauncherState::default()
        };
        state.close();
        assert!(!state.open);
        assert_eq!(state.query, "");
        assert_eq!(state.hv_dirty_since, None);
        assert!(!state.hv_loading);
    }
}
