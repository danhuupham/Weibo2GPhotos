//! GPUI Dashboard and Studio-wide sync controls; all reads and job requests use the existing backend.

use std::cmp::Reverse;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyWindowHandle, App, Context, Div, ElementId, Entity, EventEmitter, FocusHandle, IntoElement,
    KeyDownEvent, ParentElement, Render, Role, SharedString, Stateful, Styled, Task, Window, div,
    prelude::*, px,
};
use gpui_component::{
    ActiveTheme, Disableable, Icon, IconName, Selectable, Sizable, WindowExt as _,
    alert::Alert,
    button::{Button, ButtonGroup, ButtonVariants},
    chart::{BarChart, PieChart},
    dialog::{DialogFooter, DialogId},
    group_box::{GroupBox, GroupBoxVariants},
    h_flex,
    scroll::ScrollableElement,
    skeleton::Skeleton,
    spinner::Spinner,
    v_flex,
};
use w2g_core::net::sina_cdn::CdnClient;
use w2g_db::queries::{OverviewPayload, OverviewSummary, UploadBucket, upload_window_minutes};
use w2g_desktop::dashboard_cache::{DashboardState, cached_overview, remember_overview};
use w2g_desktop::runtime::DesktopRuntime;
use w2g_desktop::types::{
    ActiveJobDto, AppStateDto, ConnectionStatus, JobKind, SyncStartReq, SyncStopReq,
};
use w2g_studio_core::{
    input::{content_viewport, number},
    locale::{message, tr},
    notices::{NoticeEvent, NoticeLevel, NoticeSource, NoticeText, SyncAck},
    route::{LauncherJob, PHOTO_STATUSES, SettingsSection as Section, StudioRoute, Workspace},
    theme::{eyebrow, numeric_font_in, paint_scope, section_title},
    thumbnails::cdn_fetcher,
};

use crate::activity::{active_job_row, last_job_row};

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
pub mod test_support {
    pub const ALL_ALBUMS_SYNC_LABEL: &str = super::ALL_ALBUMS_SYNC_LABEL;
    pub use super::{can_start, stop_request};
}

const ALL_ALBUMS_SYNC_LABEL: &str = "Sync all albums";
pub const EXTERNAL_LIBRARY_LOCK_REASON: &str = "Library locked by another process";
pub const DEFAULT_RANGE: (&str, i64, Option<i64>) = ("3D", 3, None);
const RANGES: [(&str, i64, Option<i64>); 7] = [
    ("12H", 1, Some(12)),
    ("24H", 1, Some(24)),
    DEFAULT_RANGE,
    ("6D", 6, None),
    ("12D", 12, None),
    ("24D", 24, None),
    ("72D", 72, None),
];
pub const CHART_PLOT_HEIGHT: gpui::Pixels = px(444.);
pub const PHOTO_STATUS_HEIGHT: gpui::Pixels = px(186.);
pub const PHOTO_STATUS_ROW_HEIGHT: gpui::Pixels = px(31.);

type OverviewRead = Result<Arc<OverviewPayload>, String>;

struct ForceReview {
    job_id: u64,
    dialog: DialogId,
    window: AnyWindowHandle,
    scope: Option<FocusHandle>,
}

impl ForceReview {
    fn close_after_job_change(self, refresh_focus: &FocusHandle, cx: &mut App) {
        let _ = self.window.update(cx, |_, window, cx| {
            let previous = window.focused(cx);
            let owned_focus = self.scope.as_ref().is_some_and(|scope| {
                scope.is_focused(window) || scope.contains_focused(window, cx)
            });
            window.close_dialog_by_id(self.dialog, cx);
            if owned_focus
                && !window.has_active_dialog(cx)
                && !window.has_active_sheet(cx)
                && refresh_focus.is_rendered(window)
            {
                // The job's trigger is disappearing. Use the mounted,
                // non-destructive Refresh control instead of the old button.
                refresh_focus.focus(window, cx);
            } else if !owned_focus
                && let Some(previous) =
                    previous.filter(|focus| focus.is_rendered(window) && !focus.is_focused(window))
            {
                // Kit restores the opening trigger when closing the top
                // dialog. Keep focus that had already moved away.
                previous.focus(window, cx);
            }
        });
    }
}

struct ForceTrigger {
    job_id: u64,
    focus: FocusHandle,
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
pub type RecordedStops = Rc<std::cell::RefCell<Vec<SyncStopReq>>>;

pub struct DashboardPane {
    runtime: DesktopRuntime,
    pub app: Option<AppStateDto>,
    cache: Option<DashboardState>,
    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    pub overview: Option<Arc<OverviewPayload>>,
    #[cfg(not(all(debug_assertions, feature = "gpui-ui-test")))]
    overview: Option<Arc<OverviewPayload>>,
    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    pub overview_error: Option<String>,
    #[cfg(not(all(debug_assertions, feature = "gpui-ui-test")))]
    overview_error: Option<String>,
    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    pub state_task: Option<Task<()>>,
    #[cfg(not(all(debug_assertions, feature = "gpui-ui-test")))]
    state_task: Option<Task<()>>,
    state_pending: bool,
    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    pub overview_task: Option<Task<()>>,
    #[cfg(not(all(debug_assertions, feature = "gpui-ui-test")))]
    overview_task: Option<Task<()>>,
    pending_overview: Option<bool>,
    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    pub overview_db_version: Option<String>,
    #[cfg(not(all(debug_assertions, feature = "gpui-ui-test")))]
    overview_db_version: Option<String>,
    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    pub action_task: Option<Task<()>>,
    #[cfg(not(all(debug_assertions, feature = "gpui-ui-test")))]
    action_task: Option<Task<()>>,
    force_review: Option<ForceReview>,
    force_trigger: Option<ForceTrigger>,
    pub refresh_focus: FocusHandle,
    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    pub recorded_stops: Option<RecordedStops>,
    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    pub range: (&'static str, i64, Option<i64>),
    #[cfg(not(all(debug_assertions, feature = "gpui-ui-test")))]
    range: (&'static str, i64, Option<i64>),
}

impl std::fmt::Debug for DashboardPane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DashboardPane")
            .field("has_app", &self.app.is_some())
            .field("range", &self.range)
            .finish_non_exhaustive()
    }
}

impl EventEmitter<StudioRoute> for DashboardPane {}
impl EventEmitter<NoticeEvent> for DashboardPane {}

impl DashboardPane {
    #[must_use]
    pub fn new(runtime: DesktopRuntime, cx: &App) -> Self {
        let cache = runtime
            .is_demo()
            .then(|| DashboardState::new(runtime.db_path().to_path_buf(), cdn_fetcher(&runtime)));
        Self {
            runtime,
            app: None,
            cache,
            overview: None,
            overview_error: None,
            state_task: None,
            state_pending: false,
            overview_task: None,
            pending_overview: None,
            overview_db_version: None,
            action_task: None,
            force_review: None,
            force_trigger: None,
            refresh_focus: cx.focus_handle().tab_stop(true),
            #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
            recorded_stops: None,
            range: DEFAULT_RANGE,
        }
    }

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    #[must_use]
    pub const fn has_loaded_state(&self) -> bool {
        self.app.is_some()
    }

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    pub fn apply_snapshot_for_test(&mut self, snapshot: AppStateDto, cx: &mut Context<'_, Self>) {
        self.apply_snapshot(snapshot, cx);
    }

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    pub fn load_overview_for_test(&mut self, force: bool, cx: &mut Context<'_, Self>) {
        self.load_overview(force, cx);
    }

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    pub fn handle_start_sync_for_test(&mut self, cx: &mut Context<'_, Self>) {
        self.handle_job_action(JobAction::Start, cx);
    }

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    pub fn confirm_force_stop_for_test(
        &mut self,
        dialog: DialogId,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.confirm_force_stop(dialog, window, cx);
    }

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    #[must_use]
    pub fn force_trigger_focus_for_test(&self) -> Option<FocusHandle> {
        self.force_trigger
            .as_ref()
            .map(|trigger| trigger.focus.clone())
    }

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    #[must_use]
    pub fn force_review_dialog_id(&self) -> Option<DialogId> {
        self.force_review.as_ref().map(|review| review.dialog)
    }

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    #[must_use]
    pub fn force_trigger_focus(&self) -> Option<FocusHandle> {
        self.force_trigger
            .as_ref()
            .map(|trigger| trigger.focus.clone())
    }

    pub fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        if self.state_task.is_some() {
            self.state_pending = true;
            return;
        }
        if self.app.is_none() {
            // The overview does not depend on the app snapshot, so do not make the
            // first content wait for it.
            self.load_overview(false, cx);
        }
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move { runtime.app_state_sync() });
        self.state_task = Some(cx.spawn(async move |this, cx| {
            let snapshot = task.await;
            let _ = this.update(cx, |pane, cx| pane.apply_snapshot(snapshot, cx));
        }));
    }

    fn apply_snapshot(&mut self, snapshot: AppStateDto, cx: &mut Context<'_, Self>) {
        let outcome_changed = self
            .app
            .as_ref()
            .is_some_and(|previous| previous.last_outcome != snapshot.last_outcome);
        let db_changed = self.overview_db_version.as_deref() != Some(snapshot.db_version.as_str());
        let idle = snapshot.active_job.is_none() && snapshot.maintenance_job.is_none();
        let abandoned_review = self
            .force_review
            .take_if(|review| !can_force(&snapshot, review.job_id));
        let stopping = active_jobs(&snapshot)
            .0
            .filter(|job| job.stop_requested)
            .map(|job| job.id);
        if self.force_trigger.as_ref().map(|trigger| trigger.job_id) != stopping {
            self.force_trigger = stopping.map(|job_id| ForceTrigger {
                job_id,
                focus: cx.focus_handle().tab_stop(true),
            });
        }
        if let Some(review) = abandoned_review {
            review.close_after_job_change(&self.refresh_focus, cx);
        }
        self.app = Some(snapshot);
        self.state_task = None;
        if overview_due(outcome_changed, db_changed, idle) {
            self.load_overview(outcome_changed, cx);
        }
        if std::mem::take(&mut self.state_pending) {
            self.refresh(cx);
        }
        cx.notify();
    }

    pub fn reload(&mut self, cx: &mut Context<'_, Self>) {
        self.refresh(cx);
        self.load_overview(true, cx);
    }

    fn load_overview(&mut self, force: bool, cx: &mut Context<'_, Self>) {
        if self.overview_task.is_some() {
            self.pending_overview = Some(force || self.pending_overview == Some(true));
            return;
        }
        self.overview_error = None;
        self.overview_db_version = self.app.as_ref().map(|app| app.db_version.clone());
        let range = self.range;
        let (_, days, hours) = range;
        let db = self.runtime.db_path().to_path_buf();
        let cache_path = self.runtime.dashboard_cache_path();
        if !force && self.overview.is_none() {
            // Paint the previous payload instead of a skeleton; the fresh query
            // below always replaces it.
            self.overview = cached_overview(&cache_path, &db, upload_window_minutes(days, hours));
        }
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
                    if let Ok(payload) = &data {
                        remember_overview(&cache_path, payload);
                    }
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

    fn overview_loading(&self) -> bool {
        self.overview.is_none()
            && self.overview_error.is_none()
            && (self.overview_task.is_some() || (self.app.is_none() && self.state_task.is_some()))
    }

    fn compact_connections(
        &self,
        on_open_accounts: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
        cx: &App,
    ) -> Div {
        let dot = self.app.as_ref().and_then(|app| {
            let checking = matches!(app.auth.weibo_status, ConnectionStatus::Checking)
                || matches!(app.auth.gp_auth_status, ConnectionStatus::Checking);
            if checking {
                return None;
            }
            let attention = !matches!(
                app.auth.weibo_status,
                ConnectionStatus::Configured | ConnectionStatus::Visitor
            ) || !matches!(app.auth.gp_auth_status, ConnectionStatus::Configured);
            Some(if attention {
                cx.theme().warning
            } else {
                cx.theme().success
            })
        });
        let status_summary = self.app.as_ref().map_or_else(
            || tr("Checking Studio status…").to_owned(),
            |app| {
                message(
                    "Weibo: {} · Google Photos: {}",
                    &[
                        &tr(app.auth.weibo_status.label()),
                        &tr(app.auth.gp_auth_status.label()),
                    ],
                )
            },
        );
        let hover = cx.theme().sidebar_accent;
        let tooltip_text = status_summary.clone();
        // Keep the toolbar's Tab order stable. Accounts is also in Settings and Quick Launcher.
        v_flex()
            .w_full()
            .items_center()
            .pt_2()
            .border_t_1()
            .border_color(cx.theme().sidebar_border)
            .child(
                h_flex()
                    .id("rail-connections-compact")
                    .role(Role::Button)
                    .aria_label(format!("{}: {status_summary}", tr("Accounts")))
                    .h_8()
                    .px_1p5()
                    .gap_1()
                    .justify_center()
                    .rounded_md()
                    .hover(move |style| style.bg(hover))
                    .tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(tooltip_text.clone())
                            .build(window, cx)
                    })
                    .on_click(on_open_accounts)
                    .child(Icon::new(IconName::Network).size_4())
                    .children(dot.map(|color| div().size_1p5().rounded_full().bg(color))),
            )
    }

    pub fn connections(
        &self,
        compact: bool,
        on_open_accounts: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
        cx: &App,
    ) -> Div {
        if compact {
            return self.compact_connections(on_open_accounts, cx);
        }
        let hover = cx.theme().sidebar_accent;
        let mut trigger = v_flex()
            .id("rail-connections")
            .role(Role::Button)
            .aria_label(tr("Accounts"))
            .w_full()
            .gap_1p5()
            .px_1p5()
            .py_2()
            .rounded_md()
            .hover(move |style| style.bg(hover))
            .on_click(on_open_accounts)
            .text_xs()
            .child(
                h_flex()
                    .justify_between()
                    .child(eyebrow(tr("Connections"), cx))
                    .child(
                        Icon::new(IconName::ChevronRight)
                            .size_3()
                            .text_color(cx.theme().muted_foreground),
                    ),
            );
        if let Some(app) = &self.app {
            for (name, status) in [
                ("Weibo", app.auth.weibo_status),
                (tr("Google Photos"), app.auth.gp_auth_status),
            ] {
                let color = match status {
                    ConnectionStatus::Configured => cx.theme().success,
                    ConnectionStatus::Checking | ConnectionStatus::Visitor => {
                        cx.theme().muted_foreground
                    }
                    _ => cx.theme().warning,
                };
                trigger = trigger.child(
                    h_flex()
                        .justify_between()
                        .gap_1()
                        .child(div().truncate().child(name))
                        .child(
                            h_flex()
                                .gap_1()
                                .flex_none()
                                .child(div().size_1p5().rounded_full().bg(color))
                                .child(div().text_color(color).child(tr(status.label()))),
                        ),
                );
            }
        }
        let mut footer = v_flex()
            .w_full()
            .gap_1()
            .pt_2()
            .border_t_1()
            .border_color(cx.theme().sidebar_border)
            .child(trigger);
        if let Some(bytes) = self.overview.as_ref().and_then(|data| data.db_size_bytes) {
            footer = footer.child(
                h_flex()
                    .justify_between()
                    .px_1p5()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr("Database"))
                    .child(numeric_font_in(div().child(storage_size(bytes)), cx)),
            );
        }
        footer
    }

    pub fn controls(entity: &Entity<Self>, cx: &App) -> Div {
        let pane = entity.read(cx);
        let mut controls = div().min_w_0().flex().flex_col().gap_2();
        if let Some(app) = &pane.app {
            let disabled = pane.action_task.is_some() || pane.force_review.is_some();
            let (sync, maintenance) = active_jobs(app);
            let mut buttons = div().flex().flex_wrap().gap_2();
            if let Some(job) = maintenance {
                buttons = buttons.child(stop_control(
                    entity,
                    job,
                    disabled,
                    pane.force_trigger.as_ref(),
                    cx,
                ));
            }
            if let Some(job) = sync {
                buttons = buttons.child(stop_control(
                    entity,
                    job,
                    disabled,
                    pane.force_trigger.as_ref(),
                    cx,
                ));
            } else {
                buttons = buttons.child(
                    job_button(
                        entity,
                        "studio-sync",
                        tr(ALL_ALBUMS_SYNC_LABEL),
                        disabled || !can_start(app),
                        JobAction::Start,
                    )
                    .when(app.external_lock_holder.is_some(), |button| {
                        button.tooltip(tr(EXTERNAL_LIBRARY_LOCK_REASON))
                    })
                    .debug_selector(|| ALL_ALBUMS_SYNC_LABEL.to_owned()),
                );
            }
            controls = controls.child(buttons);
        } else {
            // The toolbar can be shown alongside another loader. Keep its block static.
            controls = controls.child(
                div()
                    .id("studio-controls-loading")
                    .debug_selector(|| "studio-controls-loading".to_owned())
                    .role(Role::Status)
                    .aria_label(tr("Checking Studio status…"))
                    .w(px(136.))
                    .max_w_full()
                    .h(px(32.))
                    .rounded_md()
                    .bg(cx.theme().skeleton),
            );
        }
        controls
    }

    #[must_use]
    pub fn launcher_job(&self) -> Option<LauncherJob> {
        let app = self.app.as_ref()?;
        if self.action_task.is_some() || self.force_review.is_some() {
            return None;
        }
        if let Some(sync) = active_jobs(app).0 {
            return (!sync.stop_requested).then_some(LauncherJob::StopSync { job_id: sync.id });
        }
        can_start(app).then_some(LauncherJob::FullSync)
    }

    pub fn run_launcher_job(&mut self, action: LauncherJob, cx: &mut Context<'_, Self>) {
        if self.launcher_job() != Some(action) {
            return;
        }
        let job_action = match action {
            LauncherJob::FullSync => JobAction::Start,
            LauncherJob::StopSync { job_id } => JobAction::Stop(job_id, JobKind::Sync),
        };
        self.handle_job_action(job_action, cx);
    }

    fn handle_job_action(&mut self, action: JobAction, cx: &mut Context<'_, Self>) {
        if self.action_task.is_some() || self.force_review.is_some() {
            return;
        }
        match action {
            JobAction::Start => {
                if self.app.as_ref().is_some_and(can_start) {
                    self.run_job(None, SyncAck::Started, cx);
                }
            }
            JobAction::Stop(id, kind) => {
                let ack = if kind == JobKind::Sync {
                    SyncAck::FinishingBatch
                } else {
                    SyncAck::StoppingMaintenance
                };
                self.run_job(Some(stop_request(id, false)), ack, cx);
            }
        }
        cx.notify();
    }

    fn open_force_review(&mut self, job_id: u64, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(trigger) = self
            .force_trigger
            .as_ref()
            .filter(|trigger| trigger.job_id == job_id)
        else {
            return;
        };
        if self.action_task.is_some()
            || self.force_review.is_some()
            || !self.app.as_ref().is_some_and(|app| can_force(app, job_id))
            || window.has_active_dialog(cx)
        {
            return;
        }
        // Kit buttons don't take focus on pointer down. Explicitly focus the
        // real trigger so the modal can return there for either input path.
        trigger.focus.focus(window, cx);
        let pane = cx.weak_entity();
        // The builder and button handlers outlive this event. Use the identity
        // returned by Kit, not just the job ID, to reject a replaced review.
        let dialog = Rc::new(std::cell::Cell::new(None));
        let id = Rc::clone(&dialog);
        let handle = window.open_alert_dialog(cx, move |alert, _, _| {
            let cancel = {
                let pane = pane.clone();
                let id = Rc::clone(&id);
                move |window: &mut Window, cx: &mut App| {
                    if let Some(dialog) = id.get() {
                        let _ = pane.update(cx, |pane, cx| {
                            let _ = pane.close_force_review(dialog, window, cx);
                        });
                    }
                }
            };
            let escape = cancel.clone();
            let confirm_pane = pane.clone();
            let confirm_dialog = Rc::clone(&id);
            alert
                .title(tr("Force stop this sync job?"))
                .description(tr(
                    "The in-flight batch is aborted and stays unuploaded. Use Stop to finish it safely.",
                ))
                // Kit binds any bare Enter in its Dialog context to Confirm.
                // Here the focused button owns Enter/Space and checks both
                // key edges; Cancel is the first focus stop. Escape is local.
                .keyboard(false)
                .footer(DialogFooter::new().child(
                    h_flex()
                        .id("force-stop-actions")
                        .gap_2()
                        .on_key_down(move |event: &KeyDownEvent, window, cx| {
                            if event.is_held
                                || event.keystroke.modifiers.modified()
                                || event.keystroke.key != "escape"
                            {
                                return;
                            }
                            cx.stop_propagation();
                            escape(window, cx);
                        })
                        .child(
                            Button::new("cancel-force-stop")
                                .label(tr("Cancel"))
                                .on_click(move |_, window, cx| cancel(window, cx)),
                        )
                        .child(
                            Button::new("confirm-force-stop")
                                .danger()
                                .label(tr("Force Stop"))
                                .on_click(move |_, window, cx| {
                                    if let Some(dialog) = confirm_dialog.get() {
                                        let _ = confirm_pane.update(cx, |pane, cx| {
                                            pane.confirm_force_stop(dialog, window, cx);
                                        });
                                    }
                                }),
                        ),
                ))
        });
        dialog.set(Some(handle));
        self.force_review = Some(ForceReview {
            job_id,
            dialog: handle,
            window: window.window_handle(),
            scope: window.focused(cx).filter(|focus| *focus != trigger.focus),
        });
        cx.notify();
    }

    fn close_force_review(
        &mut self,
        dialog: DialogId,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Option<u64> {
        let review = self
            .force_review
            .take_if(|review| review.dialog == dialog)?;
        window.close_dialog_by_id(dialog, cx);
        cx.notify();
        Some(review.job_id)
    }

    fn confirm_force_stop(
        &mut self,
        dialog: DialogId,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(id) = self.close_force_review(dialog, window, cx) else {
            return;
        };
        if self.action_task.is_none() && self.app.as_ref().is_some_and(|app| can_force(app, id)) {
            self.run_job(Some(stop_request(id, true)), SyncAck::ForceRequested, cx);
        }
    }

    fn run_job(&mut self, stop: Option<SyncStopReq>, ack: SyncAck, cx: &mut Context<'_, Self>) {
        #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
        if let (Some(stop), Some(recorded)) = (&stop, &self.recorded_stops) {
            recorded.borrow_mut().push(stop.clone());
            return;
        }
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move {
            let response = match stop {
                Some(req) => runtime.stop_sync_sync(&req),
                None => runtime.start_sync_sync(&SyncStartReq::default()),
            };
            response.map(|_| ()).map_err(|error| error.message)
        });
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |pane, cx| {
                cx.emit(match result {
                    Ok(()) => NoticeEvent::Show(
                        NoticeSource::Sync,
                        NoticeLevel::Success,
                        NoticeText::SyncAccepted(ack),
                    ),
                    Err(detail) => {
                        NoticeEvent::Show(NoticeSource::Sync, NoticeLevel::Error, detail.into())
                    }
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
    Stop(u64, JobKind),
}

#[must_use]
pub fn job_phase(job: &ActiveJobDto) -> String {
    if job.stop_requested {
        tr("stopping").to_owned()
    } else {
        tr(&job.progress.phase.as_str().replace('_', " ")).to_owned()
    }
}

#[must_use]
pub fn active_jobs(app: &AppStateDto) -> (Option<&ActiveJobDto>, Option<&ActiveJobDto>) {
    let active = app.active_job.as_ref();
    (
        active.filter(|job| job.kind == JobKind::Sync),
        app.maintenance_job
            .as_ref()
            .or_else(|| active.filter(|job| job.kind != JobKind::Sync)),
    )
}

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[must_use]
pub fn can_start(app: &AppStateDto) -> bool {
    let (sync, maintenance) = active_jobs(app);
    sync.is_none()
        && app.external_lock_holder.is_none()
        && !maintenance.is_some_and(|job| job.kind == JobKind::Vacuum)
}

#[cfg(not(all(debug_assertions, feature = "gpui-ui-test")))]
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

#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
#[must_use]
pub const fn stop_request(id: u64, force: bool) -> SyncStopReq {
    SyncStopReq {
        force,
        job_id: Some(id),
    }
}

#[cfg(not(all(debug_assertions, feature = "gpui-ui-test")))]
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
) -> Button {
    let entity = entity.clone();
    Button::new(id)
        .label(label)
        .when(matches!(action, JobAction::Start), |item| {
            item.primary().icon(IconName::RefreshCw)
        })
        .disabled(disabled)
        .on_click(move |_, _, cx| {
            entity.update(cx, |pane, cx| pane.handle_job_action(action, cx));
        })
}

fn stop_control(
    entity: &Entity<DashboardPane>,
    job: &ActiveJobDto,
    disabled: bool,
    force_trigger: Option<&ForceTrigger>,
    cx: &App,
) -> Div {
    let label = tr(job.kind.display_label());
    let id = ("studio-job", job.id);
    let button = if job.stop_requested && job.kind == JobKind::Sync {
        let pane = entity.downgrade();
        let job_id = job.id;
        Button::new(id)
            .label(format!("{}…", tr("Force Stop")))
            .when_some(
                force_trigger.filter(|trigger| trigger.job_id == job_id),
                |button, trigger| button.track_focus(&trigger.focus),
            )
            .disabled(disabled)
            .debug_selector(|| "force-stop-trigger".to_owned())
            .on_click(move |_, window, cx| {
                let _ = pane.update(cx, |pane, cx| pane.open_force_review(job_id, window, cx));
            })
    } else {
        let text = if job.stop_requested {
            message("Stopping {}…", &[&label])
        } else {
            message("Stop {}", &[&label])
        };
        job_button(
            entity,
            id,
            text,
            disabled || job.stop_requested,
            JobAction::Stop(job.id, job.kind),
        )
    };
    h_flex()
        .gap_2()
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(format!("{}: {}", label, job_phase(job))),
        )
        .child(button)
}

/// Reload the overview after a job outcome, or once an idle snapshot shows the
/// database changed - never while a job keeps rewriting it. The first load is
/// started in parallel by `DashboardPane::refresh`.
const fn overview_due(outcome_changed: bool, db_changed: bool, idle: bool) -> bool {
    outcome_changed || (db_changed && idle)
}

impl Render for DashboardPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let entity = cx.entity();
        let overview = self.overview.as_ref().map(|data| &data.summary);
        let loading = self.overview_loading();
        let placeholder = cx.theme().skeleton;
        let width = content_viewport(window).width;
        let wide = width >= px(900.);
        let is_new = self.app.as_ref().is_some_and(|app| !app.db_exists);
        let mut body = v_flex().gap_4().px_5().pt_4().pb_5();
        if let Some(app) = &self.app {
            if let Some(error) = &app.config_error {
                body = body.child(
                    Alert::warning("dashboard-config-warning", error.clone())
                        .title(tr("Configuration parse warning")),
                );
            }
            if is_new
                || (app.album_count == 0
                    && app.config_error.is_none()
                    && overview.is_some_and(|s| s.photos_total == 0))
            {
                body = body.child(library_setup(&entity, app, cx));
            }
        }
        if let Some(error) = &self.overview_error {
            let entity = entity.clone();
            body = body.child(
                v_flex()
                    .id("dashboard-overview-error")
                    .gap_2()
                    .child(
                        Alert::error("dashboard-read-error", error.clone())
                            .title(tr("Could not load dashboard")),
                    )
                    .child(
                        div().flex().child(
                            Button::new("retry-dashboard")
                                .outline()
                                .label(tr("Retry"))
                                .debug_selector(|| "dashboard-retry-overview".to_owned())
                                .on_click(move |_, _, cx| {
                                    entity.update(cx, Self::reload);
                                }),
                        ),
                    ),
            );
        }
        div()
            .id("dashboard-scroll")
            .debug_selector(|| "dashboard-workspace".into())
            .size_full()
            .child(body.when(!is_new, |body| {
                body.child(summary_cards(
                    overview,
                    self.app.as_ref(),
                    loading.then_some(placeholder),
                    &entity,
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .gap_4()
                        .when_else(wide, Styled::items_stretch, Styled::flex_col)
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(self.chart(&entity, cx).flex_1()),
                        )
                        .child(
                            photo_status(overview, loading, placeholder, &entity, cx)
                                .when(wide, |status| {
                                    status.w(gpui::relative(0.34)).min_w(px(300.)).flex_none()
                                }),
                        ),
                )
            }))
            .overflow_y_scrollbar()
    }
}

impl DashboardPane {
    fn chart(&self, entity: &Entity<Self>, cx: &App) -> GroupBox {
        let range_pane = entity.clone();
        let ranges = ButtonGroup::new("dashboard-chart-ranges")
            .small()
            .compact()
            .outline()
            .children(RANGES.into_iter().enumerate().map(|(ix, range)| {
                Button::new(("chart-range", ix))
                    .label(range.0)
                    .selected(range == self.range)
                    .aria_selected(range == self.range)
                    .debug_selector(move || format!("dashboard-chart-{}", range.0))
            }))
            .on_click(move |indices, _, cx| {
                if let Some(range) = indices.first().and_then(|&ix| RANGES.get(ix)).copied() {
                    range_pane.update(cx, |pane, cx| {
                        if pane.range != range {
                            pane.range = range;
                            pane.overview = None;
                            pane.load_overview(false, cx);
                            cx.notify();
                        }
                    });
                }
            });
        let mut plot = GroupBox::new()
            .outline()
            .id("dashboard-upload-activity")
            .h_full()
            .content_style(gpui::StyleRefinement::default().gap_3().flex_1())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(upload_activity_heading(
                        self.overview.is_some() && self.overview_task.is_some(),
                        cx,
                    ))
                    .child(ranges),
            );
        if self.overview_loading() {
            plot = plot.child(
                div()
                    .id("chart-loading")
                    .debug_selector(|| "chart-loading".to_owned())
                    .role(Role::Status)
                    .aria_label(tr("Loading activity…"))
                    .w_full()
                    .child(Skeleton::new().h(CHART_PLOT_HEIGHT).rounded_md()),
            );
        }
        if let Some(data) = &self.overview {
            plot = plot.child(render_uploads(&data.series.uploads_per_day, cx));
        }
        plot
    }
}

fn library_setup_step(
    index: &'static str,
    done: bool,
    title: &'static str,
    detail: String,
    cx: &App,
) -> Div {
    let fill = if done {
        cx.theme().success.opacity(0.14)
    } else {
        cx.theme().secondary
    };
    let ink = if done {
        cx.theme().success
    } else {
        cx.theme().foreground
    };
    h_flex()
        .flex_1()
        .min_w(px(220.))
        .items_start()
        .gap_3()
        .p_3()
        .rounded_md()
        .border_1()
        .border_color(cx.theme().border)
        .child(
            h_flex()
                .size_6()
                .flex_none()
                .justify_center()
                .rounded_full()
                .bg(fill)
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(ink)
                .when_else(
                    done,
                    |badge| {
                        badge
                            .debug_selector(move || format!("dashboard-setup-done-{index}"))
                            .child(Icon::new(IconName::Check).size_3p5())
                    },
                    |badge| badge.child(index),
                ),
        )
        .child(
            v_flex()
                .min_w_0()
                .gap_0p5()
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(detail),
                ),
        )
}

fn library_setup(entity: &Entity<DashboardPane>, app: &AppStateDto, cx: &App) -> GroupBox {
    let accounts_ready = app.auth.weibo_ok && app.auth.gp_auth_ok;
    let albums_ready = app.album_count > 0;
    let setup = entity.clone();
    let entity = entity.clone();
    let accounts_detail = message(
        "Weibo: {} · Google Photos: {}",
        &[
            &tr(app.auth.weibo_status.label()),
            &tr(app.auth.gp_auth_status.label()),
        ],
    );
    let albums_btn = Button::new("dashboard-open-album-library")
        .icon(IconName::FolderOpen)
        .label(tr("Open album library"))
        .debug_selector(|| "dashboard-open-album-library".to_owned())
        .when_else(accounts_ready, ButtonVariants::primary, Button::outline)
        .on_click(move |_, _, cx| {
            entity.update(cx, |_, cx| {
                cx.emit(StudioRoute::Workspace(Workspace::Albums));
            });
        });
    let accounts_btn = Button::new("setup-connections")
        .icon(IconName::Network)
        .label(tr("Check accounts"))
        .debug_selector(|| "dashboard-check-connections".to_owned())
        .when_else(!accounts_ready, ButtonVariants::primary, Button::outline)
        .on_click(move |_, _, cx| {
            setup.update(cx, |_, cx| {
                cx.emit(StudioRoute::Settings(Section::Connections));
            });
        });
    GroupBox::new()
        .outline()
        .id("dashboard-library-setup")
        .content_style(gpui::StyleRefinement::default().gap_4().p_5())
        .child(
            h_flex()
                .flex_wrap()
                .justify_between()
                .gap_3()
                .child(
                    h_flex()
                        .gap_3()
                        .child(
                            h_flex()
                                .size_10()
                                .flex_none()
                                .justify_center()
                                .rounded_lg()
                                .bg(cx.theme().secondary)
                                .text_color(cx.theme().primary)
                                .child(Icon::new(IconName::FolderOpen).size_5()),
                        )
                        .child(
                            v_flex()
                                .gap_0p5()
                                .child(section_title(tr("Set up your library")))
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(tr(
                                            "Follow these three steps before your first sync.",
                                        )),
                                ),
                        ),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .child(albums_btn)
                        .child(accounts_btn),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_stretch()
                .gap_3()
                .child(library_setup_step(
                    "1",
                    accounts_ready,
                    tr("Connect accounts"),
                    accounts_detail,
                    cx,
                ))
                .child(library_setup_step(
                    "2",
                    albums_ready,
                    tr("Create an album"),
                    tr("Add a local title and Weibo UIDs in Albums.").to_owned(),
                    cx,
                ))
                .child(library_setup_step(
                    "3",
                    false,
                    tr("Link & preview"),
                    tr("Link a Google Photos album in Profile, then run Preview sync.").to_owned(),
                    cx,
                )),
        )
}

fn upload_activity_heading(refreshing: bool, cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    h_flex()
        .gap_2()
        .child(section_title(tr("Upload activity")))
        .child(
            div()
                .id("dashboard-refresh-indicator")
                .size_3()
                .flex_none()
                .when(refreshing, |slot| {
                    slot.debug_selector(|| "dashboard-refresh-loading".to_owned())
                        .role(Role::Status)
                        .aria_label(tr("Loading activity…"))
                        .child(Spinner::new().xsmall().color(muted))
                }),
        )
}

pub fn render_activity(app: &AppStateDto, wide: bool, cx: &App) -> GroupBox {
    GroupBox::new()
        .outline()
        .content_style(gpui::StyleRefinement::default().gap_2())
        .id("dashboard-studio-activity")
        .child(
            h_flex()
                .gap_2()
                .child(
                    Icon::new(IconName::Calendar)
                        .size_4()
                        .text_color(cx.theme().primary),
                )
                .child(section_title(tr("Studio activity"))),
        )
        .text_sm()
        .children(app.activity_jobs().map(active_job_row))
        .children(app.last_outcome.as_ref().map(|last| last_job_row(last, cx)))
        .child(render_schedules(app, wide, cx))
}

fn render_schedules(app: &AppStateDto, wide: bool, cx: &App) -> Stateful<Div> {
    let watch = &app.live_watch;
    let schedule = &app.schedule;
    let config_valid = app.config_error.is_none();
    let watch_status = if !config_valid {
        tr("Live Feed Watch · Paused by configuration").to_owned()
    } else if watch.enabled {
        message(
            "Live Feed Watch · {} · Every {} min",
            &[&tr(watch.state.display_label()), &watch.interval_minutes],
        )
    } else {
        tr("Live Feed Watch · Off").to_owned()
    };
    let sync_status = match (
        config_valid,
        schedule.auto_sync_enabled,
        schedule.next_sync_at.as_deref(),
    ) {
        (false, ..) => tr("Scheduled sync · Paused by configuration").to_owned(),
        (_, false, _) => tr("Scheduled sync · Off").to_owned(),
        (_, _, Some(due)) => message("Next sync: {}", &[&due]),
        _ => tr("Scheduled sync · No next run available").to_owned(),
    };
    let cleanup_status = match (
        config_valid,
        schedule.auto_trash_enabled,
        schedule.cleanup_scope,
        schedule.next_trash_at.as_deref(),
    ) {
        (false, ..) => tr("Scheduled cleanup · Paused by configuration").to_owned(),
        (_, false, ..) => tr("Scheduled cleanup · Off").to_owned(),
        (_, _, None, _) => tr("Scheduled cleanup · Scope unavailable").to_owned(),
        (_, _, Some(scope), _) if scope.allowed_mode.is_none() => {
            tr("Scheduled cleanup · Blocked").to_owned()
        }
        (_, _, _, Some(due)) => message("Next cleanup: {}", &[&due]),
        _ => tr("Scheduled cleanup · No next run available").to_owned(),
    };
    let border = cx.theme().border;
    let warning = cx.theme().warning;
    div()
        .id("dashboard-schedules")
        .debug_selector(|| "dashboard-schedules".to_owned())
        .role(Role::Group)
        .aria_label(tr("Studio schedules"))
        .text_color(cx.theme().muted_foreground)
        .flex()
        .when_else(wide, gpui::Styled::gap_4, |row| row.flex_col().gap_1())
        .min_w_0()
        .child(
            v_flex()
                .min_w_0()
                .when(wide, Styled::flex_1)
                .child(
                    schedule_line("dashboard-watch-status", watch_status)
                        .when(!config_valid, |line| line.text_color(warning)),
                )
                .when(config_valid && watch.enabled, |rows| {
                    rows.children(watch.next_check_at.as_ref().map(|due| {
                        schedule_line("dashboard-watch-next", message("Next check: {}", &[&due]))
                    }))
                    .children(watch.last_error.as_ref().map(|error| {
                        schedule_line("dashboard-watch-error", error.clone()).text_color(warning)
                    }))
                }),
        )
        .children(
            [
                schedule_line("dashboard-sync-status", sync_status)
                    .when(!config_valid, |line| line.text_color(warning)),
                schedule_line("dashboard-cleanup-status", cleanup_status)
                    .when(!config_valid, |line| line.text_color(warning)),
            ]
            .map(|line| {
                line.when(wide, |line| {
                    line.flex_1().pl_4().border_l_1().border_color(border)
                })
            }),
        )
}

fn schedule_line(id: &'static str, text: String) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .child(gpui::Text::new("label".into(), text.into()))
}

fn storage_size(bytes: u64) -> String {
    let mb = bytes as f64 / 1_000_000.;
    if mb >= 1_000_000. {
        format!("{:.2} TB", mb / 1_000_000.)
    } else if mb >= 1_000. {
        format!("{:.2} GB", mb / 1_000.)
    } else {
        format!("{mb:.1} MB")
    }
}

fn backlog_eta(days: f64) -> String {
    if days < 1. / 24. {
        message("ETA {} min", &[&(days * 1440.).ceil().max(1.)])
    } else if days < 1. {
        message("ETA {} h", &[&format_args!("{:.1}", days * 24.)])
    } else {
        message("ETA {} d", &[&format_args!("{days:.1}")])
    }
}

fn summary_cards(
    summary: Option<&OverviewSummary>,
    app: Option<&AppStateDto>,
    placeholder: Option<gpui::Hsla>,
    entity: &Entity<DashboardPane>,
    cx: &App,
) -> Div {
    let uploaded = summary.map(|s| count(s, "uploaded"));
    let pending = summary.map(|s| count(s, "pending"));
    let failed = summary.map(|s| count(s, "failed"));
    let filtered = summary.map(|s| {
        s.photos_by_status
            .iter()
            .filter(|(key, _)| !matches!(key.as_str(), "uploaded" | "pending" | "trashed"))
            .map(|(_, value)| *value)
            .sum::<i64>()
    });
    let albums = summary
        .map(|s| number(s.albums_total))
        .or_else(|| app.map(|s| number(i64::try_from(s.album_count).unwrap_or_default())));
    let metrics = [
        (
            tr("Uploaded"),
            IconName::CircleCheck,
            cx.theme().success,
            uploaded.map(number),
            summary.map(|s| storage_size(u64::try_from(s.uploaded_bytes).unwrap_or_default())),
            summary.map(|s| {
                message(
                    "{} favorites · {}/{} live",
                    &[
                        &number(s.favorites),
                        &number(s.live.embedded),
                        &number(s.live.clips),
                    ],
                )
            }),
            StudioRoute::PhotosStatus("uploaded".into()),
        ),
        (
            tr("Pending"),
            IconName::Inbox,
            cx.theme().warning,
            pending.map(number),
            summary
                .filter(|s| count(s, "pending") > 0)
                .and_then(|s| s.backlog.eta_days)
                .map(backlog_eta),
            summary.map(|s| {
                message(
                    "{}/day · {} retrying",
                    &[
                        &format_args!("{:.1}", s.backlog.rate_per_day),
                        &number(s.pending.stuck),
                    ],
                )
            }),
            StudioRoute::PhotosStatus("pending".into()),
        ),
        (
            tr("Filtered & errors"),
            IconName::TriangleAlert,
            if failed.is_some_and(|n| n > 0) {
                cx.theme().danger
            } else {
                cx.theme().primary
            },
            filtered.map(number),
            failed.map(|n| message("{} failed", &[&number(n)])),
            summary.map(|s| {
                message(
                    "{} captioned · {} missing · {} errors",
                    &[
                        &number(s.captions.applied),
                        &number(s.captions.missing),
                        &number(s.captions.failed),
                    ],
                )
            }),
            StudioRoute::Workspace(Workspace::Issues),
        ),
        (
            tr("Albums"),
            IconName::FolderOpen,
            cx.theme().primary,
            albums,
            None,
            summary.map(|s| source_accounts(s.users_total)),
            StudioRoute::Workspace(Workspace::Albums),
        ),
    ];
    let cards = metrics.into_iter().enumerate().map(
        |(ix, (label, icon, color, value, badge, detail, route))| {
            let detail = detail.unwrap_or_default();
            let (title, value_row) =
                metric_display(label, value, badge, &detail, color, placeholder, cx);
            // Keep the entire KPI a single focusable route. The Kit surface
            // is transparent so the wrapper's hover and focus stay visible.
            route_control(entity, format!("metric-{label}"), title, route, cx)
                .debug_selector(move || format!("dashboard-metric-{ix}"))
                .flex_1()
                .min_w(px(175.))
                .rounded_lg()
                .border_1()
                .border_color(cx.theme().border.opacity(0.))
                .child(
                    GroupBox::new()
                        .outline()
                        .id(("dashboard-kpi", ix))
                        .h_full()
                        .content_style(gpui::StyleRefinement::default().gap_2().p_3().flex_1())
                        .child(metric_heading(label, icon, color, cx))
                        .child(value_row)
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .truncate()
                                .child(detail),
                        ),
                )
        },
    );
    div()
        .flex()
        .flex_wrap()
        .items_stretch()
        .gap_3()
        .children(cards)
}

fn source_accounts(count: i64) -> String {
    let key = if count == 1 {
        "{} source account"
    } else {
        "{} source accounts"
    };
    message(key, &[&number(count)])
}

fn metric_heading(label: &'static str, icon: IconName, color: gpui::Hsla, cx: &App) -> Div {
    h_flex()
        .gap_2()
        .text_sm()
        .child(
            h_flex()
                .size_7()
                .justify_center()
                .rounded_md()
                .bg(color.opacity(0.12))
                .text_color(color)
                .child(Icon::new(icon).size_4()),
        )
        .child(div().flex_1().child(label))
        .child(
            Icon::new(IconName::ChevronRight)
                .size_4()
                .text_color(cx.theme().muted_foreground),
        )
}

fn metric_display(
    label: &str,
    value: Option<String>,
    badge: Option<String>,
    detail: &str,
    color: gpui::Hsla,
    placeholder: Option<gpui::Hsla>,
    cx: &App,
) -> (String, Div) {
    if let Some(fill) = placeholder.filter(|_| value.is_none()) {
        return (
            format!("{label}. {}", tr("Checking Studio status…")),
            h_flex()
                .h_8()
                .child(div().w(px(72.)).h_4().rounded_md().bg(fill)),
        );
    }
    let value = value.unwrap_or_else(|| "—".into());
    let title = format!(
        "{label}: {value}. {} {detail}",
        badge.as_deref().unwrap_or_default()
    );
    (title, metric_value(value, badge, color, cx))
}

fn metric_value(value: String, badge: Option<String>, color: gpui::Hsla, cx: &App) -> Div {
    h_flex()
        .flex_wrap()
        .justify_between()
        .gap_1()
        .child(display_number(value, cx))
        .when_some(badge, |row, text| {
            row.child(numeric_font_in(
                div()
                    .rounded_md()
                    .px_1p5()
                    .py_0p5()
                    .bg(color.opacity(0.12))
                    .text_xs()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(color)
                    .child(text),
                cx,
            ))
        })
}

fn display_number(value: String, cx: &App) -> Div {
    numeric_font_in(
        div()
            .text_2xl()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .child(value),
        cx,
    )
}

fn route_control(
    entity: &Entity<DashboardPane>,
    id: impl Into<ElementId>,
    label: String,
    route: StudioRoute,
    cx: &App,
) -> Stateful<Div> {
    let entity = entity.clone();
    let hover = cx.theme().list_hover;
    let selected = cx.theme().list_active;
    let accent = cx.theme().primary;
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .focusable()
        .tab_index(0)
        // GPUI maps an unmodified Enter/Space press and release into a click
        // for a focused control. A separate key-down handler can route twice.
        .on_click(move |_, _, cx| {
            entity.update(cx, |_, cx| cx.emit(route.clone()));
        })
        .hover(move |style| style.bg(hover))
        .focus(move |style| style.bg(selected))
        .focus_visible(move |style| style.border_color(accent))
}

fn count(summary: &OverviewSummary, key: &str) -> i64 {
    summary.photos_by_status.get(key).copied().unwrap_or(0)
}

fn status_color(key: &str, cx: &App) -> gpui::Hsla {
    match key {
        "uploaded" => cx.theme().success,
        "pending" => cx.theme().warning,
        "failed" => cx.theme().danger,
        "no_face" => cx.theme().blue,
        "duplicate" => cx.theme().magenta,
        "multi_face" => cx.theme().cyan,
        "invalid_ratio" => cx.theme().yellow_light,
        "gif" => cx.theme().blue_light,
        _ => cx.theme().muted_foreground,
    }
}

fn photo_status(
    summary: Option<&OverviewSummary>,
    loading: bool,
    placeholder: gpui::Hsla,
    entity: &Entity<DashboardPane>,
    cx: &App,
) -> Div {
    let wrapper = v_flex().debug_selector(|| "dashboard-photo-status".to_owned());
    let widget = GroupBox::new()
        .outline()
        .id("dashboard-status-panel")
        .flex_1()
        .content_style(gpui::StyleRefinement::default().gap_2().flex_1())
        .child(section_title(tr("Photo status")));
    let Some(summary) = summary else {
        if loading {
            return wrapper.child(widget.child(photo_status_placeholder(placeholder)));
        }
        return wrapper.child(
            widget.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr("No status data yet.")),
            ),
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
    let total = summary.photos_total;
    let slices = rows
        .iter()
        .filter(|(_, n)| *n > 0)
        .map(|(key, n)| (*n as f32, status_color(key, cx)));
    wrapper.child(
        widget
            .child(
                v_flex()
                    .relative()
                    .h(PHOTO_STATUS_HEIGHT)
                    .items_center()
                    .justify_center()
                    .when(total > 0, |ring| {
                        ring.child(
                            div().absolute().inset_0().child(
                                PieChart::new(slices)
                                    .value(|(n, _)| *n)
                                    .color(|(_, color)| *color)
                                    .appear(false)
                                    .interactive(false)
                                    .inner_radius_ratio(0.84)
                                    .outer_radius(90.),
                            ),
                        )
                    })
                    .child(
                        display_number(number(total), cx)
                            .when(total >= 10_000_000, Styled::text_lg),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr("Total photos")),
                    ),
            )
            .child(v_flex().children(rows.into_iter().map(|(key, count)| {
                let percent = 100.0 * count as f64 / total.max(1) as f64;
                let share = if count > 0 && percent < 0.1 {
                    "<0.1%".to_owned()
                } else {
                    format!("{percent:.1}%")
                };
                let status = PHOTO_STATUSES
                    .iter()
                    .find(|(id, _)| *id == key)
                    .map_or(key, |(_, label)| tr(label));
                let count = number(count);
                route_control(
                    entity,
                    format!("photo-status-{key}"),
                    format!("{status}: {count} ({share})"),
                    StudioRoute::PhotosStatus(key.into()),
                    cx,
                )
                .flex()
                .items_center()
                .gap_2()
                .px_1p5()
                .min_h(PHOTO_STATUS_ROW_HEIGHT)
                .rounded_md()
                .border_1()
                .border_color(gpui::transparent_black())
                .text_sm()
                .child(div().size_2().rounded_full().bg(status_color(key, cx)))
                .child(div().flex_1().child(status.to_owned()))
                .child(numeric_font_in(div().text_xs().child(count), cx))
                .child(numeric_font_in(
                    div()
                        .text_right()
                        .w(px(54.))
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(share),
                    cx,
                ))
                .child(
                    Icon::new(IconName::ChevronRight)
                        .size_3()
                        .text_color(cx.theme().muted_foreground),
                )
            }))),
    )
}

fn photo_status_placeholder(fill: gpui::Hsla) -> Stateful<Div> {
    v_flex()
        .id("photo-status-loading")
        .debug_selector(|| "photo-status-loading".to_owned())
        .role(Role::Status)
        .aria_label(tr("Checking Studio status…"))
        .gap_2()
        .child(
            v_flex()
                .h(PHOTO_STATUS_HEIGHT)
                .items_center()
                .justify_center()
                .child(
                    div()
                        .size(px(128.))
                        .rounded_full()
                        .border_4()
                        .border_color(fill),
                ),
        )
        .child(v_flex().children((0..3).map(|_| {
            h_flex()
                .w_full()
                .h(PHOTO_STATUS_ROW_HEIGHT)
                .px_1()
                .child(div().w(px(72.)).h_2().rounded_md().bg(fill))
        })))
}

/// Describe every plotted upload slot without requiring pointer hover.
fn upload_chart_label(buckets: &[UploadBucket]) -> String {
    let mut label = tr("Upload activity").to_owned();
    for bucket in buckets {
        use std::fmt::Write as _;
        let kept = bucket.count.max(0);
        let _ = write!(
            label,
            "; {} · {}: {}",
            bucket.day,
            tr("Uploaded"),
            number(kept)
        );
    }
    label
}

const fn upload_tick_count(peak: i64) -> usize {
    // BarChart::nice_extent chooses steps from [1, 2, 2.5, 5, 10] * 10^n.
    // Choose a tick count that keeps every Y-axis step an exact integer for
    // small peaks (1, 2, 9, 10 would otherwise round fractional ticks).
    match peak {
        1 => 2,
        2 => 3,
        9 | 10 => 6,
        _ => 5,
    }
}

fn upload_chart(
    buckets: &[UploadBucket],
    peak: i64,
    cx: &App,
) -> BarChart<UploadBucket, String, f64> {
    let color = cx.theme().success;
    BarChart::new(buckets.iter().cloned())
        .id("dashboard-upload-bar-chart")
        .appear(false)
        .band(|bucket: &UploadBucket| bucket.day.get(5..).unwrap_or(&bucket.day).to_owned())
        .value(|bucket: &UploadBucket| bucket.count.max(0) as f64)
        .name(tr("Uploaded"))
        .fill(move |_, _, _, _| color)
        .corner_radii(gpui::Corners {
            top_left: px(4.),
            top_right: px(4.),
            bottom_right: px(0.),
            bottom_left: px(0.),
        })
        .padding_inner(0.32)
        .padding_outer(0.45)
        .max_band_width(px(32.))
        .band_tick_count(3)
        .value_axis(true)
        .value_tick_count(upload_tick_count(peak))
        .value_tick_format(|value| number(value.round() as i64))
        .accessibility_label(upload_chart_label(buckets))
        .tooltip_title(|bucket| bucket.day.clone().into())
        .tooltip_value(|bucket, _| number(bucket.count.max(0)).into())
}

fn render_uploads(buckets: &[UploadBucket], cx: &App) -> gpui::AnyElement {
    let peak = buckets
        .iter()
        .map(|bucket| bucket.count.max(0))
        .max()
        .unwrap_or(0);
    if peak == 0 {
        let reason = tr("No activity in this range.");
        return v_flex()
            .id("chart-settled-empty")
            .debug_selector(|| "chart-settled-empty".to_owned())
            .role(Role::Status)
            .aria_label(reason)
            .flex_1()
            .min_h(CHART_PLOT_HEIGHT)
            .items_center()
            .justify_center()
            .rounded_md()
            .border_1()
            .border_dashed()
            .border_color(cx.theme().border)
            .p_6()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(reason)
            .into_any_element();
    }
    div()
        .debug_selector(|| "dashboard-upload-plot".to_owned())
        .w_full()
        .h(CHART_PLOT_HEIGHT)
        .child(upload_chart(buckets, peak, cx))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use w2g_desktop::types::{AuthStatusDto, JobProgressDto, LiveWatchStatusDto, ScheduleDto};

    #[test]
    fn library_figures_keep_grouping_and_scale_to_terabytes() {
        assert_eq!(backlog_eta(0.0001), "ETA 1 min");
        assert_eq!(backlog_eta(0.5), "ETA 12.0 h");
        assert_eq!(backlog_eta(1.5), "ETA 1.5 d");
        assert_eq!(number(2_734_501), "2,734,501");
        assert_eq!(storage_size(17_900_000), "17.9 MB");
        assert_eq!(storage_size(4_530_000_000), "4.53 GB");
        assert_eq!(storage_size(6_120_000_000_000), "6.12 TB");
    }

    #[test]
    fn overview_reloads_when_idle_but_not_during_a_job() {
        assert!(overview_due(true, true, false));
        assert!(overview_due(true, false, true));
        assert!(overview_due(false, true, true));
        assert!(!overview_due(false, true, false));
        assert!(!overview_due(false, false, true));
    }

    #[test]
    fn stop_keeps_job_identity_and_is_graceful_by_default() {
        let request = stop_request(42, false);
        assert_eq!((request.force, request.job_id), (false, Some(42)));
        let confirmed = stop_request(42, true);
        assert_eq!((confirmed.force, confirmed.job_id), (true, Some(42)));
    }

    fn fixture_app() -> AppStateDto {
        AppStateDto {
            active_jobs: Vec::new(),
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
    fn copied_diagnostics_omit_provider_text_and_do_not_repeat_a_maintenance_job() {
        use w2g_studio_core::diagnostics::diagnostics;
        let mut app = fixture_app();
        let private = "private-fixture";
        app.db_path = private.to_owned();
        app.auth.gp_auth_detail = private.to_owned();
        let job = ActiveJobDto {
            id: 777,
            kind: JobKind::Vacuum,
            scope: None,
            started_at: private.to_owned(),
            stop_requested: true,
            dry_run: false,
            progress: JobProgressDto {
                album: Some(private.to_owned()),
                uid: Some(private.to_owned()),
                message: private.to_owned(),
                photos_failed: 3,
                ..JobProgressDto::default()
            },
        };
        app.active_job = Some(job.clone());
        app.maintenance_job = Some(job);
        app.last_outcome = Some(w2g_desktop::types::LastJobOutcomeDto {
            id: 778,
            kind: JobKind::Sync,
            ok: true,
            interrupted: false,
            details: None,
            scope: None,
            started_at: String::new(),
            finished_at: String::new(),
            local_summary: None,
            summary: format!("Synced: 2 uploaded, 3 matched, 1 failed {private}"),
            error: None,
        });
        let report = diagnostics(&app);
        assert!(report.contains("outcome=completed") && report.contains("job-level error=false"));
        assert!(!report.contains("success=") && !report.contains("uploaded"));
        assert_eq!(report.matches("Vacuum").count(), 1);
        assert!(report.contains("stopping=true") && !report.contains("failed=3"));
        assert!(!report.contains(private) && !report.contains("777"));

        let last = app.last_outcome.as_mut().unwrap();
        last.ok = false;
        last.interrupted = true;
        let stopped = diagnostics(&app);
        assert!(stopped.contains("job-level error=false") && stopped.contains("outcome=cancelled"));
        assert!(!stopped.contains(private));
    }

    #[test]
    fn stop_confirmation_does_not_follow_a_replaced_or_maintenance_job() {
        let mut app = fixture_app();
        let mut job = ActiveJobDto {
            id: 42,
            kind: JobKind::Sync,
            scope: None,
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
                    .child(render_activity(&self.0, false, cx)),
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
        use w2g_desktop::types::{CleanupScopeDto, LiveWatchState, ScheduledCleanup};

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
            ..CleanupScopeDto::default()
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
                ..CleanupScopeDto::default()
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

    #[test]
    fn upload_tick_count_keeps_integer_steps_for_small_peaks() {
        assert_eq!(upload_tick_count(1), 2);
        assert_eq!(upload_tick_count(2), 3);
        assert_eq!(upload_tick_count(4), 5);
        assert_eq!(upload_tick_count(9), 6);
        assert_eq!(upload_tick_count(10), 6);
        assert_eq!(upload_tick_count(50), 5);
    }

    #[test]
    fn time_ranges_keep_their_existing_meaning() {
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
    }
}
