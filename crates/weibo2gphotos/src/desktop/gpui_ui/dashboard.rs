//! GPUI Dashboard and Studio-wide sync controls; all reads and job requests use the existing backend.

use std::cmp::Reverse;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::desktop::gpui_ui::theme::{Tone, card, eyebrow, paint_scope, rgb, tone};
use gpui::{
    App, ClickEvent, Context, Div, ElementId, Entity, EventEmitter, IntoElement, ParentElement,
    Render, Role, SharedString, Stateful, Styled, Task, Window, div, prelude::*, px,
};
use gpui_component::{
    Selectable, Sizable,
    alert::Alert,
    button::{Button, ButtonVariants},
    empty::{Empty, EmptyDescription, EmptyHeader, EmptyTitle},
    group_box::{GroupBox, GroupBoxVariants},
    scroll::ScrollableElement,
    tooltip::Tooltip,
};
use w2g_core::net::sina_cdn::CdnClient;
use w2g_db::queries::{OverviewPayload, OverviewSummary, UploadBucket};

use super::{StudioRoute, Workspace, launcher::LauncherJob};
use crate::desktop::dashboard_cache::DashboardState;
use crate::desktop::runtime::DesktopRuntime;
use crate::desktop::types::{ActiveJobDto, AppStateDto, JobKind, SyncStartReq, SyncStopReq};

const ALL_ALBUMS_SYNC_LABEL: &str = "Sync all albums";
const DEFAULT_RANGE: (&str, i64, Option<i64>) = ("3D", 3, None);
const RANGES: [(&str, i64, Option<i64>); 7] = [
    ("12H", 1, Some(12)),
    ("24H", 1, Some(24)),
    DEFAULT_RANGE,
    ("6D", 6, None),
    ("12D", 12, None),
    ("24D", 24, None),
    ("72D", 72, None),
];
const PANEL: u32 = 0x0022_2b38;
const DB_REFRESH_INTERVAL: Duration = Duration::from_secs(5);
const MUTED: u32 = 0x00a9_bacd;
const UPLOADED: u32 = 0x004c_b496;

type OverviewRead = Result<Arc<OverviewPayload>, String>;

pub(super) struct DashboardPane {
    runtime: DesktopRuntime,
    app: Option<AppStateDto>,
    cache: Option<DashboardState>,
    overview: Option<Arc<OverviewPayload>>,
    overview_error: Option<String>,
    state_task: Option<Task<()>>,
    state_pending: bool,
    overview_task: Option<Task<()>>,
    pending_overview: Option<bool>,
    overview_db_version: Option<String>,
    last_overview_start: Option<Instant>,
    action_task: Option<Task<()>>,
    confirm_force: Option<u64>,
    job_notice: Option<(bool, String)>,
    range: (&'static str, i64, Option<i64>),
    show_uploaded: bool,
    show_filtered: bool,
}

impl EventEmitter<StudioRoute> for DashboardPane {}

impl DashboardPane {
    pub(super) fn new(runtime: DesktopRuntime) -> Self {
        Self {
            runtime,
            app: None,
            cache: None,
            overview: None,
            overview_error: None,
            state_task: None,
            state_pending: false,
            overview_task: None,
            pending_overview: None,
            overview_db_version: None,
            last_overview_start: None,
            action_task: None,
            confirm_force: None,
            job_notice: None,
            range: DEFAULT_RANGE,
            show_uploaded: true,
            show_filtered: true,
        }
    }

    #[cfg(all(test, feature = "gpui-ui-test"))]
    pub(super) fn has_loaded_state(&self) -> bool {
        self.app.is_some()
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        if self.state_task.is_some() {
            self.state_pending = true;
            return;
        }
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move { runtime.app_state_sync() });
        self.state_task = Some(cx.spawn(async move |this, cx| {
            let snapshot = task.await;
            let _ = this.update(cx, |pane, cx| pane.apply_snapshot(snapshot, cx));
        }));
    }

    fn apply_snapshot(&mut self, snapshot: AppStateDto, cx: &mut Context<'_, Self>) {
        let initial = self.app.is_none();
        let outcome_changed = self
            .app
            .as_ref()
            .is_some_and(|previous| previous.last_outcome != snapshot.last_outcome);
        let db_changed = self.overview_db_version.as_deref() != Some(snapshot.db_version.as_str());
        let idle = snapshot.active_job.is_none() && snapshot.maintenance_job.is_none();
        let due = self
            .last_overview_start
            .is_none_or(|last| last.elapsed() >= DB_REFRESH_INTERVAL);
        if self
            .confirm_force
            .is_some_and(|id| !can_force(&snapshot, id))
        {
            self.confirm_force = None;
        }
        self.app = Some(snapshot);
        self.state_task = None;
        if initial || outcome_changed || (db_changed && (idle || due)) {
            self.load_overview(outcome_changed, cx);
        }
        if std::mem::take(&mut self.state_pending) {
            self.refresh(cx);
        }
        cx.notify();
    }

    pub(super) fn reload(&mut self, cx: &mut Context<'_, Self>) {
        self.refresh(cx);
        self.load_overview(true, cx);
    }

    fn load_overview(&mut self, force: bool, cx: &mut Context<'_, Self>) {
        if self.overview_task.is_some() {
            self.pending_overview = Some(force || self.pending_overview == Some(true));
            return;
        }
        self.overview_db_version = self.app.as_ref().map(|app| app.db_version.clone());
        self.last_overview_start = Some(Instant::now());
        let range = self.range;
        let (_, days, hours) = range;
        let db = self.runtime.db_path().to_path_buf();
        let existing = self.cache.clone();
        let task = cx.background_spawn(async move {
            let cache = match existing {
                Some(cache) => Ok(cache),
                None => CdnClient::try_new()
                    .map(|cdn| DashboardState::new(db, Arc::new(cdn)))
                    .map_err(|error| error.to_string()),
            };
            match cache {
                Ok(cache) => {
                    let data: OverviewRead = cache
                        .overview_blocking(days, hours, force)
                        .map_err(|error| error.to_string());
                    (Some(cache), data)
                }
                Err(error) => (None, Err(error)),
            }
        });
        self.overview_task = Some(cx.spawn(async move |this, cx| {
            let (cache, data) = task.await;
            let _ = this.update(cx, |pane, cx| {
                pane.cache = cache;
                if pane.range == range {
                    match data {
                        Ok(overview) => {
                            pane.overview = Some(overview);
                            pane.overview_error = None;
                        }
                        Err(error) => pane.overview_error = Some(error),
                    }
                }
                pane.overview_task = None;
                if let Some(force) = pane.pending_overview.take() {
                    pane.load_overview(force, cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn controls(entity: &Entity<Self>, cx: &App) -> Div {
        let pane = entity.read(cx);
        let mut controls = div().flex().flex_col().gap_2();
        if let Some(app) = &pane.app {
            let disabled = pane.action_task.is_some() || pane.confirm_force.is_some();
            let (sync, maintenance) = active_jobs(app);
            let mut buttons = div().flex().flex_wrap().gap_2();
            if let Some(job) = maintenance {
                buttons = buttons.child(stop_control(entity, job, disabled));
            }
            if let Some(job) = sync {
                buttons = buttons.child(stop_control(entity, job, disabled));
            } else {
                buttons = buttons.child(
                    job_button(
                        entity,
                        "studio-sync",
                        ALL_ALBUMS_SYNC_LABEL,
                        disabled || !can_start(app),
                        JobAction::Start,
                    )
                    .debug_selector(|| ALL_ALBUMS_SYNC_LABEL.to_owned()),
                );
            }
            controls = controls.child(buttons);
            if app.external_lock_holder.is_some() {
                controls = controls.child(
                    div()
                        .text_color(rgb(MUTED))
                        .child("Library locked by another process"),
                );
            }
            if let Some(id) = pane.confirm_force {
                controls = controls.child(force_confirmation(entity, id));
            }
        } else {
            controls = controls.child(
                div()
                    .text_color(rgb(MUTED))
                    .child("Checking Studio status…"),
            );
        }
        if let Some((ok, notice)) = &pane.job_notice {
            controls = controls.child(
                div()
                    .id("studio-job-notice")
                    .role(Role::Status)
                    .text_color(rgb(if *ok { UPLOADED } else { 0x00ff_9994 }))
                    .child(notice.clone())
                    .child(job_button(
                        entity,
                        "dismiss-job-notice",
                        "Dismiss",
                        false,
                        JobAction::Dismiss,
                    )),
            );
        }
        controls
    }

    pub(super) fn launcher_job(&self) -> Option<LauncherJob> {
        let app = self.app.as_ref()?;
        if self.action_task.is_some() || self.confirm_force.is_some() {
            return None;
        }
        if let Some(sync) = active_jobs(app).0 {
            return (!sync.stop_requested).then_some(LauncherJob::StopSync { job_id: sync.id });
        }
        can_start(app).then_some(LauncherJob::FullSync)
    }

    pub(super) fn run_launcher_job(&mut self, action: LauncherJob, cx: &mut Context<'_, Self>) {
        if self.launcher_job() != Some(action) {
            return;
        }
        let job_action = match action {
            LauncherJob::FullSync => JobAction::Start,
            LauncherJob::StopSync { job_id } => JobAction::Stop(job_id),
        };
        self.handle_job_action(job_action, cx);
    }

    fn handle_job_action(&mut self, action: JobAction, cx: &mut Context<'_, Self>) {
        if self.action_task.is_some() && !matches!(action, JobAction::Dismiss) {
            return;
        }
        match action {
            JobAction::Dismiss => self.job_notice = None,
            JobAction::CancelForce => self.confirm_force = None,
            JobAction::AskForce(id) => {
                if self.app.as_ref().is_some_and(|app| can_force(app, id)) {
                    self.confirm_force = Some(id);
                }
            }
            JobAction::ConfirmForce(id) => {
                if self.confirm_force.take() == Some(id)
                    && self.app.as_ref().is_some_and(|app| can_force(app, id))
                {
                    self.run_job(Some(stop_request(id, true)), cx);
                }
            }
            JobAction::Stop(id) => {
                if self.confirm_force.is_none() {
                    self.run_job(Some(stop_request(id, false)), cx);
                }
            }
            JobAction::Start => {
                if self.confirm_force.is_none() && self.app.as_ref().is_some_and(can_start) {
                    self.run_job(None, cx);
                }
            }
        }
        cx.notify();
    }

    fn run_job(&mut self, stop: Option<SyncStopReq>, cx: &mut Context<'_, Self>) {
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move {
            let response = match stop {
                Some(req) => runtime.stop_sync_sync(&req),
                None => runtime.start_sync_sync(&SyncStartReq::default()),
            };
            response.map(|ok| ok.message).map_err(|error| error.message)
        });
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |pane, cx| {
                pane.job_notice = Some(match result {
                    Ok(message) => (true, message),
                    Err(message) => (false, message),
                });
                pane.action_task = None;
                pane.refresh(cx);
                cx.notify();
            });
        }));
    }
}

#[derive(Clone, Copy)]
enum JobAction {
    Start,
    Stop(u64),
    AskForce(u64),
    ConfirmForce(u64),
    CancelForce,
    Dismiss,
}

fn active_jobs(app: &AppStateDto) -> (Option<&ActiveJobDto>, Option<&ActiveJobDto>) {
    let active = app.active_job.as_ref();
    (
        active.filter(|job| job.kind == JobKind::Sync),
        app.maintenance_job
            .as_ref()
            .or_else(|| active.filter(|job| job.kind != JobKind::Sync)),
    )
}

fn can_start(app: &AppStateDto) -> bool {
    let (sync, maintenance) = active_jobs(app);
    sync.is_none()
        && app.external_lock_holder.is_none()
        && !maintenance.is_some_and(|job| job.kind == JobKind::Vacuum)
}

fn can_force(app: &AppStateDto, id: u64) -> bool {
    active_jobs(app)
        .0
        .is_some_and(|job| job.id == id && job.stop_requested)
}

const fn stop_request(id: u64, force: bool) -> SyncStopReq {
    SyncStopReq {
        force,
        job_id: Some(id),
    }
}

fn job_button(
    entity: &Entity<DashboardPane>,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    disabled: bool,
    action: JobAction,
) -> Stateful<Div> {
    let entity = entity.clone();
    styled_button(
        id,
        label,
        disabled,
        matches!(action, JobAction::Start),
        move |ctx| {
            entity.update(ctx, |pane, cx| pane.handle_job_action(action, cx));
        },
    )
}

fn stop_control(entity: &Entity<DashboardPane>, job: &ActiveJobDto, disabled: bool) -> Div {
    let label = job.kind.display_label();
    let (text, action, unavailable) = if job.stop_requested && job.kind == JobKind::Sync {
        ("Force Stop".to_owned(), JobAction::AskForce(job.id), false)
    } else if job.stop_requested {
        (format!("Stopping {label}…"), JobAction::Stop(job.id), true)
    } else {
        (format!("Stop {label}"), JobAction::Stop(job.id), false)
    };
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(job_button(
            entity,
            ("studio-job", job.id),
            text,
            disabled || unavailable,
            action,
        ))
        .child(div().text_sm().text_color(rgb(MUTED)).child(format!(
            "{}: {}",
            label,
            job.progress.phase.as_str().replace('_', " ")
        )))
}

fn force_confirmation(entity: &Entity<DashboardPane>, id: u64) -> Stateful<Div> {
    panel()
        .id("force-stop-confirmation")
        .role(Role::AlertDialog)
        .aria_label("Force stop this sync job?")
        .child("Force stop this sync job?")
        .child("The in-flight batch is aborted and stays unuploaded. Use Stop to finish it safely.")
        .child(
            div()
                .flex()
                .gap_2()
                .child(job_button(
                    entity,
                    "cancel-force-stop",
                    "Cancel",
                    false,
                    JobAction::CancelForce,
                ))
                .child(job_button(
                    entity,
                    "confirm-force-stop",
                    "Force Stop",
                    false,
                    JobAction::ConfirmForce(id),
                )),
        )
}

pub(super) fn panel() -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded_lg()
        .bg(rgb(PANEL))
}

fn styled_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    disabled: bool,
    primary: bool,
    action: impl Fn(&mut App) + 'static,
) -> Stateful<Div> {
    let label = label.into();
    let item = action_control(id, label.clone(), disabled, action)
        .px_2()
        .py_1()
        .rounded_md()
        .child(label);
    if primary && !disabled {
        item.bg(tone(Tone::Accent))
            .text_color(tone(Tone::OnAccent))
            .border_1()
            .border_color(tone(Tone::Accent))
            .hover(|style| style.border_color(tone(Tone::OnAccent)))
            .focus_visible(|style| style.border_color(tone(Tone::OnAccent)))
    } else {
        item.bg(rgb(0x0035_4257)).when(!disabled, |item| {
            item.hover(|style| style.bg(rgb(0x0049_6085)))
                .focus(|style| style.bg(rgb(0x0049_6085)))
        })
    }
}

fn chart_control(
    id: impl Into<ElementId>,
    label: &'static str,
    selected: bool,
    action: impl Fn(&mut App) + 'static,
) -> Button {
    Button::new(id)
        .small()
        .compact()
        .selected(selected)
        .label(label)
        .debug_selector(move || format!("dashboard-chart-{label}"))
        .on_click(move |_, _, cx| action(cx))
}

fn action_control(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    disabled: bool,
    action: impl Fn(&mut App) + 'static,
) -> Stateful<Div> {
    let item = div().id(id).role(Role::Button).aria_label(label);
    if disabled {
        item.text_color(tone(Tone::Disabled))
    } else {
        let action = Rc::new(action);
        let key_action = Rc::clone(&action);
        item.focusable()
            .tab_index(0)
            .cursor_pointer()
            .on_click(move |_: &ClickEvent, _, cx| action(cx))
            .on_key_down(move |event, _, cx| {
                if !event.is_held && matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    cx.stop_propagation();
                    key_action(cx);
                }
            })
    }
}

impl Render for DashboardPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let entity = cx.entity();
        let overview = self.overview.as_ref().map(|data| &data.summary);
        let wide = window.viewport_size().width >= px(1160.);
        let mut body = div().flex().flex_col().gap_4().p_5().child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(eyebrow("STUDIO OVERVIEW"))
                .child(
                    div()
                        .id("dashboard-heading")
                        .role(Role::Heading)
                        .text_size(px(28.))
                        .font_weight(gpui::FontWeight::BOLD)
                        .child("Dashboard"),
                ),
        );
        if let Some(app) = &self.app {
            if let Some(error) = &app.config_error {
                body = body.child(
                    Alert::new("dashboard-config-warning", error.clone())
                        .title("Configuration parse warning"),
                );
            }
            if !app.db_exists {
                body = body.child(library_setup(&entity));
            }
        }
        if let Some(error) = &self.overview_error {
            let entity = entity.clone();
            body = body.child(
                GroupBox::new()
                    .outline()
                    .id("dashboard-overview-error")
                    .child(
                        Alert::new("dashboard-read-error", error.clone())
                            .title("Could not load dashboard"),
                    )
                    .child(
                        div().flex().child(
                            Button::new("retry-dashboard")
                                .outline()
                                .label("Retry")
                                .on_click(move |_, _, cx| {
                                    entity.update(cx, Self::reload);
                                }),
                        ),
                    ),
            );
        }
        div()
            .id("dashboard-scroll")
            .size_full()
            .child(
                body.child(summary_cards(overview, self.app.as_ref(), &entity))
                    .child(
                        div()
                            .flex()
                            .gap_4()
                            .when(!wide, Styled::flex_col)
                            .child(self.chart(&entity).flex_1().min_w_0())
                            .child(
                                photo_status(overview, &entity)
                                    .when(wide, |status| status.w(px(318.)).flex_none()),
                            ),
                    )
                    .children(self.app.as_ref().map(render_activity)),
            )
            .overflow_y_scrollbar()
    }
}

impl DashboardPane {
    fn chart(&self, entity: &Entity<Self>) -> GroupBox {
        let ranges = RANGES.into_iter().enumerate().map(|(ix, range)| {
            let entity = entity.clone();
            chart_control(
                ("chart-range", ix),
                range.0,
                range == self.range,
                move |cx| {
                    entity.update(cx, |pane, cx| {
                        if pane.range != range {
                            pane.range = range;
                            pane.overview = None;
                            pane.load_overview(false, cx);
                        }
                    });
                },
            )
            .when(range == self.range, ButtonVariants::primary)
            .aria_selected(range == self.range)
        });
        let series = [
            ("Uploaded", true, self.show_uploaded),
            ("Filtered", false, self.show_filtered),
        ]
        .into_iter()
        .map(|(label, uploaded, visible)| {
            let entity = entity.clone();
            chart_control(format!("chart-series-{label}"), label, visible, move |cx| {
                entity.update(cx, |pane, cx| {
                    let show = if uploaded {
                        &mut pane.show_uploaded
                    } else {
                        &mut pane.show_filtered
                    };
                    *show = !*show;
                    cx.notify();
                });
            })
            .toggled(visible)
            .when(visible, |item| {
                item.child(div().w(px(7.)).h(px(7.)).rounded_md().bg(tone(if uploaded {
                    Tone::Success
                } else {
                    Tone::ChartFiltered
                })))
            })
        });
        let mut plot = GroupBox::new()
            .outline()
            .id("dashboard-upload-activity")
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(section_title("Upload activity"))
                    .child(div().flex().flex_wrap().gap_1().children(ranges)),
            )
            .child(div().flex().flex_wrap().gap_2().children(series));
        if self.overview_task.is_some() {
            plot = plot.child(
                div()
                    .id("chart-loading")
                    .role(Role::Status)
                    .child("Loading activity…"),
            );
        }
        if let Some(data) = &self.overview {
            plot = plot.child(render_uploads(
                &data.series.uploads_per_day,
                self.show_uploaded,
                self.show_filtered,
            ));
        }
        plot
    }
}

fn library_setup(entity: &Entity<DashboardPane>) -> GroupBox {
    let entity = entity.clone();
    GroupBox::new()
        .outline()
        .id("dashboard-library-setup")
        .child(
            Empty::new().header(
                EmptyHeader::new()
                    .title(EmptyTitle::new().child("Set up your library"))
                    .description(EmptyDescription::new().child(concat!(
                        "Save a local album profile first. Before uploading, use the CLI to ",
                        "bind its Google Photos destination and preview one album.",
                    ))),
            ),
        )
        .child(
            div().flex().justify_center().child(
                Button::new("dashboard-open-album-library")
                    .outline()
                    .label("Open album library")
                    .debug_selector(|| "dashboard-open-album-library".to_owned())
                    .on_click(move |_, _, cx| {
                        entity.update(cx, |_, cx| {
                            cx.emit(StudioRoute::Workspace(Workspace::Albums));
                        });
                    }),
            ),
        )
}

fn render_activity(app: &AppStateDto) -> GroupBox {
    let (sync, maintenance) = active_jobs(app);
    let mut output = GroupBox::new()
        .outline()
        .id("dashboard-studio-activity")
        .child(section_title("Studio activity"))
        .text_sm();
    for job in [sync, maintenance].into_iter().flatten() {
        output = output.child(
            div()
                .child(format!(
                    "{} · {}{}",
                    job.kind.display_label(),
                    job.progress.phase.as_str().replace('_', " "),
                    if job.dry_run { " · Preview" } else { "" },
                ))
                .child(job.progress.message.clone()),
        );
    }
    if let Some(outcome) = &app.last_outcome {
        output = output.child(
            div()
                .text_color(tone(if outcome.ok {
                    Tone::Success
                } else {
                    Tone::Danger
                }))
                .child(format!(
                    "Last job · {} · {}",
                    outcome.kind.display_label(),
                    outcome.summary
                ))
                .children(outcome.error.clone()),
        );
    }
    output.child(render_schedules(app))
}

fn render_schedules(app: &AppStateDto) -> Stateful<Div> {
    let watch = &app.live_watch;
    let schedule = &app.schedule;
    let config_valid = app.config_error.is_none();
    let watch_status = if !config_valid {
        "Live Feed Watch · Paused by configuration".to_owned()
    } else if watch.enabled {
        format!(
            "Live Feed Watch · {} · Every {} min",
            watch.state.display_label(),
            watch.interval_minutes
        )
    } else {
        "Live Feed Watch · Off".to_owned()
    };
    let sync_status = match (
        config_valid,
        schedule.auto_sync_enabled,
        schedule.next_sync_at.as_deref(),
    ) {
        (false, ..) => "Scheduled sync · Paused by configuration".to_owned(),
        (_, false, _) => "Scheduled sync · Off".to_owned(),
        (_, _, Some(due)) => format!("Next sync: {due}"),
        _ => "Scheduled sync · No next run available".to_owned(),
    };
    let cleanup_status = match (
        config_valid,
        schedule.auto_trash_enabled,
        schedule.cleanup_scope,
        schedule.next_trash_at.as_deref(),
    ) {
        (false, ..) => "Scheduled cleanup · Paused by configuration".to_owned(),
        (_, false, ..) => "Scheduled cleanup · Off".to_owned(),
        (_, _, None, _) => "Scheduled cleanup · Scope unavailable".to_owned(),
        (_, _, Some(scope), _) if scope.allowed_mode.is_none() => {
            "Scheduled cleanup · Blocked".to_owned()
        }
        (_, _, _, Some(due)) => format!("Next cleanup: {due}"),
        _ => "Scheduled cleanup · No next run available".to_owned(),
    };
    div()
        .id("dashboard-schedules")
        .debug_selector(|| "dashboard-schedules".to_owned())
        .role(Role::Group)
        .aria_label("Studio schedules")
        .flex()
        .flex_col()
        .gap_1()
        .min_w_0()
        .child(schedule_line("dashboard-watch-status", watch_status))
        .when(config_valid && watch.enabled, |rows| {
            rows.children(
                watch
                    .next_check_at
                    .as_ref()
                    .map(|due| schedule_line("dashboard-watch-next", format!("Next check: {due}"))),
            )
            .children(
                watch
                    .last_error
                    .as_ref()
                    .map(|error| schedule_line("dashboard-watch-error", error.clone())),
            )
        })
        .child(schedule_line("dashboard-sync-status", sync_status))
        .child(schedule_line("dashboard-cleanup-status", cleanup_status))
}

fn schedule_line(id: &'static str, text: String) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .child(gpui::Text::new("label".into(), text.into()))
}

fn summary_cards(
    summary: Option<&OverviewSummary>,
    app: Option<&AppStateDto>,
    entity: &Entity<DashboardPane>,
) -> Div {
    let blank = || "—".to_owned();
    let upload = summary.map_or_else(blank, |s| count(s, "uploaded").to_string());
    let upload_detail = summary.map_or_else(blank, |s| {
        format!(
            "{:.1} MiB · {} favorites · {}/{} live",
            s.uploaded_bytes.max(0) as f64 / 1_048_576.0,
            s.favorites,
            s.live.embedded,
            s.live.clips
        )
    });
    let pending = summary.map_or_else(blank, |s| count(s, "pending").to_string());
    let pending_detail = summary.map_or_else(blank, |s| {
        let eta = s
            .backlog
            .eta_days
            .map_or_else(blank, |days| format!("{days:.1}d"));
        format!(
            "{} retrying · {:.1}/day · ETA {eta}",
            s.pending.stuck, s.backlog.rate_per_day
        )
    });
    let filtered = summary.map_or_else(blank, |s| {
        s.photos_by_status
            .iter()
            .filter(|(key, _)| !matches!(key.as_str(), "uploaded" | "pending" | "trashed"))
            .map(|(_, value)| *value)
            .sum::<i64>()
            .to_string()
    });
    let failure_detail = summary.map_or_else(blank, |s| {
        format!(
            "{} failed photos · captions: {} applied, {} missing, {} errors",
            count(s, "failed"),
            s.captions.applied,
            s.captions.missing,
            s.captions.failed
        )
    });
    let albums = summary.map_or_else(
        || app.map_or_else(blank, |s| s.album_count.to_string()),
        |s| s.albums_total.to_string(),
    );
    let sources = summary.map_or_else(blank, |s| format!("{} source accounts", s.users_total));
    let metrics = [
        (
            "Uploaded",
            upload,
            upload_detail,
            Tone::Success,
            StudioRoute::PhotosStatus("uploaded".into()),
        ),
        (
            "Pending",
            pending,
            pending_detail,
            Tone::Accent,
            StudioRoute::PhotosStatus("pending".into()),
        ),
        (
            "Filtered & errors",
            filtered,
            failure_detail,
            Tone::Warning,
            StudioRoute::Workspace(Workspace::Issues),
        ),
        (
            "Albums",
            albums,
            sources,
            Tone::Text,
            StudioRoute::Workspace(Workspace::Albums),
        ),
    ];
    div()
        .flex()
        .flex_wrap()
        .gap_3()
        .children(
            metrics
                .into_iter()
                .map(|(label, value, detail, color, route)| {
                    route_control(
                        entity,
                        format!("metric-{label}"),
                        format!("{label}: {value}. {detail}"),
                        route,
                    )
                    .flex_1()
                    .min_w(px(168.))
                    .min_h(px(112.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(tone(Tone::Border))
                    .bg(tone(Tone::Surface))
                    .child(eyebrow(label))
                    .child(
                        div()
                            .text_size(px(25.))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(tone(color))
                            .child(value),
                    )
                    .child(div().text_sm().text_color(tone(Tone::Muted)).child(detail))
                }),
        )
}

fn section_title(label: &'static str) -> Div {
    div().font_weight(gpui::FontWeight::SEMIBOLD).child(label)
}

fn route_control(
    entity: &Entity<DashboardPane>,
    id: impl Into<ElementId>,
    label: String,
    route: StudioRoute,
) -> Stateful<Div> {
    let entity = entity.clone();
    action_control(id, label, false, move |cx| {
        entity.update(cx, |_, cx| cx.emit(route.clone()));
    })
    .hover(|style| style.bg(tone(Tone::Hover)))
    .focus(|style| style.bg(tone(Tone::Selected)))
    .focus_visible(|style| style.border_color(tone(Tone::Accent)))
}

fn count(summary: &OverviewSummary, key: &str) -> i64 {
    summary.photos_by_status.get(key).copied().unwrap_or(0)
}

fn photo_status(summary: Option<&OverviewSummary>, entity: &Entity<DashboardPane>) -> Div {
    let mut widget = card().child(section_title("Photo status"));
    let Some(summary) = summary else {
        return widget.child(
            div()
                .text_sm()
                .text_color(tone(Tone::Muted))
                .child("No status data yet."),
        );
    };
    let mut rows: Vec<_> = summary
        .photos_by_status
        .iter()
        .filter(|(_, count)| **count > 0)
        .map(|(key, count)| (key.as_str(), *count))
        .collect();
    for required in ["uploaded", "pending", "failed"] {
        if !rows.iter().any(|(key, _)| *key == required) {
            rows.push((required, 0));
        }
    }
    rows.sort_by_key(|(_, total)| Reverse(*total));
    widget = widget
        .child(
            div()
                .text_sm()
                .text_color(tone(Tone::Muted))
                .child(format!("{} total photos", summary.photos_total)),
        )
        .children(rows.into_iter().map(|(key, total)| {
            let percent = 100.0 * total as f64 / summary.photos_total.max(1) as f64;
            let share = if total > 0 && percent < 0.1 {
                "<0.1%".to_owned()
            } else {
                format!("{percent:.1}%")
            };
            let status = key.replace('_', " ");
            let state_tone = match key {
                "uploaded" => Tone::Success,
                "pending" => Tone::Accent,
                "failed" => Tone::Danger,
                _ => Tone::Muted,
            };
            route_control(
                entity,
                format!("photo-status-{key}"),
                format!("{status}: {total} ({share})"),
                StudioRoute::PhotosStatus(key.into()),
            )
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(tone(Tone::Surface))
            .text_sm()
            .child(div().text_color(tone(state_tone)).child(status))
            .child(
                div()
                    .flex_none()
                    .text_color(tone(Tone::Muted))
                    .child(format!("{total} · {share}")),
            )
        }));
    widget
}

fn visible_counts(bucket: &UploadBucket, uploaded: bool, filtered: bool) -> (i64, i64) {
    let stored = bucket.count.max(0);
    (
        if uploaded { stored } else { 0 },
        if filtered {
            bucket.processed.saturating_sub(stored).max(0)
        } else {
            0
        },
    )
}

fn render_uploads(buckets: &[UploadBucket], uploaded: bool, filtered: bool) -> Div {
    let peak = buckets
        .iter()
        .map(|bucket| {
            let (stored, removed) = visible_counts(bucket, uploaded, filtered);
            stored.saturating_add(removed)
        })
        .max()
        .unwrap_or(0);
    if peak == 0 {
        return div()
            .rounded_md()
            .bg(tone(Tone::Inset))
            .p_4()
            .text_sm()
            .text_color(tone(Tone::Muted))
            .child(if uploaded || filtered {
                "No activity in this range."
            } else {
                "Select Uploaded or Filtered to show activity."
            });
    }
    let scale = |n: i64| px(148.0 * n as f32 / peak as f32);
    let bars = buckets.iter().enumerate().map(|(ix, bucket)| {
        let (stored, removed) = visible_counts(bucket, uploaded, filtered);
        let label = format!(
            "{} · {} uploaded · {} filtered",
            bucket.day,
            bucket.count,
            bucket.processed.saturating_sub(bucket.count).max(0)
        );
        div()
            .id(("upload-bucket", ix))
            .role(Role::Image)
            .aria_label(label.clone())
            .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
            .flex_1()
            .flex()
            .flex_col()
            .justify_end()
            .h(px(148.0))
            .child(div().h(scale(removed)).bg(tone(Tone::ChartFiltered)))
            .child(div().h(scale(stored)).bg(tone(Tone::Success)))
    });
    let span = buckets
        .first()
        .zip(buckets.last())
        .map(|(first, last)| format!("{} to {}", first.day, last.day));
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .gap_1()
                .p_2()
                .rounded_md()
                .bg(tone(Tone::Inset))
                .border_1()
                .border_color(tone(Tone::Border))
                .children(bars),
        )
        .children(span.map(|label| div().text_xs().text_color(tone(Tone::Muted)).child(label)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::types::{AuthStatusDto, JobProgressDto, LiveWatchStatusDto, ScheduleDto};

    #[test]
    fn stop_keeps_job_identity_and_is_graceful_by_default() {
        let request = stop_request(42, false);
        assert_eq!((request.force, request.job_id), (false, Some(42)));
        let confirmed = stop_request(42, true);
        assert_eq!((confirmed.force, confirmed.job_id), (true, Some(42)));
    }

    fn fixture_app() -> AppStateDto {
        AppStateDto {
            active_job: None,
            maintenance_job: None,
            last_outcome: None,
            external_lock_holder: None,
            db_exists: false,
            db_path: String::new(),
            config_path: String::new(),
            config_error: None,
            auth: AuthStatusDto::default(),
            schedule: ScheduleDto::default(),
            live_watch: LiveWatchStatusDto::default(),
            album_count: 0,
            rev: 0,
            db_version: String::new(),
        }
    }

    #[test]
    fn stop_confirmation_does_not_follow_a_replaced_or_maintenance_job() {
        let mut app = fixture_app();
        let mut job = ActiveJobDto {
            id: 42,
            kind: JobKind::Sync,
            started_at: String::new(),
            stop_requested: false,
            dry_run: false,
            progress: JobProgressDto::default(),
        };
        assert!(can_start(&app));
        app.active_job = Some(job.clone());
        assert!(!can_start(&app));
        assert!(!can_force(&app, 42));
        job.stop_requested = true;
        app.active_job = Some(job.clone());
        assert!(can_force(&app, 42));
        job.id = 43;
        app.active_job = Some(job.clone());
        assert!(!can_force(&app, 42));
        job.kind = JobKind::Vacuum;
        app.active_job = None;
        app.maintenance_job = Some(job);
        assert!(!can_force(&app, 43));
        assert!(!can_start(&app));
    }

    // The 960 px Studio loses 172 px to its rail and 40 px to Dashboard
    // insets. Reserve another 18 px for the scrollbar.
    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    const COMPACT_ACTIVITY_WIDTH: f32 = 730.;

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    struct ActivityFixture(AppStateDto);

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    impl Render for ActivityFixture {
        fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
            let _palette = paint_scope(cx);
            div().size_full().p_3().child(
                div()
                    .debug_selector(|| "dashboard-activity-fixture".to_owned())
                    .w(px(COMPACT_ACTIVITY_WIDTH))
                    .child(render_activity(&self.0)),
            )
        }
    }

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    #[gpui::test]
    fn dashboard_activity_shows_independent_times_and_omits_blocked_runs(
        cx: &mut gpui::TestAppContext,
    ) {
        let result = check_dashboard_activity_schedules(cx);
        assert!(result.is_ok(), "{result:?}");
    }

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    fn check_dashboard_activity_schedules(cx: &mut gpui::TestAppContext) -> Result<(), String> {
        use crate::desktop::types::{CleanupScopeDto, LiveWatchState, ScheduledCleanup};

        const WATCH: &str = "2026-12-19 09:00:15";
        const SYNC: &str = "2026-12-19 10:00";
        const CLEANUP: &str = "2026-12-19 11:00";
        let mut app = fixture_app();
        app.db_exists = true;
        app.live_watch.enabled = true;
        app.live_watch.state = LiveWatchState::Watching;
        app.live_watch.next_check_at = Some(WATCH.to_owned());
        app.schedule.auto_sync_enabled = true;
        app.schedule.next_sync_at = Some(SYNC.to_owned());
        app.schedule.auto_trash_enabled = true;
        app.schedule.next_trash_at = Some(CLEANUP.to_owned());
        app.schedule.cleanup_scope = Some(CleanupScopeDto {
            configured_mode: ScheduledCleanup::ArchiveToTrash,
            allowed_mode: Some(ScheduledCleanup::ArchiveToTrash),
        });

        cx.update(gpui_component::init);
        let (activity, cx) = cx.add_window_view(|_, _| ActivityFixture(app));
        cx.simulate_resize(gpui::size(px(960.), px(560.)));
        cx.simulate_accessibility_activation();
        let next_sync = format!("Next sync: {SYNC}");
        check_activity_text(
            &activity_tree(cx)?,
            &[
                &format!("Next check: {WATCH}"),
                &next_sync,
                &format!("Next cleanup: {CLEANUP}"),
            ],
            &[],
        )?;
        check_activity_layout(cx)?;

        activity.update(cx, |fixture, cx| {
            fixture.0.live_watch.state = LiveWatchState::AuthExpired;
            fixture.0.live_watch.next_check_at = None;
            fixture.0.live_watch.last_error = Some("Watch needs a fresh login".to_owned());
            fixture.0.schedule.cleanup_scope = Some(CleanupScopeDto {
                configured_mode: ScheduledCleanup::ArchiveToTrash,
                allowed_mode: None,
            });
            cx.notify();
        });
        check_activity_text(
            &activity_tree(cx)?,
            &[
                "Watch needs a fresh login",
                &next_sync,
                "Scheduled cleanup · Blocked",
            ],
            &[WATCH, CLEANUP],
        )?;

        activity.update(cx, |fixture, cx| {
            fixture.0.schedule.cleanup_scope = None;
            fixture.0.schedule.next_sync_at = None;
            cx.notify();
        });
        check_activity_text(
            &activity_tree(cx)?,
            &[
                "Scheduled cleanup · Scope unavailable",
                "Scheduled sync · No next run available",
            ],
            &[CLEANUP],
        )?;

        activity.update(cx, |fixture, cx| {
            fixture.0.config_error = Some("Invalid synthetic settings".to_owned());
            fixture.0.live_watch.next_check_at = Some(WATCH.to_owned());
            fixture.0.schedule.next_sync_at = Some(SYNC.to_owned());
            cx.notify();
        });
        check_activity_text(
            &activity_tree(cx)?,
            &[
                "Scheduled sync · Paused by configuration",
                "Scheduled cleanup · Paused by configuration",
            ],
            &["Watch needs a fresh login", WATCH, SYNC, CLEANUP],
        )
    }

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    fn check_activity_text(tree: &str, expected: &[&str], absent: &[&str]) -> Result<(), String> {
        for &text in expected {
            if !tree.contains(text) {
                return Err(format!("Missing activity text {text:?}: {tree}"));
            }
        }
        for &text in absent {
            if tree.contains(text) {
                return Err(format!("Unexpected activity text {text:?}: {tree}"));
            }
        }
        Ok(())
    }

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    fn check_activity_layout(cx: &mut gpui::VisualTestContext) -> Result<(), String> {
        fn check(holds: bool, failure: impl FnOnce() -> String) -> Result<(), String> {
            holds.then_some(()).ok_or_else(failure)
        }

        let card = cx
            .debug_bounds("dashboard-activity-fixture")
            .ok_or("render the compact activity card")?;
        check(card.size.width == px(COMPACT_ACTIVITY_WIDTH), || {
            format!("Unexpected compact card bounds: {card:?}")
        })?;
        let area = cx
            .debug_bounds("dashboard-schedules")
            .ok_or("render the schedule rows")?;
        check(
            area.left() >= card.left() && area.right() <= card.right(),
            || format!("Schedule area {area:?} exceeds card {card:?}"),
        )?;
        let mut bottom = area.top();
        for selector in [
            "dashboard-watch-status",
            "dashboard-watch-next",
            "dashboard-sync-status",
            "dashboard-cleanup-status",
        ] {
            let row = cx
                .debug_bounds(selector)
                .ok_or_else(|| format!("render schedule row {selector}"))?;
            check(
                row.left() >= area.left() && row.right() <= area.right(),
                || format!("Schedule row {selector} at {row:?} exceeds area {area:?}"),
            )?;
            check(row.top() >= bottom, || {
                format!(
                    "Schedule row {selector} at {row:?} overlaps previous row ending at {bottom:?}"
                )
            })?;
            bottom = row.bottom();
        }
        check(bottom <= area.bottom(), || {
            format!("Last row ends at {bottom:?}, beyond schedule area {area:?}")
        })?;
        check(
            area.right() <= px(960.) && area.bottom() <= px(560.),
            || format!("Schedule area {area:?} exceeds the compact viewport"),
        )
    }

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    fn activity_tree(cx: &mut gpui::VisualTestContext) -> Result<String, &'static str> {
        cx.run_until_parked();
        cx.update(|window, app| {
            window.draw(app).clear(app);
            window
                .debug_a11y_tree_json()
                .ok_or("render the schedule accessibility tree")
        })
    }

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    #[gpui::test]
    fn kit_dashboard_chart_controls_keep_exact_range_and_independent_series(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::Modifiers;

        let home = tempfile::tempdir().expect("create an offline Studio home");
        let runtime = DesktopRuntime::with_credential_store(
            home.path().to_path_buf(),
            home.path().join("config.toml"),
            home.path().join("state.sqlite3"),
            Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        cx.update(gpui_component::init);
        let (pane, cx) = cx.add_window_view(|_, _| DashboardPane::new(runtime));
        cx.simulate_resize(gpui::size(px(960.), px(560.)));
        cx.run_until_parked();
        let toggle = |cx: &mut gpui::VisualTestContext, selector| {
            let bounds = cx.debug_bounds(selector).expect("render the chart control");
            cx.simulate_click(bounds.center(), Modifiers::default());
            cx.run_until_parked();
        };
        assert_eq!(
            pane.read_with(cx, |pane, _| (
                pane.range,
                pane.show_uploaded,
                pane.show_filtered
            )),
            (DEFAULT_RANGE, true, true),
        );
        toggle(cx, "dashboard-chart-Uploaded");
        assert_eq!(
            pane.read_with(cx, |pane, _| (
                pane.range,
                pane.show_uploaded,
                pane.show_filtered
            )),
            (DEFAULT_RANGE, false, true),
        );
        toggle(cx, "dashboard-chart-6D");
        assert_eq!(
            pane.read_with(cx, |pane, _| (
                pane.range,
                pane.show_uploaded,
                pane.show_filtered
            )),
            (("6D", 6, None), false, true),
        );
        toggle(cx, "dashboard-chart-Filtered");
        assert_eq!(
            pane.read_with(cx, |pane, _| (
                pane.range,
                pane.show_uploaded,
                pane.show_filtered
            )),
            (("6D", 6, None), false, false),
        );
        assert!(!home.path().join("config.toml").exists());
    }

    #[test]
    fn time_ranges_and_chart_toggles_keep_their_existing_meaning() {
        assert_eq!(RANGES[0], ("12H", 1, Some(12)));
        assert_eq!(RANGES[2], ("3D", 3, None));
        assert_eq!(RANGES[6], ("72D", 72, None));
        for (label, days, hours) in RANGES {
            let (keys, _, step_minutes) = w2g_db::uploads_axis(days, hours);
            assert_eq!(keys.len(), 24, "{label} must fill the 24-slot chart");
            let step_secs = step_minutes * 60;
            assert!(step_secs > 0);
            assert!(
                86_400 % step_secs == 0 || step_secs % 86_400 == 0,
                "{label} step must align to day boundaries",
            );
        }
        let bucket = UploadBucket {
            day: "2026-01-01".into(),
            count: 2,
            processed: 5,
        };
        for (uploaded, filtered, expected) in [
            (true, true, (2, 3)),
            (false, true, (0, 3)),
            (true, false, (2, 0)),
            (false, false, (0, 0)),
        ] {
            assert_eq!(visible_counts(&bucket, uploaded, filtered), expected);
        }
    }
}
