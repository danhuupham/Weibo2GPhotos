//! Root pure-Rust `egui` Studio application orchestrating all 5 workspaces, modals, and workers.
//!
//! Key items: `StudioUiApp`.

mod album_diagnostics;
pub(crate) mod albums;
pub(crate) mod albums_covers;
pub(crate) mod command_bar;
pub(crate) mod curate_tools;
pub(crate) mod dashboard;
pub mod fonts;
pub mod formatters;
pub(crate) mod issues;
pub(crate) mod media_tile;
pub(crate) mod photo_loupe;
pub(crate) mod photos;
pub(crate) mod pulse_chart;
pub(crate) mod quick_launcher;
pub(crate) mod settings;
mod sidebar;
pub mod state;
pub mod texture_cache;
pub mod theme;
pub(crate) mod thumb_loader;
pub(crate) mod worker;

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::desktop::types::{
    AppStateDto, ConfigViewDto, FindUidRespDto, JobKind, JobStartReq, ScheduleDto,
    SinoLookupRespDto, SyncStartReq, SyncStopReq,
};
use egui::{CentralPanel, Context, Frame, Id, Key, Margin, Modal, Modifiers, RichText, Ui};
use w2g_core::credentials::login_revision;
use w2g_core::net::sina_cdn::ThumbSize;
use w2g_db::queries::{AlbumRow, FailuresPayload, OverviewPayload, PhotosPage, UserRow};
use w2g_sync::maint::cover_picker::PickerAlbumsPayload;
use w2g_sync::maint::photo_actions::{PhotoActionKind, PhotoActionOutcome};

use crate::desktop::runtime::DesktopRuntime;
use crate::desktop::ui::albums::{
    AlbumsEvent, AlbumsStageTab, AlbumsViewState, AlbumsWorkspaceCtx, CoverAdvanceTarget,
    render_albums_workspace,
};
use crate::desktop::ui::command_bar::{
    CommandBarProps, CommandBarState, render_command_bar, render_toasts,
};
use crate::desktop::ui::dashboard::{DashboardViewState, render_dashboard_workspace};
use crate::desktop::ui::formatters::Tone;
use crate::desktop::ui::issues::{IssuesViewState, render_issues_workspace};
use crate::desktop::ui::photo_loupe::{PhotoLoupeState, render_photo_loupe};
use crate::desktop::ui::photos::{
    PhotosEvent, PhotosViewState, PhotosWorkspaceCtx, render_photos_workspace,
};
use crate::desktop::ui::quick_launcher::{QuickLauncherState, render_quick_launcher};
use crate::desktop::ui::settings::{SettingsViewState, render_settings_workspace};
use crate::desktop::ui::state::{
    ConfirmAction, ConfirmDialog, PendingNavAction, ThemeChoice, WorkspaceEvent, WorkspaceTab,
};
use crate::desktop::ui::texture_cache::StudioTextureCache;
use crate::desktop::ui::theme::{
    Palette, command_key_pressed, danger_button, primary_button, subtle_divider,
};
use crate::desktop::ui::worker::{
    CoverPickOrigin, DataCommand, OwnedPhotoQuery, SinoTarget, StudioWorker, WorkerEvent,
};

const LIVE_JOB_POLL_INTERVAL: Duration = Duration::from_millis(450);
const ACTIVE_JOB_DB_REFRESH_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StartupHydration {
    Deferred,
    Hydrated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingRefresh {
    None,
    Db,
    Outcome,
}

#[derive(Debug)]
struct UiLoadFlags {
    loading_overview: bool,
    loading_photos: bool,
    hydrated_outcome: bool,
}

/// Top-level native `egui` Studio application state.
pub struct StudioUiApp {
    worker: StudioWorker,
    textures: StudioTextureCache,
    workspace: WorkspaceTab,
    theme: ThemeChoice,
    refreshing: bool,
    window_visible: bool,
    pending_refresh: PendingRefresh,
    startup_hydration: StartupHydration,
    flags: UiLoadFlags,
    bar: CommandBarState,
    launcher: QuickLauncherState,
    dashboard: DashboardViewState,
    issues: IssuesViewState,
    photos_view: PhotosViewState,
    loupe: PhotoLoupeState,
    albums: AlbumsViewState,
    settings: SettingsViewState,
    confirm_modal: Option<ConfirmDialog>,
    discard_nav_modal: Option<PendingNavAction>,
    app_state: Option<AppStateDto>,
    config_view: Option<ConfigViewDto>,
    overview: Option<Arc<OverviewPayload>>,
    overview_seq: u64,
    db_albums: Vec<AlbumRow>,
    users: Vec<UserRow>,
    failures: Option<FailuresPayload>,
    photos: Option<PhotosPage>,
    photo_seq: u64,
    covers: Option<PickerAlbumsPayload>,
    last_db_version: String,
    last_outcome_id: Option<u64>,
    last_login_rev: u64,
    last_live_poll: Instant,
    last_db_refresh: Option<Instant>,
}

impl std::fmt::Debug for StudioUiApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StudioUiApp")
            .field("workspace", &self.workspace)
            .field("theme", &self.theme)
            .field("textures", &self.textures)
            .finish_non_exhaustive()
    }
}

/// Follow-up for a successful Loupe cover pick: apply its resolved album/shard once, never forced.
fn loupe_cover_follow_up(
    origin: CoverPickOrigin,
    succeeded: bool,
    album_name: &str,
) -> Option<DataCommand> {
    match (origin, succeeded) {
        (CoverPickOrigin::Loupe, true) => Some(DataCommand::StartJob(JobStartReq::SetCovers {
            album: Some(album_name.to_owned()),
            dry_run: false,
            force: false,
        })),
        _ => None,
    }
}

impl StudioUiApp {
    /// Construct and kick off initial background hydration for a visible Studio UI.
    #[must_use]
    pub fn new(runtime: DesktopRuntime, wake: &Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::new_with_visibility(runtime, wake, true)
    }

    /// Construct the Studio UI, deferring initial DB/cover hydration while `initially_visible` is `false`.
    #[must_use]
    pub fn new_with_visibility(
        runtime: DesktopRuntime,
        wake: &Arc<dyn Fn() + Send + Sync>,
        initially_visible: bool,
    ) -> Self {
        let worker = StudioWorker::spawn(runtime, wake);
        let startup_hydration = if initially_visible {
            StartupHydration::Hydrated
        } else {
            StartupHydration::Deferred
        };
        let app = Self {
            worker,
            textures: StudioTextureCache::default(),
            workspace: WorkspaceTab::Dashboard,
            theme: ThemeChoice::Dark,
            refreshing: false,
            window_visible: initially_visible,
            pending_refresh: PendingRefresh::None,
            startup_hydration,
            flags: UiLoadFlags {
                loading_overview: initially_visible,
                loading_photos: false,
                hydrated_outcome: false,
            },
            bar: CommandBarState::default(),
            launcher: QuickLauncherState::default(),
            dashboard: DashboardViewState::default(),
            issues: IssuesViewState::default(),
            photos_view: PhotosViewState::default(),
            loupe: PhotoLoupeState::default(),
            albums: AlbumsViewState::default(),
            settings: SettingsViewState::default(),
            confirm_modal: None,
            discard_nav_modal: None,
            app_state: None,
            config_view: None,
            overview: None,
            overview_seq: 0,
            db_albums: Vec::new(),
            users: Vec::new(),
            failures: None,
            photos: None,
            photo_seq: 0,
            covers: None,
            last_db_version: String::new(),
            last_outcome_id: None,
            last_login_rev: login_revision(),
            last_live_poll: Instant::now(),
            last_db_refresh: initially_visible.then(Instant::now),
        };
        if initially_visible {
            let (days, hours) = app.dashboard.chart.range.query_window();
            app.worker.send(DataCommand::HydrateStartup { days, hours });
        }
        app
    }

    /// Return whether the Studio window is currently considered visible/active for background polling.
    #[must_use]
    pub const fn is_window_visible(&self) -> bool {
        self.window_visible
    }

    /// Update Studio window visibility, pausing background polling while hidden and hydrating on show.
    pub fn set_window_visible(&mut self, visible: bool) {
        if self.window_visible == visible {
            return;
        }
        self.window_visible = visible;
        if visible {
            if self.startup_hydration == StartupHydration::Deferred {
                self.startup_hydration = StartupHydration::Hydrated;
                self.flags.loading_overview = true;
                self.pending_refresh = PendingRefresh::None;
                self.last_db_refresh = Some(Instant::now());
                let (days, hours) = self.dashboard.chart.range.query_window();
                self.worker
                    .send(DataCommand::HydrateStartup { days, hours });
            } else {
                self.last_live_poll = Instant::now();
                self.worker.send(DataCommand::LoadAppState);
                match self.pending_refresh {
                    PendingRefresh::Outcome => self.dispatch_outcome_refresh(),
                    PendingRefresh::Db => self.dispatch_db_refresh(),
                    PendingRefresh::None => {}
                }
            }
        }
    }

    /// Notify the UI that `DesktopRuntime` state revision advanced.
    pub fn on_runtime_state_changed(&self) {
        if self.window_visible {
            self.worker.send(DataCommand::LoadAppState);
        }
    }

    /// Dispatch a default full sync on the background worker (used by tray menu actions).
    pub fn trigger_default_sync(&self) {
        self.worker
            .send(DataCommand::StartSync(SyncStartReq::default()));
    }

    /// Dispatch graceful or force stop on the background worker (used by tray menu actions).
    pub fn trigger_stop(&self, force: bool) {
        self.worker.send(DataCommand::StopJob(SyncStopReq {
            force,
            job_id: None,
        }));
    }

    /// Dispatch Windows Run-at-Login toggle on the background worker (used by tray menu actions).
    pub fn toggle_run_at_login(&self) {
        self.worker.send(DataCommand::ToggleRunAtLogin);
    }

    /// Dispatch Live Feed Watch toggle on the background worker (used by tray menu actions).
    pub fn toggle_live_watch(&self) {
        self.worker.send(DataCommand::ToggleLiveWatch);
    }

    /// Drain worker responses and active-job progress polls.
    pub fn poll_background(&mut self, ctx: &Context) {
        while let Ok(ev) = self.worker.event_rx.try_recv() {
            self.apply_worker_event(ctx, ev);
        }
        if !self.window_visible {
            return;
        }
        // Lookups and photo actions can change a login while the job poller is idle.
        let revision = login_revision();
        if self.last_login_rev != revision {
            self.last_login_rev = revision;
            self.worker.send(DataCommand::LoadAppState);
        }
        let job_running = self
            .app_state
            .as_ref()
            .is_some_and(|s| s.active_job.is_some() || s.maintenance_job.is_some());
        match self.pending_refresh {
            PendingRefresh::Outcome => self.dispatch_outcome_refresh(),
            PendingRefresh::Db
                if !job_running
                    || self
                        .last_db_refresh
                        .is_none_or(|t| t.elapsed() >= ACTIVE_JOB_DB_REFRESH_INTERVAL) =>
            {
                self.dispatch_db_refresh();
            }
            PendingRefresh::Db | PendingRefresh::None => {}
        }

        if job_running {
            ctx.request_repaint_after(LIVE_JOB_POLL_INTERVAL);
            if self.last_live_poll.elapsed() >= LIVE_JOB_POLL_INTERVAL {
                self.last_live_poll = Instant::now();
                self.worker.send(DataCommand::LoadAppState);
            }
        }
    }

    /// Shut down background worker pools cleanly before exit.
    pub fn shutdown(&mut self) {
        self.worker.shutdown();
    }

    fn apply_worker_event(&mut self, ctx: &Context, ev: WorkerEvent) {
        match ev {
            WorkerEvent::AppState(next) => self.handle_app_state_update(next),
            WorkerEvent::Overview { seq, result } => self.handle_overview(seq, result),
            WorkerEvent::Slices {
                albums,
                users,
                failures,
            } => self.handle_slices(albums, users, failures),
            WorkerEvent::Photos { seq, result } => self.handle_photos(seq, result),
            WorkerEvent::PhotoPreviews { seq, cols, items } => {
                if self.workspace == WorkspaceTab::Photos
                    && seq == self.photo_seq
                    && self.photos_view.prefetched_cols == Some(cols)
                {
                    photos::prefetch_row(&items, &mut self.textures, &self.worker);
                }
            }
            WorkerEvent::PhotoDetail { seq, result } => self.loupe.apply_loaded(seq, result),
            WorkerEvent::Config(cfg) => self.handle_config(cfg),
            WorkerEvent::AlbumUpserted {
                requested_name,
                result,
            } => self.handle_album_upserted(&requested_name, result),
            WorkerEvent::AlbumDeleted {
                deleted_name,
                result,
            } => self.handle_album_deleted(&deleted_name, result),
            WorkerEvent::ScheduleSaved(result) => self.handle_schedule_saved(result),
            WorkerEvent::CredentialsSaved(result) => self.handle_credentials_saved(result),
            WorkerEvent::JobAction(result) => match result {
                Ok(msg) => self.bar.push_banner(Tone::Info, msg),
                Err(err) => self.bar.push_banner(Tone::Danger, err),
            },
            WorkerEvent::Covers(result) => self.handle_covers(result),
            WorkerEvent::CoverPreviews { album, cells } => {
                if self.workspace == WorkspaceTab::Albums
                    && self.albums.stage_tab == AlbumsStageTab::CoverSheet
                    && self.albums.cover_prefetch == Some(CoverAdvanceTarget::NextAlbum(album))
                {
                    albums_covers::prefetch_tiles(&cells, &mut self.textures, &self.worker);
                }
            }
            WorkerEvent::CoverPicked {
                album_name,
                pid,
                origin,
                result,
            } => self.handle_cover_picked(&album_name, &pid, origin, result),
            WorkerEvent::DataError(err) => {
                self.bar
                    .push_banner(Tone::Danger, format!("Data error: {err}"));
            }
            WorkerEvent::SinoResult {
                seq,
                target,
                result,
            } => self.handle_sino_result(seq, target, result),
            WorkerEvent::FindUidResult { seq, result } => {
                self.handle_find_uid_result(seq, result);
            }
            WorkerEvent::PhotoActionDone { action, result } => {
                self.handle_photo_action_done(action, result);
            }
            WorkerEvent::RefreshCompleted(maybe_err) => {
                self.refreshing = false;
                if let Some(err) = maybe_err {
                    self.bar
                        .push_banner(Tone::Danger, format!("Refresh error: {err}"));
                }
            }
            WorkerEvent::FaceBoxes(saved) => {
                self.photos_view.backfill_busy = false;
                for face in &saved {
                    self.textures.remember_grid_face(face);
                }
                if !saved.is_empty()
                    && let Some(page) = &mut self.photos
                {
                    self.textures.apply_grid_faces(&mut page.items);
                }
            }
            WorkerEvent::ThumbLoaded { key, image } => {
                self.textures.store_decoded(ctx, key, image);
            }
            WorkerEvent::ThumbFailed { key, error } => {
                self.textures.store_failed(key, error);
            }
            WorkerEvent::ThumbDropped(key) => {
                self.textures.clear_in_flight(&key);
            }
        }
    }

    fn handle_overview(&mut self, seq: u64, result: Result<Arc<OverviewPayload>, String>) {
        if seq == 0 || seq == self.overview_seq {
            self.flags.loading_overview = false;
            match result {
                Ok(ov) => self.overview = Some(ov),
                Err(err) => self
                    .bar
                    .push_banner(Tone::Danger, format!("Could not refresh dashboard: {err}")),
            }
        }
    }

    fn handle_slices(
        &mut self,
        albums: Vec<AlbumRow>,
        users: Vec<UserRow>,
        failures: FailuresPayload,
    ) {
        self.photos_view.sync_picker_options(&albums, &users);
        self.db_albums = albums;
        self.users = users;
        self.failures = Some(failures);
    }

    fn handle_photos(&mut self, seq: u64, result: Result<PhotosPage, String>) {
        if seq == self.photo_seq {
            match result {
                Ok(mut page) => {
                    self.photos_view.prefetched_cols = None;
                    self.textures.apply_grid_faces(&mut page.items);
                    self.photos_view.filters.page = page.page;
                    self.photos_view
                        .loaded_filters
                        .clone_from(&self.photos_view.filters);
                    self.photos_view.page_jump_input = page.page.to_string();
                    self.photos_view.sync_selected_statuses(&page.items);
                    self.photos = Some(page);
                }
                Err(err) => {
                    if self.flags.loading_photos {
                        self.photos = None;
                    }
                    self.bar.push_banner(Tone::Danger, err);
                }
            }
            self.flags.loading_photos = false;
        }
    }

    fn handle_config(&mut self, cfg: ConfigViewDto) {
        self.albums
            .sync_with_config(&cfg, self.covers.as_ref(), false);
        self.config_view = Some(cfg);
    }

    fn handle_album_upserted(
        &mut self,
        requested_name: &str,
        result: Result<ConfigViewDto, String>,
    ) {
        self.albums.saving_album = false;
        match result {
            Ok(cfg) => {
                self.albums.creating_new = false;
                self.albums.selected_album = Some(requested_name.to_owned());
                self.albums
                    .sync_with_config(&cfg, self.covers.as_ref(), true);
                self.config_view = Some(cfg);
                self.bar
                    .push_banner(Tone::Ok, format!("Saved album \"{requested_name}\""));
            }
            Err(err) => self.albums.draft_error = Some(err),
        }
    }

    fn handle_album_deleted(&mut self, deleted_name: &str, result: Result<ConfigViewDto, String>) {
        match result {
            Ok(cfg) => {
                if self.albums.selected_album.as_deref() == Some(deleted_name) {
                    self.albums.selected_album = None;
                }
                self.albums
                    .sync_with_config(&cfg, self.covers.as_ref(), true);
                self.config_view = Some(cfg);
                self.bar
                    .push_banner(Tone::Ok, format!("Deleted album \"{deleted_name}\""));
            }
            Err(err) => self.bar.push_banner(Tone::Danger, err),
        }
    }

    fn handle_schedule_saved(&mut self, result: Result<ScheduleDto, String>) {
        self.settings.schedule.saving = false;
        match result {
            Ok(dto) => {
                self.settings.bind_schedule(&dto, true);
                if let Some(ref mut s) = self.app_state {
                    s.schedule = dto;
                }
                self.bar
                    .push_banner(Tone::Ok, "Schedule and tray preferences saved".to_owned());
            }
            Err(err) => self.settings.schedule.error = Some(err),
        }
    }

    fn handle_credentials_saved(
        &mut self,
        result: Result<crate::desktop::types::CredentialsUpdateResp, String>,
    ) {
        self.settings.credentials.saving = false;
        match result {
            Ok(resp) => {
                if resp.updated_weibo_cookie {
                    self.settings.credentials.weibo_input.clear();
                    self.settings.credentials.show_weibo = false;
                }
                if resp.updated_gp_auth {
                    self.settings.credentials.gp_input.clear();
                    self.settings.credentials.show_gp = false;
                }
                self.settings.credentials.error = None;
                if let Some(ref mut s) = self.app_state {
                    s.auth = resp.auth;
                }
                self.bar.push_banner(Tone::Ok, resp.summary);
            }
            Err(err) => self.settings.credentials.error = Some(err),
        }
    }

    fn handle_covers(&mut self, result: Result<PickerAlbumsPayload, String>) {
        self.albums.loading_covers = false;
        match result {
            Ok(payload) => {
                self.albums
                    .fallback_select_from_covers(&payload, self.config_view.as_ref());
                self.covers = Some(payload);
            }
            Err(err) => {
                self.bar
                    .push_banner(Tone::Danger, format!("Cover load failed: {err}"));
            }
        }
    }

    fn handle_cover_picked(
        &mut self,
        album_name: &str,
        pid: &str,
        origin: CoverPickOrigin,
        result: Result<PickerAlbumsPayload, String>,
    ) {
        self.loupe
            .cover_pick_done(pid, result.as_ref().map(|_| ()).map_err(Clone::clone));
        let cover_follow_up = loupe_cover_follow_up(origin, result.is_ok(), album_name);
        let from_sheet = origin == CoverPickOrigin::Sheet;
        if from_sheet {
            self.albums.picking_pid = None;
        }
        let pending = if from_sheet {
            self.albums.take_cover_advance_for(album_name)
        } else {
            None
        };
        match result {
            Ok(mut payload) => {
                let msg = format!(
                    "Cover picked for {album_name} ({}/{})",
                    payload.picked, payload.total
                );
                if let Some(previous) = self.covers.take() {
                    albums::reuse_cover_cells(&mut payload, previous);
                }
                self.covers = Some(payload);
                self.bar.push_banner(Tone::Ok, msg);
                if let Some(cmd) = cover_follow_up {
                    self.worker.send(cmd);
                }
                if let Some(pending) = pending
                    && self.workspace == WorkspaceTab::Albums
                    && self.albums.selected_album == pending.parent_album
                    && self.albums.cover_album == pending.cover_album
                {
                    match pending.target {
                        CoverAdvanceTarget::Chip(name) => {
                            self.albums.cover_album = Some(name);
                        }
                        CoverAdvanceTarget::NextAlbum(name) if !self.albums.is_dirty() => {
                            self.request_navigation(PendingNavAction::SelectAlbum(name));
                        }
                        CoverAdvanceTarget::NextAlbum(_) => {}
                    }
                }
            }
            Err(err) => {
                if from_sheet {
                    self.albums.pending_cover_advance = None;
                }
                self.bar
                    .push_banner(Tone::Danger, format!("Cover pick failed: {err}"));
            }
        }
    }

    fn handle_sino_result(
        &mut self,
        seq: u64,
        target: SinoTarget,
        result: Result<SinoLookupRespDto, String>,
    ) {
        match target {
            SinoTarget::QuickLauncher => self.launcher.apply_sino_result(seq, result),
            SinoTarget::AlbumsCard => {
                if seq == self.albums.tools.sino_seq {
                    self.albums.tools.sino_busy = false;
                    match result {
                        Ok(r) => self.albums.tools.sino_result = Some(r),
                        Err(e) => self.albums.tools.sino_error = Some(e),
                    }
                }
            }
        }
    }

    fn handle_find_uid_result(&mut self, seq: u64, result: Result<FindUidRespDto, String>) {
        if seq == self.albums.tools.uid_seq {
            self.albums.tools.uid_busy = false;
            match result {
                Ok(r) => self.albums.tools.uid_result = Some(r),
                Err(e) => self.albums.tools.uid_error = Some(e),
            }
        }
    }

    fn handle_photo_action_done(
        &mut self,
        action: PhotoActionKind,
        result: Result<w2g_sync::maint::photo_actions::PhotoActionSummary, String>,
    ) {
        self.photos_view.action_busy = false;
        match result {
            Ok(sum) => {
                for item in &sum.items {
                    if item.outcome == PhotoActionOutcome::Applied
                        && let (Some(u), Some(p)) = (&item.uid, &item.pid)
                    {
                        self.photos_view.selected.remove(&(u.clone(), p.clone()));
                    }
                }
                if self.photos_view.selected.is_empty() {
                    self.photos_view.last_selected = None;
                }
                let tone = if sum.failed > 0 && sum.applied == 0 {
                    Tone::Danger
                } else if sum.failed > 0 || sum.skipped > 0 {
                    Tone::Warn
                } else {
                    Tone::Ok
                };
                let label = action.display_label();
                let mut msg = format!("{label}: {} updated", sum.applied);
                if sum.skipped > 0 {
                    let _ = write!(msg, ", {} skipped", sum.skipped);
                }
                if sum.failed > 0 {
                    let _ = write!(msg, ", {} failed", sum.failed);
                }
                self.bar.push_banner(tone, msg);
                if sum.applied > 0 {
                    self.trigger_photos_load();
                    self.trigger_overview_load(true);
                    self.worker.send(DataCommand::LoadSlices { force: true });
                    self.worker.send(DataCommand::LoadCovers {
                        focus: self.albums.selected_album.clone(),
                    });
                }
            }
            Err(err) => {
                self.bar.push_banner(
                    Tone::Danger,
                    format!("{} failed: {err}", action.display_label()),
                );
            }
        }
    }

    fn dispatch_db_refresh(&mut self) {
        self.last_db_refresh = Some(Instant::now());
        self.pending_refresh = PendingRefresh::None;
        self.trigger_overview_load(false);
        self.worker.send(DataCommand::LoadSlices { force: false });
        if self.workspace == WorkspaceTab::Photos {
            // The photo worker replies in order. A sync refresh must not supersede navigation.
            self.request_photo_page();
        }
    }

    fn dispatch_outcome_refresh(&mut self) {
        self.last_db_refresh = Some(Instant::now());
        self.pending_refresh = PendingRefresh::None;
        self.trigger_overview_load(true);
        self.worker.send(DataCommand::LoadSlices { force: true });
        self.worker.send(DataCommand::LoadCovers {
            focus: self.albums.selected_album.clone(),
        });
        self.worker.send(DataCommand::LoadConfig);
        if self.workspace == WorkspaceTab::Photos {
            self.request_photo_page();
        }
    }

    fn handle_app_state_update(&mut self, next: AppStateDto) {
        self.settings.bind_schedule(&next.schedule, false);
        let job_running = next.active_job.is_some() || next.maintenance_job.is_some();
        let has_new_outcome = self.flags.hydrated_outcome
            && next
                .last_outcome
                .as_ref()
                .is_some_and(|o| Some(o.id) != self.last_outcome_id);
        let db_changed = !next.db_version.is_empty() && next.db_version != self.last_db_version;
        if db_changed {
            self.last_db_version.clone_from(&next.db_version);
            if !has_new_outcome {
                let throttle_ok = self
                    .last_db_refresh
                    .is_none_or(|t| t.elapsed() >= ACTIVE_JOB_DB_REFRESH_INTERVAL);
                if self.window_visible && (!job_running || throttle_ok) {
                    self.dispatch_db_refresh();
                } else if self.pending_refresh == PendingRefresh::None {
                    self.pending_refresh = PendingRefresh::Db;
                }
            }
        }

        if !self.flags.hydrated_outcome {
            self.flags.hydrated_outcome = true;
            self.last_outcome_id = next.last_outcome.as_ref().map(|o| o.id);
        } else if let Some(ref outcome) = next.last_outcome
            && Some(outcome.id) != self.last_outcome_id
        {
            self.last_outcome_id = Some(outcome.id);
            let tone = if outcome.ok { Tone::Ok } else { Tone::Danger };
            let msg = outcome
                .error
                .clone()
                .filter(|_| !outcome.ok)
                .unwrap_or_else(|| outcome.summary.clone());
            self.bar.push_banner(tone, msg);
            if self.window_visible {
                self.dispatch_outcome_refresh();
            } else {
                self.pending_refresh = PendingRefresh::Outcome;
            }
        }
        self.app_state = Some(next);
    }

    fn current_photo_query(&self) -> OwnedPhotoQuery {
        let f = &self.photos_view.filters;
        OwnedPhotoQuery {
            album: f.album.clone(),
            uid: f.uid.clone(),
            status: f.status.clone(),
            q: f.q.clone(),
            order: f.sort.db_order(),
            page: f.page,
            per_page: f.per_page,
        }
    }

    fn trigger_overview_load(&mut self, force: bool) {
        self.overview_seq = self.overview_seq.wrapping_add(1);
        self.flags.loading_overview = true;
        let (days, hours) = self.dashboard.chart.range.query_window();
        self.worker.send(DataCommand::LoadOverview {
            seq: self.overview_seq,
            days,
            hours,
            force,
        });
    }

    fn trigger_photos_load(&mut self) {
        self.photos_view
            .cancel_grid(&mut self.textures, &self.worker);
        self.photo_seq = self.photo_seq.wrapping_add(1);
        self.flags.loading_photos = true;
        self.request_photo_page();
    }

    fn request_photo_page(&self) {
        self.worker.send(DataCommand::LoadPhotos {
            seq: self.photo_seq,
            query: self.current_photo_query(),
        });
    }

    #[must_use]
    pub fn active_workspace(&self) -> WorkspaceTab {
        self.workspace
    }

    #[must_use]
    pub fn active_workspace_is_dirty(&self) -> bool {
        match self.workspace {
            WorkspaceTab::Albums => self.albums.is_dirty(),
            WorkspaceTab::Settings => self.settings.is_dirty(),
            WorkspaceTab::Dashboard | WorkspaceTab::Issues | WorkspaceTab::Photos => false,
        }
    }

    fn needs_dirty_confirmation(&self, nav: &PendingNavAction) -> bool {
        if !self.active_workspace_is_dirty() {
            return false;
        }
        match nav {
            PendingNavAction::SwitchWorkspace(target) => *target != self.workspace,
            PendingNavAction::OpenPhotosStatus(_)
            | PendingNavAction::OpenPhotosUid(_)
            | PendingNavAction::OpenPhotosAlbum(_) => self.workspace != WorkspaceTab::Photos,
            PendingNavAction::SelectAlbum(alb) => {
                self.workspace != WorkspaceTab::Albums
                    || self.albums.creating_new
                    || self.albums.selected_album.as_deref() != Some(alb.as_str())
            }
            PendingNavAction::StartNewAlbum => {
                self.workspace != WorkspaceTab::Albums || !self.albums.creating_new
            }
        }
    }

    fn request_navigation(&mut self, nav: PendingNavAction) {
        if self.needs_dirty_confirmation(&nav) {
            self.discard_nav_modal = Some(nav);
        } else {
            self.execute_navigation(nav);
        }
    }

    fn discard_active_edits(&mut self) {
        match self.workspace {
            WorkspaceTab::Albums => {
                self.albums.creating_new = false;
                self.albums.revert_draft();
            }
            WorkspaceTab::Settings => self.settings.revert(),
            WorkspaceTab::Dashboard | WorkspaceTab::Issues | WorkspaceTab::Photos => {}
        }
    }

    fn execute_navigation(&mut self, nav: PendingNavAction) {
        let was_photos = self.workspace == WorkspaceTab::Photos;
        match nav {
            PendingNavAction::SwitchWorkspace(ws) => {
                if ws == self.workspace {
                    return;
                }
                self.workspace = ws;
                self.hydrate_workspace_on_enter(ws);
            }
            PendingNavAction::OpenPhotosStatus(status) => {
                self.photos_view.reset_filters();
                self.photos_view.filters.status = status;
                self.workspace = WorkspaceTab::Photos;
                self.trigger_photos_load();
            }
            PendingNavAction::OpenPhotosUid(uid) => {
                self.photos_view.reset_filters();
                self.photos_view.filters.uid = uid;
                self.workspace = WorkspaceTab::Photos;
                self.trigger_photos_load();
            }
            PendingNavAction::OpenPhotosAlbum(album) => {
                self.photos_view.reset_filters();
                self.photos_view.filters.album = album;
                self.workspace = WorkspaceTab::Photos;
                self.trigger_photos_load();
            }
            PendingNavAction::SelectAlbum(album_name) => {
                let entering = self.workspace != WorkspaceTab::Albums;
                let albums = self.config_view.as_ref().map_or(&[][..], |c| &c.albums);
                self.albums
                    .select_album_from_config(Some(album_name), albums);
                self.workspace = WorkspaceTab::Albums;
                self.albums.load_cover_focus(&self.worker);
                // A cover pick changes the DB version but leaves all dashboard counts intact.
                if entering {
                    self.worker.send(DataCommand::LoadConfig);
                    self.worker.send(DataCommand::LoadSlices { force: false });
                }
            }
            PendingNavAction::StartNewAlbum => {
                self.albums.start_new_album();
                self.workspace = WorkspaceTab::Albums;
            }
        }
        if was_photos && self.workspace != WorkspaceTab::Photos {
            self.photos_view
                .cancel_grid(&mut self.textures, &self.worker);
        }
    }

    fn hydrate_workspace_on_enter(&mut self, ws: WorkspaceTab) {
        match ws {
            WorkspaceTab::Dashboard | WorkspaceTab::Issues => {
                self.trigger_overview_load(false);
                self.worker.send(DataCommand::LoadSlices { force: false });
            }
            WorkspaceTab::Photos => self.trigger_photos_load(),
            WorkspaceTab::Albums => {
                self.albums.load_cover_focus(&self.worker);
                self.worker.send(DataCommand::LoadConfig);
                self.worker.send(DataCommand::LoadSlices { force: false });
            }
            WorkspaceTab::Settings => {
                self.worker.send(DataCommand::LoadAppState);
            }
        }
    }

    /// Render the entire Studio UI inside the root `eframe` viewport [`Ui`].
    pub fn render(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let was_refreshing = self.refreshing;
        self.handle_global_shortcuts(&ctx);

        let health_issues = self
            .failures
            .as_ref()
            .map_or(0, |f| f.retrying_total.saturating_add(f.dead_total));
        let covers_remaining = self
            .covers
            .as_ref()
            .map_or(0, |c| c.total.saturating_sub(c.picked));
        let is_dirty = self.active_workspace_is_dirty();

        let mut pending_nav = render_command_bar(
            ui,
            &mut CommandBarProps {
                workspace: self.workspace,
                is_dirty,
                theme: &mut self.theme,
                refreshing: &mut self.refreshing,
                launcher: &mut self.launcher,
                app_state: self.app_state.as_ref(),
                db_size_bytes: self.overview.as_deref().and_then(|o| o.db_size_bytes),
                covers_remaining,
                health_issues,
                confirm: &mut self.confirm_modal,
                worker: &self.worker,
            },
        );

        if !was_refreshing && self.refreshing {
            self.textures.clear_failures();
            self.textures.evict_cover_textures();
            self.albums.cover_prefetch = None;
            let (days, hours) = self.dashboard.chart.range.query_window();
            let photo_query = (self.workspace == WorkspaceTab::Photos)
                .then(|| (self.photo_seq, self.current_photo_query()));
            self.worker.send(DataCommand::ForceRefreshAll {
                days,
                hours,
                photo_query,
                cover_focus: self.albums.selected_album.clone(),
            });
        }

        self.render_active_workspace(ui, &mut pending_nav);
        self.render_modals(&ctx, &mut pending_nav);
        render_toasts(&ctx, &mut self.bar);

        if let Some(nav) = pending_nav {
            self.request_navigation(nav);
        }
    }

    // shortcut: no shortcuts-help overlay; hints stay in-label for modal keys and in tooltips for global keys, upgrade if the key set outgrows tooltips.
    fn handle_global_shortcuts(&mut self, ctx: &Context) {
        // Drop stale focus/save requests for workspaces other than the active one.
        if self.workspace != WorkspaceTab::Photos {
            self.photos_view.focus_search = false;
        }
        if self.workspace != WorkspaceTab::Albums {
            self.albums.focus_search = false;
            self.albums.save_requested = false;
        }
        if self.workspace != WorkspaceTab::Settings {
            self.settings.schedule.save_requested = false;
            self.settings.credentials.save_requested = false;
        }
        let any_modal = self.launcher.open
            || self.loupe.open
            || self.confirm_modal.is_some()
            || self.discard_nav_modal.is_some();
        if any_modal {
            return;
        }
        // Command-modified accelerators also fire while a text field is focused; bare keys below keep the focus guard.
        if command_key_pressed(ctx, Key::K) {
            self.launcher.toggle();
            return;
        }
        if command_key_pressed(ctx, Key::R) {
            if !self.refreshing {
                self.refreshing = true;
            }
            return;
        }
        if command_key_pressed(ctx, Key::F) {
            match self.workspace {
                WorkspaceTab::Photos => self.photos_view.focus_search = true,
                WorkspaceTab::Albums => self.albums.focus_search = true,
                _ => {}
            }
            return;
        }
        if command_key_pressed(ctx, Key::S) {
            match self.workspace {
                WorkspaceTab::Albums
                    if self.albums.creating_new
                        || self.albums.stage_tab == AlbumsStageTab::AlbumStudio =>
                {
                    self.albums.save_requested = true;
                }
                WorkspaceTab::Settings => {
                    if self.settings.schedule_is_dirty() {
                        self.settings.schedule.save_requested = true;
                    }
                    if self.settings.credentials.is_dirty() {
                        self.settings.credentials.save_requested = true;
                    }
                }
                _ => {}
            }
            return;
        }
        if self.workspace == WorkspaceTab::Photos && !ctx.egui_wants_keyboard_input() {
            let pages = self.photos.as_ref().map_or(1, |p| p.pages.max(1));
            let cur_page = self.photos_view.filters.page.clamp(1, pages);
            let target = if command_key_pressed(ctx, Key::ArrowRight) {
                Some(cur_page + 1)
            } else if command_key_pressed(ctx, Key::ArrowLeft) {
                Some(cur_page.saturating_sub(1))
            } else {
                None
            };
            if let Some(target) = target.filter(|t| *t >= 1 && *t <= pages) {
                self.photos_view.filters.page = target;
                self.photos_view.page_jump_input = target.to_string();
                self.trigger_photos_load();
            }
            if target.is_some() {
                return;
            }
        }
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let chosen = ctx.input(|i| {
            if i.modifiers.any() {
                return None;
            }
            if i.key_pressed(Key::Num1) {
                Some(WorkspaceTab::Dashboard)
            } else if i.key_pressed(Key::Num2) {
                Some(WorkspaceTab::Issues)
            } else if i.key_pressed(Key::Num3) {
                Some(WorkspaceTab::Photos)
            } else if i.key_pressed(Key::Num4) {
                Some(WorkspaceTab::Albums)
            } else if i.key_pressed(Key::Num5) {
                Some(WorkspaceTab::Settings)
            } else {
                None
            }
        });
        if let Some(ws) = chosen {
            self.request_navigation(PendingNavAction::SwitchWorkspace(ws));
        }
    }

    fn render_active_workspace(&mut self, ui: &mut Ui, pending_nav: &mut Option<PendingNavAction>) {
        let pal = Palette::for_ui(ui);
        let stage_frame = Frame::new()
            .fill(pal.canvas)
            .inner_margin(Margin::symmetric(20, 10));
        match self.workspace {
            WorkspaceTab::Dashboard => {
                CentralPanel::default().frame(stage_frame).show(ui, |ui| {
                    if let Some(ev) = render_dashboard_workspace(
                        ui,
                        &mut self.dashboard,
                        self.overview.as_deref(),
                        self.app_state.as_ref(),
                        self.flags.loading_overview,
                    ) {
                        self.apply_workspace_event(ev, pending_nav);
                    }
                });
            }
            WorkspaceTab::Issues => {
                CentralPanel::default().frame(stage_frame).show(ui, |ui| {
                    if let Some(ev) = render_issues_workspace(
                        ui,
                        &mut self.issues,
                        self.overview.as_deref(),
                        self.app_state.as_ref(),
                        self.failures.as_ref(),
                    ) {
                        self.apply_workspace_event(ev, pending_nav);
                    }
                });
            }
            WorkspaceTab::Photos => {
                CentralPanel::default().frame(stage_frame).show(ui, |ui| {
                    for ev in render_photos_workspace(
                        ui,
                        &mut self.photos_view,
                        PhotosWorkspaceCtx {
                            photos: self.photos.as_ref(),
                            backfill: self.config_view.as_ref()
                                .filter(|cfg| self.window_visible && cfg.error.is_none())
                                .map(|cfg| cfg.albums.as_slice()),
                            db_albums: &self.db_albums,
                            users: &self.users,
                            loading: self.flags.loading_photos,
                            textures: &mut self.textures,
                            worker: &self.worker,
                        },
                    ) {
                        match ev {
                            PhotosEvent::ReloadPhotos => self.trigger_photos_load(),
                            PhotosEvent::PrefetchRow(cols) => {
                                // Release queued keys before a resized row can claim them again.
                                self.albums.cover_prefetch = None;
                                photos::prefetch_row(&[], &mut self.textures, &self.worker);
                                self.worker.prefetch_photo_row(self.photo_seq, self.current_photo_query(), cols);
                            }
                            PhotosEvent::OpenLoupe { uid, pid } => {
                                self.loupe.open_photo(uid, pid, &self.worker);
                            }
                            PhotosEvent::RequestPhotoAction { action, targets } => {
                                self.photos_view.action_busy = true;
                                self.worker.apply_photo_action(action, targets);
                            }
                            PhotosEvent::ConfirmPhotoTrash { targets } => {
                                let count = targets.len();
                                self.confirm_modal = Some(ConfirmDialog {
                                    title: format!("Move {count} photo(s) to Google Photos Trash?"),
                                    description: "Selected uploaded photos will be moved to the Google Photos bin and marked trashed in state.sqlite3. You can restore them later from the Photos tab or CLI.".to_owned(),
                                    confirm_label: format!("Trash {count} photo(s)"),
                                    destructive: true,
                                    action: ConfirmAction::PhotoAction {
                                        action: PhotoActionKind::Trash,
                                        targets,
                                    },
                                });
                            }
                        }
                    }
                });
            }
            WorkspaceTab::Albums => {
                if let Some(ev) = render_albums_workspace(
                    ui,
                    &mut self.albums,
                    AlbumsWorkspaceCtx {
                        config_view: self.config_view.as_ref(),
                        db_albums: &self.db_albums,
                        users: &self.users,
                        covers: self.covers.as_ref(),
                        textures: &mut self.textures,
                        worker: &self.worker,
                    },
                ) {
                    match ev {
                        AlbumsEvent::Navigate(nav) => *pending_nav = Some(nav),
                        AlbumsEvent::Confirm(dlg) => self.confirm_modal = Some(dlg),
                    }
                }
            }
            WorkspaceTab::Settings => {
                CentralPanel::default().frame(stage_frame).show(ui, |ui| {
                    render_settings_workspace(
                        ui,
                        &mut self.settings,
                        self.app_state.as_ref(),
                        &self.worker,
                    );
                });
            }
        }
    }

    fn apply_workspace_event(
        &mut self,
        ev: WorkspaceEvent,
        pending_nav: &mut Option<PendingNavAction>,
    ) {
        match ev {
            WorkspaceEvent::ChangeRange => self.trigger_overview_load(false),
            WorkspaceEvent::Navigate(nav) => *pending_nav = Some(nav),
            WorkspaceEvent::OpenLoupe { uid, pid } => {
                self.loupe.open_photo(uid, pid, &self.worker);
            }
        }
    }

    fn render_modals(&mut self, ctx: &Context, pending_nav: &mut Option<PendingNavAction>) {
        let loupe_seq = self.loupe.open.then_some(self.loupe.detail_seq);
        // shortcut: Esc always closes the topmost modal (egui 0.38 TextEdit does not consume Esc and no modal hosts a DragValue); upgrade to defocus-then-close if a modal gains a cancel-first field.
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            if self.confirm_modal.is_some() {
                self.confirm_modal = None;
            } else if self.discard_nav_modal.is_some() {
                self.discard_nav_modal = None;
            } else if self.loupe.open {
                self.loupe.close();
            } else if self.launcher.open {
                self.launcher.close();
            } else if self.workspace == WorkspaceTab::Photos
                && !self.photos_view.action_busy
                && !ctx.egui_wants_keyboard_input()
                && !self.photos_view.selected.is_empty()
            {
                self.photos_view.clear_selection();
            }
        }
        let albums = self.config_view.as_ref().map_or(&[][..], |c| &c.albums);
        let sync_active = self
            .app_state
            .as_ref()
            .and_then(|s| s.active_job.as_ref())
            .is_some_and(|j| j.kind == JobKind::Sync);

        if let Some(nav) = render_quick_launcher(
            ctx,
            &mut self.launcher,
            albums,
            sync_active,
            &mut self.theme,
            &self.worker,
        ) {
            *pending_nav = Some(nav);
        }

        let loupe_items = self.photos.as_ref().map_or(&[][..], |p| p.items.as_slice());
        render_photo_loupe(
            ctx,
            &mut self.loupe,
            loupe_items,
            &mut self.textures,
            &self.worker,
        );
        if loupe_seq.is_some_and(|seq| !self.loupe.open || seq != self.loupe.detail_seq) {
            for key in self.worker.cancel_queued(ThumbSize::Preview) {
                self.textures.clear_in_flight(&key);
            }
        }

        self.render_confirm_modal(ctx);
        self.render_discard_modal(ctx);
    }

    fn render_confirm_modal(&mut self, ctx: &Context) {
        let Some(dlg) = self.confirm_modal.clone() else {
            return;
        };
        match render_action_modal(
            ctx,
            ActionModalSpec {
                id: "studio_confirm_modal",
                width: 440.0,
                title: &dlg.title,
                description: &dlg.description,
                confirm_label: &dlg.confirm_label,
                cancel_label: format!("{} Cancel (Esc)", fonts::X),
                destructive: dlg.destructive,
            },
        ) {
            Some(true) => {
                self.confirm_modal = None;
                match dlg.action {
                    ConfirmAction::RunJob(req) => self.worker.send(DataCommand::StartJob(req)),
                    ConfirmAction::StopJob(req) => self.worker.send(DataCommand::StopJob(req)),
                    ConfirmAction::DeleteAlbum(name) => {
                        self.worker.send(DataCommand::DeleteAlbum(name));
                    }
                    ConfirmAction::PhotoAction { action, targets } => {
                        self.photos_view.action_busy = true;
                        self.worker.apply_photo_action(action, targets);
                    }
                }
            }
            Some(false) => self.confirm_modal = None,
            None => {}
        }
    }

    fn render_discard_modal(&mut self, ctx: &Context) {
        let Some(nav) = self.discard_nav_modal.clone() else {
            return;
        };
        match render_action_modal(
            ctx,
            ActionModalSpec {
                id: "studio_discard_dirty_modal",
                width: 420.0,
                title: "Discard unsaved changes?",
                description: "You have unsaved edits in this workspace. Discard changes and continue?",
                confirm_label: "Discard & Switch",
                cancel_label: format!("{} Stay Here (Esc)", fonts::X),
                destructive: true,
            },
        ) {
            Some(true) => {
                self.discard_nav_modal = None;
                self.discard_active_edits();
                self.execute_navigation(nav);
            }
            Some(false) => self.discard_nav_modal = None,
            None => {}
        }
    }
}

/// Layout and copy for one confirmation modal.
#[derive(Clone)]
struct ActionModalSpec<'a> {
    id: &'a str,
    width: f32,
    title: &'a str,
    description: &'a str,
    confirm_label: &'a str,
    cancel_label: String,
    destructive: bool,
}

fn render_action_modal(ctx: &Context, spec: ActionModalSpec<'_>) -> Option<bool> {
    let ActionModalSpec {
        id,
        width,
        title,
        description,
        confirm_label,
        cancel_label,
        destructive,
    } = spec;
    let mut confirmed = false;
    let mut cancelled = false;
    let resp = Modal::new(Id::unique(id)).show(ctx, |ui| {
        let pal = Palette::for_ui(ui);
        ui.set_width(width);
        ui.label(RichText::new(title).heading().color(pal.ink));
        ui.add_space(6.0);
        ui.label(RichText::new(description).color(pal.ink_2));
        subtle_divider(ui, &pal);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let confirm_btn = if destructive {
                danger_button(&pal, confirm_label)
            } else {
                primary_button(&pal, confirm_label)
            };
            if ui.add(confirm_btn).clicked() {
                confirmed = true;
            }
            if ui.button(cancel_label).clicked() {
                cancelled = true;
            }
        });
    });
    if confirmed {
        Some(true)
    } else if cancelled || resp.backdrop_response.clicked() {
        Some(false)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::loupe_cover_follow_up;
    use crate::desktop::types::JobStartReq;
    use crate::desktop::ui::worker::{CoverPickOrigin, DataCommand};

    #[test]
    fn loupe_cover_pick_selects_one_nonforced_set_covers() {
        assert!(matches!(
            loupe_cover_follow_up(CoverPickOrigin::Loupe, true, "Show 2019"),
            Some(DataCommand::StartJob(JobStartReq::SetCovers {
                album: Some(name),
                dry_run: false,
                force: false,
            })) if name == "Show 2019"
        ));
        assert!(loupe_cover_follow_up(CoverPickOrigin::Sheet, true, "Show 2019").is_none());
        assert!(loupe_cover_follow_up(CoverPickOrigin::Loupe, false, "Show 2019").is_none());
        assert!(loupe_cover_follow_up(CoverPickOrigin::Sheet, false, "Show 2019").is_none());
    }

    pub(super) fn test_studio_app() -> (
        tempfile::TempDir,
        super::StudioUiApp,
        crate::desktop::runtime::DesktopRuntime,
    ) {
        use std::sync::Arc;

        use w2g_core::config::save_config_doc;
        use w2g_core::config_profiles::ConfigDocument;
        use w2g_db::SyncDatabase;

        use crate::desktop::runtime::DesktopRuntime;

        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = tmp.path().join("config.toml");
        let db = tmp.path().join("state.sqlite3");
        save_config_doc(&cfg, &ConfigDocument::default()).unwrap();
        drop(SyncDatabase::open(&db).unwrap());
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let rt = DesktopRuntime::with_credential_store(
            tmp.path().to_path_buf(),
            cfg,
            db,
            Arc::new(w2g_core::credentials::MemoryCredentialStore::new()),
            Arc::clone(&wake),
            Arc::clone(&wake),
        );
        let app = super::StudioUiApp::new_with_visibility(rt.clone(), &wake, false);
        (tmp, app, rt)
    }

    pub(super) fn render_frame(
        app: &mut super::StudioUiApp,
        ctx: &egui::Context,
        size: egui::Vec2,
        events: Vec<egui::Event>,
    ) -> Vec<(String, egui::Rect)> {
        let mut frame = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                events,
                ..Default::default()
            },
            |ui| app.render(ui),
        );
        frame.textures_delta.clear();
        frame
            .shapes
            .into_iter()
            .filter_map(|shape| {
                let egui::Shape::Text(text) = shape.shape else {
                    return None;
                };
                Some((text.galley.text().to_owned(), text.visual_bounding_rect()))
            })
            .collect()
    }

    #[test]
    fn dashboard_actions_fit_and_pending_card_opens_filtered_photos() {
        use super::state::{ChartRange, WorkspaceTab};
        let (_tmp, mut app, rt) = test_studio_app();
        let ctx = egui::Context::default();
        super::fonts::install_windows_fonts(&ctx);
        super::theme::configure_studio_style(&ctx);
        for (size, theme) in [
            (
                crate::desktop::shell::window::INITIAL_SIZE.into(),
                egui::Theme::Light,
            ),
            (egui::vec2(960.0, 560.0), egui::Theme::Dark),
        ] {
            ctx.set_theme(theme);
            app.workspace = WorkspaceTab::Dashboard;
            render_frame(&mut app, &ctx, size, vec![]);
            let frame = render_frame(&mut app, &ctx, size, vec![]);
            let locate = |label: &str| {
                frame
                    .iter()
                    .find(|(text, _)| text == label)
                    .unwrap_or_else(|| panic!("missing {label}"))
                    .1
            };
            let search = locate("Quick Search");
            let sync = locate(&format!(
                "{}  Sync Now",
                super::fonts::icons::regular::ARROWS_CLOCKWISE
            ));
            assert!(search.right() < sync.left() && sync.right() <= size.x);
            assert!((search.center().y - sync.center().y).abs() < 5.0);
            let mut right = locate("Upload activity").right();
            for range in ChartRange::ALL {
                let label = locate(range.label());
                assert!(right < label.left() && label.right() < locate("Photo status").left());
                right = label.right();
            }
            assert!(locate("Failed").bottom() < size.y);
            let pos = locate("Pending").center();
            for pressed in [true, false] {
                render_frame(
                    &mut app,
                    &ctx,
                    size,
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                );
            }
            assert_eq!(app.workspace, WorkspaceTab::Photos);
            assert_eq!(app.photos_view.filters.status, "pending");
        }
        app.shutdown();
        rt.shutdown_blocking();
    }

    #[test]
    fn idle_studio_reloads_a_changed_login_on_repaint() {
        use crate::desktop::types::{ConnectionStatus, CredentialsUpdateReq};
        if std::env::var_os("WEIBO_COOKIE").is_some() {
            return;
        }
        let (_tmp, mut app, rt) = test_studio_app();
        rt.update_credentials_sync(&CredentialsUpdateReq {
            weibo_cookie: Some("SUB=idle_example".to_owned()),
            ..Default::default()
        })
        .unwrap();
        app.window_visible = true;
        app.app_state = Some(rt.app_state_sync());
        let login = w2g_core::credentials::CredentialKey::WeiboCookie.login_id("idle_example");
        login.set_rejected(true);
        app.poll_background(&egui::Context::default());
        let event = app
            .worker
            .event_rx
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap();
        assert!(
            matches!(event, super::WorkerEvent::AppState(state) if state.auth.weibo_status == ConnectionStatus::LoginRequired)
        );
        login.set_rejected(false);
        app.shutdown();
        rt.shutdown_blocking();
    }

    #[test]
    fn refresh_shortcut_dispatches_and_clears_the_busy_state() {
        let (_tmp, mut app, rt) = test_studio_app();
        let ctx = egui::Context::default();
        super::fonts::install_windows_fonts(&ctx);
        render_frame(
            &mut app,
            &ctx,
            egui::vec2(960.0, 560.0),
            vec![egui::Event::Key {
                key: egui::Key::R,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::COMMAND,
            }],
        );
        assert!(app.refreshing);
        while app.refreshing {
            let event = app
                .worker
                .event_rx
                .recv_timeout(std::time::Duration::from_secs(3))
                .unwrap();
            app.apply_worker_event(&ctx, event);
        }
        assert!(app.overview.is_some());
        app.shutdown();
        rt.shutdown_blocking();
    }

    fn empty_photos_page(page: i64) -> w2g_db::queries::PhotosPage {
        w2g_db::queries::PhotosPage {
            items: Vec::new(),
            total: 0,
            page,
            per_page: super::state::ContactFilters::default().per_page,
            pages: 1,
        }
    }

    #[test]
    fn previous_page_finishes_when_a_db_refresh_arrives_mid_load() {
        use egui_kittest::kittest::Queryable;

        let (_tmp, mut app, rt) = test_studio_app();
        app.workspace = super::WorkspaceTab::Photos;
        app.photos_view.filters.page = 2;
        app.handle_photos(
            0,
            Ok(w2g_db::PhotosPage {
                pages: 2,
                ..empty_photos_page(2)
            }),
        );
        let mut harness = egui_kittest::Harness::builder()
            .with_size(crate::desktop::shell::window::INITIAL_SIZE)
            .with_context_setup(|ctx| {
                super::fonts::install_windows_fonts(ctx);
                super::theme::configure_studio_style(ctx);
            })
            .build_ui_state(|ui, app| app.render(ui), app);
        harness
            .get_by_label(&format!("{} Prev", super::fonts::CARET_LEFT))
            .click();
        harness.run();
        assert!(harness.query_by_label("Loading...").is_some());
        let app = harness.state_mut();
        let super::WorkerEvent::Photos { seq, result } = app
            .worker
            .event_rx
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap()
        else {
            panic!("expected the requested page");
        };
        app.dispatch_db_refresh();
        app.handle_photos(seq, result);
        assert_eq!(app.photos.as_ref().unwrap().page, 1);
        harness.run();
        assert!(harness.query_by_label("Loading...").is_none());
        harness.state_mut().shutdown();
        rt.shutdown_blocking();
    }

    fn assert_stale_results_and_error_busy_flags(
        app: &mut super::StudioUiApp,
        ctx: &egui::Context,
    ) {
        use crate::desktop::ui::worker::WorkerEvent;
        use w2g_sync::maint::photo_actions::PhotoActionKind;

        // Stale (non-zero, mismatched) photo result is ignored entirely: data and loading flag stay.
        app.photo_seq = 5;
        app.flags.loading_photos = true;
        app.apply_worker_event(
            ctx,
            WorkerEvent::Photos {
                seq: 4,
                result: Ok(empty_photos_page(2)),
            },
        );
        assert!(app.photos.is_none());
        assert!(app.flags.loading_photos);
        // An earlier refresh must not restore the old page after navigation.
        app.apply_worker_event(
            ctx,
            WorkerEvent::Photos {
                seq: 0,
                result: Ok(empty_photos_page(1)),
            },
        );
        assert!(app.photos.is_none());
        assert!(app.flags.loading_photos);
        app.apply_worker_event(
            ctx,
            WorkerEvent::Photos {
                seq: 5,
                result: Ok(empty_photos_page(3)),
            },
        );
        assert!(!app.flags.loading_photos);
        assert_eq!(app.photos.as_ref().map(|p| p.page), Some(3));
        // Matching-sequence error clears the loading flag.
        app.flags.loading_photos = true;
        app.apply_worker_event(
            ctx,
            WorkerEvent::Photos {
                seq: 5,
                result: Err("boom".to_owned()),
            },
        );
        assert!(!app.flags.loading_photos);
        assert!(app.photos.is_none());
        // Stale overview error does not clear its loading flag; sequence zero does.
        app.overview_seq = 7;
        app.flags.loading_overview = true;
        app.apply_worker_event(
            ctx,
            WorkerEvent::Overview {
                seq: 6,
                result: Err("stale".to_owned()),
            },
        );
        assert!(app.flags.loading_overview);
        assert!(app.overview.is_none());
        app.apply_worker_event(
            ctx,
            WorkerEvent::Overview {
                seq: 0,
                result: Err("zero".to_owned()),
            },
        );
        assert!(!app.flags.loading_overview);

        // Busy flags clear on errors (album save, schedule save, refresh, photo action).
        app.albums.saving_album = true;
        app.apply_worker_event(
            ctx,
            WorkerEvent::AlbumUpserted {
                requested_name: "A".to_owned(),
                result: Err("nope".to_owned()),
            },
        );
        assert!(!app.albums.saving_album);
        assert_eq!(app.albums.draft_error.as_deref(), Some("nope"));
        app.settings.schedule.saving = true;
        app.apply_worker_event(ctx, WorkerEvent::ScheduleSaved(Err("bad sched".to_owned())));
        assert!(!app.settings.schedule.saving);
        assert_eq!(app.settings.schedule.error.as_deref(), Some("bad sched"));
        assert_credentials_form_events_and_dirty_guard(app, ctx);
        app.refreshing = true;
        app.apply_worker_event(
            ctx,
            WorkerEvent::RefreshCompleted(Some("refresh boom".to_owned())),
        );
        assert!(!app.refreshing);
        app.photos_view.action_busy = true;
        app.apply_worker_event(
            ctx,
            WorkerEvent::PhotoActionDone {
                action: PhotoActionKind::Trash,
                result: Err("trash boom".to_owned()),
            },
        );
        assert!(!app.photos_view.action_busy);
        assert_stale_lookup_results(app, ctx);
    }

    fn assert_credentials_form_events_and_dirty_guard(
        app: &mut super::StudioUiApp,
        ctx: &egui::Context,
    ) {
        use crate::desktop::types::{AuthStatusDto, CredentialsUpdateResp, ScheduleDto};
        use crate::desktop::ui::worker::WorkerEvent;

        app.settings.credentials.weibo_input = "_2A25draft".to_owned();
        app.settings.credentials.show_weibo = true;
        assert!(app.settings.is_dirty());
        app.settings.credentials.saving = true;
        app.apply_worker_event(
            ctx,
            WorkerEvent::CredentialsSaved(Err("bad cookie".to_owned())),
        );
        assert!(!app.settings.credentials.saving);
        assert_eq!(
            app.settings.credentials.error.as_deref(),
            Some("bad cookie")
        );
        assert_eq!(app.settings.credentials.weibo_input, "_2A25draft");
        app.settings.credentials.saving = true;
        app.apply_worker_event(
            ctx,
            WorkerEvent::CredentialsSaved(Ok(CredentialsUpdateResp {
                auth: AuthStatusDto {
                    weibo_status: crate::desktop::types::ConnectionStatus::Configured,
                    weibo_ok: true,
                    weibo_personal: true,
                    weibo_keyring_configured: true,
                    ..Default::default()
                },
                summary: "Saved Weibo cookie (SUB)".to_owned(),
                updated_gp_auth: false,
                updated_weibo_cookie: true,
            })),
        );
        assert!(!app.settings.credentials.saving);
        assert!(app.settings.credentials.error.is_none());
        assert_eq!(app.settings.credentials.weibo_input, "");
        assert!(!app.settings.credentials.show_weibo);
        assert!(!app.settings.credentials.is_dirty());

        let mut sched = ScheduleDto::default();
        app.settings.bind_schedule(&sched, true);
        app.settings.credentials.gp_input = "unsaved_gp".to_owned();
        assert!(app.settings.is_dirty());
        assert!(!app.settings.schedule_is_dirty());
        sched.auto_sync_enabled = true;
        app.settings.bind_schedule(&sched, false);
        assert!(app.settings.schedule.draft.auto_sync_enabled);
        assert_eq!(app.settings.credentials.gp_input, "unsaved_gp");
        app.settings.revert();
        assert!(!app.settings.is_dirty());
        assert_eq!(app.settings.credentials.gp_input, "");
    }

    fn assert_stale_lookup_results(app: &mut super::StudioUiApp, ctx: &egui::Context) {
        use crate::desktop::ui::worker::{SinoTarget, WorkerEvent};

        // Stale lookup results keep the busy flag; matching errors clear it and record the error.
        app.albums.tools.sino_seq = 3;
        app.albums.tools.sino_busy = true;
        app.apply_worker_event(
            ctx,
            WorkerEvent::SinoResult {
                seq: 2,
                target: SinoTarget::AlbumsCard,
                result: Err("stale".to_owned()),
            },
        );
        assert!(app.albums.tools.sino_busy);
        assert!(app.albums.tools.sino_error.is_none());
        app.apply_worker_event(
            ctx,
            WorkerEvent::SinoResult {
                seq: 3,
                target: SinoTarget::AlbumsCard,
                result: Err("sino boom".to_owned()),
            },
        );
        assert!(!app.albums.tools.sino_busy);
        assert_eq!(app.albums.tools.sino_error.as_deref(), Some("sino boom"));
        app.albums.tools.uid_seq = 9;
        app.albums.tools.uid_busy = true;
        app.apply_worker_event(
            ctx,
            WorkerEvent::FindUidResult {
                seq: 8,
                result: Err("stale".to_owned()),
            },
        );
        assert!(app.albums.tools.uid_busy);
        app.apply_worker_event(
            ctx,
            WorkerEvent::FindUidResult {
                seq: 9,
                result: Err("uid boom".to_owned()),
            },
        );
        assert!(!app.albums.tools.uid_busy);
        assert_eq!(app.albums.tools.uid_error.as_deref(), Some("uid boom"));
    }

    fn assert_cover_pick_origins(app: &mut super::StudioUiApp, ctx: &egui::Context) {
        use crate::desktop::ui::worker::WorkerEvent;
        use w2g_sync::maint::cover_picker::PickerAlbumsPayload;

        // A successful Loupe pick leaves the Cover Sheet picking state alone...
        app.albums.picking_pid = Some("pid1".to_owned());
        app.apply_worker_event(
            ctx,
            WorkerEvent::CoverPicked {
                album_name: "Show".to_owned(),
                pid: "pid1".to_owned(),
                origin: CoverPickOrigin::Loupe,
                result: Ok(PickerAlbumsPayload::default()),
            },
        );
        assert_eq!(app.albums.picking_pid.as_deref(), Some("pid1"));
        assert!(app.covers.is_some());
        // ...while a successful sheet pick clears it.
        app.apply_worker_event(
            ctx,
            WorkerEvent::CoverPicked {
                album_name: "Show".to_owned(),
                pid: "pid1".to_owned(),
                origin: CoverPickOrigin::Sheet,
                result: Ok(PickerAlbumsPayload::default()),
            },
        );
        assert!(app.albums.picking_pid.is_none());
    }

    #[test]
    fn cover_advance_waits_for_success_and_keeps_warm_thumbnails() {
        use super::albums::{CoverAdvanceTarget, PendingCoverAdvance};
        use super::texture_cache::TextureSlot;
        use super::{PickerAlbumsPayload, WorkspaceTab};

        let (_tmp, mut app, runtime) = test_studio_app();
        let ctx = egui::Context::default();
        app.workspace = WorkspaceTab::Albums;
        app.albums.selected_album = Some("A".to_owned());
        let advance = PendingCoverAdvance {
            source_title: "A".to_owned(),
            parent_album: Some("A".to_owned()),
            cover_album: None,
            target: CoverAdvanceTarget::NextAlbum("B".to_owned()),
        };
        app.albums.pending_cover_advance = Some(advance.clone());
        app.handle_cover_picked("", "pid", CoverPickOrigin::Sheet, Err("failed".to_owned()));
        assert_eq!(app.albums.selected_album.as_deref(), Some("A"));
        assert!(app.albums.pending_cover_advance.is_none());

        app.textures.store_decoded(
            &ctx,
            "cover:ready".to_owned(),
            egui::ColorImage::filled([2, 2], egui::Color32::WHITE),
        );
        assert!(app.textures.mark_loading("cover:pending"));
        app.albums.pending_cover_advance = Some(advance);
        app.handle_cover_picked(
            "A",
            "pid",
            CoverPickOrigin::Sheet,
            Ok(PickerAlbumsPayload::default()),
        );
        assert_eq!(app.albums.selected_album.as_deref(), Some("B"));
        assert_eq!(app.albums.cover_focus.as_deref(), Some("B"));
        // The next command should load the new grid, with no intervening config or rollup.
        let event = app
            .worker
            .event_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert!(matches!(event, super::WorkerEvent::Covers(Ok(_))));
        app.apply_worker_event(&ctx, event);
        assert!(matches!(
            app.textures.probe("cover:ready"),
            TextureSlot::Ready(_)
        ));
        assert!(matches!(
            app.textures.probe("cover:pending"),
            TextureSlot::Loading
        ));
        app.shutdown();
        runtime.shutdown_blocking();
    }

    #[test]
    fn worker_events_gate_stale_results_clear_busy_flags_and_distinguish_cover_origins() {
        let (_tmp, mut app, rt) = test_studio_app();
        let ctx = egui::Context::default();
        assert_stale_results_and_error_busy_flags(&mut app, &ctx);
        assert_cover_pick_origins(&mut app, &ctx);
        app.shutdown();
        rt.shutdown_blocking();
    }
}
