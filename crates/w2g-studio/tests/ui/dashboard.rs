//! Cross-workspace `StudioRoot` GPUI tests for Dashboard.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{Entity, FocusHandle, KeyDownEvent, Window, px};
use gpui_component::{ActiveTheme as _, WindowExt as _};
use w2g_core::net::sina_cdn::CdnClient;
use w2g_db::queries::{OverviewPayload, UploadBucket};
use w2g_desktop::dashboard_cache::DashboardState;
use w2g_desktop::runtime::DesktopRuntime;
use w2g_desktop::types::{
    ActiveJobDto, AppStateDto, AuthStatusDto, ConnectionStatus, JobKind, JobProgressDto,
    LiveWatchStatusDto, ScheduleDto,
};
use w2g_studio_core::{
    route::{StudioRoute, Workspace},
    theme,
};
#[cfg(feature = "studio-demo")]
use w2g_studio_monitor::dashboard::test_support::can_start;
use w2g_studio_monitor::dashboard::{
    CHART_PLOT_HEIGHT, DEFAULT_RANGE, DashboardPane, RecordedStops,
    test_support::{ALL_ALBUMS_SYNC_LABEL, stop_request},
};

use super::activity::activity_tree;
use w2g_studio::StudioRoot;

fn fixture_app() -> AppStateDto {
    AppStateDto {
        active_jobs: Vec::new(),
        active_job: None,
        maintenance_job: None,
        last_outcome: None,
        external_lock_holder: None,
        sync_start_blocked: None,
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

include!("dashboard/force_stop.inc.rs");

include!("dashboard/dialog_motion.inc.rs");

include!("dashboard/loading_and_refresh.inc.rs");

include!("dashboard/chart_and_routes.inc.rs");

include!("dashboard/motion.inc.rs");

include!("dashboard/toolbar_and_layout.inc.rs");
