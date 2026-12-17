//! GPUI Dashboard and Studio-wide sync controls; all reads and job requests use the existing backend.

use std::cmp::Reverse;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::desktop::gpui_ui::theme::{paint_scope, rgb};
use gpui::{
    App, ClickEvent, Context, Div, ElementId, Entity, EventEmitter, IntoElement, ParentElement,
    Render, Role, SharedString, Stateful, Styled, Task, Window, div, prelude::*, px,
};
use w2g_core::net::sina_cdn::CdnClient;
use w2g_db::queries::{OverviewPayload, OverviewSummary, UploadBucket};

use super::{StudioRoute, Workspace, launcher::LauncherJob};
use crate::desktop::dashboard_cache::DashboardState;
use crate::desktop::runtime::DesktopRuntime;
use crate::desktop::types::{ActiveJobDto, AppStateDto, JobKind, SyncStartReq, SyncStopReq};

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
const FILTERED: u32 = 0x0077_98ed;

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
                buttons = buttons.child(job_button(
                    entity,
                    "studio-sync",
                    "Sync Now",
                    disabled || !can_start(app),
                    JobAction::Start,
                ));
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
    button(id, label, disabled, move |ctx| {
        entity.update(ctx, |pane, cx| pane.handle_job_action(action, cx));
    })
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

pub(super) fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    disabled: bool,
    action: impl Fn(&mut App) + 'static,
) -> Stateful<Div> {
    let label = label.into();
    let item = div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.clone())
        .px_2()
        .py_1()
        .rounded_md()
        .bg(rgb(0x0035_4257))
        .child(label);
    if disabled {
        item.text_color(rgb(MUTED))
    } else {
        let action = Rc::new(action);
        let key_action = Rc::clone(&action);
        item.focusable()
            .tab_index(0)
            .cursor_pointer()
            .hover(|style| style.bg(rgb(0x0049_6085)))
            .focus(|style| style.bg(rgb(0x0049_6085)))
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let entity = cx.entity();
        let summary = self.overview.as_ref().map(|data| &data.summary);
        let mut body = div().flex().flex_col().gap_3().p_3().child(
            div()
                .id("dashboard-heading")
                .role(Role::Heading)
                .text_xl()
                .child("Dashboard"),
        );
        if let Some(app) = &self.app {
            if let Some(error) = &app.config_error {
                body = body.child(
                    panel()
                        .text_color(rgb(0x00ff_9994))
                        .child("Configuration parse warning")
                        .child(error.clone()),
                );
            }
            if !app.db_exists {
                body =
                    body.child(panel().child(
                        "New workspace: Add albums in Albums and click Sync Now when ready.",
                    ));
            }
            body = body.child(render_activity(app));
        }
        if let Some(error) = &self.overview_error {
            let entity = entity.clone();
            body = body.child(
                panel()
                    .child(format!("Could not load dashboard: {error}"))
                    .child(button("retry-dashboard", "Retry", false, move |cx| {
                        entity.update(cx, Self::reload);
                    })),
            );
        }
        let summary = summary_cards(summary, self.app.as_ref(), &entity);
        div()
            .id("dashboard-scroll")
            .size_full()
            .overflow_y_scroll()
            .child(
                body.child(summary)
                    .child(self.chart(&entity))
                    .child(photo_status(
                        self.overview.as_ref().map(|data| &data.summary),
                        &entity,
                    )),
            )
    }
}

impl DashboardPane {
    fn chart(&self, entity: &Entity<Self>) -> Div {
        let ranges = RANGES.into_iter().enumerate().map(|(ix, range)| {
            let entity = entity.clone();
            button(("chart-range", ix), range.0, false, move |cx| {
                entity.update(cx, |pane, cx| {
                    if pane.range != range {
                        pane.range = range;
                        pane.overview = None;
                        pane.load_overview(false, cx);
                    }
                });
            })
            .aria_selected(range == self.range)
            .when(range == self.range, |item| item.bg(rgb(0x0049_6085)))
        });
        let series = [
            ("Uploaded", true, self.show_uploaded),
            ("Filtered", false, self.show_filtered),
        ]
        .into_iter()
        .map(|(label, uploaded, visible)| {
            let entity = entity.clone();
            button(format!("chart-series-{label}"), label, false, move |cx| {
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
            .aria_toggled(visible.into())
            .when(visible, |item| item.bg(rgb(0x0049_6085)))
        });
        let mut plot = panel()
            .child("Upload activity")
            .child(div().flex().flex_wrap().gap_1().children(ranges))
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

fn render_activity(app: &AppStateDto) -> Div {
    let (sync, maintenance) = active_jobs(app);
    let mut output = panel().child("Studio activity");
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
                .text_color(rgb(if outcome.ok { UPLOADED } else { 0x00ff_9994 }))
                .child(format!(
                    "Last job · {} · {}",
                    outcome.kind.display_label(),
                    outcome.summary
                ))
                .children(outcome.error.clone()),
        );
    }
    if app.live_watch.enabled {
        output = output
            .child(format!(
                "Live Feed Watch · {} · Every {} min",
                app.live_watch.state.display_label(),
                app.live_watch.interval_minutes
            ))
            .children(
                app.live_watch
                    .next_check_at
                    .as_ref()
                    .map(|due| format!("Next check: {due}")),
            )
            .children(app.live_watch.last_error.clone());
    } else {
        output = output.child(app.schedule.next_sync_at.as_ref().map_or_else(
            || "Manual sync".to_owned(),
            |due| format!("Next sync: {due}"),
        ));
    }
    output
}

fn summary_cards(
    summary: Option<&OverviewSummary>,
    app: Option<&AppStateDto>,
    entity: &Entity<DashboardPane>,
) -> Div {
    let upload = summary.map_or_else(
        || "—".into(),
        |s| {
            format!(
                "{} photos · {:.1} MiB · {} favorites · {}/{} live",
                count(s, "uploaded"),
                s.uploaded_bytes.max(0) as f64 / 1_048_576.0,
                s.favorites,
                s.live.embedded,
                s.live.clips
            )
        },
    );
    let pending = summary.map_or_else(
        || "—".into(),
        |s| {
            let eta = s
                .backlog
                .eta_days
                .map_or_else(|| "—".into(), |days| format!("{days:.1}d"));
            format!(
                "{} photos · {} retrying · {:.1}/day · ETA {eta}",
                count(s, "pending"),
                s.pending.stuck,
                s.backlog.rate_per_day
            )
        },
    );
    let failure = summary.map_or_else(
        || "—".into(),
        |s| {
            let filtered = s
                .photos_by_status
                .iter()
                .filter(|(key, _)| !matches!(key.as_str(), "uploaded" | "pending" | "trashed"))
                .map(|(_, value)| *value)
                .sum::<i64>();
            format!(
                "{filtered} filtered · {} failed · {} captioned · {} missing · {} caption errors",
                count(s, "failed"),
                s.captions.applied,
                s.captions.missing,
                s.captions.failed
            )
        },
    );
    let library = summary.map_or_else(
        || app.map_or_else(|| "—".into(), |s| format!("{} albums", s.album_count)),
        |s| format!("{} albums · {} accounts", s.albums_total, s.users_total),
    );
    let metrics = [
        (
            "Uploaded",
            upload,
            StudioRoute::PhotosStatus("uploaded".into()),
        ),
        (
            "Pending",
            pending,
            StudioRoute::PhotosStatus("pending".into()),
        ),
        (
            "Filtered & errors",
            failure,
            StudioRoute::Workspace(Workspace::Issues),
        ),
        (
            "Library",
            library,
            StudioRoute::Workspace(Workspace::Albums),
        ),
    ];
    div()
        .flex()
        .flex_wrap()
        .gap_2()
        .children(metrics.into_iter().map(|(label, value, route)| {
            let text = format!("{label} · {value}");
            route_button(entity, format!("metric-{label}"), text, route)
        }))
}

fn route_button(
    entity: &Entity<DashboardPane>,
    id: impl Into<ElementId>,
    label: String,
    route: StudioRoute,
) -> Stateful<Div> {
    let entity = entity.clone();
    button(id, label, false, move |cx| {
        entity.update(cx, |_, cx| cx.emit(route.clone()));
    })
}

fn count(summary: &OverviewSummary, key: &str) -> i64 {
    summary.photos_by_status.get(key).copied().unwrap_or(0)
}

fn photo_status(summary: Option<&OverviewSummary>, entity: &Entity<DashboardPane>) -> Div {
    let mut widget = panel().child("Photo status");
    let Some(summary) = summary else {
        return widget;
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
        .child(format!("{} total photos", summary.photos_total))
        .children(rows.into_iter().map(|(key, total)| {
            let percent = 100.0 * total as f64 / summary.photos_total.max(1) as f64;
            let share = if total > 0 && percent < 0.1 {
                "<0.1%".to_owned()
            } else {
                format!("{percent:.1}%")
            };
            route_button(
                entity,
                format!("photo-status-{key}"),
                format!("{} · {total} ({share})", key.replace('_', " ")),
                StudioRoute::PhotosStatus(key.into()),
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
        return div().text_color(rgb(MUTED)).child(if uploaded || filtered {
            "No activity in this range."
        } else {
            "Select Uploaded or Filtered to show activity."
        });
    }
    let scale = |n: i64| px(124.0 * n as f32 / peak as f32);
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
            .tooltip(move |_, cx| cx.new(|_| BucketTooltip(label.clone())).into())
            .flex_1()
            .flex()
            .flex_col()
            .justify_end()
            .h(px(124.0))
            .child(div().h(scale(removed)).bg(rgb(FILTERED)))
            .child(div().h(scale(stored)).bg(rgb(UPLOADED)))
    });
    let span = buckets
        .first()
        .zip(buckets.last())
        .map(|(first, last)| format!("{} to {}", first.day, last.day));
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(div().flex().gap_1().children(bars))
        .children(span)
}

struct BucketTooltip(String);

impl Render for BucketTooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        panel().child(self.0.clone())
    }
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

    #[test]
    fn stop_confirmation_does_not_follow_a_replaced_or_maintenance_job() {
        let mut app = AppStateDto {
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
        };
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
