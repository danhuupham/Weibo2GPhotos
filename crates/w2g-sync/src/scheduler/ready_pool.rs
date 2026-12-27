//! Byte-bounded in-memory `ReadyPool` decoupling download/screening from upload/commit.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::{Condvar, Mutex};

use w2g_core::{lock_mutex, wait_condvar_timeout};
use w2g_media::phash_index::{AlbumHashIndex, Reservation, UidPidKey};
use w2g_media::quality::PhotoQuality;

use crate::EXTERNAL_STOP_FALLBACK;
use crate::models::{CandidateResult, ScreenOutcome};
use crate::scheduler::abort::RunAbort;
use crate::scheduler::balancer::PoolSnapshot;

/// Flush standalone non-upload outcomes once this many rejected/failed items accumulate.
pub const NON_UPLOAD_FLUSH_THRESHOLD: usize = 32;

type WakerFn = Box<dyn Fn() + Send + Sync>;

/// One screened, pHash-arbitrated photo holding upload-ready bytes in RAM.
pub struct ReadyItem {
    pub album_idx: usize,
    pub album_num: u32,
    pub album_name: String,
    pub uids: Vec<String>,
    pub result: CandidateResult,
    pub reservation: Option<Reservation>,
    pub quality: Option<PhotoQuality>,
    pub bytes_downloaded: u64,
    pub payload_bytes: usize,
    pub hash_index: Option<AlbumHashIndex>,
}

impl fmt::Debug for ReadyItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadyItem")
            .field("album_idx", &self.album_idx)
            .field("album_num", &self.album_num)
            .field("album_name", &self.album_name)
            .field("pid", &self.result.cand.pid)
            .field("payload_bytes", &self.payload_bytes)
            .finish_non_exhaustive()
    }
}

impl ReadyItem {
    /// Resolve the owning UID for this candidate (falling back to the album's first UID).
    #[must_use]
    pub fn resolved_uid(&self) -> &str {
        if self.result.cand.uid.is_empty() {
            self.uids.first().map_or("", String::as_str)
        } else {
            self.result.cand.uid.as_str()
        }
    }

    /// Composite `(Some(uid), pid)` key matching `AlbumHashIndex` reservations.
    #[must_use]
    pub fn uid_pid_key(&self) -> UidPidKey {
        (
            Some(self.resolved_uid().to_owned()),
            self.result.cand.pid.clone(),
        )
    }

    /// Convert this queued item into a rejected `Duplicate` [`NonUploadItem`], dropping RAM bytes
    /// and releasing any held pHash reservation.
    #[must_use]
    pub fn into_evicted_duplicate(mut self) -> NonUploadItem {
        if let Some(mut res) = self.reservation.take() {
            res.release();
        }
        self.result.status = ScreenOutcome::Duplicate;
        self.result.data = None;
        self.result.error = None;
        self.result.displaced.clear();
        NonUploadItem {
            album_idx: self.album_idx,
            album_num: self.album_num,
            album_name: self.album_name,
            uids: self.uids,
            result: self.result,
            bytes_downloaded: self.bytes_downloaded,
        }
    }
}

/// One screened non-upload photo (rejected, duplicate, evicted, or failed) awaiting DB persistence.
#[derive(Debug)]
pub struct NonUploadItem {
    pub album_idx: usize,
    pub album_num: u32,
    pub album_name: String,
    pub uids: Vec<String>,
    pub result: CandidateResult,
    pub bytes_downloaded: u64,
}

impl NonUploadItem {
    /// Resolve the owning UID for this non-upload item (falling back to the album's first UID).
    #[must_use]
    pub fn resolved_uid(&self) -> &str {
        if self.result.cand.uid.is_empty() {
            self.uids.first().map_or("", String::as_str)
        } else {
            self.result.cand.uid.as_str()
        }
    }
}

#[derive(Default)]
struct ReadyPoolState {
    items: VecDeque<ReadyItem>,
    used_bytes: usize,
    closed: bool,
    aborted: bool,
    non_upload: Vec<NonUploadItem>,
}

/// Byte-bounded FIFO pool holding screened [`ReadyItem`]s and buffered [`NonUploadItem`]s.
///
/// Always permits at least one item into an empty pool so an oversized Motion Photo cannot
/// deadlock producers when `payload_bytes > max_bytes`.
pub struct ReadyPool {
    max_bytes: usize,
    state: Mutex<ReadyPoolState>,
    space_cv: Condvar,
    item_cv: Condvar,
    non_upload_wakers: Mutex<Vec<WakerFn>>,
}

impl fmt::Debug for ReadyPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guard = lock_mutex(&self.state);
        f.debug_struct("ReadyPool")
            .field("max_bytes", &self.max_bytes)
            .field("used_bytes", &guard.used_bytes)
            .field("ready_items", &guard.items.len())
            .field("non_upload_items", &guard.non_upload.len())
            .field("closed", &guard.closed)
            .finish_non_exhaustive()
    }
}

impl ReadyPool {
    /// Construct an empty open pool bounded by `max_bytes` (clamped to at least 1 byte).
    #[must_use]
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes: max_bytes.max(1),
            state: Mutex::new(ReadyPoolState::default()),
            space_cv: Condvar::new(),
            item_cv: Condvar::new(),
            non_upload_wakers: Mutex::new(Vec::new()),
        }
    }

    /// Register a callback invoked when buffered non-upload items hit [`NON_UPLOAD_FLUSH_THRESHOLD`]
    /// or when the pool closes.
    pub fn register_non_upload_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        lock_mutex(&self.non_upload_wakers).push(Box::new(waker));
    }

    /// Configured byte budget of this pool.
    #[must_use]
    pub const fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// Current total payload bytes queued inside the pool.
    #[must_use]
    pub fn used_bytes(&self) -> usize {
        lock_mutex(&self.state).used_bytes
    }

    /// Number of upload-ready items currently queued inside the pool.
    #[must_use]
    pub fn len(&self) -> usize {
        lock_mutex(&self.state).items.len()
    }

    /// Return `true` when no upload-ready items are queued.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        lock_mutex(&self.state).items.is_empty()
    }

    /// Return `true` when the byte budget is currently saturated (and at least one item is queued).
    #[must_use]
    pub fn is_full(&self) -> bool {
        let guard = lock_mutex(&self.state);
        guard.used_bytes >= self.max_bytes && !guard.items.is_empty()
    }

    /// Return `true` when the producer side has closed this pool.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        lock_mutex(&self.state).closed
    }

    /// Return the count of buffered non-upload items awaiting DB flush.
    #[must_use]
    pub fn non_upload_len(&self) -> usize {
        lock_mutex(&self.state).non_upload.len()
    }

    /// Capture a [`PoolSnapshot`] for [`crate::scheduler::balancer::AutoBalancer`].
    #[must_use]
    pub fn snapshot(&self, prefetch_active: bool, upload_active: usize) -> PoolSnapshot {
        let guard = lock_mutex(&self.state);
        PoolSnapshot {
            used_bytes: guard.used_bytes,
            max_bytes: self.max_bytes,
            ready_items: guard.items.len(),
            prefetch_active,
            upload_active,
        }
    }

    /// Wait until the pool has room below `max_bytes` (or is empty), returning `false` on close/abort.
    pub fn wait_for_space(&self, abort: &RunAbort) -> bool {
        let mut guard = lock_mutex(&self.state);
        while !guard.closed
            && !guard.aborted
            && !abort.should_abort()
            && guard.used_bytes >= self.max_bytes
            && !guard.items.is_empty()
        {
            guard = wait_condvar_timeout(&self.space_cv, guard, EXTERNAL_STOP_FALLBACK).0;
        }
        !guard.closed && !guard.aborted && !abort.should_abort()
    }

    /// Wait until `item.payload_bytes` fits under `max_bytes` (or the pool is empty), then push.
    ///
    /// # Errors
    /// Returns the unconsumed `item` boxed when the pool is closed or `abort` fires.
    pub fn push_blocking(&self, item: ReadyItem, abort: &RunAbort) -> Result<(), Box<ReadyItem>> {
        let needed = item.payload_bytes;
        let mut guard = lock_mutex(&self.state);
        while !guard.closed
            && !guard.aborted
            && !abort.should_abort()
            && !guard.items.is_empty()
            && guard.used_bytes.saturating_add(needed) > self.max_bytes
        {
            guard = wait_condvar_timeout(&self.space_cv, guard, EXTERNAL_STOP_FALLBACK).0;
        }
        if guard.closed || guard.aborted || abort.should_abort() {
            return Err(Box::new(item));
        }
        guard.used_bytes = guard.used_bytes.saturating_add(item.payload_bytes);
        guard.items.push_back(item);
        drop(guard);
        self.item_cv.notify_one();
        Ok(())
    }

    /// Insert an item whose space was already admitted outside per-album arbitration locks.
    ///
    /// # Errors
    /// Returns the unconsumed `item` boxed when the pool has already been closed or aborted.
    pub fn push_admitted(&self, item: ReadyItem) -> Result<(), Box<ReadyItem>> {
        let mut guard = lock_mutex(&self.state);
        if guard.closed || guard.aborted {
            return Err(Box::new(item));
        }
        guard.used_bytes = guard.used_bytes.saturating_add(item.payload_bytes);
        guard.items.push_back(item);
        drop(guard);
        self.item_cv.notify_one();
        Ok(())
    }

    /// Snapshot `(qualities, keys)` of items currently waiting inside the pool for `album_num`.
    #[must_use]
    pub fn snapshot_album_qualities(
        &self,
        album_num: u32,
    ) -> (HashMap<UidPidKey, PhotoQuality>, HashSet<UidPidKey>) {
        let guard = lock_mutex(&self.state);
        let mut qualities = HashMap::new();
        let mut keys = HashSet::new();
        for item in &guard.items {
            if item.album_num != album_num {
                continue;
            }
            let key = item.uid_pid_key();
            if let Some(ref q) = item.quality {
                qualities.insert(key.clone(), q.clone());
            }
            keys.insert(key);
        }
        (qualities, keys)
    }

    /// Atomically evict every key in `evict_keys` for `album_num` and enqueue `winner`.
    ///
    /// Returns `Err(Box<ReadyItem>)` untouched if the pool is closed or if any key in `evict_keys`
    /// was already popped by a Stage 1 upload worker before eviction ran (signaling the caller to
    /// re-run collision arbitration against the in-flight upload).
    ///
    /// # Errors
    /// Returns `winner` boxed when the pool is closed or any target key is no longer queued.
    pub fn try_evict_keys_and_push(
        &self,
        album_num: u32,
        evict_keys: &[UidPidKey],
        winner: ReadyItem,
    ) -> Result<Vec<NonUploadItem>, Box<ReadyItem>> {
        let evict_set: HashSet<&UidPidKey> = evict_keys.iter().collect();
        let mut guard = lock_mutex(&self.state);
        if guard.closed || guard.aborted {
            return Err(Box::new(winner));
        }
        let present = guard
            .items
            .iter()
            .filter(|item| item.album_num == album_num && evict_set.contains(&item.uid_pid_key()))
            .count();
        if present < evict_set.len() {
            return Err(Box::new(winner));
        }

        let mut evicted_items = Vec::with_capacity(present);
        let mut kept = VecDeque::with_capacity(guard.items.len());
        while let Some(item) = guard.items.pop_front() {
            if item.album_num == album_num && evict_set.contains(&item.uid_pid_key()) {
                guard.used_bytes = guard.used_bytes.saturating_sub(item.payload_bytes);
                evicted_items.push(item);
            } else {
                kept.push_back(item);
            }
        }
        guard.items = kept;
        guard.used_bytes = guard.used_bytes.saturating_add(winner.payload_bytes);
        guard.items.push_back(winner);
        drop(guard);

        let non_uploads: Vec<NonUploadItem> = evicted_items
            .into_iter()
            .map(ReadyItem::into_evicted_duplicate)
            .collect();
        self.item_cv.notify_one();
        self.space_cv.notify_all();
        Ok(non_uploads)
    }

    /// Pop the next ready item for Stage 1 upload, returning `None` on abort or closed+empty.
    pub fn pop_for_upload(&self, abort: &RunAbort) -> Option<ReadyItem> {
        let mut guard = lock_mutex(&self.state);
        loop {
            if abort.should_abort() || guard.aborted {
                return None;
            }
            if let Some(item) = guard.items.pop_front() {
                guard.used_bytes = guard.used_bytes.saturating_sub(item.payload_bytes);
                drop(guard);
                self.space_cv.notify_all();
                return Some(item);
            }
            if guard.closed {
                return None;
            }
            guard = wait_condvar_timeout(&self.item_cv, guard, EXTERNAL_STOP_FALLBACK).0;
        }
    }

    /// Buffer one screened non-upload item for lightweight DB persistence.
    pub fn push_non_upload(&self, item: NonUploadItem) {
        let should_wake = {
            let mut guard = lock_mutex(&self.state);
            guard.non_upload.push(item);
            guard.non_upload.len() >= NON_UPLOAD_FLUSH_THRESHOLD
        };
        if should_wake {
            self.notify_non_upload_wakers();
        }
    }

    /// Buffer multiple screened non-upload items (e.g., in-pool evicted duplicates).
    pub fn push_non_uploads(&self, items: Vec<NonUploadItem>) {
        if items.is_empty() {
            return;
        }
        let should_wake = {
            let mut guard = lock_mutex(&self.state);
            guard.non_upload.extend(items);
            guard.non_upload.len() >= NON_UPLOAD_FLUSH_THRESHOLD
        };
        if should_wake {
            self.notify_non_upload_wakers();
        }
    }

    /// Drain all currently buffered non-upload items.
    #[must_use]
    pub fn drain_non_upload(&self) -> Vec<NonUploadItem> {
        let mut guard = lock_mutex(&self.state);
        std::mem::take(&mut guard.non_upload)
    }

    /// Close the producer side gracefully so Stage 1 consumers drain remaining items and exit.
    pub fn close_graceful(&self) {
        lock_mutex(&self.state).closed = true;
        self.space_cv.notify_all();
        self.item_cv.notify_all();
        self.notify_non_upload_wakers();
    }

    /// Close and mark aborted so both producers and consumers exit immediately.
    pub fn close_on_abort(&self) {
        let mut guard = lock_mutex(&self.state);
        guard.closed = true;
        guard.aborted = true;
        drop(guard);
        self.space_cv.notify_all();
        self.item_cv.notify_all();
        self.notify_non_upload_wakers();
    }

    /// Wake all threads blocked on pool space or items (registered with [`RunAbort`]).
    pub fn wake_all(&self) {
        let guard = lock_mutex(&self.state);
        drop(guard);
        self.space_cv.notify_all();
        self.item_cv.notify_all();
        self.notify_non_upload_wakers();
    }

    /// Drain all remaining queued upload items and non-upload items (used on shutdown cleanup).
    #[must_use]
    pub fn drain_all_remaining(&self) -> (Vec<ReadyItem>, Vec<NonUploadItem>) {
        let mut guard = lock_mutex(&self.state);
        guard.closed = true;
        guard.used_bytes = 0;
        let items = Vec::from(std::mem::take(&mut guard.items));
        let non_upload = std::mem::take(&mut guard.non_upload);
        drop(guard);
        self.space_cv.notify_all();
        self.item_cv.notify_all();
        (items, non_upload)
    }

    fn notify_non_upload_wakers(&self) {
        let guard = lock_mutex(&self.non_upload_wakers);
        for waker in guard.iter() {
            waker();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::Duration;

    use w2g_core::shutdown::GracefulShutdown;
    use w2g_media::phash_index::AlbumHashIndex;

    use super::*;
    use crate::models::Candidate;

    fn make_item(
        pid: &str,
        size: usize,
        hash_index: Option<&AlbumHashIndex>,
        phash: u64,
    ) -> ReadyItem {
        let cand = Candidate::new("p1", pid, format!("https://wx1.sinaimg.cn/large/{pid}.jpg"))
            .with_uid("u1", 0);
        let mut res = CandidateResult::new(cand, ScreenOutcome::Matched);
        res.filename = Some(format!("u1_p1_{pid}.jpg"));
        res.data = Some(Arc::from(vec![0xAB; size]));
        let reservation = hash_index.map(|idx| idx.reserve(pid, Some(phash), Some("u1")));
        ReadyItem {
            album_idx: 0,
            album_num: 1,
            album_name: "Alb".to_owned(),
            uids: vec!["u1".to_owned()],
            result: res,
            reservation,
            quality: Some(PhotoQuality {
                uid: "u1".to_owned(),
                pid: pid.to_owned(),
                live_embedded: false,
                width: Some(1000),
                height: Some(1500),
                final_bytes: Some(size as u64),
                live_bytes: None,
                uid_rank: 0,
                posted_ts: Some(100.0),
                pic_idx: 1,
            }),
            bytes_downloaded: size as u64,
            payload_bytes: size,
            hash_index: hash_index.cloned(),
        }
    }

    #[test]
    fn byte_cap_blocks_second_item_and_allows_single_oversized_item() {
        let abort = Arc::new(RunAbort::new(Arc::new(GracefulShutdown::new())));
        let pool = Arc::new(ReadyPool::new(100));

        // Oversized single item (250 > 100) enters empty pool without deadlock.
        pool.push_blocking(make_item("giant", 250, None, 1), &abort)
            .unwrap();
        assert_eq!(pool.used_bytes(), 250);
        assert!(pool.is_full());

        let entered = Arc::new(AtomicBool::new(false));
        let entered_c = Arc::clone(&entered);
        let pool_p = Arc::clone(&pool);
        let abort_p = Arc::clone(&abort);
        let producer = thread::spawn(move || {
            pool_p
                .push_blocking(make_item("next", 60, None, 2), &abort_p)
                .unwrap();
            entered_c.store(true, Ordering::Release);
        });

        thread::sleep(Duration::from_millis(40));
        assert!(
            !entered.load(Ordering::Acquire),
            "must block while over cap"
        );

        // Popping giant frees bytes and immediately unblocks producer.
        let popped = pool.pop_for_upload(&abort).unwrap();
        assert_eq!(popped.result.cand.pid, "giant");
        producer.join().unwrap();
        assert!(entered.load(Ordering::Acquire));
        assert_eq!(pool.used_bytes(), 60);
    }

    #[test]
    fn abort_wakes_blocked_producer_and_consumer_promptly() {
        let abort = Arc::new(RunAbort::new(Arc::new(GracefulShutdown::new())));
        let pool = Arc::new(ReadyPool::new(50));
        let waker_pool = Arc::clone(&pool);
        abort.register_waker(move || waker_pool.wake_all());

        pool.push_blocking(make_item("fill", 50, None, 1), &abort)
            .unwrap();
        let pool_p = Arc::clone(&pool);
        let abort_p = Arc::clone(&abort);
        let prod = thread::spawn(move || {
            pool_p
                .push_blocking(make_item("blocked", 50, None, 2), &abort_p)
                .is_err()
        });

        thread::sleep(Duration::from_millis(30));
        abort.signal_stop();
        assert!(prod.join().unwrap());
        assert!(pool.pop_for_upload(&abort).is_none());
    }

    #[test]
    fn atomic_in_pool_eviction_preserves_unselected_ready_photos() {
        let pool = ReadyPool::new(1024);
        let idx = AlbumHashIndex::with_defaults("Alb");
        let h = 0x1111_2222_3333_4444;

        let loser = make_item("shared_pid", 100, Some(&idx), h);
        let loser_key = loser.uid_pid_key();
        let neighbor = make_item("distinct_pid", 60, Some(&idx), !h);
        // Each configured UID belongs to one album. The same PID may be tracked by
        // a different UID in another album, which must remain independent.
        let mut other = make_item("shared_pid", 80, None, h);
        other.album_idx = 1;
        other.album_num = 2;
        other.album_name = "Other".to_owned();
        other.uids = vec!["u2".to_owned()];
        other.result.cand.uid = "u2".to_owned();
        other.result.filename = Some("u2_p1_shared_pid.jpg".to_owned());
        other.quality.as_mut().unwrap().uid = "u2".to_owned();

        for item in [loser, neighbor, other] {
            pool.push_admitted(item).unwrap();
        }

        let winner = make_item("winner", 150, None, h);
        let evicted = pool
            .try_evict_keys_and_push(1, &[loser_key], winner)
            .unwrap();

        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].album_num, 1);
        assert_eq!(evicted[0].resolved_uid(), "u1");
        assert_eq!(evicted[0].result.cand.pid, "shared_pid");
        assert_eq!(evicted[0].result.status, ScreenOutcome::Duplicate);
        assert!(evicted[0].result.data.is_none());
        assert!(idx.get_hash("shared_pid", Some("u1")).is_none());
        assert_eq!(idx.get_hash("distinct_pid", Some("u1")), Some(!h));

        assert_eq!(pool.used_bytes(), 290);
        let (ready, non_upload) = pool.drain_all_remaining();
        assert!(non_upload.is_empty());
        assert_eq!(ready.len(), 3);
        for (item, (album, uid, pid, size)) in ready.iter().zip([
            (1, "u1", "distinct_pid", 60),
            (2, "u2", "shared_pid", 80),
            (1, "u1", "winner", 150),
        ]) {
            assert_eq!(item.album_num, album);
            assert_eq!(item.resolved_uid(), uid);
            assert_eq!(item.result.cand.pid, pid);
            assert_eq!(item.result.status, ScreenOutcome::Matched);
            assert_eq!(
                item.result.data.as_deref(),
                Some(vec![0xAB; size].as_slice())
            );
        }
    }

    #[test]
    fn atomic_in_pool_eviction_releases_loser_and_rejects_if_already_popped() {
        let abort = Arc::new(RunAbort::new(Arc::new(GracefulShutdown::new())));
        let pool = ReadyPool::new(1024);
        let idx = AlbumHashIndex::with_defaults("Alb");
        let h: u64 = 0x1111_2222_3333_4444;

        let loser = make_item("pid_loser", 100, Some(&idx), h);
        let loser_key = loser.uid_pid_key();
        pool.push_admitted(loser).unwrap();
        assert_eq!(pool.used_bytes(), 100);
        assert!(idx.get_hash("pid_loser", Some("u1")).is_some());

        let winner = make_item("pid_winner", 150, None, h);
        let evicted = pool
            .try_evict_keys_and_push(1, std::slice::from_ref(&loser_key), winner)
            .unwrap();
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].result.cand.pid, "pid_loser");
        assert_eq!(evicted[0].result.status, ScreenOutcome::Duplicate);
        assert!(evicted[0].result.data.is_none());
        // Loser reservation was released from AlbumHashIndex and RAM bytes updated.
        assert!(idx.get_hash("pid_loser", Some("u1")).is_none());
        assert_eq!(pool.used_bytes(), 150);

        // Popping winner, then attempting to evict winner fails atomically so caller retries.
        let popped = pool.pop_for_upload(&abort).unwrap();
        let winner_key = popped.uid_pid_key();
        let challenger = make_item("pid_challenger", 200, None, h);
        assert!(
            pool.try_evict_keys_and_push(1, &[winner_key], challenger)
                .is_err()
        );
        assert!(pool.is_empty());
    }
}
