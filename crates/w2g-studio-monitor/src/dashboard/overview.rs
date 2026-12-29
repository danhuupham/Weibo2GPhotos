use super::controls::{active_jobs, can_force};
use super::{DashboardPane, ForceTrigger, OverviewRead};
use gpui::Context;
use gpui::prelude::*;
use std::sync::Arc;
use w2g_core::net::sina_cdn::CdnClient;
use w2g_db::queries::{OverviewPayload, UploadSeries, upload_window_minutes};
use w2g_desktop::dashboard_cache::{DashboardState, cached_overview, remember_overview};
use w2g_desktop::types::AppStateDto;

impl DashboardPane {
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

    pub(super) fn apply_snapshot(&mut self, snapshot: AppStateDto, cx: &mut Context<'_, Self>) {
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

    pub(super) fn hydrate(&mut self, overview: Arc<OverviewPayload>) {
        if self.hydrated_epoch == 0 {
            self.hydrated_epoch = 1;
        }
        self.overview = Some(overview);
    }

    #[cfg(all(debug_assertions, feature = "gpui-ui-test"))]
    #[must_use]
    pub const fn hydrated_epoch_for_test(&self) -> u64 {
        self.hydrated_epoch
    }

    pub(super) fn load_overview(&mut self, force: bool, cx: &mut Context<'_, Self>) {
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
        if !force
            && self.chart_series().is_none()
            && let Some(cached) =
                cached_overview(&cache_path, &db, upload_window_minutes(days, hours))
        {
            // Paint the previous payload instead of a skeleton; the fresh query
            // below always replaces it.
            self.hydrate(cached);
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
                            pane.hydrate(overview);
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

    // A range change invalidates only the chart, not the library-wide summary.
    pub(super) fn chart_series(&self) -> Option<&UploadSeries> {
        let series = &self.overview.as_ref()?.series;
        let (_, days, hours) = self.range;
        (series.chart_window_minutes == upload_window_minutes(days, hours)).then_some(series)
    }

    pub(super) fn reading_overview(&self) -> bool {
        self.overview_error.is_none()
            && (self.overview_task.is_some() || (self.app.is_none() && self.state_task.is_some()))
    }
}

/// Reload the overview after a job outcome, or once an idle snapshot shows the
/// database changed - never while a job keeps rewriting it. The first load is
/// started in parallel by `DashboardPane::refresh`.
pub(super) const fn overview_due(outcome_changed: bool, db_changed: bool, idle: bool) -> bool {
    outcome_changed || (db_changed && idle)
}
