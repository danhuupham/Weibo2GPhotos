//! Shared in-memory runtime state, bounded 32-album LRU cache, and queues.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, after, bounded, select};
use w2g_core::constants::ALBUM_SPLIT_THRESHOLD;
use w2g_core::lock_mutex;
use w2g_db::{PendingAttemptsByUid, SyncDatabase};
use w2g_gphotos::rpc::client::GPhotosClient;
use w2g_gphotos::uploader::StagedBatch;
use w2g_media::aspect_ratio::AspectRatioFilter;
use w2g_media::gif_filter::GifFilter;
use w2g_media::phash_index::{AlbumHashIndex, Reservation};

use crate::cpu::CpuLimiter;
use crate::discovery::feed::FeedDiscoveryConfig;
use crate::discovery::watch::{UidAlbumMap, WatchBatch, WatchCommitOutcome, commit_watch_batch};
use crate::error::SyncError;
use crate::models::{AlbumFilters, AlbumProfileFilters, Candidate, CandidateResult, SyncStats};
use crate::ports::{FaceAnalyzer, MediaDownloader, WeiboClientOps};
use crate::post_batch::PostBatchWorker;
use crate::progress::counters::{BatchProgress, RunActivity};
use crate::scheduler::abort::RunAbort;
use crate::scheduler::balancer::AutoBalancer;
use crate::sync_run::load_album_index;

/// Maximum number of `AlbumHashIndex` instances kept resident in RAM simultaneously.
pub const ALBUM_INDEX_LRU_CAP: usize = 32;

/// Broadcast wakeup signal backed by `crossbeam_channel` disconnect notifications.
#[derive(Debug)]
pub(crate) struct WakeSignal {
    channel: Mutex<(Sender<()>, Receiver<()>)>,
}

impl WakeSignal {
    pub(crate) fn new() -> Self {
        Self {
            channel: Mutex::new(bounded(0)),
        }
    }

    pub(crate) fn subscribe(&self) -> Receiver<()> {
        lock_mutex(&self.channel).1.clone()
    }

    pub(crate) fn notify_all(&self) {
        let old_tx = {
            let mut guard = lock_mutex(&self.channel);
            let (old_tx, _) = std::mem::replace(&mut *guard, bounded(0));
            old_tx
        };
        drop(old_tx);
    }

    pub(crate) fn wait_once_timeout(&self, timeout: Duration, is_done: impl Fn() -> bool) {
        if is_done() || timeout.is_zero() {
            return;
        }
        let wake_rx = self.subscribe();
        if is_done() {
            return;
        }
        select! {
            recv(wake_rx) -> _ => {}
            recv(after(timeout)) -> _ => {}
        }
    }
}

/// Discovery lifecycle phase for a single UID stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UidDiscoveryPhase {
    #[default]
    Pending,
    Completed,
    Interrupted,
    Failed,
}

/// Per-UID discovery progress and completion tracking across sliced backfill and catch-up.
#[derive(Debug, Clone)]
pub struct UidDiscoveryTrack {
    pub uid: String,
    pub screen_name: String,
    pub album_num: u32,
    pub album_name: String,
    pub discovery_phase: UidDiscoveryPhase,
    pub pages_fetched_this_pass: u64,
    pub stats: SyncStats,
    pub active: bool,
}

/// Album-scoped upload runtime state coalescing pending posts across all UIDs in the album.
#[derive(Debug)]
pub struct AlbumRunState {
    pub album_num: u32,
    pub album_name: String,
    pub uids: Vec<String>,
    pub filters: AlbumFilters,
    pub in_flight_batches: usize,
    pub in_flight_posts: HashSet<(String, String)>,
    pub attempted_posts: HashSet<(String, String)>,
    pub uploaded_count_cached: i64,
    pub batch_num: usize,
    pub stats: SyncStats,
    pub per_uid_stats: HashMap<String, SyncStats>,
    pub active: bool,
    pub hash_index: Option<AlbumHashIndex>,
}

/// One screened and (optionally) Stage-1-uploaded album batch waiting to commit in FIFO order.
pub struct PreparedBatch {
    pub album_idx: usize,
    pub album_num: u32,
    pub album_name: String,
    pub uids: Vec<String>,
    pub batch_num: usize,
    pub posts: Vec<(String, String)>,
    pub results: Vec<CandidateResult>,
    pub reservations: Vec<Reservation>,
    pub stats_delta: SyncStats,
    pub staged: Option<StagedBatch>,
    pub hash_index: Option<AlbumHashIndex>,
    pub candidates_len: usize,
    pub permit_weight: usize,
}

impl fmt::Debug for PreparedBatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedBatch")
            .field("album_idx", &self.album_idx)
            .field("album_num", &self.album_num)
            .field("album_name", &self.album_name)
            .field("uids", &self.uids)
            .field("batch_num", &self.batch_num)
            .field("posts_len", &self.posts.len())
            .field("results_len", &self.results.len())
            .field("reservations_len", &self.reservations.len())
            .field("stats_delta", &self.stats_delta)
            .field("has_staged", &self.staged.is_some())
            .field("has_hash_index", &self.hash_index.is_some())
            .field("candidates_len", &self.candidates_len)
            .field("permit_weight", &self.permit_weight)
            .finish()
    }
}

/// One or more distinct-album [`PreparedBatch`]es coalesced for shared Stage 1 + Stage 2 upload.
#[derive(Debug)]
pub struct PreparedGroup {
    pub batches: Vec<PreparedBatch>,
    pub staged: Option<StagedBatch>,
    /// Collector-prepared full-upload partition for single-batch groups;
    /// consumed by the Phase A worker (see `commit::batch` split path).
    pub single_prep: Option<crate::commit::batch::PreparedFullUpload>,
}

impl PreparedGroup {
    /// Wrap a single [`PreparedBatch`], lifting any pre-staged handle onto the group.
    #[must_use]
    pub fn single(mut batch: PreparedBatch) -> Self {
        let staged = batch.staged.take();
        Self {
            batches: vec![batch],
            staged,
            single_prep: None,
        }
    }
}

/// Bounded LRU cache of `AlbumHashIndex` entries protecting in-flight albums from eviction.
#[derive(Debug, Default)]
pub struct AlbumIndexLru {
    entries: Vec<(String, AlbumHashIndex)>,
}

impl AlbumIndexLru {
    /// Return `true` when `album_name` currently resides in the cache.
    #[must_use]
    pub fn contains(&self, album_name: &str) -> bool {
        self.entries.iter().any(|(name, _)| name == album_name)
    }

    /// Number of resident entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Return `true` when empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Look up `album_name` and promote it to most-recently-used on hit.
    pub fn get_and_touch(&mut self, album_name: &str) -> Option<AlbumHashIndex> {
        let pos = self
            .entries
            .iter()
            .position(|(name, _)| name == album_name)?;
        let item = self.entries.remove(pos);
        let cloned = item.1.clone();
        self.entries.push(item);
        Some(cloned)
    }

    /// Insert `album_name` as MRU, evicting the oldest idle entries down to [`ALBUM_INDEX_LRU_CAP`].
    ///
    /// Never evicts an album for which `is_in_flight(name)` returns `true`. Returns the names of
    /// evicted albums so callers can clear idle `AlbumRunState.hash_index` handles.
    pub fn insert_with_eviction(
        &mut self,
        album_name: String,
        index: AlbumHashIndex,
        is_in_flight: impl Fn(&str) -> bool,
    ) -> Vec<String> {
        if let Some(pos) = self
            .entries
            .iter()
            .position(|(name, _)| name == &album_name)
        {
            self.entries.remove(pos);
            self.entries.push((album_name, index));
            return Vec::new();
        }
        let mut evicted = Vec::new();
        while self.entries.len() >= ALBUM_INDEX_LRU_CAP {
            let Some(evict_pos) = self
                .entries
                .iter()
                .position(|(name, _)| !is_in_flight(name))
            else {
                break;
            };
            let (evicted_name, _) = self.entries.remove(evict_pos);
            evicted.push(evicted_name);
        }
        if self.entries.len() >= ALBUM_INDEX_LRU_CAP {
            // Every resident is in-flight: the caller still gets its loaded
            // index, just uncached this time, instead of exceeding the cap.
            return evicted;
        }
        self.entries.push((album_name, index));
        evicted
    }
}

struct WorkSignal {
    generation: AtomicU64,
    wake: WakeSignal,
}

impl WorkSignal {
    fn new() -> Self {
        Self {
            generation: AtomicU64::new(0),
            wake: WakeSignal::new(),
        }
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    fn notify_all(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.wake.notify_all();
    }
}

/// Initialization parameters for constructing a [`SyncRunContext`].
pub struct SyncRunContextInit {
    pub db: Arc<SyncDatabase>,
    pub weibo: Arc<dyn WeiboClientOps>,
    pub gp_client: Arc<GPhotosClient>,
    pub media: Arc<dyn MediaDownloader>,
    pub face_filter: Option<Arc<dyn FaceAnalyzer>>,
    pub default_filters: AlbumFilters,
    pub profile_filters: AlbumProfileFilters,
    pub abort: Arc<RunAbort>,
    pub post_batch: Arc<PostBatchWorker>,
    pub batch_progress: BatchProgress,
    pub activity: RunActivity,
    pub max_wall_pages: Option<u64>,
    pub scoped_run: bool,
    pub feed_discovery: FeedDiscoveryConfig,
    pub force_upload: bool,
    pub trash_displaced_duplicates: bool,
    pub dry_run: bool,
    pub pipeline_depth: usize,
    pub run_id: Option<i64>,
    pub started_at: Instant,
    pub initial_albums: Vec<AlbumRunState>,
    pub initial_discovery: Vec<UidDiscoveryTrack>,
}

impl fmt::Debug for SyncRunContextInit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyncRunContextInit")
            .field("db_path", &self.db.db_path)
            .field("max_wall_pages", &self.max_wall_pages)
            .field("force_upload", &self.force_upload)
            .field("dry_run", &self.dry_run)
            .field("pipeline_depth", &self.pipeline_depth)
            .field("run_id", &self.run_id)
            .field("initial_albums_len", &self.initial_albums.len())
            .field("initial_discovery_len", &self.initial_discovery.len())
            .finish_non_exhaustive()
    }
}

/// Shared execution context across discovery, prefetch, staging, and commit threads.
pub struct SyncRunContext {
    pub db: Arc<SyncDatabase>,
    pub weibo: Arc<dyn WeiboClientOps>,
    pub gp_client: Arc<GPhotosClient>,
    pub media: Arc<dyn MediaDownloader>,
    pub face_filter: Option<Arc<dyn FaceAnalyzer>>,
    pub default_filters: AlbumFilters,
    pub profile_filters: AlbumProfileFilters,
    pub abort: Arc<RunAbort>,
    pub post_batch: Arc<PostBatchWorker>,
    pub batch_progress: BatchProgress,
    pub activity: RunActivity,
    pub max_wall_pages: Option<u64>,
    pub scoped_run: bool,
    pub feed_discovery: FeedDiscoveryConfig,
    pub force_upload: bool,
    pub trash_displaced_duplicates: bool,
    pub dry_run: bool,
    pub pipeline_depth: usize,
    pub cpu_threads: usize,
    pub ready_pool_bytes: usize,
    pub balancer: Arc<AutoBalancer>,
    pub pending_attempts_by_uid: Option<PendingAttemptsByUid>,
    pub split_threshold: usize,
    pub run_id: Option<i64>,
    pub started_at: Instant,
    pub discovery_coalesce_wait: Duration,
    pub cpu_limiter: CpuLimiter,
    stats: Mutex<SyncStats>,
    album_indexes: Mutex<AlbumIndexLru>,
    album_prepare_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    album_states: Mutex<Vec<AlbumRunState>>,
    streaming_post_counts: Mutex<HashMap<(usize, String, String), usize>>,
    discovery_tracks: Mutex<Vec<UidDiscoveryTrack>>,
    active_upload_workers: AtomicUsize,
    work_signal: Arc<WorkSignal>,
    blocked_destinations: Arc<Mutex<Vec<String>>>,
    pub(crate) injection_gate: Option<Arc<Mutex<bool>>>,
}

/// Thread-safe handle allowing a background watcher to inject new posts into an active sync run.
#[derive(Clone)]
pub struct ActiveSyncBridge {
    db: Arc<SyncDatabase>,
    accepting: Arc<Mutex<bool>>,
    abort: Arc<RunAbort>,
    uid_to_album: Arc<UidAlbumMap>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl fmt::Debug for ActiveSyncBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ActiveSyncBridge")
            .field("db_path", &self.db.db_path)
            .field("uids_len", &self.uid_to_album.len())
            .finish_non_exhaustive()
    }
}

impl ActiveSyncBridge {
    pub(crate) fn new(
        db: Arc<SyncDatabase>,
        accepting: Arc<Mutex<bool>>,
        abort: Arc<RunAbort>,
        uid_to_album: Arc<UidAlbumMap>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self {
            db,
            accepting,
            abort,
            uid_to_album,
            wake,
        }
    }

    /// Return `true` when every hydrated post belongs to an album active in this run.
    #[must_use]
    pub fn covers_all_uids(&self, batch: WatchBatch<'_>) -> bool {
        batch.uids().all(|uid| self.uid_to_album.contains_key(uid))
    }

    /// Commit `posts` without touching `feed_watermark` if the run is still accepting injections.
    pub fn try_inject(
        &self,
        batch: WatchBatch<'_>,
    ) -> Result<Option<WatchCommitOutcome>, SyncError> {
        let guard = lock_mutex(&self.accepting);
        if !*guard || self.abort.should_abort() || !self.covers_all_uids(batch) {
            return Ok(None);
        }
        let outcome = commit_watch_batch(&self.db, batch, &self.uid_to_album, None)?;
        (self.wake)();
        drop(guard);
        Ok(Some(outcome))
    }

    /// Close the bridge so future watch injections fall back to a dedicated run.
    pub fn close(&self) {
        *lock_mutex(&self.accepting) = false;
    }
}

impl fmt::Debug for SyncRunContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyncRunContext")
            .field("db_path", &self.db.db_path)
            .field("max_wall_pages", &self.max_wall_pages)
            .field("force_upload", &self.force_upload)
            .field("dry_run", &self.dry_run)
            .field("pipeline_depth", &self.pipeline_depth)
            .field("run_id", &self.run_id)
            .finish_non_exhaustive()
    }
}

impl SyncRunContext {
    /// Construct a new [`SyncRunContext`] and wire work-signal and post-batch wakers.
    #[must_use]
    pub fn new(init: SyncRunContextInit) -> Self {
        let pipeline_depth = init.pipeline_depth.max(1);
        let discovery_coalesce_wait = if init.default_filters.wall_page_delay > 0.0 {
            Duration::from_secs(20)
        } else {
            Duration::ZERO
        };
        let work_signal = Arc::new(WorkSignal::new());

        let work_waker = Arc::clone(&work_signal);
        init.abort.register_waker(move || work_waker.notify_all());

        let post_batch_waker = Arc::clone(&init.post_batch);
        init.abort
            .register_waker(move || post_batch_waker.notify_stop());

        let cpu_threads = crate::cpu::resolve_cpu_permits(init.default_filters.runtime.cpu_threads);
        let ready_pool_bytes = init.default_filters.runtime.resolved_ready_pool_bytes();
        let balancer = Arc::new(AutoBalancer::new(
            init.default_filters.runtime.download_ceiling,
            init.default_filters.runtime.upload_ceiling,
        ));

        Self {
            db: init.db,
            weibo: init.weibo,
            gp_client: init.gp_client,
            media: init.media,
            face_filter: init.face_filter,
            default_filters: init.default_filters,
            profile_filters: init.profile_filters,
            abort: init.abort,
            post_batch: init.post_batch,
            batch_progress: init.batch_progress,
            activity: init.activity,
            max_wall_pages: init.max_wall_pages,
            scoped_run: init.scoped_run,
            feed_discovery: init.feed_discovery,
            force_upload: init.force_upload,
            trash_displaced_duplicates: init.trash_displaced_duplicates,
            dry_run: init.dry_run,
            pipeline_depth,
            cpu_threads,
            ready_pool_bytes,
            balancer,
            pending_attempts_by_uid: None,
            split_threshold: ALBUM_SPLIT_THRESHOLD,
            run_id: init.run_id,
            started_at: init.started_at,
            discovery_coalesce_wait,
            cpu_limiter: CpuLimiter::new(cpu_threads),
            stats: Mutex::new(SyncStats::default()),
            album_indexes: Mutex::new(AlbumIndexLru::default()),
            album_prepare_locks: Mutex::new(HashMap::new()),
            album_states: Mutex::new(init.initial_albums),
            streaming_post_counts: Mutex::new(HashMap::new()),
            discovery_tracks: Mutex::new(init.initial_discovery),
            active_upload_workers: AtomicUsize::new(0),
            work_signal,
            blocked_destinations: Arc::new(Mutex::new(Vec::new())),
            injection_gate: None,
        }
    }

    pub(crate) fn set_injection_gate(&mut self, gate: Arc<Mutex<bool>>) {
        self.injection_gate = Some(gate);
    }

    pub(crate) fn set_blocked_destinations(&mut self, blocked: Arc<Mutex<Vec<String>>>) {
        self.blocked_destinations = blocked;
    }

    /// Record one destination that could not be verified so the run reports it at the end.
    pub(crate) fn record_blocked_destination(&self, message: String) {
        lock_mutex(&self.blocked_destinations).push(message);
    }

    pub(crate) fn close_injection_gate(&self) {
        if let Some(ref gate) = self.injection_gate {
            *lock_mutex(gate) = false;
        }
    }

    /// Borrow all album run states immutably under the internal lock.
    pub fn with_album_states<R>(&self, f: impl FnOnce(&[AlbumRunState]) -> R) -> R {
        let guard = lock_mutex(&self.album_states);
        f(&guard)
    }

    /// Borrow all album run states mutably under the internal lock.
    pub fn with_album_states_mut<R>(&self, f: impl FnOnce(&mut [AlbumRunState]) -> R) -> R {
        let mut guard = lock_mutex(&self.album_states);
        f(&mut guard)
    }

    /// Borrow all UID discovery tracks immutably under the internal lock.
    pub fn with_discovery_tracks<R>(&self, f: impl FnOnce(&[UidDiscoveryTrack]) -> R) -> R {
        let guard = lock_mutex(&self.discovery_tracks);
        f(&guard)
    }

    /// Borrow all UID discovery tracks mutably under the internal lock.
    pub fn with_discovery_tracks_mut<R>(&self, f: impl FnOnce(&mut [UidDiscoveryTrack]) -> R) -> R {
        let mut guard = lock_mutex(&self.discovery_tracks);
        f(&mut guard)
    }

    /// Return `true` when any UID still has pending discovery work.
    #[must_use]
    pub fn has_pending_discovery(&self) -> bool {
        lock_mutex(&self.discovery_tracks)
            .iter()
            .any(|t| t.active && t.discovery_phase == UidDiscoveryPhase::Pending)
    }

    pub(crate) fn set_active_upload_workers(&self, count: usize) {
        self.active_upload_workers.store(count, Ordering::Release);
    }

    /// Number of Stage 1 upload workers currently executing Scotty uploads.
    #[must_use]
    pub fn active_upload_workers(&self) -> usize {
        self.active_upload_workers.load(Ordering::Acquire)
    }

    /// Record exact in-flight photo counts per `(uid, post_id)` when reserving a streaming chunk.
    pub(crate) fn register_streaming_post_counts(
        &self,
        album_idx: usize,
        fallback_uid: &str,
        candidates: &[Candidate],
    ) {
        let mut counts = lock_mutex(&self.streaming_post_counts);
        for cand in candidates {
            let uid = if cand.uid.is_empty() {
                fallback_uid.to_owned()
            } else {
                cand.uid.clone()
            };
            *counts
                .entry((album_idx, uid, cand.post_id.clone()))
                .or_insert(0) += 1;
        }
    }

    /// Decrement per-post streaming photo counts and release `in_flight_posts` once a post's
    /// remaining count hits zero (or directly remove whole posts for legacy batch callers).
    pub(crate) fn release_batch_posts_locked(
        &self,
        st: &mut AlbumRunState,
        album_idx: usize,
        posts: &[(String, String)],
        post_item_counts: &HashMap<(String, String), usize>,
        also_clear_attempted: bool,
    ) {
        let mut counts = lock_mutex(&self.streaming_post_counts);
        let mut handled_streaming = false;
        for ((uid, post_id), &settled) in post_item_counts {
            let key = (album_idx, uid.clone(), post_id.clone());
            if let Some(rem) = counts.get_mut(&key) {
                handled_streaming = true;
                *rem = rem.saturating_sub(settled);
                if *rem == 0 {
                    counts.remove(&key);
                    let post_key = (uid.clone(), post_id.clone());
                    st.in_flight_posts.remove(&post_key);
                    if also_clear_attempted {
                        st.attempted_posts.remove(&post_key);
                    }
                }
            }
        }
        if handled_streaming {
            for post in posts {
                let key = (album_idx, post.0.clone(), post.1.clone());
                if !counts.contains_key(&key) {
                    st.in_flight_posts.remove(post);
                    if also_clear_attempted {
                        st.attempted_posts.remove(post);
                    }
                }
            }
        } else {
            for post in posts {
                st.in_flight_posts.remove(post);
                if also_clear_attempted {
                    st.attempted_posts.remove(post);
                }
            }
        }
    }

    /// Release streaming photo items directly (used during abort/shutdown cleanup).
    pub(crate) fn release_streaming_post_items(
        &self,
        album_idx: usize,
        post_item_counts: &HashMap<(String, String), usize>,
        also_clear_attempted: bool,
    ) {
        if post_item_counts.is_empty() {
            return;
        }
        self.with_album_states_mut(|albums| {
            if let Some(st) = albums.get_mut(album_idx) {
                self.release_batch_posts_locked(
                    st,
                    album_idx,
                    &[],
                    post_item_counts,
                    also_clear_attempted,
                );
            }
        });
    }

    /// Snapshot the current work-readiness generation counter before probing queues.
    #[must_use]
    pub fn work_generation(&self) -> u64 {
        self.work_signal.generation()
    }

    /// Signal waiting prefetch threads that discovery or batch settlement changed readiness.
    pub fn notify_work_ready(&self) {
        self.work_signal.notify_all();
    }

    /// Sleep up to `timeout` until work readiness advances past `seen_gen` or the run aborts/stops.
    pub fn wait_for_work_timeout(&self, seen_gen: u64, timeout: Duration) {
        self.work_signal.wake.wait_once_timeout(timeout, || {
            self.work_signal.generation() != seen_gen || self.abort.should_abort()
        });
    }

    /// Return `true` when `album_name`'s `AlbumHashIndex` is currently resident in the 32-slot LRU.
    #[must_use]
    pub fn is_album_index_cached(&self, album_name: &str) -> bool {
        lock_mutex(&self.album_indexes).contains(album_name)
    }

    /// Number of resident `AlbumHashIndex` entries currently cached.
    #[must_use]
    pub fn cached_album_index_count(&self) -> usize {
        lock_mutex(&self.album_indexes).len()
    }

    /// Lazily construct or return the per-album pHash index from the bounded 32-slot LRU cache.
    pub fn album_index_for(
        &self,
        album_name: &str,
        filters: &AlbumFilters,
    ) -> Option<AlbumHashIndex> {
        {
            let mut lru = lock_mutex(&self.album_indexes);
            if let Some(hit) = lru.get_and_touch(album_name) {
                return Some(hit);
            }
        }
        let loaded = match load_album_index(&self.db, album_name, filters) {
            Ok(loaded) => loaded,
            Err(err) => {
                self.set_abort_error_if_empty(err);
                return None;
            }
        };
        let loaded = loaded?;
        let in_flight_albums: HashSet<String> = lock_mutex(&self.album_states)
            .iter()
            .filter(|st| st.in_flight_batches > 0 || !st.in_flight_posts.is_empty())
            .map(|st| st.album_name.clone())
            .collect();
        let evicted = {
            let mut lru = lock_mutex(&self.album_indexes);
            lru.insert_with_eviction(album_name.to_owned(), loaded.clone(), |name| {
                in_flight_albums.contains(name)
            })
        };
        if !evicted.is_empty() {
            let evicted_set: HashSet<String> = evicted.into_iter().collect();
            let mut states = lock_mutex(&self.album_states);
            for st in states.iter_mut() {
                if st.in_flight_batches == 0
                    && st.in_flight_posts.is_empty()
                    && evicted_set.contains(&st.album_name)
                {
                    st.hash_index = None;
                }
            }
        }
        Some(loaded)
    }

    /// Return the serialization mutex protecting collision arbitration for `album_name`.
    pub fn album_prepare_lock_for(&self, album_name: &str) -> Arc<Mutex<()>> {
        let mut guard = lock_mutex(&self.album_prepare_locks);
        Arc::clone(
            guard
                .entry(album_name.to_owned())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    /// Return aspect ratio filter + GIF filter for `filters`.
    #[must_use]
    pub fn media_filters_for(filters: &AlbumFilters) -> (AspectRatioFilter, GifFilter) {
        let ratio = crate::screen::candidate::build_aspect_ratio_filter(
            &filters.screening.aspect_ratios,
            filters.screening.uses_aspect_ratio_filter(),
            true,
        );
        let gif = GifFilter::new(true);
        (ratio, gif)
    }

    /// Merge `delta` into run statistics and refresh the live activity tracker atomically.
    pub fn merge_stats(&self, delta: &SyncStats) {
        let mut guard = lock_mutex(&self.stats);
        guard.merge(delta);
        self.activity.update_from_stats(&guard);
    }

    /// Return a cloned snapshot of accumulated run statistics.
    #[must_use]
    pub fn snapshot_stats(&self) -> SyncStats {
        lock_mutex(&self.stats).clone()
    }

    /// Record the first fatal abort error if empty.
    pub fn set_abort_error_if_empty(&self, err: SyncError) {
        self.abort.set_abort_error_if_empty(err);
    }

    /// Return `true` if a fatal abort error has been recorded.
    #[must_use]
    pub fn has_abort_error(&self) -> bool {
        self.abort.has_abort_error()
    }

    /// Take the recorded fatal abort error, if any.
    #[must_use]
    pub fn take_abort_error(&self) -> Option<SyncError> {
        self.abort.take_abort_error()
    }
}
