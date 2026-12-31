//! GPUI Dashboard and Studio-wide sync controls; all reads and job requests use the existing backend.

mod controls;
mod metrics;
mod overview;
pub(crate) mod view;

#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
use controls::JobAction;
use gpui::{AnyWindowHandle, App, EventEmitter, FocusHandle, Task, px};
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
use gpui::{Context, Window};
use gpui_component::WindowExt as _;
use gpui_component::dialog::DialogId;
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
use std::rc::Rc;
use std::sync::Arc;
use w2g_db::queries::OverviewPayload;
use w2g_desktop::dashboard_cache::DashboardState;
use w2g_desktop::runtime::DesktopRuntime;
use w2g_desktop::types::AppStateDto;
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
use w2g_desktop::types::SyncStopReq;
use w2g_studio_core::notices::NoticeEvent;
use w2g_studio_core::route::StudioRoute;
use w2g_studio_core::thumbnails::cdn_fetcher;

pub use controls::{active_jobs, job_phase};
#[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
pub use controls::{can_start, stop_request};
pub use view::render_activity;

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
pub const CHART_PLOT_HEIGHT: gpui::Pixels = px(460.);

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
    hydrated_epoch: u64,
    hovered_metric: Option<usize>,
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
    queued_snapshot: Option<bool>,
    active_overview_delay: Option<Task<()>>,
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
            hydrated_epoch: 0,
            hovered_metric: None,
            overview: None,
            overview_error: None,
            state_task: None,
            queued_snapshot: None,
            active_overview_delay: None,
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
        self.apply_snapshot(snapshot, false, cx);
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
}

#[cfg(test)]
mod tests;
