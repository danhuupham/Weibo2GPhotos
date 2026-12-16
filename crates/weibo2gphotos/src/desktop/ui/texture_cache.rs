//! Bounded LRU texture cache (`<= 2048` textures / `<= 256 MiB`) and in-flight deduplication tracker.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use egui::{ColorImage, Context, TextureHandle, TextureOptions};
use w2g_core::models::NormalizedFaceBox;
use w2g_db::PhotoItem;
use w2g_db::photos::PhotoFaceBox;

/// Hard upper bound on simultaneously resident thumbnail/preview textures in GPU memory.
pub const MAX_TEXTURE_CACHE_ENTRIES: usize = 2048;
/// Hard byte budget for resident GPU textures (`w * h * 4` each).
pub const MAX_TEXTURE_CACHE_BYTES: usize = 256 * 1024 * 1024;
const MAX_FAILED_KEYS: usize = 2048;

#[derive(Debug)]
struct LruNode<V> {
    key: String,
    value: V,
    prev: Option<usize>,
    next: Option<usize>,
}

/// Deterministic O(1) bounded LRU map used to cap resident thumbnail textures.
#[derive(Debug)]
struct BoundedLruMap<V> {
    capacity: usize,
    index: HashMap<String, usize>,
    nodes: Vec<Option<LruNode<V>>>,
    free_slots: Vec<usize>,
    head: Option<usize>,
    tail: Option<usize>,
}

impl<V> BoundedLruMap<V> {
    /// Construct a new bounded LRU map with `capacity` (`>= 1`).
    #[must_use]
    fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            index: HashMap::new(),
            nodes: Vec::new(),
            free_slots: Vec::new(),
            head: None,
            tail: None,
        }
    }

    /// Number of currently cached entries.
    #[must_use]
    fn len(&self) -> usize {
        self.index.len()
    }

    #[must_use]
    fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    fn unlink(&mut self, idx: usize) {
        let (prev, next) = match self.nodes.get_mut(idx).and_then(Option::as_mut) {
            Some(node) => (node.prev.take(), node.next.take()),
            None => return,
        };
        if let Some(p) = prev {
            if let Some(pnode) = self.nodes.get_mut(p).and_then(Option::as_mut) {
                pnode.next = next;
            }
        } else {
            self.head = next;
        }
        if let Some(n) = next {
            if let Some(nnode) = self.nodes.get_mut(n).and_then(Option::as_mut) {
                nnode.prev = prev;
            }
        } else {
            self.tail = prev;
        }
    }

    fn push_back(&mut self, idx: usize) {
        let old_tail = self.tail;
        if let Some(node) = self.nodes.get_mut(idx).and_then(Option::as_mut) {
            node.prev = old_tail;
            node.next = None;
        } else {
            return;
        }
        if let Some(t) = old_tail {
            if let Some(tnode) = self.nodes.get_mut(t).and_then(Option::as_mut) {
                tnode.next = Some(idx);
            }
        } else {
            self.head = Some(idx);
        }
        self.tail = Some(idx);
    }

    fn touch_idx(&mut self, idx: usize) {
        if self.tail != Some(idx) {
            self.unlink(idx);
            self.push_back(idx);
        }
    }

    /// Remove `key` without touching recency of any other entry.
    fn remove(&mut self, key: &str) -> Option<V> {
        let idx = self.index.remove(key)?;
        self.unlink(idx);
        let node = self.nodes.get_mut(idx)?.take()?;
        self.free_slots.push(idx);
        Some(node.value)
    }

    /// Remove the least-recently-used entry in O(1), if any.
    fn evict_lru(&mut self) -> Option<(String, V)> {
        let idx = self.head?;
        self.unlink(idx);
        let node = self.nodes.get_mut(idx)?.take()?;
        self.index.remove(&node.key);
        self.free_slots.push(idx);
        Some((node.key, node.value))
    }

    /// Return `true` if `key` is present without updating recency.
    #[must_use]
    fn contains_key(&self, key: &str) -> bool {
        self.index.contains_key(key)
    }

    /// Fetch `key` and mark it as most-recently used in O(1).
    fn get_touch(&mut self, key: &str) -> Option<&mut V> {
        let idx = *self.index.get(key)?;
        self.touch_idx(idx);
        self.nodes
            .get_mut(idx)?
            .as_mut()
            .map(|node| &mut node.value)
    }

    /// Insert or replace `key`, evicting the least-recently-used entry if at capacity.
    fn insert(&mut self, key: String, value: V) -> Option<(String, V)> {
        if let Some(&idx) = self.index.get(&key) {
            if let Some(node) = self.nodes.get_mut(idx).and_then(Option::as_mut) {
                node.value = value;
            }
            self.touch_idx(idx);
            return None;
        }

        let evicted = if self.index.len() >= self.capacity {
            self.evict_lru()
        } else {
            None
        };

        let node = LruNode {
            key: key.clone(),
            value,
            prev: None,
            next: None,
        };
        let idx = if let Some(slot) = self.free_slots.pop() {
            if let Some(cell) = self.nodes.get_mut(slot) {
                *cell = Some(node);
            }
            slot
        } else {
            let slot = self.nodes.len();
            self.nodes.push(Some(node));
            slot
        };
        self.index.insert(key, idx);
        self.push_back(idx);
        evicted
    }

    /// Retain only entries satisfying `keep`, preserving relative LRU order.
    fn retain(&mut self, mut keep: impl FnMut(&str, &V) -> bool) {
        let mut cur = self.head;
        while let Some(idx) = cur {
            let (next, should_keep) = match self.nodes.get(idx).and_then(Option::as_ref) {
                Some(node) => (node.next, keep(node.key.as_str(), &node.value)),
                None => break,
            };
            if !should_keep {
                self.unlink(idx);
                if let Some(node) = self.nodes.get_mut(idx).and_then(Option::take) {
                    self.index.remove(&node.key);
                    self.free_slots.push(idx);
                }
            }
            cur = next;
        }
    }

    fn values(&self) -> impl Iterator<Item = &V> {
        self.nodes
            .iter()
            .filter_map(|slot| slot.as_ref().map(|node| &node.value))
    }
}

/// Lookup outcome for a thumbnail or preview texture key on a UI frame.
#[derive(Clone)]
pub enum TextureSlot {
    Ready(TextureHandle),
    Loading,
    Failed,
    Missing,
}

impl std::fmt::Debug for TextureSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ready(_) => f.write_str("Ready(..)"),
            Self::Loading => f.write_str("Loading"),
            Self::Failed => f.write_str("Failed"),
            Self::Missing => f.write_str("Missing"),
        }
    }
}

struct ResidentTexture {
    handle: TextureHandle,
    bytes: usize,
    grid_image: Option<Arc<ColorImage>>,
    saved_face: Option<NormalizedFaceBox>,
}

pub(super) fn grid_key(uid: &str, pid: &str) -> String {
    format!("small:{uid}:{pid}")
}

/// Bounded GPU texture cache tracking resident [`TextureHandle`]s, in-flight requests, and errors.
pub struct StudioTextureCache {
    lru: BoundedLruMap<ResidentTexture>,
    in_flight: HashSet<String>,
    failed: HashMap<String, String>,
    total_bytes: usize,
    byte_budget: usize,
}

impl std::fmt::Debug for StudioTextureCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StudioTextureCache")
            .field("resident", &self.lru.len())
            .field("bytes", &self.total_bytes)
            .field("byte_budget", &self.byte_budget)
            .field("in_flight", &self.in_flight.len())
            .field("failed", &self.failed.len())
            .finish()
    }
}

impl Default for StudioTextureCache {
    fn default() -> Self {
        Self::new(MAX_TEXTURE_CACHE_ENTRIES)
    }
}

impl StudioTextureCache {
    /// Create a texture cache bounded to `capacity` textures.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self::with_byte_budget(capacity, MAX_TEXTURE_CACHE_BYTES)
    }

    #[must_use]
    fn with_byte_budget(capacity: usize, byte_budget: usize) -> Self {
        Self {
            lru: BoundedLruMap::new(capacity),
            in_flight: HashSet::new(),
            failed: HashMap::new(),
            total_bytes: 0,
            byte_budget,
        }
    }

    /// Number of resident GPU textures.
    #[must_use]
    pub fn resident_count(&self) -> usize {
        self.lru.len()
    }

    /// Approximate resident texture bytes (`w * h * 4` per texture).
    #[must_use]
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Probe `key`, touching its LRU timestamp if resident.
    pub fn probe(&mut self, key: &str) -> TextureSlot {
        if let Some(texture) = self.lru.get_touch(key) {
            return TextureSlot::Ready(texture.handle.clone());
        }
        if self.in_flight.contains(key) {
            return TextureSlot::Loading;
        }
        if self.failed.contains_key(key) {
            return TextureSlot::Failed;
        }
        TextureSlot::Missing
    }

    /// Hand off the decoded pixels at most once, even if detection finds no face.
    pub(super) fn take_grid_image(&mut self, key: &str) -> Option<Arc<ColorImage>> {
        self.lru.get_touch(key)?.grid_image.take()
    }

    pub(super) fn remember_grid_face(&mut self, face: &PhotoFaceBox) {
        if let Some(texture) = self.lru.get_touch(&grid_key(&face.uid, &face.pid)) {
            texture.saved_face = Some(face.bounds);
        }
    }

    /// A page read started before the commit can arrive after its worker event.
    pub(super) fn apply_grid_faces(&mut self, items: &mut [PhotoItem]) {
        for item in items {
            if let Some(texture) = self.lru.get_touch(&grid_key(&item.uid, &item.pid)) {
                if item.has_faces && item.face_box_norm.is_none() {
                    item.face_box_norm = texture.saved_face;
                } else {
                    texture.saved_face = item.face_box_norm;
                }
            }
        }
    }

    /// Check completion without touching the LRU or cloning a GPU handle.
    pub(super) fn is_settled(&self, key: &str) -> bool {
        self.lru.contains_key(key) || self.failed.contains_key(key)
    }

    /// Mark `key` as queued for background fetching; returns `false` if already resident/in-flight/failed.
    pub fn mark_loading(&mut self, key: &str) -> bool {
        if self.is_settled(key) || self.in_flight.contains(key) {
            return false;
        }
        self.in_flight.insert(key.to_owned());
        true
    }

    /// Upload a decoded [`ColorImage`] into `ctx` and store it in the bounded LRU cache.
    pub fn store_decoded(&mut self, ctx: &Context, key: String, image: ColorImage) {
        self.in_flight.remove(&key);
        self.failed.remove(&key);
        let bytes = image
            .resolution()
            .iter()
            .copied()
            .fold(1usize, usize::saturating_mul)
            .saturating_mul(4);
        if bytes > self.byte_budget {
            self.store_failed(key, "decoded texture exceeds cache byte budget".to_owned());
            return;
        }
        if let Some(old) = self.lru.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
        }
        while !self.lru.is_empty() && self.total_bytes.saturating_add(bytes) > self.byte_budget {
            if let Some((_, old)) = self.lru.evict_lru() {
                self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
            }
        }
        let image = Arc::new(image);
        let handle = ctx.load_texture(&key, Arc::clone(&image), TextureOptions::LINEAR);
        let texture = ResidentTexture {
            handle,
            bytes,
            grid_image: key.starts_with("small:").then_some(image),
            saved_face: None,
        };
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        if let Some((_, evicted)) = self.lru.insert(key, texture) {
            self.total_bytes = self.total_bytes.saturating_sub(evicted.bytes);
        }
    }

    /// Record a fetch/decode failure for `key` so the UI stops re-requesting it until cleared.
    pub fn store_failed(&mut self, key: String, error: String) {
        self.in_flight.remove(&key);
        if self.failed.len() >= MAX_FAILED_KEYS {
            self.failed.clear();
        }
        self.failed.insert(key, error);
    }

    /// Clear transient failure markers (e.g. on manual refresh) so broken thumbnails can retry.
    pub fn clear_failures(&mut self) {
        self.failed.clear();
    }

    /// Remove `key` from `in_flight` when a queued request was dropped before execution.
    pub fn clear_in_flight(&mut self, key: &str) {
        self.in_flight.remove(key);
    }

    /// Evict cover thumbnails (`cover:*`) from resident LRU, failures, and in-flight sets
    /// when the user explicitly refreshes the workspace.
    pub fn evict_cover_textures(&mut self) {
        self.lru.retain(|k, _| !k.starts_with("cover:"));
        self.total_bytes = self.lru.values().map(|entry| entry.bytes).sum();
        self.failed.retain(|k, _| !k.starts_with("cover:"));
        self.in_flight.retain(|k| !k.starts_with("cover:"));
    }
}

#[cfg(test)]
mod tests {
    use egui::Color32;

    use super::*;

    fn store_small(cache: &mut StudioTextureCache, ctx: &Context, key: &str) {
        cache.store_decoded(
            ctx,
            key.to_owned(),
            ColorImage::filled([4, 4], Color32::WHITE),
        );
    }

    #[test]
    fn byte_budget_evicts_least_recently_used_textures() {
        let ctx = Context::default();
        let mut cache = StudioTextureCache::with_byte_budget(MAX_TEXTURE_CACHE_ENTRIES, 128);
        store_small(&mut cache, &ctx, "a");
        store_small(&mut cache, &ctx, "b");
        assert_eq!(cache.resident_count(), 2);
        assert_eq!(cache.total_bytes(), 128);

        assert!(matches!(cache.probe("a"), TextureSlot::Ready(_)));
        store_small(&mut cache, &ctx, "c");
        assert_eq!(cache.resident_count(), 2);
        assert_eq!(cache.total_bytes(), 128);
        assert!(matches!(cache.probe("b"), TextureSlot::Missing));
        assert!(matches!(cache.probe("a"), TextureSlot::Ready(_)));
        assert!(matches!(cache.probe("c"), TextureSlot::Ready(_)));
    }

    #[test]
    fn entry_cap_eviction_keeps_total_bytes_in_sync() {
        let ctx = Context::default();
        let mut cache = StudioTextureCache::with_byte_budget(2, usize::MAX);
        store_small(&mut cache, &ctx, "a");
        store_small(&mut cache, &ctx, "b");
        assert_eq!(cache.total_bytes(), 128);
        store_small(&mut cache, &ctx, "c");
        assert_eq!(cache.resident_count(), 2);
        assert_eq!(cache.total_bytes(), 128);
        assert!(matches!(cache.probe("a"), TextureSlot::Missing));
        assert!(matches!(cache.probe("b"), TextureSlot::Ready(_)));
        assert!(matches!(cache.probe("c"), TextureSlot::Ready(_)));
    }

    #[test]
    fn oversized_texture_is_skipped_without_writing_a_handle() {
        let ctx = Context::default();
        let mut cache = StudioTextureCache::with_byte_budget(4, 64);
        cache.store_decoded(
            &ctx,
            "big".to_owned(),
            ColorImage::filled([8, 8], Color32::WHITE),
        );
        assert_eq!(cache.resident_count(), 0);
        assert_eq!(cache.total_bytes(), 0);
        assert!(matches!(cache.probe("big"), TextureSlot::Failed));
    }

    #[test]
    fn evict_cover_textures_preserves_non_cover_lru_order_and_reuses_slots() {
        let ctx = Context::default();
        let mut cache = StudioTextureCache::with_byte_budget(3, usize::MAX);
        store_small(&mut cache, &ctx, "cover:1");
        store_small(&mut cache, &ctx, "thumb:a");
        store_small(&mut cache, &ctx, "cover:2");
        cache.evict_cover_textures();
        assert_eq!(cache.resident_count(), 1);
        assert_eq!(cache.total_bytes(), 64);

        store_small(&mut cache, &ctx, "thumb:b");
        store_small(&mut cache, &ctx, "thumb:c");
        // Touch `thumb:a` so `thumb:b` becomes the least-recently-used entry.
        assert!(matches!(cache.probe("thumb:a"), TextureSlot::Ready(_)));
        store_small(&mut cache, &ctx, "thumb:d");
        assert!(matches!(cache.probe("thumb:b"), TextureSlot::Missing));
        assert!(matches!(cache.probe("thumb:a"), TextureSlot::Ready(_)));
        assert!(matches!(cache.probe("thumb:c"), TextureSlot::Ready(_)));
        assert!(matches!(cache.probe("thumb:d"), TextureSlot::Ready(_)));
    }
}
