//! Background worker threads isolating DB queries, TOML writes, and network lookups from the 60fps UI.
//!
//! Key items: `StudioWorker`, `DataCommand`, `WorkerEvent`.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use egui::ColorImage;
use w2g_core::config_profiles::{AlbumOverrides, FavoritesConfig, ScreeningConfig};
use w2g_core::logging::{log_debug, log_error};
use w2g_core::net::sina_cdn::{CdnClient, CdnError, ThumbSize};
use w2g_core::shutdown::StopEvent;
use w2g_db::photos::PhotoFaceBox;
use w2g_db::queries::{
    AlbumRow, FailuresPayload, OverviewPayload, PhotoDetail, PhotoFilterParams, PhotoItem,
    PhotoSortOrder, PhotosPage, UserRow,
};
use w2g_db::{DbError, SyncDatabase};
use w2g_sync::maint::cover_picker::{PickerAlbumsPayload, PickerCell, PickerState};
use w2g_sync::maint::photo_actions::{PhotoActionKind, PhotoActionSummary};
use w2g_sync::ports::{FaceAnalyzer, FacePolicy};

use crate::desktop::dashboard_cache::{CdnFetcher, DashboardState};
use crate::desktop::runtime::DesktopRuntime;
use crate::desktop::types::{
    AlbumDeleteReq, AlbumUpsertReq, AppStateDto, ConfigViewDto, CredentialsUpdateReq,
    CredentialsUpdateResp, FindUidReq, FindUidRespDto, JobStartReq, ScheduleDto, ScheduleUpdateReq,
    SinoLookupReq, SinoLookupRespDto, SyncStartReq, SyncStopReq,
};
use crate::desktop::ui::thumb_loader::{ThumbLoaderPool, ThumbRequest};

const WORKER_CHANNEL_CLOSED: &str = "background worker channel closed";
pub(crate) const WORKER_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) struct GridPreview {
    pub uid: String,
    pub pid: String,
    pub overrides: AlbumOverrides,
    pub image: Arc<ColorImage>,
}

struct FallbackCdnFetcher;

impl CdnFetcher for FallbackCdnFetcher {
    fn fetch_bytes(&self, _url: &str) -> Result<Vec<u8>, CdnError> {
        Err(CdnError::Fetch("HTTP client unavailable".to_owned()))
    }
}

/// Target consumer for a Sino-Vietnamese dictionary lookup response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SinoTarget {
    AlbumsCard,
    QuickLauncher,
}

/// Owned snapshot of Photos DB query parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OwnedPhotoQuery {
    pub(crate) album: String,
    pub(crate) uid: String,
    pub(crate) status: String,
    pub(crate) q: String,
    pub(crate) order: PhotoSortOrder,
    pub(crate) page: i64,
    pub(crate) per_page: i64,
}

/// Where a cover pick was started, carried through success and dead-channel events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CoverPickOrigin {
    Sheet,
    Loupe,
}

/// Commands dispatched asynchronously from the `egui` thread to background workers.
#[derive(Debug)]
pub(crate) enum DataCommand {
    HydrateStartup {
        days: i64,
        hours: Option<i64>,
    },
    ForceRefreshAll {
        days: i64,
        hours: Option<i64>,
        photo_query: Option<(u64, OwnedPhotoQuery)>,
        cover_focus: Option<String>,
    },
    LoadAppState,
    LoadOverview {
        seq: u64,
        days: i64,
        hours: Option<i64>,
        force: bool,
    },
    LoadSlices {
        force: bool,
    },
    LoadPhotos {
        seq: u64,
        query: OwnedPhotoQuery,
    },
    LoadPhotoDetail {
        seq: u64,
        uid: String,
        pid: String,
    },
    LoadConfig,
    UpsertAlbum(AlbumUpsertReq),
    DeleteAlbum(String),
    SaveSchedule(ScheduleUpdateReq),
    SaveCredentials(CredentialsUpdateReq),
    StartSync(SyncStartReq),
    StopJob(SyncStopReq),
    StartJob(JobStartReq),
    ToggleLiveWatch,
    TriggerWatchCheck,
    ToggleRunAtLogin,
    LoadCovers {
        focus: Option<String>,
    },
    PickCover {
        uid: String,
        pid: String,
        origin: CoverPickOrigin,
    },
    Shutdown,
}

#[derive(Debug)]
enum PhotoCommand {
    LoadPhotos {
        seq: u64,
        query: OwnedPhotoQuery,
    },
    PrefetchRow {
        seq: u64,
        query: OwnedPhotoQuery,
        cols: usize,
    },
    LoadPhotoDetail {
        seq: u64,
        uid: String,
        pid: String,
    },
    PrefetchCovers(String),
    Shutdown,
}

#[derive(Debug)]
enum LookupCommand {
    Sino {
        seq: u64,
        target: SinoTarget,
        req: SinoLookupReq,
    },
    FindUid {
        seq: u64,
        req: FindUidReq,
    },
    PhotoAction {
        action: PhotoActionKind,
        targets: Vec<(String, String)>,
    },
    Shutdown,
}

/// Results pushed back from background workers onto the `egui` thread.
#[derive(Debug)]
pub(crate) enum WorkerEvent {
    AppState(AppStateDto),
    Overview {
        seq: u64,
        result: Result<Arc<OverviewPayload>, String>,
    },
    Slices {
        albums: Vec<AlbumRow>,
        users: Vec<UserRow>,
        failures: FailuresPayload,
    },
    Photos {
        seq: u64,
        result: Result<PhotosPage, String>,
    },
    PhotoPreviews {
        seq: u64,
        cols: usize,
        items: Vec<PhotoItem>,
    },
    PhotoDetail {
        seq: u64,
        result: Result<Option<PhotoDetail>, String>,
    },
    Config(ConfigViewDto),
    AlbumUpserted {
        requested_name: String,
        result: Result<ConfigViewDto, String>,
    },
    AlbumDeleted {
        deleted_name: String,
        result: Result<ConfigViewDto, String>,
    },
    ScheduleSaved(Result<ScheduleDto, String>),
    CredentialsSaved(Result<CredentialsUpdateResp, String>),
    JobAction(Result<String, String>),
    Covers(Result<PickerAlbumsPayload, String>),
    CoverPreviews {
        album: String,
        cells: Vec<PickerCell>,
    },
    CoverPicked {
        album_name: String,
        pid: String,
        origin: CoverPickOrigin,
        result: Result<PickerAlbumsPayload, String>,
    },
    DataError(String),
    SinoResult {
        seq: u64,
        target: SinoTarget,
        result: Result<SinoLookupRespDto, String>,
    },
    FindUidResult {
        seq: u64,
        result: Result<FindUidRespDto, String>,
    },
    PhotoActionDone {
        action: PhotoActionKind,
        result: Result<PhotoActionSummary, String>,
    },
    RefreshCompleted(Option<String>),
    FaceBoxes(Vec<PhotoFaceBox>),
    ThumbLoaded {
        key: String,
        image: ColorImage,
    },
    ThumbFailed {
        key: String,
        error: String,
    },
    ThumbDropped(String),
}

struct WorkerBackingState {
    dashboard: DashboardState,
    picker: PickerState,
}

struct QueuedDataCommand {
    seq: u64,
    cmd: DataCommand,
}

#[derive(Clone)]
struct DataSeqTrackers {
    overview: Arc<AtomicU64>,
    app_state: Arc<AtomicU64>,
    slices: Arc<AtomicU64>,
    slices_force_pending: Arc<AtomicBool>,
    covers: Arc<AtomicU64>,
}

impl DataSeqTrackers {
    fn new() -> Self {
        Self {
            overview: Arc::new(AtomicU64::new(0)),
            app_state: Arc::new(AtomicU64::new(0)),
            slices: Arc::new(AtomicU64::new(0)),
            slices_force_pending: Arc::new(AtomicBool::new(false)),
            covers: Arc::new(AtomicU64::new(0)),
        }
    }

    fn enqueue_slices(&self, force: bool) -> u64 {
        if force {
            self.slices_force_pending.store(true, Ordering::Release);
        }
        self.slices.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn claim_slices_run(&self, seq: u64, force: bool) -> Option<bool> {
        if seq < self.slices.load(Ordering::Acquire) {
            return None;
        }
        let pending_force = self.slices_force_pending.swap(false, Ordering::AcqRel);
        Some(force || pending_force)
    }
}

/// Per-target Sino lookup sequence so superseded queries never reach the network.
#[derive(Default)]
struct SinoSeqTrackers {
    albums_card: AtomicU64,
    quick_launcher: AtomicU64,
}

impl SinoSeqTrackers {
    fn for_target(&self, target: SinoTarget) -> &AtomicU64 {
        match target {
            SinoTarget::AlbumsCard => &self.albums_card,
            SinoTarget::QuickLauncher => &self.quick_launcher,
        }
    }

    fn is_current(&self, target: SinoTarget, seq: u64) -> bool {
        seq >= self.for_target(target).load(Ordering::Acquire)
    }
}

fn spawn_worker<F>(name: &str, event: &'static str, job: F) -> Option<JoinHandle<()>>
where
    F: FnOnce() + Send + 'static,
{
    match thread::Builder::new().name(name.to_owned()).spawn(job) {
        Ok(handle) => Some(handle),
        Err(err) => {
            log_error(
                "desktop.ui.worker",
                Some(event),
                &[],
                &format!("failed to spawn {name}: {err}"),
            );
            None
        }
    }
}

/// Handle owned by the `egui` application to submit non-blocking work and receive [`WorkerEvent`]s.
pub(crate) struct StudioWorker {
    data_tx: mpsc::Sender<QueuedDataCommand>,
    photo_tx: mpsc::Sender<PhotoCommand>,
    face_tx: Option<mpsc::Sender<Vec<GridPreview>>>,
    lookup_tx: mpsc::Sender<LookupCommand>,
    event_tx: mpsc::Sender<WorkerEvent>,
    pub(crate) event_rx: mpsc::Receiver<WorkerEvent>,
    latest_photo_seq: Arc<AtomicU64>,
    data_seqs: DataSeqTrackers,
    sino_seqs: Arc<SinoSeqTrackers>,
    action_stop: Arc<StopEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
    send_fault_logged: Arc<AtomicBool>,
    thumbs: ThumbLoaderPool,
    data_thread: Option<JoinHandle<()>>,
    photo_thread: Option<JoinHandle<()>>,
    face_thread: Option<JoinHandle<()>>,
    lookup_thread: Option<JoinHandle<()>>,
}

impl StudioWorker {
    pub(crate) fn spawn(runtime: DesktopRuntime, wake: &Arc<dyn Fn() + Send + Sync>) -> Self {
        let (data_tx, data_rx) = mpsc::channel::<QueuedDataCommand>();
        let (photo_tx, photo_rx) = mpsc::channel::<PhotoCommand>();
        let (lookup_tx, lookup_rx) = mpsc::channel::<LookupCommand>();
        let (event_tx, event_rx) = mpsc::channel::<WorkerEvent>();
        let latest_photo_seq = Arc::new(AtomicU64::new(0));
        let data_seqs = DataSeqTrackers::new();
        let sino_seqs = Arc::new(SinoSeqTrackers::default());
        let action_stop = Arc::new(StopEvent::new());
        let wake_handle = Arc::clone(wake);

        let db_path = runtime.db_path().to_path_buf();
        let cdn: Arc<dyn CdnFetcher> = match CdnClient::try_new() {
            Ok(client) => Arc::new(client),
            Err(_) => Arc::new(FallbackCdnFetcher),
        };
        let dashboard = DashboardState::new(db_path, cdn);
        let photo_dashboard = dashboard.clone();
        let picker = runtime.picker();
        let photo_picker = picker.clone();
        let thumbs = ThumbLoaderPool::spawn(&dashboard, &event_tx, wake);

        let backing = WorkerBackingState { dashboard, picker };
        let rt_data = runtime.clone();
        let tx_data = event_tx.clone();
        let wake_data = Arc::clone(wake);
        let data_seqs_ref = data_seqs.clone();
        let stop_data = Arc::clone(&action_stop);
        let data_thread = spawn_worker("w2g-ui-data", "spawn_data", move || {
            run_data_loop(
                &rt_data,
                &backing,
                &data_rx,
                &tx_data,
                &wake_data,
                &data_seqs_ref,
                &stop_data,
            );
        });

        let tx_photos = event_tx.clone();
        let wake_photos = Arc::clone(wake);
        let photo_seq_ref = Arc::clone(&latest_photo_seq);
        let stop_photos = Arc::clone(&action_stop);
        let photo_thread = spawn_worker("w2g-ui-photos", "spawn_photos", move || {
            run_photos_loop(
                &photo_dashboard,
                &photo_picker,
                &photo_rx,
                &tx_photos,
                &wake_photos,
                &photo_seq_ref,
                &stop_photos,
            );
        });

        let (face_tx, face_rx) = mpsc::channel();
        let face_thread = spawn_face_worker(
            runtime.clone(),
            face_rx,
            event_tx.clone(),
            Arc::clone(wake),
            Arc::clone(&action_stop),
        );

        let tx_lookup = event_tx.clone();
        let wake_lookup = Arc::clone(wake);
        let stop_lookup = Arc::clone(&action_stop);
        let sino_lookup = Arc::clone(&sino_seqs);
        let lookup_thread = spawn_worker("w2g-ui-lookup", "spawn_lookup", move || {
            run_lookup_loop(
                &runtime,
                &lookup_rx,
                &tx_lookup,
                &wake_lookup,
                &stop_lookup,
                &sino_lookup,
            );
        });

        Self {
            data_tx,
            photo_tx,
            face_tx: Some(face_tx),
            lookup_tx,
            event_tx,
            event_rx,
            latest_photo_seq,
            data_seqs,
            sino_seqs,
            action_stop,
            wake: wake_handle,
            send_fault_logged: Arc::new(AtomicBool::new(false)),
            thumbs,
            data_thread,
            photo_thread,
            face_thread,
            lookup_thread,
        }
    }

    pub(crate) fn send(&self, cmd: DataCommand) {
        if let Some(events) = self.queue_data(cmd) {
            for event in events {
                self.report_channel_failure(event);
            }
        }
    }

    /// Enqueue a command, returning UI-matching error events if its worker is gone.
    fn queue_data(&self, cmd: DataCommand) -> Option<Vec<WorkerEvent>> {
        let failure_events = data_error_events(&cmd);
        match cmd {
            DataCommand::LoadPhotos { seq, query } => {
                self.latest_photo_seq.store(seq, Ordering::Relaxed);
                self.photo_tx
                    .send(PhotoCommand::LoadPhotos { seq, query })
                    .err()
                    .map(|_| failure_events)
            }
            DataCommand::LoadPhotoDetail { seq, uid, pid } => self
                .photo_tx
                .send(PhotoCommand::LoadPhotoDetail { seq, uid, pid })
                .err()
                .map(|_| failure_events),
            DataCommand::LoadAppState => {
                let seq = self.data_seqs.app_state.fetch_add(1, Ordering::AcqRel) + 1;
                self.data_tx
                    .send(QueuedDataCommand {
                        seq,
                        cmd: DataCommand::LoadAppState,
                    })
                    .err()
                    .map(|_| failure_events)
            }
            DataCommand::LoadSlices { force } => {
                let seq = self.data_seqs.enqueue_slices(force);
                self.data_tx
                    .send(QueuedDataCommand {
                        seq,
                        cmd: DataCommand::LoadSlices { force },
                    })
                    .err()
                    .map(|_| failure_events)
            }
            DataCommand::LoadOverview {
                seq,
                days,
                hours,
                force,
            } => {
                self.data_seqs.overview.store(seq, Ordering::Relaxed);
                self.data_tx
                    .send(QueuedDataCommand {
                        seq: 0,
                        cmd: DataCommand::LoadOverview {
                            seq,
                            days,
                            hours,
                            force,
                        },
                    })
                    .err()
                    .map(|_| failure_events)
            }
            cmd @ DataCommand::LoadCovers { .. } => {
                let seq = self.data_seqs.covers.fetch_add(1, Ordering::AcqRel) + 1;
                self.data_tx
                    .send(QueuedDataCommand { seq, cmd })
                    .err()
                    .map(|_| failure_events)
            }
            cmd @ (DataCommand::HydrateStartup { .. }
            | DataCommand::ForceRefreshAll { .. }
            | DataCommand::LoadConfig
            | DataCommand::UpsertAlbum(_)
            | DataCommand::DeleteAlbum(_)
            | DataCommand::SaveSchedule(_)
            | DataCommand::SaveCredentials(_)
            | DataCommand::StartSync(_)
            | DataCommand::StopJob(_)
            | DataCommand::StartJob(_)
            | DataCommand::ToggleLiveWatch
            | DataCommand::TriggerWatchCheck
            | DataCommand::ToggleRunAtLogin
            | DataCommand::PickCover { .. }
            | DataCommand::Shutdown) => self
                .data_tx
                .send(QueuedDataCommand { seq: 0, cmd })
                .err()
                .map(|_| failure_events),
        }
    }

    /// Log a dead channel once, then unblock any UI spinner waiting on that command.
    fn report_channel_failure(&self, event: WorkerEvent) {
        if !self.send_fault_logged.swap(true, Ordering::AcqRel) {
            log_error(
                "desktop.ui.worker",
                Some("channel_send"),
                &[],
                WORKER_CHANNEL_CLOSED,
            );
        }
        let _ = self.event_tx.send(event);
        (self.wake)();
    }

    pub(crate) fn lookup_sino(&self, seq: u64, target: SinoTarget, req: SinoLookupReq) {
        self.sino_seqs
            .for_target(target)
            .store(seq, Ordering::Release);
        if self
            .lookup_tx
            .send(LookupCommand::Sino { seq, target, req })
            .is_err()
        {
            self.report_channel_failure(WorkerEvent::SinoResult {
                seq,
                target,
                result: Err(WORKER_CHANNEL_CLOSED.to_owned()),
            });
        }
    }

    pub(crate) fn lookup_find_uid(&self, seq: u64, req: FindUidReq) {
        if self
            .lookup_tx
            .send(LookupCommand::FindUid { seq, req })
            .is_err()
        {
            self.report_channel_failure(WorkerEvent::FindUidResult {
                seq,
                result: Err(WORKER_CHANNEL_CLOSED.to_owned()),
            });
        }
    }

    pub(crate) fn apply_photo_action(
        &self,
        action: PhotoActionKind,
        targets: Vec<(String, String)>,
    ) {
        if self
            .lookup_tx
            .send(LookupCommand::PhotoAction { action, targets })
            .is_err()
        {
            self.report_channel_failure(WorkerEvent::PhotoActionDone {
                action,
                result: Err(WORKER_CHANNEL_CLOSED.to_owned()),
            });
        }
    }

    pub(crate) fn request_thumb(&self, req: ThumbRequest) {
        self.thumbs.enqueue(req, &self.event_tx);
    }

    pub(super) fn cancel_queued(&self, size: ThumbSize) -> Vec<String> {
        self.thumbs.cancel_queued(size)
    }

    pub(super) fn prefetch_photo_row(&self, seq: u64, mut query: OwnedPhotoQuery, cols: usize) {
        // Keep the page size so the cached cursor and search offsets still match.
        query.page += 1;
        let _ = self
            .photo_tx
            .send(PhotoCommand::PrefetchRow { seq, query, cols });
    }

    pub(super) fn backfill_faces(&self, previews: Vec<GridPreview>) -> bool {
        self.face_tx
            .as_ref()
            .is_some_and(|tx| tx.send(previews).is_ok())
    }

    pub(crate) fn prefetch_covers(&self, album: String) {
        // Speculative reads must never hold up a write on the data worker.
        let _ = self.photo_tx.send(PhotoCommand::PrefetchCovers(album));
    }

    pub(crate) fn replace_thumb_prefetch(&self, requests: Vec<ThumbRequest>) -> Vec<String> {
        self.thumbs.replace_prefetch(requests)
    }

    pub(crate) fn shutdown(&mut self) {
        self.action_stop.set();
        self.face_tx.take();
        self.thumbs.shutdown();
        let _ = self.data_tx.send(QueuedDataCommand {
            seq: 0,
            cmd: DataCommand::Shutdown,
        });
        let _ = self.photo_tx.send(PhotoCommand::Shutdown);
        let _ = self.lookup_tx.send(LookupCommand::Shutdown);
        if let Some(h) = self.data_thread.take() {
            join_worker_bounded(h, "data", WORKER_JOIN_TIMEOUT);
        }
        if let Some(h) = self.photo_thread.take() {
            join_worker_bounded(h, "photo", WORKER_JOIN_TIMEOUT);
        }
        if let Some(h) = self.face_thread.take() {
            join_worker_bounded(h, "face", WORKER_JOIN_TIMEOUT);
        }
        if let Some(h) = self.lookup_thread.take() {
            join_worker_bounded(h, "lookup", WORKER_JOIN_TIMEOUT);
        }
    }
}

pub(crate) fn join_worker_bounded(handle: JoinHandle<()>, name: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while !handle.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    if handle.is_finished() {
        let _ = handle.join();
    } else {
        log_error(
            "desktop.ui.worker",
            Some("worker_join_timeout"),
            &[],
            &format!(
                "{name} worker still busy after {}s; detaching it",
                timeout.as_secs()
            ),
        );
    }
}

/// Error events for a dead worker channel, shaped like each command's success event.
fn data_error_events(cmd: &DataCommand) -> Vec<WorkerEvent> {
    let err = || WORKER_CHANNEL_CLOSED.to_owned();
    match cmd {
        DataCommand::HydrateStartup { .. } => vec![
            WorkerEvent::DataError(err()),
            WorkerEvent::Overview {
                seq: 0,
                result: Err(err()),
            },
        ],
        DataCommand::LoadOverview { seq, .. } => vec![WorkerEvent::Overview {
            seq: *seq,
            result: Err(err()),
        }],
        DataCommand::ForceRefreshAll { .. } => vec![WorkerEvent::RefreshCompleted(Some(err()))],
        DataCommand::LoadPhotos { seq, .. } => vec![WorkerEvent::Photos {
            seq: *seq,
            result: Err(err()),
        }],
        DataCommand::LoadPhotoDetail { seq, .. } => vec![WorkerEvent::PhotoDetail {
            seq: *seq,
            result: Err(err()),
        }],
        DataCommand::UpsertAlbum(req) => vec![WorkerEvent::AlbumUpserted {
            requested_name: req.name.clone(),
            result: Err(err()),
        }],
        DataCommand::DeleteAlbum(name) => vec![WorkerEvent::AlbumDeleted {
            deleted_name: name.clone(),
            result: Err(err()),
        }],
        DataCommand::SaveSchedule(_) => vec![WorkerEvent::ScheduleSaved(Err(err()))],
        DataCommand::SaveCredentials(_) => vec![WorkerEvent::CredentialsSaved(Err(err()))],
        DataCommand::StartSync(_)
        | DataCommand::StopJob(_)
        | DataCommand::StartJob(_)
        | DataCommand::ToggleLiveWatch
        | DataCommand::TriggerWatchCheck
        | DataCommand::ToggleRunAtLogin => vec![WorkerEvent::JobAction(Err(err()))],
        DataCommand::LoadCovers { .. } => vec![WorkerEvent::Covers(Err(err()))],
        DataCommand::PickCover { pid, origin, .. } => vec![WorkerEvent::CoverPicked {
            album_name: String::new(),
            pid: pid.clone(),
            origin: *origin,
            result: Err(err()),
        }],
        DataCommand::LoadAppState
        | DataCommand::LoadSlices { .. }
        | DataCommand::LoadConfig
        | DataCommand::Shutdown => vec![WorkerEvent::DataError(err())],
    }
}

fn run_lookup_loop(
    runtime: &DesktopRuntime,
    rx: &mpsc::Receiver<LookupCommand>,
    tx: &mpsc::Sender<WorkerEvent>,
    wake: &Arc<dyn Fn() + Send + Sync>,
    action_stop: &Arc<StopEvent>,
    sino_seqs: &SinoSeqTrackers,
) {
    while !action_stop.is_set() {
        let Ok(cmd) = rx.recv() else {
            break;
        };
        if action_stop.is_set() {
            break;
        }
        let event = match cmd {
            LookupCommand::Shutdown => break,
            LookupCommand::Sino { seq, target, req } => {
                if !sino_seqs.is_current(target, seq) {
                    continue;
                }
                WorkerEvent::SinoResult {
                    seq,
                    target,
                    result: runtime.lookup_sino_sync(&req).map_err(|e| e.message),
                }
            }
            LookupCommand::FindUid { seq, req } => WorkerEvent::FindUidResult {
                seq,
                result: runtime.lookup_find_uid_sync(&req).map_err(|e| e.message),
            },
            LookupCommand::PhotoAction { action, targets } => WorkerEvent::PhotoActionDone {
                action,
                result: runtime
                    .apply_photo_action_sync(action, targets, Some(action_stop.as_ref()))
                    .map_err(|e| e.message),
            },
        };
        if tx.send(event).is_err() {
            break;
        }
        (wake)();
    }
}

fn spawn_face_worker(
    runtime: DesktopRuntime,
    rx: mpsc::Receiver<Vec<GridPreview>>,
    tx: mpsc::Sender<WorkerEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
    stop: Arc<StopEvent>,
) -> Option<JoinHandle<()>> {
    spawn_worker("w2g-ui-faces", "spawn_faces", move || {
        let mut db = None;
        while let Ok(previews) = rx.recv() {
            if stop.is_set() {
                break;
            }
            let saved = backfill_grid(&runtime, &mut db, previews, &stop).unwrap_or_else(|err| {
                log_debug("desktop.ui.faces", Some("backfill"), &[], &err.to_string());
                Vec::new()
            });
            if tx.send(WorkerEvent::FaceBoxes(saved)).is_err() {
                break;
            }
            wake();
        }
    })
}

fn backfill_grid(
    runtime: &DesktopRuntime,
    db: &mut Option<SyncDatabase>,
    previews: Vec<GridPreview>,
    stop: &StopEvent,
) -> Result<Vec<PhotoFaceBox>, w2g_sync::SyncError> {
    let Some((detector, screening)) = runtime.preview_face_filter()? else {
        return Ok(Vec::new());
    };
    let boxes = previews
        .into_iter()
        .take_while(|_| !stop.is_set())
        .filter_map(|preview| detect_preview(preview, detector.as_ref(), screening.clone()))
        .collect::<Vec<_>>();
    if boxes.is_empty() || stop.is_set() {
        return Ok(Vec::new());
    }
    let writer = match db {
        Some(writer) => writer,
        None => db.insert(SyncDatabase::open_existing(runtime.db_path())?),
    };
    Ok(writer.photos.backfill_face_boxes(boxes)?)
}

fn detect_preview(
    preview: GridPreview,
    detector: &dyn FaceAnalyzer,
    mut screening: ScreeningConfig,
) -> Option<PhotoFaceBox> {
    let GridPreview {
        uid,
        pid,
        image,
        overrides,
    } = preview;
    overrides.apply_to(&mut screening, &mut FavoritesConfig::default());
    let [width, height] = image.resolution();
    let rgb: Vec<_> = image
        .pixels()
        .iter()
        .flat_map(|p| [p.r(), p.g(), p.b()])
        .collect();
    let result = detector.analyze_rgb(
        &rgb,
        width as u32,
        height as u32,
        FacePolicy::from(&screening),
    );
    Some(PhotoFaceBox {
        uid,
        pid,
        bounds: result.best_box_norm?,
    })
}

fn run_photos_loop(
    dashboard: &DashboardState,
    picker: &PickerState,
    rx: &mpsc::Receiver<PhotoCommand>,
    tx: &mpsc::Sender<WorkerEvent>,
    wake: &Arc<dyn Fn() + Send + Sync>,
    latest_photo_seq: &AtomicU64,
    action_stop: &Arc<StopEvent>,
) {
    while !action_stop.is_set() {
        let Ok(cmd) = rx.recv() else {
            break;
        };
        if action_stop.is_set() {
            break;
        }
        match cmd {
            PhotoCommand::Shutdown => break,
            PhotoCommand::PrefetchCovers(album) => {
                if let Ok(payload) = picker.albums_blocking(Some(&album))
                    && let Some(target) = payload.albums.into_iter().find(|t| !t.cells.is_empty())
                {
                    if tx
                        .send(WorkerEvent::CoverPreviews {
                            album,
                            cells: target.cells,
                        })
                        .is_err()
                    {
                        break;
                    }
                    (wake)();
                }
            }
            PhotoCommand::LoadPhotos { seq, query } => {
                if seq < latest_photo_seq.load(Ordering::Relaxed) {
                    continue;
                }
                let res = query_photos(dashboard, &query).map_err(|e| e.to_string());
                if tx.send(WorkerEvent::Photos { seq, result: res }).is_err() {
                    break;
                }
                (wake)();
            }
            PhotoCommand::PrefetchRow { seq, query, cols } => {
                if seq == latest_photo_seq.load(Ordering::Relaxed)
                    && let Ok(mut page) = query_photos(dashboard, &query)
                {
                    page.items.truncate(cols);
                    if tx
                        .send(WorkerEvent::PhotoPreviews {
                            seq,
                            cols,
                            items: page.items,
                        })
                        .is_err()
                    {
                        break;
                    }
                    (wake)();
                }
            }
            PhotoCommand::LoadPhotoDetail { seq, uid, pid } => {
                let res = dashboard
                    .photo_detail_blocking(&uid, &pid)
                    .map_err(|e| e.to_string());
                if tx
                    .send(WorkerEvent::PhotoDetail { seq, result: res })
                    .is_err()
                {
                    break;
                }
                (wake)();
            }
        }
    }
}

fn run_data_loop(
    runtime: &DesktopRuntime,
    backing: &WorkerBackingState,
    rx: &mpsc::Receiver<QueuedDataCommand>,
    tx: &mpsc::Sender<WorkerEvent>,
    wake: &Arc<dyn Fn() + Send + Sync>,
    seqs: &DataSeqTrackers,
    action_stop: &Arc<StopEvent>,
) {
    while !action_stop.is_set() {
        let Ok(queued) = rx.recv() else {
            break;
        };
        if action_stop.is_set() || matches!(queued.cmd, DataCommand::Shutdown) {
            break;
        }
        if handle_data_command(runtime, backing, queued, tx, seqs) {
            (wake)();
        }
    }
}

fn load_covers(
    picker: &PickerState,
    focus: Option<&str>,
    seq: u64,
    latest: &AtomicU64,
    tx: &mpsc::Sender<WorkerEvent>,
) -> bool {
    if seq != latest.load(Ordering::Acquire) {
        return false;
    }
    let result = picker.albums_blocking(focus).map_err(|e| e.to_string());
    if seq != latest.load(Ordering::Acquire) {
        return false;
    }
    let _ = tx.send(WorkerEvent::Covers(result));
    true
}

fn hydrate_startup(
    runtime: &DesktopRuntime,
    backing: &WorkerBackingState,
    days: i64,
    hours: Option<i64>,
    tx: &mpsc::Sender<WorkerEvent>,
) {
    let _ = tx.send(WorkerEvent::AppState(runtime.app_state_sync()));
    let _ = tx.send(WorkerEvent::Config(runtime.get_config_sync()));
    let ov = backing.dashboard.overview_blocking(days, hours, false);
    let _ = tx.send(WorkerEvent::Overview {
        seq: 0,
        result: ov.map_err(|e| e.to_string()),
    });
    match query_slices(&backing.dashboard, false) {
        Ok((albums, users, failures)) => {
            let _ = tx.send(WorkerEvent::Slices {
                albums,
                users,
                failures,
            });
        }
        Err(err) => {
            let _ = tx.send(WorkerEvent::DataError(err.to_string()));
        }
    }
    let _ = tx.send(WorkerEvent::Covers(
        backing
            .picker
            .albums_blocking(None)
            .map_err(|e| e.to_string()),
    ));
}

fn handle_data_command(
    runtime: &DesktopRuntime,
    backing: &WorkerBackingState,
    queued: QueuedDataCommand,
    tx: &mpsc::Sender<WorkerEvent>,
    seqs: &DataSeqTrackers,
) -> bool {
    match queued.cmd {
        DataCommand::HydrateStartup { days, hours } => {
            hydrate_startup(runtime, backing, days, hours, tx);
            true
        }
        DataCommand::ForceRefreshAll {
            days,
            hours,
            photo_query,
            cover_focus,
        } => {
            handle_force_refresh(
                runtime,
                backing,
                days,
                hours,
                photo_query,
                cover_focus.as_deref(),
                tx,
            );
            true
        }
        DataCommand::LoadAppState => {
            if queued.seq < seqs.app_state.load(Ordering::Acquire) {
                return false;
            }
            let _ = tx.send(WorkerEvent::AppState(runtime.app_state_sync()));
            true
        }
        DataCommand::LoadOverview {
            seq,
            days,
            hours,
            force,
        } => {
            if seq != 0 && seq < seqs.overview.load(Ordering::Relaxed) {
                return false;
            }
            let res = backing
                .dashboard
                .overview_blocking(days, hours, force)
                .map_err(|e| e.to_string());
            let _ = tx.send(WorkerEvent::Overview { seq, result: res });
            true
        }
        DataCommand::LoadSlices { force } => {
            let Some(effective_force) = seqs.claim_slices_run(queued.seq, force) else {
                return false;
            };
            match query_slices(&backing.dashboard, effective_force) {
                Ok((albums, users, failures)) => {
                    let _ = tx.send(WorkerEvent::Slices {
                        albums,
                        users,
                        failures,
                    });
                }
                Err(err) => {
                    let _ = tx.send(WorkerEvent::DataError(err.to_string()));
                }
            }
            true
        }
        DataCommand::LoadCovers { focus } => load_covers(
            &backing.picker,
            focus.as_deref(),
            queued.seq,
            &seqs.covers,
            tx,
        ),
        cmd @ (DataCommand::LoadConfig
        | DataCommand::UpsertAlbum(_)
        | DataCommand::DeleteAlbum(_)
        | DataCommand::SaveSchedule(_)
        | DataCommand::SaveCredentials(_)
        | DataCommand::StartSync(_)
        | DataCommand::StopJob(_)
        | DataCommand::StartJob(_)
        | DataCommand::ToggleLiveWatch
        | DataCommand::TriggerWatchCheck
        | DataCommand::ToggleRunAtLogin
        | DataCommand::PickCover { .. }) => {
            handle_mutation_command(runtime, backing, cmd, tx);
            true
        }
        // `queue_data` routes photo commands to the photo queue and `run_data_loop`
        // stops on `Shutdown`, so these never reach the data loop; ignore defensively.
        DataCommand::LoadPhotos { .. }
        | DataCommand::LoadPhotoDetail { .. }
        | DataCommand::Shutdown => true,
    }
}

fn handle_force_refresh(
    runtime: &DesktopRuntime,
    backing: &WorkerBackingState,
    days: i64,
    hours: Option<i64>,
    photo_query: Option<(u64, OwnedPhotoQuery)>,
    cover_focus: Option<&str>,
    tx: &mpsc::Sender<WorkerEvent>,
) {
    let mut first_err: Option<String> = None;
    runtime.invalidate_auth_cache();
    let _ = tx.send(WorkerEvent::AppState(runtime.app_state_sync()));
    let _ = tx.send(WorkerEvent::Config(runtime.get_config_sync()));
    match backing.dashboard.overview_blocking(days, hours, true) {
        Ok(ov) => {
            let _ = tx.send(WorkerEvent::Overview {
                seq: 0,
                result: Ok(ov),
            });
        }
        Err(e) => first_err = Some(e.to_string()),
    }
    match query_slices(&backing.dashboard, true) {
        Ok((albums, users, failures)) => {
            let _ = tx.send(WorkerEvent::Slices {
                albums,
                users,
                failures,
            });
        }
        Err(e) if first_err.is_none() => first_err = Some(e.to_string()),
        Err(_) => {}
    }
    if let Some((seq, q)) = photo_query {
        let res = query_photos(&backing.dashboard, &q).map_err(|e| e.to_string());
        if let Err(ref e) = res
            && first_err.is_none()
        {
            first_err = Some(e.clone());
        }
        let _ = tx.send(WorkerEvent::Photos { seq, result: res });
    }
    let _ = tx.send(WorkerEvent::Covers(
        backing
            .picker
            .albums_blocking(cover_focus)
            .map_err(|e| e.to_string()),
    ));
    let _ = tx.send(WorkerEvent::RefreshCompleted(first_err));
}

fn handle_mutation_command(
    runtime: &DesktopRuntime,
    backing: &WorkerBackingState,
    cmd: DataCommand,
    tx: &mpsc::Sender<WorkerEvent>,
) {
    match cmd {
        DataCommand::LoadConfig => {
            let _ = tx.send(WorkerEvent::Config(runtime.get_config_sync()));
        }
        DataCommand::UpsertAlbum(req) => {
            let requested_name = req.name.clone();
            let res = runtime.upsert_album_sync(req).map_err(|e| e.message);
            let _ = tx.send(WorkerEvent::AlbumUpserted {
                requested_name,
                result: res,
            });
            let _ = tx.send(WorkerEvent::AppState(runtime.app_state_sync()));
        }
        DataCommand::DeleteAlbum(deleted_name) => {
            let res = runtime
                .delete_album_sync(&AlbumDeleteReq {
                    name: deleted_name.clone(),
                })
                .map_err(|e| e.message);
            let _ = tx.send(WorkerEvent::AlbumDeleted {
                deleted_name,
                result: res,
            });
            let _ = tx.send(WorkerEvent::AppState(runtime.app_state_sync()));
        }
        DataCommand::SaveSchedule(req) => {
            let res = runtime.update_schedule_sync(&req).map_err(|e| e.message);
            let _ = tx.send(WorkerEvent::ScheduleSaved(res));
            let _ = tx.send(WorkerEvent::AppState(runtime.app_state_sync()));
        }
        DataCommand::SaveCredentials(req) => {
            let res = runtime.update_credentials_sync(&req).map_err(|e| e.message);
            let _ = tx.send(WorkerEvent::CredentialsSaved(res));
            let _ = tx.send(WorkerEvent::AppState(runtime.app_state_sync()));
        }
        DataCommand::StartSync(req) => {
            let res = runtime
                .start_sync_sync(&req)
                .map(|r| r.message)
                .map_err(|e| e.message);
            let _ = tx.send(WorkerEvent::JobAction(res));
            let _ = tx.send(WorkerEvent::AppState(runtime.app_state_sync()));
        }
        DataCommand::StopJob(req) => {
            let res = runtime
                .stop_sync_sync(&req)
                .map(|r| r.message)
                .map_err(|e| e.message);
            let _ = tx.send(WorkerEvent::JobAction(res));
            let _ = tx.send(WorkerEvent::AppState(runtime.app_state_sync()));
        }
        DataCommand::StartJob(req) => {
            let res = runtime
                .start_job_sync(req)
                .map(|r| r.message)
                .map_err(|e| e.message);
            let _ = tx.send(WorkerEvent::JobAction(res));
            let _ = tx.send(WorkerEvent::AppState(runtime.app_state_sync()));
        }
        DataCommand::ToggleLiveWatch => {
            let res = runtime
                .toggle_live_watch()
                .map(|enabled| {
                    if enabled {
                        "Live Feed Watch enabled".to_owned()
                    } else {
                        "Live Feed Watch disabled".to_owned()
                    }
                })
                .map_err(|e| e.to_string());
            let _ = tx.send(WorkerEvent::JobAction(res));
            let _ = tx.send(WorkerEvent::AppState(runtime.app_state_sync()));
        }
        DataCommand::TriggerWatchCheck => {
            let res = runtime
                .trigger_watch_check_sync()
                .map(|r| r.message)
                .map_err(|e| e.message);
            let _ = tx.send(WorkerEvent::JobAction(res));
            let _ = tx.send(WorkerEvent::AppState(runtime.app_state_sync()));
        }
        DataCommand::ToggleRunAtLogin => {
            let res = runtime
                .toggle_run_at_login()
                .map(|enabled| {
                    if enabled {
                        "Launch at Windows Login enabled".to_owned()
                    } else {
                        "Launch at Windows Login disabled".to_owned()
                    }
                })
                .map_err(|e| e.to_string());
            let _ = tx.send(WorkerEvent::JobAction(res));
            let _ = tx.send(WorkerEvent::AppState(runtime.app_state_sync()));
        }
        DataCommand::PickCover { uid, pid, origin } => {
            let (album_name, res) = match backing.picker.pick_cover_blocking(&uid, &pid) {
                Ok((title, payload)) => (title, Ok(payload)),
                Err(err) => (String::new(), Err(err.to_string())),
            };
            let _ = tx.send(WorkerEvent::CoverPicked {
                album_name,
                pid,
                origin,
                result: res,
            });
        }
        // Handled by `handle_data_command`, the photo queue, or the data loop itself.
        DataCommand::HydrateStartup { .. }
        | DataCommand::ForceRefreshAll { .. }
        | DataCommand::LoadAppState
        | DataCommand::LoadOverview { .. }
        | DataCommand::LoadSlices { .. }
        | DataCommand::LoadCovers { .. }
        | DataCommand::LoadPhotos { .. }
        | DataCommand::LoadPhotoDetail { .. }
        | DataCommand::Shutdown => {}
    }
}

fn query_slices(
    dashboard: &DashboardState,
    force: bool,
) -> Result<(Vec<AlbumRow>, Vec<UserRow>, FailuresPayload), DbError> {
    let albums = dashboard.albums_blocking(force)?;
    let users = dashboard.users_blocking(force)?;
    let failures = dashboard.failures_blocking(force)?;
    Ok((
        albums.as_ref().clone(),
        users.as_ref().clone(),
        failures.as_ref().clone(),
    ))
}

fn query_photos(dashboard: &DashboardState, q: &OwnedPhotoQuery) -> Result<PhotosPage, DbError> {
    dashboard.photos_blocking(&PhotoFilterParams {
        album: (!q.album.is_empty()).then_some(q.album.as_str()),
        uid: (!q.uid.is_empty()).then_some(q.uid.as_str()),
        status: (!q.status.is_empty()).then_some(q.status.as_str()),
        q: (!q.q.trim().is_empty()).then_some(q.q.trim()),
        order: q.order,
        page: q.page.max(1),
        per_page: q.per_page,
    })
}

#[cfg(test)]
mod tests {
    use crate::desktop::types::{
        AlbumOverrides, AlbumUpsertReq, JobStartReq, ScheduleUpdateReq, SyncStartReq, SyncStopReq,
    };
    use w2g_db::queries::PhotoSortOrder;

    use super::{
        CoverPickOrigin, CredentialsUpdateReq, DataCommand, DataSeqTrackers, OwnedPhotoQuery,
        SinoSeqTrackers, SinoTarget, WorkerEvent, data_error_events,
    };

    fn event_name(ev: &WorkerEvent) -> &'static str {
        match ev {
            WorkerEvent::AppState(_) => "AppState",
            WorkerEvent::Overview { .. } => "Overview",
            WorkerEvent::Slices { .. } => "Slices",
            WorkerEvent::Photos { .. } => "Photos",
            WorkerEvent::PhotoPreviews { .. } => "PhotoPreviews",
            WorkerEvent::PhotoDetail { .. } => "PhotoDetail",
            WorkerEvent::Config(_) => "Config",
            WorkerEvent::AlbumUpserted { .. } => "AlbumUpserted",
            WorkerEvent::AlbumDeleted { .. } => "AlbumDeleted",
            WorkerEvent::ScheduleSaved(_) => "ScheduleSaved",
            WorkerEvent::CredentialsSaved(_) => "CredentialsSaved",
            WorkerEvent::JobAction(_) => "JobAction",
            WorkerEvent::Covers(_) => "Covers",
            WorkerEvent::CoverPreviews { .. } => "CoverPreviews",
            WorkerEvent::CoverPicked { .. } => "CoverPicked",
            WorkerEvent::DataError(_) => "DataError",
            WorkerEvent::SinoResult { .. } => "SinoResult",
            WorkerEvent::FindUidResult { .. } => "FindUidResult",
            WorkerEvent::PhotoActionDone { .. } => "PhotoActionDone",
            WorkerEvent::RefreshCompleted(_) => "RefreshCompleted",
            WorkerEvent::FaceBoxes(_) => "FaceBoxes",
            WorkerEvent::ThumbLoaded { .. } => "ThumbLoaded",
            WorkerEvent::ThumbFailed { .. } => "ThumbFailed",
            WorkerEvent::ThumbDropped(_) => "ThumbDropped",
        }
    }

    #[test]
    fn photo_grid_prefetches_one_filtered_row_after_visible_tiles_settle() {
        use crate::desktop::shell::window::INITIAL_SIZE;
        use crate::desktop::ui::{
            WorkspaceTab, fonts,
            state::ContactSort,
            tests::{render_frame, test_studio_app},
            texture_cache::{TextureSlot, grid_key},
            theme,
        };
        use std::sync::Arc;
        use std::time::Duration;
        use w2g_core::models::PhotoStatus;
        use w2g_db::{PhotoRecord, PostRecord, SyncDatabase};

        let (_tmp, mut app, runtime) = test_studio_app();
        let offline = super::DashboardState::new(
            runtime.db_path().to_path_buf(),
            Arc::new(super::FallbackCdnFetcher),
        );
        app.worker.thumbs =
            super::ThumbLoaderPool::spawn(&offline, &app.worker.event_tx, &app.worker.wake);
        let db = SyncDatabase::open_existing(runtime.db_path()).unwrap();
        let mut photos: Vec<_> = (0..32)
            .map(|i| {
                let mut photo = PhotoRecord::new(format!("p{i}"), "post", PhotoStatus::Uploaded);
                photo.taken_ts = Some(f64::from(i + 1));
                photo
            })
            .collect();
        photos[0].status = PhotoStatus::NoFace;
        db.photos
            .record_batch_sync("u", 1, &["post"], &photos, None, &[PostRecord::new("post")])
            .unwrap();
        let ctx = egui::Context::default();
        fonts::install_windows_fonts(&ctx);
        theme::configure_studio_style(&ctx);
        app.workspace = WorkspaceTab::Photos;
        app.photos_view.filters.sort = ContactSort::Oldest;
        app.photos_view.filters.status = "uploaded".to_owned();
        app.trigger_photos_load();
        let recv = |worker: &super::StudioWorker| {
            worker
                .event_rx
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
        };
        app.apply_worker_event(&ctx, recv(&app.worker));
        let key = |i| grid_key("u", &format!("p{i}"));
        for i in 1..=20 {
            app.textures.store_failed(key(i), "offline".to_owned());
        }
        assert!(app.textures.mark_loading(&key(21)));
        render_frame(&mut app, &ctx, INITIAL_SIZE.into(), vec![]);
        assert_eq!(app.photos_view.prefetched_cols, None);
        app.textures.store_decoded(
            &ctx,
            key(21),
            egui::ColorImage::filled([2, 2], egui::Color32::WHITE),
        );
        render_frame(&mut app, &ctx, INITIAL_SIZE.into(), vec![]);
        render_frame(&mut app, &ctx, INITIAL_SIZE.into(), vec![]);
        let row = recv(&app.worker);
        let WorkerEvent::PhotoPreviews { items, .. } = &row else {
            panic!("expected next row, got {row:?}");
        };
        assert_eq!(
            items.iter().map(|i| i.pid.as_str()).collect::<Vec<_>>(),
            ["p22", "p23", "p24", "p25", "p26", "p27", "p28"]
        );
        app.apply_worker_event(
            &ctx,
            WorkerEvent::PhotoPreviews {
                seq: app.photo_seq - 1,
                cols: 7,
                items: items.clone(),
            },
        );
        assert!(matches!(app.textures.probe(&key(22)), TextureSlot::Missing));

        // A cached tile is skipped. Speculative failures can retry when visible.
        app.textures.store_decoded(
            &ctx,
            key(22),
            egui::ColorImage::filled([2, 2], egui::Color32::WHITE),
        );
        app.apply_worker_event(&ctx, row);
        for _ in 23..=28 {
            let event = recv(&app.worker);
            assert!(matches!(event, WorkerEvent::ThumbDropped(_)));
            app.apply_worker_event(&ctx, event);
        }
        assert!(matches!(app.textures.probe(&key(23)), TextureSlot::Missing));
        assert!(matches!(
            app.textures.probe(&key(22)),
            TextureSlot::Ready(_)
        ));

        app.textures.clear_failures();
        app.photos_view.filters.page = 2;
        app.trigger_photos_load();
        render_frame(&mut app, &ctx, INITIAL_SIZE.into(), vec![]);
        assert!(matches!(app.textures.probe(&key(1)), TextureSlot::Missing));
        app.apply_worker_event(&ctx, recv(&app.worker));
        assert_eq!(app.photos.as_ref().unwrap().page, 2);
        for i in 23..=31 {
            app.textures.store_failed(key(i), "offline".to_owned());
        }
        render_frame(&mut app, &ctx, INITIAL_SIZE.into(), vec![]);
        assert_eq!(app.photos_view.prefetched_cols, None);
        app.shutdown();
        runtime.shutdown_blocking();
    }

    #[test]
    fn superseded_cover_focus_does_not_publish_a_roster() {
        let tmp = tempfile::TempDir::new().unwrap();
        let picker = super::PickerState::new(tmp.path().join("missing.sqlite3"));
        let latest = std::sync::atomic::AtomicU64::new(2);
        let (tx, rx) = std::sync::mpsc::channel();
        assert!(!super::load_covers(&picker, Some("A"), 1, &latest, &tx));
        assert!(rx.try_recv().is_err());
        assert!(super::load_covers(&picker, Some("B"), 2, &latest, &tx));
        assert!(matches!(rx.try_recv(), Ok(WorkerEvent::Covers(Ok(_)))));
    }

    #[test]
    fn dead_channel_events_match_each_command_success_event() {
        let query = OwnedPhotoQuery {
            album: String::new(),
            uid: String::new(),
            status: String::new(),
            q: String::new(),
            order: PhotoSortOrder::Newest,
            page: 1,
            per_page: 18,
        };
        let schedule = ScheduleUpdateReq {
            auto_sync_enabled: false,
            auto_sync_times: Vec::new(),
            auto_sync_interval_hours: 0,
            auto_trash_enabled: false,
            auto_trash_times: Vec::new(),
            auto_trash_interval_hours: 0,
            live_watch_enabled: false,
            live_watch_interval_minutes: 15,
            run_at_login: false,
            close_to_tray: false,
        };
        let album = AlbumUpsertReq {
            original_name: None,
            name: "a".to_owned(),
            han: None,
            uids: Vec::new(),
            overrides: AlbumOverrides::default(),
        };
        let cases: Vec<(DataCommand, &[&str])> = vec![
            (
                DataCommand::HydrateStartup {
                    days: 1,
                    hours: None,
                },
                &["DataError", "Overview"],
            ),
            (
                DataCommand::ForceRefreshAll {
                    days: 1,
                    hours: None,
                    photo_query: None,
                    cover_focus: None,
                },
                &["RefreshCompleted"],
            ),
            (DataCommand::LoadAppState, &["DataError"]),
            (
                DataCommand::LoadOverview {
                    seq: 1,
                    days: 1,
                    hours: None,
                    force: false,
                },
                &["Overview"],
            ),
            (DataCommand::LoadSlices { force: false }, &["DataError"]),
            (DataCommand::LoadPhotos { seq: 1, query }, &["Photos"]),
            (
                DataCommand::LoadPhotoDetail {
                    seq: 1,
                    uid: "u".to_owned(),
                    pid: "p".to_owned(),
                },
                &["PhotoDetail"],
            ),
            (DataCommand::LoadConfig, &["DataError"]),
            (DataCommand::UpsertAlbum(album), &["AlbumUpserted"]),
            (DataCommand::DeleteAlbum("a".to_owned()), &["AlbumDeleted"]),
            (DataCommand::SaveSchedule(schedule), &["ScheduleSaved"]),
            (
                DataCommand::SaveCredentials(CredentialsUpdateReq::default()),
                &["CredentialsSaved"],
            ),
            (
                DataCommand::StartSync(SyncStartReq::default()),
                &["JobAction"],
            ),
            (DataCommand::StopJob(SyncStopReq::default()), &["JobAction"]),
            (DataCommand::StartJob(JobStartReq::CheckDb), &["JobAction"]),
            (DataCommand::ToggleLiveWatch, &["JobAction"]),
            (DataCommand::TriggerWatchCheck, &["JobAction"]),
            (DataCommand::ToggleRunAtLogin, &["JobAction"]),
            (DataCommand::LoadCovers { focus: None }, &["Covers"]),
            (
                DataCommand::PickCover {
                    uid: "u".to_owned(),
                    pid: "p".to_owned(),
                    origin: CoverPickOrigin::Sheet,
                },
                &["CoverPicked"],
            ),
            (
                DataCommand::PickCover {
                    uid: "u".to_owned(),
                    pid: "p".to_owned(),
                    origin: CoverPickOrigin::Loupe,
                },
                &["CoverPicked"],
            ),
            (DataCommand::Shutdown, &["DataError"]),
        ];
        for (cmd, expected) in cases {
            let names: Vec<_> = data_error_events(&cmd).iter().map(event_name).collect();
            assert_eq!(names.as_slice(), expected, "wrong events for {cmd:?}");
        }
    }

    #[test]
    fn cover_pick_events_carry_their_origin() {
        let loupe = data_error_events(&DataCommand::PickCover {
            uid: "u".to_owned(),
            pid: "p".to_owned(),
            origin: CoverPickOrigin::Loupe,
        });
        let sheet = data_error_events(&DataCommand::PickCover {
            uid: "u".to_owned(),
            pid: "p".to_owned(),
            origin: CoverPickOrigin::Sheet,
        });
        assert!(matches!(
            loupe.as_slice(),
            [WorkerEvent::CoverPicked {
                origin: CoverPickOrigin::Loupe,
                ..
            }]
        ));
        assert!(matches!(
            sheet.as_slice(),
            [WorkerEvent::CoverPicked {
                origin: CoverPickOrigin::Sheet,
                ..
            }]
        ));
    }

    #[test]
    fn slices_force_pending_does_not_leak_and_coalesces() {
        let trackers = DataSeqTrackers::new();

        // Direct `force: true` run must clear `slices_force_pending` so a following `force: false`
        // does not inherit stale force bypass.
        let s1 = trackers.enqueue_slices(true);
        assert_eq!(trackers.claim_slices_run(s1, true), Some(true));
        let s2 = trackers.enqueue_slices(false);
        assert_eq!(trackers.claim_slices_run(s2, false), Some(false));

        // Coalesced `force: true` followed by `force: false`: older dropped, latest inherits force,
        // and subsequent `force: false` sees `false`.
        let s3 = trackers.enqueue_slices(true);
        let s4 = trackers.enqueue_slices(false);
        assert_eq!(trackers.claim_slices_run(s3, true), None);
        assert_eq!(trackers.claim_slices_run(s4, false), Some(true));
        let s5 = trackers.enqueue_slices(false);
        assert_eq!(trackers.claim_slices_run(s5, false), Some(false));
    }

    #[test]
    fn sino_seq_tracks_each_target_independently() {
        let seqs = SinoSeqTrackers::default();
        let quick = seqs.for_target(SinoTarget::QuickLauncher);
        let albums = seqs.for_target(SinoTarget::AlbumsCard);

        quick.store(7, std::sync::atomic::Ordering::Relaxed);
        albums.store(2, std::sync::atomic::Ordering::Relaxed);
        assert!(seqs.is_current(SinoTarget::QuickLauncher, 7));
        assert!(!seqs.is_current(SinoTarget::QuickLauncher, 6));
        assert!(seqs.is_current(SinoTarget::AlbumsCard, 2));
        assert!(!seqs.is_current(SinoTarget::AlbumsCard, 1));
        // A newer quick-launcher query must not supersede an albums-card request.
        quick.store(9, std::sync::atomic::Ordering::Relaxed);
        assert!(seqs.is_current(SinoTarget::AlbumsCard, 2));
    }

    #[test]
    fn event_name_distinguishes_thumbnail_variants() {
        let loaded = WorkerEvent::ThumbLoaded {
            key: "k".to_owned(),
            image: egui::ColorImage::new([1, 1], vec![egui::Color32::BLACK]),
        };
        let failed = WorkerEvent::ThumbFailed {
            key: "k".to_owned(),
            error: "e".to_owned(),
        };
        let dropped = WorkerEvent::ThumbDropped("k".to_owned());
        assert_eq!(event_name(&loaded), "ThumbLoaded");
        assert_eq!(event_name(&failed), "ThumbFailed");
        assert_eq!(event_name(&dropped), "ThumbDropped");
    }
}
