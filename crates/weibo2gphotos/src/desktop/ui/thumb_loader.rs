//! Bounded multi-threaded thumbnail fetcher & decoder for Sina CDN (`wx1..wx4`).

use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use egui::ColorImage;
use image::imageops::FilterType;
use image::{DynamicImage, ImageDecoder, ImageReader, Limits};
use w2g_core::logging::log_error;

use crate::desktop::dashboard_cache::DashboardState;
use crate::desktop::ui::worker::{WORKER_JOIN_TIMEOUT, WorkerEvent, join_worker_bounded};
use w2g_core::net::sina_cdn::ThumbSize;

const THUMB_WORKER_THREADS: usize = 8;
const MAX_QUEUED_REQUESTS: usize = 256;
const MAX_DECODE_WIDTH: u32 = 8192;
const MAX_DECODE_HEIGHT: u32 = 16384;
const MAX_DECODE_ALLOC_BYTES: u64 = 64 * 1024 * 1024;

/// Source of an image to decode off the GUI thread.
#[derive(Debug, Clone)]
pub(crate) struct ThumbJobSource {
    pub(crate) pid: String,
    pub(crate) ext: Option<String>,
    pub(crate) size: ThumbSize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ThumbPriority {
    Prefetch,
    Tile,
    FirstRow,
    Loupe,
}

#[derive(Debug, Clone)]
pub(crate) struct ThumbRequest {
    pub(super) priority: ThumbPriority,
    pub(crate) key: String,
    pub(crate) source: ThumbJobSource,
}

#[derive(Default)]
struct QueueState {
    queue: VecDeque<ThumbRequest>,
    shutting_down: bool,
}

impl QueueState {
    fn cancel_queued(&mut self, size: ThumbSize) -> Vec<String> {
        let mut dropped = Vec::new();
        self.queue.retain_mut(|req| {
            if req.source.size == size {
                dropped.push(std::mem::take(&mut req.key));
                return false;
            }
            true
        });
        dropped
    }

    fn enqueue(&mut self, req: ThumbRequest) -> Option<String> {
        // Pop from the back. Keep the first row in reading order and newer viewports ahead of older ones.
        let index = self.queue.partition_point(|pending| {
            pending.priority < req.priority
                || (pending.priority == req.priority && req.priority != ThumbPriority::FirstRow)
        });
        self.queue.insert(index, req);
        if self.queue.len() > MAX_QUEUED_REQUESTS {
            return self.queue.pop_front().map(|req| req.key);
        }
        None
    }

    fn replace_prefetch(&mut self, requests: Vec<ThumbRequest>) -> Vec<String> {
        let count = self
            .queue
            .partition_point(|req| req.priority == ThumbPriority::Prefetch);
        let mut dropped: Vec<_> = self.queue.drain(..count).map(|req| req.key).collect();
        let room = MAX_QUEUED_REQUESTS.saturating_sub(self.queue.len());
        let mut requests = requests.into_iter();
        for req in requests.by_ref().take(room) {
            self.queue.push_front(req);
        }
        dropped.extend(requests.map(|req| req.key));
        dropped
    }
}

/// Background thread pool fetching Sina CDN thumbnails into [`ColorImage`]s.
pub(crate) struct ThumbLoaderPool {
    shared: Arc<(Mutex<QueueState>, Condvar)>,
    handles: Vec<JoinHandle<()>>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl ThumbLoaderPool {
    pub(crate) fn spawn(
        dashboard: &DashboardState,
        event_tx: &mpsc::Sender<WorkerEvent>,
        wake: &Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let shared = Arc::new((Mutex::new(QueueState::default()), Condvar::new()));
        let mut handles = Vec::with_capacity(THUMB_WORKER_THREADS);

        for idx in 0..THUMB_WORKER_THREADS {
            let shared_ref = Arc::clone(&shared);
            let dashboard_ref = dashboard.clone();
            let tx_ref = event_tx.clone();
            let wake_ref = Arc::clone(wake);

            match thread::Builder::new()
                .name(format!("w2g-ui-thumb-{idx}"))
                .spawn(move || {
                    thumb_worker_loop(&shared_ref, &dashboard_ref, &tx_ref, &wake_ref);
                }) {
                Ok(handle) => handles.push(handle),
                Err(err) => {
                    log_error(
                        "desktop.ui.thumb",
                        Some("spawn_worker"),
                        &[],
                        &format!("failed to spawn thumbnail worker {idx}: {err}"),
                    );
                }
            }
        }

        Self {
            shared,
            handles,
            wake: Arc::clone(wake),
        }
    }

    /// Drop the lowest priority work first if the queue fills up.
    pub(crate) fn enqueue(&self, req: ThumbRequest, event_tx: &mpsc::Sender<WorkerEvent>) {
        let (lock, cvar) = &*self.shared;
        let mut guard = w2g_core::lock_mutex(lock);
        if guard.shutting_down {
            return;
        }
        if self.handles.is_empty() {
            let _ = event_tx.send(WorkerEvent::ThumbFailed {
                key: req.key,
                error: "thumbnail workers unavailable".to_owned(),
            });
            (self.wake)();
            return;
        }
        let dropped_key = guard.enqueue(req);
        drop(guard);
        cvar.notify_one();
        if let Some(key) = dropped_key {
            let _ = event_tx.send(WorkerEvent::ThumbDropped(key));
        }
    }

    /// Leave running requests alone so a new page can reuse their results.
    pub(super) fn cancel_queued(&self, size: ThumbSize) -> Vec<String> {
        w2g_core::lock_mutex(&self.shared.0).cancel_queued(size)
    }

    /// Keep only the next target's speculative work. Return discarded keys to the UI
    /// synchronously so newly visible cells can claim them in the same frame.
    pub(crate) fn replace_prefetch(&self, requests: Vec<ThumbRequest>) -> Vec<String> {
        let (lock, cvar) = &*self.shared;
        let mut guard = w2g_core::lock_mutex(lock);
        if guard.shutting_down || self.handles.is_empty() {
            return requests.into_iter().map(|req| req.key).collect();
        }
        let dropped = guard.replace_prefetch(requests);
        let has_work = !guard.queue.is_empty();
        drop(guard);
        if has_work {
            cvar.notify_all();
        }
        dropped
    }

    pub(crate) fn shutdown(&mut self) {
        let (lock, cvar) = &*self.shared;
        {
            let mut guard = w2g_core::lock_mutex(lock);
            guard.shutting_down = true;
            guard.queue.clear();
        };
        cvar.notify_all();
        // Stalled CDN requests share one shutdown budget regardless of pool size.
        let deadline = Instant::now() + WORKER_JOIN_TIMEOUT;
        for handle in self.handles.drain(..) {
            join_worker_bounded(
                handle,
                "thumb",
                deadline.saturating_duration_since(Instant::now()),
            );
        }
    }
}

impl Drop for ThumbLoaderPool {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn thumb_worker_loop(
    shared: &(Mutex<QueueState>, Condvar),
    dashboard: &DashboardState,
    tx: &mpsc::Sender<WorkerEvent>,
    wake: &Arc<dyn Fn() + Send + Sync>,
) {
    let (lock, cvar) = shared;
    loop {
        let next_req = {
            let guard = w2g_core::lock_mutex(lock);
            let mut guard = w2g_core::wait_condvar_while(cvar, guard, |s| {
                s.queue.is_empty() && !s.shutting_down
            });
            if guard.shutting_down {
                break;
            }
            let Some(request) = guard.queue.pop_back() else {
                continue;
            };
            request
        };

        let event = match fetch_and_decode_sina(dashboard, &next_req.source) {
            Ok(image) => WorkerEvent::ThumbLoaded {
                key: next_req.key,
                image,
            },
            Err(_) if next_req.priority == ThumbPriority::Prefetch => {
                WorkerEvent::ThumbDropped(next_req.key)
            }
            Err(error) => WorkerEvent::ThumbFailed {
                key: next_req.key,
                error,
            },
        };
        if tx.send(event).is_err() {
            break;
        }
        (wake)();
    }
}

fn fetch_and_decode_sina(
    dashboard: &DashboardState,
    source: &ThumbJobSource,
) -> Result<ColorImage, String> {
    let (url, _) = dashboard
        .resolve_thumb_url_with_ext_blocking(&source.pid, source.ext.as_deref(), source.size)?
        .ok_or_else(|| "unknown pid".to_owned())?;
    let bytes = dashboard.cdn.fetch_bytes(&url).map_err(|e| e.to_string())?;
    decode_rgba_bounded(&bytes, source.size)
}

fn decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_WIDTH);
    limits.max_image_height = Some(MAX_DECODE_HEIGHT);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    limits
}

fn decode_rgba_bounded(bytes: &[u8], size: ThumbSize) -> Result<ColorImage, String> {
    let max_edge = match size {
        ThumbSize::Small => 300,
        ThumbSize::Grid => 360,
        ThumbSize::Preview => 1280,
    };
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("decode failed: {e}"))?;
    let mut limits = decode_limits();
    reader.limits(limits.clone());
    let decode_error = |e| format!("decode failed: {e}");
    let mut decoder = reader.into_decoder().map_err(decode_error)?;
    // Keep ImageReader::decode's allocation budget while reading the screening orientation.
    limits
        .reserve(decoder.total_bytes())
        .map_err(decode_error)?;
    decoder.set_limits(limits).map_err(decode_error)?;
    let orientation = if matches!(size, ThumbSize::Grid | ThumbSize::Preview) {
        decoder.orientation().ok()
    } else {
        None
    };
    let mut image = DynamicImage::from_decoder(decoder).map_err(decode_error)?;
    if let Some(orientation) = orientation {
        image.apply_orientation(orientation);
    }
    let fitted = if image.width() > max_edge || image.height() > max_edge {
        image.resize(max_edge, max_edge, FilterType::Triangle)
    } else {
        image
    };
    let rgba = fitted.into_rgba8();
    let dims = [rgba.width() as usize, rgba.height() as usize];
    Ok(ColorImage::from_rgba_unmultiplied(dims, rgba.as_raw()))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use image::{ImageFormat, Rgba, RgbaImage};
    use tempfile::TempDir;
    use w2g_core::models::{PhotoStatus, PostStatus};
    use w2g_db::{PhotoRecord, PostRecord, SyncDatabase};

    use super::*;
    use crate::desktop::dashboard_cache::{CdnFetcher, DashboardState};
    use w2g_core::net::sina_cdn::CdnError;

    struct StaticCdn {
        bytes: Arc<[u8]>,
    }

    impl CdnFetcher for StaticCdn {
        fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, CdnError> {
            if !url.ends_with("/orj360/pid001.jpg") {
                return Err(CdnError::Fetch(format!("unexpected grid URL {url}")));
            }
            Ok(self.bytes.to_vec())
        }
    }

    #[test]
    fn grid_fetches_the_full_frame_and_matches_screening_orientation() {
        use image::{ImageEncoder, RgbImage, codecs::jpeg::JpegEncoder};

        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("state.sqlite3");
        let db = SyncDatabase::open(&db_path).unwrap();
        let mut post = PostRecord::new("post_1");
        post.status = Some(PostStatus::Done);
        let mut photo = PhotoRecord::new("pid001", "post_1", PhotoStatus::Uploaded);
        photo.filename = Some("u1-p1-i01.jpg".to_owned());
        db.photos
            .record_batch_sync("u1", 1, &["post_1"], &[photo], None, &[post])
            .unwrap();
        db.close();

        let mut jpeg = Vec::new();
        let mut encoder = JpegEncoder::new(&mut jpeg);
        // TIFF orientation 6 rotates the landscape pixels into a portrait.
        let exif = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
        encoder.set_exif_metadata(exif.to_vec()).unwrap();
        encoder.encode_image(&RgbImage::new(4, 2)).unwrap();
        assert_eq!(
            decode_rgba_bounded(&jpeg, ThumbSize::Preview)
                .unwrap()
                .resolution(),
            [2, 4]
        );

        let dashboard = DashboardState::new(
            db_path,
            Arc::new(StaticCdn {
                bytes: Arc::from(jpeg),
            }),
        );
        let (event_tx, event_rx) = mpsc::channel();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let mut pool = ThumbLoaderPool::spawn(&dashboard, &event_tx, &wake);
        pool.enqueue(
            ThumbRequest {
                priority: ThumbPriority::Tile,
                key: "small:pid001".to_owned(),
                source: ThumbJobSource {
                    size: ThumbSize::Grid,
                    pid: "pid001".to_owned(),
                    ext: Some(".jpg".to_owned()),
                },
            },
            &event_tx,
        );

        let ev = event_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        match ev {
            WorkerEvent::ThumbLoaded { key, image } => {
                assert_eq!(key, "small:pid001");
                assert_eq!(image.resolution(), [2, 4]);
            }
            other => panic!("expected ThumbLoaded, got {other:?}"),
        }
        pool.shutdown();
    }

    struct GateFlag {
        open: Mutex<bool>,
        cv: Condvar,
    }

    impl GateFlag {
        fn new() -> Self {
            Self {
                open: Mutex::new(false),
                cv: Condvar::new(),
            }
        }

        fn wait(&self) {
            let guard = self.open.lock().unwrap();
            drop(self.cv.wait_while(guard, |open| !*open).unwrap());
        }

        fn open(&self) {
            *self.open.lock().unwrap() = true;
            self.cv.notify_all();
        }
    }

    struct GatedCdn {
        bytes: Arc<[u8]>,
        entered_tx: Mutex<mpsc::Sender<String>>,
        release_first: Arc<GateFlag>,
        release_rest: Arc<GateFlag>,
    }

    impl CdnFetcher for GatedCdn {
        fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, CdnError> {
            let is_blk0 = url.contains("pblk0");
            let is_blk = url.contains("pblk");
            if is_blk {
                let _ = self.entered_tx.lock().unwrap().send(url.to_owned());
            }
            if is_blk0 {
                self.release_first.wait();
            } else if is_blk {
                self.release_rest.wait();
            }
            Ok(self.bytes.to_vec())
        }
    }

    #[test]
    fn thumb_loader_pool_evicts_oldest_and_decodes_lifo() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("state.sqlite3");
        let db = SyncDatabase::open(&db_path).unwrap();
        let mut post = PostRecord::new("post_1");
        post.status = Some(PostStatus::Done);
        let photos: Vec<PhotoRecord> = (0..THUMB_WORKER_THREADS)
            .map(|idx| format!("pblk{idx}"))
            .chain(std::iter::once("pid_q".to_owned()))
            .enumerate()
            .map(|(i, pid)| {
                let mut photo = PhotoRecord::new(pid, "post_1", PhotoStatus::Uploaded);
                photo.filename = Some(format!("u1-p1-i{:02}.png", i + 1));
                photo
            })
            .collect();
        db.photos
            .record_batch_sync("u1", 1, &["post_1"], &photos, None, &[post])
            .unwrap();
        db.close();

        let img = RgbaImage::from_pixel(2, 2, Rgba([40, 50, 60, 255]));
        let mut png = Vec::new();
        img.write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .unwrap();

        let (entered_tx, entered_rx) = mpsc::channel();
        let release_first = Arc::new(GateFlag::new());
        let release_rest = Arc::new(GateFlag::new());
        let cdn = Arc::new(GatedCdn {
            bytes: Arc::from(png),
            entered_tx: Mutex::new(entered_tx),
            release_first: Arc::clone(&release_first),
            release_rest: Arc::clone(&release_rest),
        });
        let dashboard = DashboardState::new(db_path, cdn);
        let (event_tx, event_rx) = mpsc::channel();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let mut pool = ThumbLoaderPool::spawn(&dashboard, &event_tx, &wake);

        // Occupy every worker inside `GatedCdn`.
        for idx in 0..THUMB_WORKER_THREADS {
            pool.enqueue(
                ThumbRequest {
                    priority: ThumbPriority::Tile,
                    key: format!("blk_{idx}"),
                    source: ThumbJobSource {
                        size: ThumbSize::Small,
                        pid: format!("pblk{idx}"),
                        ext: None,
                    },
                },
                &event_tx,
            );
        }
        for _ in 0..THUMB_WORKER_THREADS {
            entered_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("worker thread should enter GatedCdn");
        }

        // Fill queue past `MAX_QUEUED_REQUESTS` by 2 entries; oldest two must emit `ThumbDropped`.
        let total_queued = MAX_QUEUED_REQUESTS + 2;
        for idx in 0..total_queued {
            pool.enqueue(
                ThumbRequest {
                    priority: ThumbPriority::Tile,
                    key: format!("q_{idx:02}"),
                    source: ThumbJobSource {
                        size: if idx == 2 {
                            ThumbSize::Grid
                        } else {
                            ThumbSize::Small
                        },
                        pid: "pid_q".to_owned(),
                        ext: None,
                    },
                },
                &event_tx,
            );
        }

        let mut dropped = Vec::new();
        for _ in 0..2 {
            match event_rx.recv_timeout(Duration::from_secs(5)).unwrap() {
                WorkerEvent::ThumbDropped(key) => dropped.push(key),
                other => panic!("expected ThumbDropped, got {other:?}"),
            }
        }
        assert_eq!(dropped, vec!["q_00".to_owned(), "q_01".to_owned()]);
        assert_eq!(pool.cancel_queued(ThumbSize::Grid), ["q_02"]);

        // Unblock exactly one worker so LIFO `pop_back` ordering is strictly sequential.
        release_first.open();
        let mut loaded_keys = Vec::new();
        while loaded_keys.len() < 4 {
            match event_rx.recv_timeout(Duration::from_secs(5)).unwrap() {
                WorkerEvent::ThumbLoaded { key, .. } => loaded_keys.push(key),
                other => panic!("expected ThumbLoaded, got {other:?}"),
            }
        }
        assert_eq!(
            loaded_keys,
            vec![
                "blk_0".to_owned(),
                format!("q_{:02}", total_queued - 1),
                format!("q_{:02}", total_queued - 2),
                format!("q_{:02}", total_queued - 3),
            ]
        );

        // The other workers are still blocked in the CDN when Studio quits.
        let start = Instant::now();
        pool.shutdown();
        release_rest.open();
        assert!(start.elapsed() < WORKER_JOIN_TIMEOUT * 2);
    }

    fn request(key: &str, priority: ThumbPriority, size: ThumbSize) -> ThumbRequest {
        ThumbRequest {
            key: key.to_owned(),
            priority,
            source: ThumbJobSource {
                size,
                pid: key.to_owned(),
                ext: None,
            },
        }
    }

    #[test]
    fn page_change_drops_only_queued_grid_thumbnails() {
        use ThumbPriority::{FirstRow, Loupe, Prefetch, Tile};
        let mut queue = QueueState::default();
        queue.enqueue(request("cover", Tile, ThumbSize::Small));
        queue.enqueue(request("old", Tile, ThumbSize::Grid));
        queue.enqueue(request("running", FirstRow, ThumbSize::Grid));
        assert_eq!(queue.queue.pop_back().unwrap().key, "running");
        queue.enqueue(request("loupe", Loupe, ThumbSize::Preview));
        queue.replace_prefetch(vec![request("next", Prefetch, ThumbSize::Grid)]);
        assert_eq!(queue.cancel_queued(ThumbSize::Grid), ["next", "old"]);
        assert_eq!(queue.cancel_queued(ThumbSize::Preview), ["loupe"]);
        assert_eq!(queue.queue.pop_back().unwrap().key, "cover");
        assert!(queue.queue.is_empty());
    }

    #[test]
    fn visible_tiles_precede_prefetch_and_only_the_latest_target_stays_queued() {
        use ThumbPriority::{FirstRow, Loupe, Prefetch, Tile};
        let prefetch = |pid| request(pid, Prefetch, ThumbSize::Small);
        let mut queue = QueueState::default();
        assert_eq!(
            queue.replace_prefetch(vec![prefetch("old")]),
            Vec::<String>::new()
        );
        assert_eq!(
            queue.replace_prefetch(vec![prefetch("best"), prefetch("second")]),
            ["old"]
        );
        queue.enqueue(request("left", FirstRow, ThumbSize::Grid));
        queue.enqueue(request("loupe", Loupe, ThumbSize::Preview));
        queue.enqueue(request("right", FirstRow, ThumbSize::Grid));
        queue.enqueue(request("visible", Tile, ThumbSize::Grid));
        for expected in ["loupe", "left", "right", "visible", "best"] {
            assert_eq!(queue.queue.pop_back().unwrap().key, expected);
        }
        assert_eq!(queue.replace_prefetch(vec![]), ["second"]);
        queue.queue.resize(
            MAX_QUEUED_REQUESTS - 1,
            request("full", Tile, ThumbSize::Grid),
        );
        assert_eq!(
            queue.replace_prefetch(vec![prefetch("last"), prefetch("extra")]),
            ["extra"]
        );
        assert_eq!(
            queue
                .enqueue(request("priority", Loupe, ThumbSize::Preview))
                .as_deref(),
            Some("last")
        );
        assert_eq!(queue.queue.pop_back().unwrap().key, "priority");
    }

    #[test]
    fn enqueue_reports_failure_when_no_thumb_workers_are_alive() {
        let (event_tx, event_rx) = mpsc::channel();
        let woke = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let woke_ref = Arc::clone(&woke);
        let pool = ThumbLoaderPool {
            shared: Arc::new((Mutex::new(QueueState::default()), Condvar::new())),
            handles: Vec::new(),
            wake: Arc::new(move || woke_ref.store(true, std::sync::atomic::Ordering::Release)),
        };
        pool.enqueue(
            ThumbRequest {
                priority: ThumbPriority::Tile,
                key: "cover:missing".to_owned(),
                source: ThumbJobSource {
                    size: ThumbSize::Small,
                    pid: "p".to_owned(),
                    ext: None,
                },
            },
            &event_tx,
        );
        match event_rx.try_recv() {
            Ok(WorkerEvent::ThumbFailed { key, error }) => {
                assert_eq!(key, "cover:missing");
                assert_ne!(error, "");
            }
            other => panic!("expected ThumbFailed, got {other:?}"),
        }
        assert!(woke.load(std::sync::atomic::Ordering::Acquire));
    }

    #[test]
    fn decode_rgba_bounded_rejects_images_over_the_dimension_budget() {
        let limits = decode_limits();
        assert_eq!(limits.max_image_width, Some(MAX_DECODE_WIDTH));
        assert_eq!(limits.max_image_height, Some(MAX_DECODE_HEIGHT));
        assert_eq!(limits.max_alloc, Some(MAX_DECODE_ALLOC_BYTES));

        for (w, h) in [(MAX_DECODE_WIDTH + 1, 1), (1, MAX_DECODE_HEIGHT + 1)] {
            let img = RgbaImage::new(w, h);
            let mut png = Vec::new();
            img.write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
                .expect("test PNG encoding");
            assert!(
                decode_rgba_bounded(&png, ThumbSize::Grid).is_err(),
                "{w}x{h} image must hit the decode limit"
            );
        }
    }
}
