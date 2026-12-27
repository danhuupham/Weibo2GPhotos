//! Thread-safe album-scoped 9-way Pigeonhole pHash index and reservation lifecycle.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use thiserror::Error;
use w2g_core::config_profiles::PhashConfig;
pub use w2g_core::constants::PIGEONHOLE_MAX_DISTANCE;
use w2g_core::{lock_mutex, wait_condvar_timeout};

/// 9 chunks: 8 chunks of 7 bits + 1 chunk of 8 bits = 64 bits total.
const CHUNK_SPECS: [(u32, u64); 9] = [
    (0, 0x7F),
    (7, 0x7F),
    (14, 0x7F),
    (21, 0x7F),
    (28, 0x7F),
    (35, 0x7F),
    (42, 0x7F),
    (49, 0x7F),
    (56, 0xFF),
];

/// Compute the Hamming distance between two 64-bit perceptual hashes.
#[inline]
#[must_use]
pub fn hamming_distance(h1: u64, h2: u64) -> u32 {
    (h1 ^ h2).count_ones()
}

/// Composite key `(uid, pid)` identifying an owner slot in `AlbumHashIndex`.
pub type UidPidKey = (Option<String>, String);

/// Errors returned when constructing `AlbumHashIndex` with invalid thresholds.
#[derive(Debug, Error)]
pub enum IndexConfigError {
    #[error("same_uid_max_distance must not exceed cross_uid_max_distance")]
    SameExceedsCross,
    #[error("cross_uid_max_distance must not exceed {PIGEONHOLE_MAX_DISTANCE}")]
    CrossExceedsMax,
    #[error("same_uid_overrides[{0:?}] must not exceed cross_uid_max_distance")]
    OverrideExceedsCross(String),
}

/// One photo's claim on an album pHash, released on `Drop` unless committed.
pub struct Reservation {
    inner: Arc<IndexInner>,
    pid: String,
    uid: Option<String>,
    owns: bool,
    pub duplicate: bool,
    pub matched_hashes: Vec<u64>,
}

impl fmt::Debug for Reservation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reservation")
            .field("pid", &self.pid)
            .field("uid", &self.uid)
            .field("owns", &self.owns)
            .field("duplicate", &self.duplicate)
            .field("matched_hashes", &self.matched_hashes)
            .finish_non_exhaustive()
    }
}

impl Reservation {
    fn new(
        inner: &Arc<IndexInner>,
        pid: &str,
        uid: Option<&str>,
        owns: bool,
        duplicate: bool,
        matched_hashes: Vec<u64>,
    ) -> Self {
        Self {
            inner: Arc::clone(inner),
            pid: pid.to_owned(),
            uid: uid.map(str::to_owned),
            owns,
            duplicate,
            matched_hashes,
        }
    }

    /// Return the photo ID associated with this reservation.
    #[must_use]
    pub fn pid(&self) -> &str {
        &self.pid
    }

    /// Keep the hash: the photo reached Google Photos under it.
    pub fn commit(&mut self) {
        if !self.owns {
            return;
        }
        self.owns = false;
        self.inner.mark_committed(&self.pid, self.uid.as_deref());
    }

    /// Release the hash back to the index so a later retry is not shadowed.
    pub fn release(&mut self) {
        if !self.owns {
            return;
        }
        self.owns = false;
        self.inner.unregister(&self.pid, self.uid.as_deref());
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if !self.owns {
            return;
        }
        self.owns = false;
        self.inner
            .unregister_best_effort(&self.pid, self.uid.as_deref());
    }
}

#[derive(Default)]
struct IndexState {
    pid_to_hash: HashMap<UidPidKey, u64>,
    hash_pids: HashMap<u64, HashSet<UidPidKey>>,
    keys_by_pid: HashMap<String, HashSet<UidPidKey>>,
    hash_owners: HashMap<u64, HashSet<Option<String>>>,
    chunk_tables: [HashMap<u16, HashSet<u64>>; 9],
    in_flight_keys: HashSet<UidPidKey>,
}

struct IndexInner {
    /// Run-wide shared pHash config (thresholds + per-UID overrides); never cloned per album.
    phash: Arc<PhashConfig>,
    enabled: AtomicBool,
    state: Mutex<IndexState>,
    settled_cond: Condvar,
}

impl IndexInner {
    fn add_chunks(state: &mut IndexState, phash: u64) {
        for (i, &(shift, mask)) in CHUNK_SPECS.iter().enumerate() {
            let chunk = ((phash >> shift) & mask) as u16;
            state.chunk_tables[i]
                .entry(chunk)
                .or_default()
                .insert(phash);
        }
    }

    fn remove_chunks(state: &mut IndexState, phash: u64) {
        for (i, &(shift, mask)) in CHUNK_SPECS.iter().enumerate() {
            let chunk = ((phash >> shift) & mask) as u16;
            if let Some(bucket) = state.chunk_tables[i].get_mut(&chunk) {
                bucket.remove(&phash);
                if bucket.is_empty() {
                    state.chunk_tables[i].remove(&chunk);
                }
            }
        }
    }

    fn tier_limit(&self, state: &IndexState, stored_hash: u64, candidate_uid: Option<&str>) -> u32 {
        let Some(cand_uid) = candidate_uid else {
            return self.phash.cross_uid_threshold;
        };
        if let Some(owners) = state.hash_owners.get(&stored_hash)
            && owners.len() == 1
            && owners.iter().any(|o| o.as_deref() == Some(cand_uid))
        {
            return self
                .phash
                .same_uid_overrides
                .get(cand_uid)
                .copied()
                .unwrap_or(self.phash.same_uid_threshold);
        }
        self.phash.cross_uid_threshold
    }

    fn key_collides(
        &self,
        dist: u32,
        owner_uid: Option<&str>,
        candidate_uid: Option<&str>,
    ) -> bool {
        if let (Some(cand), Some(owner)) = (candidate_uid, owner_uid)
            && cand == owner
        {
            let limit = self
                .phash
                .same_uid_overrides
                .get(cand)
                .copied()
                .unwrap_or(self.phash.same_uid_threshold);
            return dist <= limit;
        }
        dist <= self.phash.cross_uid_threshold
    }

    fn match_all_locked(
        &self,
        state: &IndexState,
        phash: u64,
        candidate_uid: Option<&str>,
    ) -> Vec<u64> {
        if state.pid_to_hash.is_empty() {
            return Vec::new();
        }
        let mut checked: HashSet<u64> = HashSet::new();
        let mut matches: Vec<(u32, u64)> = Vec::new();
        for (i, &(shift, mask)) in CHUNK_SPECS.iter().enumerate() {
            let chunk = ((phash >> shift) & mask) as u16;
            let Some(bucket) = state.chunk_tables[i].get(&chunk) else {
                continue;
            };
            for &h in bucket {
                // Every same-UID limit is bounded by the cross-UID threshold.
                // Reject distant hashes before allocating or looking up owners.
                let dist = hamming_distance(phash, h);
                if dist <= self.phash.cross_uid_threshold
                    && checked.insert(h)
                    && dist <= self.tier_limit(state, h, candidate_uid)
                {
                    matches.push((dist, h));
                }
            }
        }
        matches.sort_unstable();
        matches.into_iter().map(|(_, h)| h).collect()
    }

    fn colliding_keys_locked(
        &self,
        state: &IndexState,
        phash: u64,
        candidate_uid: Option<&str>,
        hashes: &[u64],
        exclude: Option<&UidPidKey>,
    ) -> HashSet<UidPidKey> {
        let mut keys = HashSet::new();
        for &h in hashes {
            let Some(stored) = state.hash_pids.get(&h) else {
                continue;
            };
            let dist = hamming_distance(phash, h);
            for key in stored {
                if exclude == Some(key) {
                    continue;
                }
                if self.key_collides(dist, key.0.as_deref(), candidate_uid) {
                    keys.insert(key.clone());
                }
            }
        }
        keys
    }

    fn register_locked(state: &mut IndexState, pid: &str, phash: u64, uid: Option<&str>) {
        let key: UidPidKey = (uid.map(str::to_owned), pid.to_owned());
        if state.pid_to_hash.contains_key(&key) {
            return;
        }
        state.pid_to_hash.insert(key.clone(), phash);
        state
            .keys_by_pid
            .entry(pid.to_owned())
            .or_default()
            .insert(key.clone());
        let is_new_hash = !state.hash_pids.contains_key(&phash);
        if is_new_hash {
            Self::add_chunks(state, phash);
        }
        let keys = state.hash_pids.entry(phash).or_default();
        keys.insert(key);
        let owners = keys.iter().map(|k| k.0.clone()).collect();
        state.hash_owners.insert(phash, owners);
    }

    fn unregister_key_locked(&self, state: &mut IndexState, key: &UidPidKey) {
        let Some(old_hash) = state.pid_to_hash.remove(key) else {
            return;
        };
        if let Some(pid_keys) = state.keys_by_pid.get_mut(&key.1) {
            pid_keys.remove(key);
            if pid_keys.is_empty() {
                state.keys_by_pid.remove(&key.1);
            }
        }
        if let Some(keys) = state.hash_pids.get_mut(&old_hash) {
            keys.remove(key);
            if keys.is_empty() {
                state.hash_pids.remove(&old_hash);
                state.hash_owners.remove(&old_hash);
                Self::remove_chunks(state, old_hash);
            } else {
                let owners = keys.iter().map(|k| k.0.clone()).collect();
                state.hash_owners.insert(old_hash, owners);
            }
        }
        if state.in_flight_keys.remove(key) {
            self.settled_cond.notify_all();
        }
    }

    fn mark_committed(&self, pid: &str, uid: Option<&str>) {
        let mut state = lock_mutex(&self.state);
        let key: UidPidKey = (uid.map(str::to_owned), pid.to_owned());
        if state.in_flight_keys.remove(&key) {
            self.settled_cond.notify_all();
        }
    }

    fn unregister_locked(&self, state: &mut IndexState, pid: &str, uid: Option<&str>) {
        if let Some(u) = uid {
            self.unregister_key_locked(state, &(Some(u.to_owned()), pid.to_owned()));
            return;
        }
        let none_key = (None, pid.to_owned());
        if state.pid_to_hash.contains_key(&none_key) {
            self.unregister_key_locked(state, &none_key);
            return;
        }
        if let Some(pid_keys) = state.keys_by_pid.get(pid)
            && pid_keys.len() == 1
            && let Some(only_key) = pid_keys.iter().next().cloned()
        {
            self.unregister_key_locked(state, &only_key);
        }
    }

    fn unregister(&self, pid: &str, uid: Option<&str>) {
        let mut state = lock_mutex(&self.state);
        self.unregister_locked(&mut state, pid, uid);
    }

    fn unregister_best_effort(&self, pid: &str, uid: Option<&str>) {
        if let Ok(mut state) = self.state.lock() {
            self.unregister_locked(&mut state, pid, uid);
        }
    }

    fn in_flight_for_locked(
        state: &IndexState,
        hashes: &[u64],
        is_excluded: impl Fn(&UidPidKey) -> bool,
    ) -> bool {
        for &h in hashes {
            let Some(stored) = state.hash_pids.get(&h) else {
                continue;
            };
            if stored
                .iter()
                .any(|key| !is_excluded(key) && state.in_flight_keys.contains(key))
            {
                return true;
            }
        }
        false
    }
}

/// Thread-safe in-memory index of 64-bit pHashes scoped to one album.
#[derive(Clone)]
pub struct AlbumHashIndex {
    pub album_name: String,
    inner: Arc<IndexInner>,
}

impl fmt::Debug for AlbumHashIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AlbumHashIndex")
            .field("album_name", &self.album_name)
            .field(
                "same_uid_max_distance",
                &self.inner.phash.same_uid_threshold,
            )
            .field(
                "cross_uid_max_distance",
                &self.inner.phash.cross_uid_threshold,
            )
            .field("enabled", &self.is_enabled())
            .finish_non_exhaustive()
    }
}

/// Seed entry `(phash, pid, uid)` used when initializing an `AlbumHashIndex`.
pub type InitialHashEntry<'a> = (u64, &'a str, Option<&'a str>);

impl AlbumHashIndex {
    /// Build an album pHash index from the shared run-wide `phash` config and optional initial hashes.
    pub fn new(
        album_name: impl Into<String>,
        phash: Arc<PhashConfig>,
        enabled: bool,
        initial_hashes: Option<&[InitialHashEntry<'_>]>,
    ) -> Result<Self, IndexConfigError> {
        if phash.same_uid_threshold > phash.cross_uid_threshold {
            return Err(IndexConfigError::SameExceedsCross);
        }
        if phash.cross_uid_threshold > PIGEONHOLE_MAX_DISTANCE {
            return Err(IndexConfigError::CrossExceedsMax);
        }
        for (uid, &dist) in &phash.same_uid_overrides {
            if dist > phash.cross_uid_threshold {
                return Err(IndexConfigError::OverrideExceedsCross(uid.clone()));
            }
        }

        let index = Self {
            album_name: album_name.into(),
            inner: Arc::new(IndexInner {
                phash,
                enabled: AtomicBool::new(enabled),
                state: Mutex::new(IndexState::default()),
                settled_cond: Condvar::new(),
            }),
        };

        if let Some(entries) = initial_hashes {
            let mut state = lock_mutex(&index.inner.state);
            for &(phash, pid, uid) in entries {
                IndexInner::register_locked(&mut state, pid, phash, uid);
            }
        }
        Ok(index)
    }

    /// Build an album pHash index using the default thresholds (`same=2`, `cross=6`, `enabled=true`).
    #[must_use]
    pub fn with_defaults(album_name: impl Into<String>) -> Self {
        Self {
            album_name: album_name.into(),
            inner: Arc::new(IndexInner {
                phash: Arc::new(PhashConfig::default()),
                enabled: AtomicBool::new(true),
                state: Mutex::new(IndexState::default()),
                settled_cond: Condvar::new(),
            }),
        }
    }

    /// Return `true` when deduplication checks and reservations are enabled.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.inner.enabled.load(Ordering::Relaxed)
    }

    /// Return `true` if `phash` collides with any stored hash under the two-tier rule.
    #[must_use]
    pub fn is_duplicate(&self, phash: Option<u64>, candidate_uid: Option<&str>) -> bool {
        !self.find_duplicates(phash, candidate_uid).is_empty()
    }

    /// Return every stored album hash `phash` collides with, closest first.
    #[must_use]
    pub fn find_duplicates(&self, phash: Option<u64>, candidate_uid: Option<&str>) -> Vec<u64> {
        let Some(h) = phash else {
            return Vec::new();
        };
        if !self.is_enabled() {
            return Vec::new();
        }
        let state = lock_mutex(&self.inner.state);
        self.inner.match_all_locked(&state, h, candidate_uid)
    }

    /// Tentatively register a photo hash without marking it in-flight.
    pub fn register(&self, pid: &str, phash: u64, uid: Option<&str>) {
        let mut state = lock_mutex(&self.inner.state);
        IndexInner::register_locked(&mut state, pid, phash, uid);
    }

    /// Atomically check for a duplicate and reserve an in-flight `Reservation` for `(candidate_uid, pid)`.
    #[must_use]
    pub fn reserve(
        &self,
        pid: &str,
        phash: Option<u64>,
        candidate_uid: Option<&str>,
    ) -> Reservation {
        let Some(h) = phash else {
            return Reservation::new(&self.inner, pid, candidate_uid, false, false, Vec::new());
        };
        if !self.is_enabled() {
            return Reservation::new(&self.inner, pid, candidate_uid, false, false, Vec::new());
        }
        let key: UidPidKey = (candidate_uid.map(str::to_owned), pid.to_owned());
        let mut state = lock_mutex(&self.inner.state);
        if state.pid_to_hash.contains_key(&key) {
            return Reservation::new(&self.inner, pid, candidate_uid, false, false, Vec::new());
        }
        let matched = self.inner.match_all_locked(&state, h, candidate_uid);
        if !matched.is_empty() {
            return Reservation::new(&self.inner, pid, candidate_uid, false, true, matched);
        }
        IndexInner::register_locked(&mut state, pid, h, candidate_uid);
        state.in_flight_keys.insert(key);
        Reservation::new(&self.inner, pid, candidate_uid, true, false, Vec::new())
    }

    /// Register a hash for a replacement unless a non-replaceable owner holds a collision.
    #[must_use]
    pub fn claim(
        &self,
        pid: &str,
        phash: u64,
        candidate_uid: Option<&str>,
        replaceable_keys: Option<&HashSet<UidPidKey>>,
    ) -> Reservation {
        if !self.is_enabled() {
            return Reservation::new(&self.inner, pid, candidate_uid, false, false, Vec::new());
        }
        let self_key: UidPidKey = (candidate_uid.map(str::to_owned), pid.to_owned());
        let mut state = lock_mutex(&self.inner.state);
        if state.pid_to_hash.contains_key(&self_key) {
            return Reservation::new(&self.inner, pid, candidate_uid, false, false, Vec::new());
        }
        if let Some(allowed) = replaceable_keys {
            let matched = self.inner.match_all_locked(&state, phash, candidate_uid);
            let live_keys = self.inner.colliding_keys_locked(
                &state,
                phash,
                candidate_uid,
                &matched,
                Some(&self_key),
            );
            if live_keys.iter().any(|k| !allowed.contains(k)) {
                return Reservation::new(&self.inner, pid, candidate_uid, false, true, matched);
            }
        }
        IndexInner::register_locked(&mut state, pid, phash, candidate_uid);
        state.in_flight_keys.insert(self_key);
        Reservation::new(&self.inner, pid, candidate_uid, true, false, Vec::new())
    }

    /// Return the effective same-UID Hamming distance threshold for `uid`.
    #[must_use]
    pub fn same_uid_limit_for(&self, uid: Option<&str>) -> u32 {
        let Some(u) = uid else {
            return self.inner.phash.cross_uid_threshold;
        };
        self.inner
            .phash
            .same_uid_overrides
            .get(u)
            .copied()
            .unwrap_or(self.inner.phash.same_uid_threshold)
    }

    /// Return all `(uid, pid)` owner keys colliding with `phash` among `hashes`.
    #[must_use]
    pub fn colliding_keys_for(
        &self,
        phash: u64,
        candidate_uid: Option<&str>,
        hashes: &[u64],
    ) -> HashSet<UidPidKey> {
        let state = lock_mutex(&self.inner.state);
        self.inner
            .colliding_keys_locked(&state, phash, candidate_uid, hashes, None)
    }

    /// Block until all unexcluded in-flight reservations on `hashes` commit or release.
    /// Returns `false` if `stop_flag` is set before they settle.
    pub fn wait_until_settled(
        &self,
        hashes: &[u64],
        stop_flag: Option<&AtomicBool>,
        poll_timeout: Duration,
        is_excluded: impl Fn(&UidPidKey) -> bool,
    ) -> bool {
        let mut state = lock_mutex(&self.inner.state);
        while IndexInner::in_flight_for_locked(&state, hashes, &is_excluded) {
            if stop_flag.is_some_and(|f| f.load(Ordering::Relaxed)) {
                return false;
            }
            let (guard, _) = wait_condvar_timeout(&self.inner.settled_cond, state, poll_timeout);
            state = guard;
            if stop_flag.is_some_and(|f| f.load(Ordering::Relaxed))
                && IndexInner::in_flight_for_locked(&state, hashes, &is_excluded)
            {
                return false;
            }
        }
        true
    }

    /// Look up the registered pHash for `(uid, pid)` (or any UID owning `pid` when `uid` is `None`).
    #[must_use]
    pub fn get_hash(&self, pid: &str, uid: Option<&str>) -> Option<u64> {
        let state = lock_mutex(&self.inner.state);
        if let Some(u) = uid {
            return state
                .pid_to_hash
                .get(&(Some(u.to_owned()), pid.to_owned()))
                .copied();
        }
        let none_key = (None, pid.to_owned());
        if let Some(&h) = state.pid_to_hash.get(&none_key) {
            return Some(h);
        }
        state
            .keys_by_pid
            .get(pid)
            .and_then(|keys| keys.iter().next())
            .and_then(|k| state.pid_to_hash.get(k))
            .copied()
    }

    /// Remove `(uid, pid)` from the index and notify any waiters.
    pub fn unregister(&self, pid: &str, uid: Option<&str>) {
        self.inner.unregister(pid, uid);
    }

    /// Return the total number of registered `(uid, pid)` entries in the index.
    #[must_use]
    pub fn len(&self) -> usize {
        lock_mutex(&self.inner.state).pid_to_hash.len()
    }

    /// Return `true` when the index contains no registered entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::sync::Barrier;
    use std::sync::mpsc;
    use std::thread;

    fn phash_cfg(same: u32, cross: u32, overrides: &[(&str, u32)]) -> Arc<PhashConfig> {
        Arc::new(PhashConfig {
            same_uid_threshold: same,
            cross_uid_threshold: cross,
            same_uid_overrides: overrides
                .iter()
                .map(|&(uid, dist)| (uid.to_owned(), dist))
                .collect(),
        })
    }

    #[test]
    fn test_shared_phash_config_arc_is_reused_across_indexes() {
        let shared = phash_cfg(2, 6, &[("uid_a", 0)]);
        let a = AlbumHashIndex::new("A", Arc::clone(&shared), true, None).unwrap();
        let b = AlbumHashIndex::new("B", Arc::clone(&shared), true, None).unwrap();
        assert!(Arc::ptr_eq(&a.inner.phash, &shared));
        assert!(Arc::ptr_eq(&b.inner.phash, &shared));
        // The shared override (uid_a -> 0) governs comparisons in both indexes.
        let base: u64 = 0x1111_2222_3333_4444;
        for idx in [&a, &b] {
            idx.register("p_a", base, Some("uid_a"));
            assert_eq!(idx.same_uid_limit_for(Some("uid_a")), 0);
            assert!(idx.is_duplicate(Some(base), Some("uid_a")));
            assert!(!idx.is_duplicate(Some(base ^ 0b1), Some("uid_a")));
        }
    }

    #[test]
    fn test_pigeonhole_max_distance_and_closest_first() {
        let idx = AlbumHashIndex::new("Max", phash_cfg(8, 8, &[]), true, None).unwrap();
        let base: u64 = 0x1111_2222_3333_4444;
        idx.register("pid_owner", base, Some("uid_a"));
        let mut at_max = base;
        for shift in [0, 7, 14, 21, 28, 35, 42, 56] {
            at_max ^= 1u64 << shift;
        }
        assert_eq!(hamming_distance(base, at_max), 8);
        assert!(idx.is_duplicate(Some(at_max), Some("uid_b")));

        let order = AlbumHashIndex::new("Order", phash_cfg(4, 4, &[]), true, None).unwrap();
        order.register("pid_far", 0b11, Some("uid_a"));
        order.register("pid_near", 0b100, Some("uid_b"));
        assert_eq!(order.find_duplicates(Some(0), None), vec![0b100, 0b11]);
    }

    proptest::proptest! {
        #[test]
        fn index_matches_exhaustive_search(
            query in proptest::num::u64::ANY,
            photos in proptest::collection::vec(
                (proptest::collection::vec(0..64_u32, 0..12), proptest::bool::ANY),
                1..24,
            ),
        ) {
            let index = AlbumHashIndex::new("Test", phash_cfg(2, 8, &[]), true, None).unwrap();
            let mut expected = Vec::new();
            for (i, (bits, same_owner)) in photos.into_iter().enumerate() {
                // Flip a small number of bits so both distance thresholds get exercised.
                let hash = bits.into_iter().fold(query, |value, bit| value ^ (1_u64 << bit));
                let owner = if same_owner { "a" } else { "b" };
                index.register(&i.to_string(), hash, Some(owner));
                let distance = (query ^ hash).count_ones();
                if distance <= if same_owner { 2 } else { 8 } {
                    expected.push((distance, hash));
                }
            }
            expected.sort_unstable();
            expected.dedup();
            let hashes: Vec<_> = expected.into_iter().map(|(_, hash)| hash).collect();
            proptest::prop_assert_eq!(index.find_duplicates(Some(query), Some("a")), hashes);
        }
    }

    #[test]
    fn distance_prefilter_preserves_shared_owners_and_inclusive_limits() {
        let idx = AlbumHashIndex::new("Album", phash_cfg(1, 4, &[("a", 2)]), true, None).unwrap();
        idx.register("own", 0b11, Some("a"));
        idx.register("outside_override", 0b111, Some("a"));
        idx.register("shared_a", 0b1111, Some("a"));
        idx.register("shared_b", 0b1111, Some("b"));
        idx.register("unknown", 0b11110, None);
        idx.register("outside_cross", 0b11111, Some("b"));

        // Each hash shares multiple chunks with zero but must appear at most once.
        assert_eq!(
            idx.find_duplicates(Some(0), Some("a")),
            vec![0b11, 0b1111, 0b11110]
        );
        idx.unregister("shared_b", Some("b"));
        assert_eq!(idx.find_duplicates(Some(0), Some("a")), vec![0b11, 0b11110]);
    }

    #[test]
    fn colliding_keys_apply_the_candidate_tier_to_each_owner_of_a_shared_hash() {
        let idx = AlbumHashIndex::new("Owners", phash_cfg(1, 4, &[("a", 2)]), true, None).unwrap();
        assert_eq!(idx.same_uid_limit_for(Some("a")), 2);
        assert_eq!(idx.same_uid_limit_for(Some("b")), 1);
        assert_eq!(idx.same_uid_limit_for(None), 4);

        let mine = (Some("a".to_owned()), "mine".to_owned());
        let theirs = (Some("b".to_owned()), "theirs".to_owned());
        idx.register("mine", 0, Some("a"));
        idx.register("theirs", 0, Some("b"));
        for (probe, expected) in [
            (0b11, HashSet::from([mine, theirs.clone()])),
            (0b1111, HashSet::from([theirs])),
            (0b11111, HashSet::new()),
        ] {
            let matched = idx.find_duplicates(Some(probe), Some("a"));
            assert_eq!(idx.colliding_keys_for(probe, Some("a"), &matched), expected);
        }
    }

    #[test]
    fn unregister_without_uid_preserves_ambiguous_owners_and_forgets_the_final_hash() {
        let idx = AlbumHashIndex::with_defaults("Remove");
        let hash = 0x0123_4567_89ab_cdef;
        idx.register("unrelated", !hash, None);
        idx.register("shared", hash, Some("a"));
        idx.register("shared", hash, Some("b"));

        idx.unregister("shared", None);
        assert_eq!(idx.get_hash("shared", Some("a")), Some(hash));
        assert_eq!(idx.get_hash("shared", Some("b")), Some(hash));
        idx.unregister("shared", Some("a"));
        assert!(idx.is_duplicate(Some(hash), None));
        idx.unregister("shared", None);
        assert_eq!(idx.get_hash("shared", Some("b")), None);
        // Keeping the unrelated entry ensures lookups still consult the chunk index.
        assert!(!idx.is_duplicate(Some(hash), None));
        assert!(idx.is_duplicate(Some(!hash), None));
    }

    #[test]
    fn release_makes_a_photo_retryable_before_the_old_handle_is_dropped() {
        let idx = AlbumHashIndex::with_defaults("Retry");
        let mut first = idx.reserve("first", Some(42), Some("u"));
        assert!(!idx.is_empty());
        assert_eq!(first.pid(), "first");
        assert!(idx.reserve("retry", Some(42), Some("u")).duplicate);
        first.release();
        assert!(idx.is_empty());
        let mut retry = idx.reserve("first", Some(42), Some("u"));
        assert!(!retry.duplicate);
        drop(first);
        retry.commit();
        assert_eq!(idx.get_hash("first", Some("u")), Some(42));
    }

    #[test]
    fn test_two_tier_and_overrides() {
        let base: u64 = 0x1111_2222_3333_4444;
        let idx =
            AlbumHashIndex::new("Tier", phash_cfg(2, 6, &[("uid_a", 0)]), true, None).unwrap();
        idx.register("p_a", base, Some("uid_a"));
        idx.register("p_b", base ^ 0xFFFF_0000, Some("uid_b"));

        assert!(idx.is_duplicate(Some(base), Some("uid_a")));
        assert!(!idx.is_duplicate(Some(base ^ 0b1), Some("uid_a")));
        assert!(idx.is_duplicate(Some(base ^ 0xFFFF_0000 ^ 0b11), Some("uid_b")));
        assert!(!idx.is_duplicate(Some(base ^ 0xFFFF_0000 ^ 0b1111), Some("uid_b")));
        assert!(idx.is_duplicate(Some(base ^ 0b1111), Some("uid_c")));

        assert!(AlbumHashIndex::new("Bad", phash_cfg(6, 2, &[]), true, None).is_err());
        assert!(AlbumHashIndex::new("Bad", phash_cfg(2, 9, &[]), true, None).is_err());
        assert!(AlbumHashIndex::new("Bad", phash_cfg(2, 6, &[("uid_a", 7)]), true, None).is_err());
    }

    #[test]
    fn test_reservation_drop_commit_and_wait_until_settled() {
        let idx = AlbumHashIndex::with_defaults("Res");
        let base: u64 = 0x1111_2222_3333_4444;
        let res = idx.reserve("pid_a", Some(base), Some("uid_a"));
        assert!(!res.duplicate);
        assert!(idx.get_hash("pid_a", Some("uid_a")).is_some());
        drop(res);
        assert!(idx.get_hash("pid_a", Some("uid_a")).is_none());

        let mut res_b = idx.reserve("pid_b", Some(base), Some("uid_a"));
        assert!(!res_b.duplicate);
        let stop = AtomicBool::new(true);
        assert!(!idx.wait_until_settled(&[base], Some(&stop), Duration::from_millis(5), |_| false));

        res_b.commit();
        assert!(idx.wait_until_settled(&[base], Some(&stop), Duration::from_millis(5), |_| false));
        res_b.release(); // no-op after commit
        assert_eq!(idx.get_hash("pid_b", Some("uid_a")), Some(base));
    }

    #[test]
    fn test_wait_until_settled_excludes_same_batch_keys_and_blocks_external() {
        let idx = AlbumHashIndex::with_defaults("BatchSettle");
        let h_a: u64 = 0xAAAA_BBBB_CCCC_DDDD;
        let h_b: u64 = 0x1234_5678_9ABC_DEF0;

        let mut batch_res_1 = idx.reserve("pid_1", Some(h_a), Some("uid_batch"));
        let mut batch_res_2 = idx.reserve("pid_2", Some(h_b), Some("uid_batch"));
        assert!(!batch_res_1.duplicate);
        assert!(!batch_res_2.duplicate);

        let batch_excluded: HashSet<UidPidKey> = [
            (Some("uid_batch".to_owned()), "pid_1".to_owned()),
            (Some("uid_batch".to_owned()), "pid_2".to_owned()),
        ]
        .into_iter()
        .collect();

        // When all colliding in-flight keys are in the excluded set, wait_until_settled returns
        // true immediately without waiting for batch reservations to settle.
        let stop = AtomicBool::new(true);
        assert!(
            idx.wait_until_settled(&[h_a, h_b], Some(&stop), Duration::from_millis(5), |k| {
                batch_excluded.contains(k)
            },)
        );

        // When an unexcluded external key is also in flight on a colliding hash,
        // wait_until_settled blocks until that external key commits or releases.
        let h_ext = h_a ^ 0xFFFF_0000_0000_0000;
        let mut ext_res = idx.reserve("pid_ext", Some(h_ext), Some("uid_other"));
        assert!(!ext_res.duplicate);

        assert!(!idx.wait_until_settled(
            &[h_a, h_ext],
            Some(&stop),
            Duration::from_millis(5),
            |k| batch_excluded.contains(k),
        ));

        // Keep the external reservation in flight through the first poll. The same owner
        // must be observed again with the stop flag clear before we commit.
        let (observed_tx, observed_rx) = mpsc::sync_channel(1);
        let (settled_tx, settled_rx) = mpsc::sync_channel(1);
        let watchdog = Duration::from_secs(10);
        stop.store(false, Ordering::Relaxed);
        thread::scope(|threads| {
            threads.spawn(|| {
                let seen_external = Cell::new(false);
                let settled = idx.wait_until_settled(
                    &[h_a, h_ext],
                    Some(&stop),
                    Duration::from_millis(50),
                    |k| {
                        if k.1 == "pid_ext" && seen_external.replace(true) {
                            let _ = observed_tx.try_send(());
                        }
                        batch_excluded.contains(k)
                    },
                );
                settled_tx.send(settled).unwrap();
            });
            let observed = observed_rx.recv_timeout(watchdog);
            ext_res.commit();
            let settled = settled_rx.recv_timeout(watchdog);
            stop.store(true, Ordering::Relaxed);
            assert_eq!(observed, Ok(()));
            assert_eq!(settled, Ok(true));
        });

        batch_res_1.release();
        batch_res_2.release();
    }

    #[test]
    fn test_concurrent_claim_only_one_wins() {
        let idx = AlbumHashIndex::with_defaults("Race");
        let target = 0x1111_2222_3333_4444u64;
        idx.register("pid_sec", target, Some("uid_sec"));
        let replaceable = HashSet::from([(Some("uid_sec".to_owned()), "pid_sec".to_owned())]);
        let n = 8;
        let barrier = Arc::new(Barrier::new(n));
        let mut handles = Vec::new();
        for i in 0..n {
            let idx_c = idx.clone();
            let b_c = Arc::clone(&barrier);
            let rep_c = replaceable.clone();
            handles.push(thread::spawn(move || {
                b_c.wait();
                let mut res =
                    idx_c.claim(&format!("pid_p_{i}"), target, Some("uid_pri"), Some(&rep_c));
                let dup = res.duplicate;
                res.commit();
                dup
            }));
        }
        let dups: Vec<bool> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(dups.iter().filter(|&&d| !d).count(), 1);
        assert_eq!(dups.iter().filter(|&&d| d).count(), n - 1);
    }

    #[test]
    fn test_claim_guards_disabled_index_and_existing_committed_key() {
        let disabled = AlbumHashIndex::new("Off", phash_cfg(0, 0, &[]), false, None).unwrap();
        let res_off = disabled.claim("pid_off", 0x1234, Some("uid_1"), None);
        assert!(!res_off.owns);
        assert!(!res_off.duplicate);
        assert_eq!(disabled.len(), 0);
        drop(res_off);

        let idx = AlbumHashIndex::with_defaults("Existing");
        let original_hash = 0xAAAA_BBBB_CCCC_DDDDu64;
        idx.register("pid_1", original_hash, Some("uid_1"));
        let res_dup_key = idx.claim("pid_1", 0x1111_2222_3333_4444, Some("uid_1"), None);
        assert!(!res_dup_key.owns);
        assert!(!res_dup_key.duplicate);
        drop(res_dup_key);
        assert_eq!(idx.len(), 1);
        assert_eq!(idx.get_hash("pid_1", Some("uid_1")), Some(original_hash));
    }
}
