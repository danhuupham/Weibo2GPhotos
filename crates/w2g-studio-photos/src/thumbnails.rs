use crate::masonry::{decoded_aspect, known_aspect};
use crate::{PhotoKey, PhotosPane, ThumbResult, photo_key};
use gpui::{AppContext as _, Context};
use std::collections::HashSet;
use std::sync::Arc;
use w2g_studio_core::locale::tr;
use w2g_studio_core::thumbnails::load_gallery_thumbnail;

pub(super) const THUMB_WORKERS: usize = 4;
pub(super) const MAX_THUMB_CACHE: usize = 128;
const MAX_THUMB_BYTES: usize = 128 * 1024 * 1024;

fn decoded_bytes(result: &ThumbResult) -> usize {
    result
        .as_ref()
        .ok()
        .and_then(|image| image.as_bytes(0))
        .map_or(0, <[u8]>::len)
}

impl PhotosPane {
    fn thumbnail_viewport(&self) -> (gpui::Pixels, gpui::Pixels) {
        let top = -self.gallery_scroll.offset().y;
        (top, top + self.gallery_scroll.bounds().size.height)
    }

    pub(super) fn update_thumbnail_viewport(
        &mut self,
        width: u32,
        reflow: bool,
        cx: &mut Context<'_, Self>,
    ) {
        let grew = width > self.thumbnail_width;
        self.thumbnail_width = width;
        if self.loading || self.page.is_none() {
            return;
        }
        if grew
            || self
                .limited_viewport
                .is_some_and(|old| reflow || old != self.thumbnail_viewport())
        {
            self.prepare_thumbnails(cx);
        }
    }

    fn prune_thumbnails(&mut self, keep: &HashSet<PhotoKey>, cx: &mut Context<'_, Self>) {
        for (key, result) in self.thumbnails.extract_if(|key, _| !keep.contains(key)) {
            self.thumbnail_widths.remove(&key);
            if let Ok(image) = result {
                cx.drop_image(image, None);
            }
        }
    }

    fn trim_thumbnail_bytes(&mut self, cx: &mut Context<'_, Self>) {
        if self.thumbnails.len() <= MAX_THUMB_CACHE
            && self.thumbnails.values().map(decoded_bytes).sum::<usize>() <= MAX_THUMB_BYTES
        {
            return;
        }
        // Discard stale and speculative entries first, then the farthest tiles.
        let (top, bottom) = self.thumbnail_viewport();
        let mut tiles: Vec<_> = self
            .page_items()
            .iter()
            .enumerate()
            .map(|(index, photo)| {
                let distance = self.layout.tiles.get(index).map_or(gpui::px(0.), |tile| {
                    (tile.top() - bottom)
                        .max(top - tile.bottom())
                        .max(gpui::px(0.))
                });
                (distance, photo_key(photo))
            })
            .collect();
        tiles.sort_by_key(|(distance, _)| *distance);
        let mut bytes = 0;
        let mut keep = HashSet::new();
        let mut dropped_retained = false;
        for (_, key) in tiles {
            if let Some(entry) = self.thumbnails.get(&key) {
                let cost = decoded_bytes(entry);
                if keep.len() < MAX_THUMB_CACHE && bytes + cost <= MAX_THUMB_BYTES {
                    bytes += cost;
                    keep.insert(key);
                } else {
                    dropped_retained = true;
                }
            }
        }
        self.prune_thumbnails(&keep, cx);
        if dropped_retained && self.limited_viewport.is_none() {
            self.limited_viewport = Some((top, bottom));
            self.prepare_thumbnails(cx);
        }
    }

    fn needs_thumbnail(&self, key: &PhotoKey) -> bool {
        !self.fetching.contains(key)
            && (!self.thumbnails.contains_key(key)
                || self
                    .thumbnail_widths
                    .get(key)
                    .is_some_and(|width| *width < self.thumbnail_width))
    }

    fn remember_thumbnail_aspect(&mut self, key: PhotoKey, aspect: f32, retained: bool) {
        // Geometry remains stable through raster eviction, resolution upgrades,
        // and filter refreshes while the same row is in the retained window.
        if let std::collections::hash_map::Entry::Vacant(entry) = self.thumbnail_aspects.entry(key)
        {
            entry.insert(aspect);
            self.thumbnail_geometry_dirty |= retained && aspect != 1.;
        }
    }

    pub(super) fn prepare_thumbnails(&mut self, cx: &mut Context<'_, Self>) {
        let prune_rasters =
            self.thumbnails.len() + self.page_items().len() + self.previews.next_row.len()
                >= MAX_THUMB_CACHE;
        if prune_rasters || !self.thumbnail_aspects.is_empty() {
            let window: HashSet<_> = self
                .page_items()
                .iter()
                .map(photo_key)
                .chain(self.previews.next_row.iter().map(|(key, _, _)| key.clone()))
                .collect();
            self.thumbnail_aspects.retain(|key, _| window.contains(key));
            if prune_rasters {
                self.prune_thumbnails(&window, cx);
            }
        }
        // Switching filters can reuse already decoded rasters. Recover their
        // aspect without another request, including rows with no DB dimensions.
        let cached: Vec<_> = self
            .page_items()
            .iter()
            .filter(|photo| known_aspect(photo.width, photo.height).is_none())
            .filter_map(|photo| {
                let key = photo_key(photo);
                if self.thumbnail_aspects.contains_key(&key) {
                    return None;
                }
                let image = self.thumbnails.get(&key)?.as_ref().ok()?;
                Some((key, decoded_aspect(image)?))
            })
            .collect();
        for (key, aspect) in cached {
            self.remember_thumbnail_aspect(key, aspect, true);
        }
        // Once the retained batches exceed the pixel budget, load only the
        // viewport and a half-screen buffer instead of refetching evicted rows.
        let (top, bottom) = self.thumbnail_viewport();
        let buffer = (bottom - top) * 0.5;
        if self.limited_viewport.is_some() {
            self.limited_viewport = Some((top, bottom));
        }
        self.queue = self
            .page_items()
            .iter()
            .enumerate()
            .filter(|(i, _)| {
                self.limited_viewport.is_none()
                    || self.layout.tiles.get(*i).is_none_or(|tile| {
                        tile.top() < bottom + buffer && tile.bottom() > top - buffer
                    })
            })
            .map(|(_, photo)| (photo_key(photo), photo.ext.clone()))
            .chain(
                self.previews
                    .next_row
                    .iter()
                    .filter(|_| self.limited_viewport.is_none())
                    .map(|(key, ext, _)| (key.clone(), ext.clone())),
            )
            .filter(|(key, _)| self.needs_thumbnail(key))
            .collect();
        self.load_next_thumbnails(cx);
        self.prefetch_first_row(cx);
    }

    pub(super) fn retry_thumbnails(&mut self, cx: &mut Context<'_, Self>) {
        self.thumbnails.retain(|_, result| result.is_ok());
        self.prepare_thumbnails(cx);
        cx.notify();
    }

    pub(super) fn load_next_thumbnails(&mut self, cx: &mut Context<'_, Self>) {
        if !self.workspace_active || self.loading {
            return;
        }
        while self.fetching.len() < THUMB_WORKERS {
            let Some((key, ext)) = self.queue.pop_front() else {
                break;
            };
            self.fetching.insert(key.clone());
            let data = Arc::clone(&self.data);
            let remote = key.1.clone();
            let pixel_width = self.thumbnail_width;
            let stop = Arc::clone(&self.stop);
            #[cfg(test)]
            let gate = self.thumbnail_gate.take();
            let task = cx.background_spawn(async move {
                #[cfg(test)]
                if let Some(gate) = gate {
                    let _ = gate.recv().await;
                }
                if stop.is_set() {
                    return Err(tr("Thumbnail request cancelled").to_owned());
                }
                load_gallery_thumbnail(&data, &remote, Some(&ext), pixel_width)
            });
            cx.spawn(async move |this, cx| {
                let result = task.await;
                let _ = this.update(cx, |this, cx| {
                    this.fetching.remove(&key);
                    // A completed fetch from an evicted batch or superseded filter
                    // must not keep an image alive or fill a new query's cache.
                    let retained = this
                        .page_items()
                        .iter()
                        .find(|p| p.uid == key.0 && p.pid == key.1);
                    let needs_geometry =
                        retained.is_some_and(|p| known_aspect(p.width, p.height).is_none());
                    let prefetched = retained.is_none()
                        && this
                            .previews
                            .next_row
                            .iter()
                            .any(|(next, _, _)| next == &key);
                    let wanted = retained.is_some() || prefetched;
                    if wanted && result.is_ok() && pixel_width < this.thumbnail_width {
                        // Rebuild from the current records, never publish an undersized result.
                        this.prepare_thumbnails(cx);
                        return;
                    }
                    if wanted {
                        // Track the requested width, not the raster: the source can be smaller.
                        // A failed upgrade must not erase a usable tile or retry on every frame.
                        if result.is_ok() || this.thumbnails.get(&key).is_some_and(Result::is_ok) {
                            this.thumbnail_widths.insert(key.clone(), pixel_width);
                        }
                        match result {
                            Ok(image) => {
                                if (needs_geometry || prefetched)
                                    && let Some(aspect) = decoded_aspect(&image)
                                {
                                    this.remember_thumbnail_aspect(
                                        key.clone(),
                                        aspect,
                                        needs_geometry,
                                    );
                                }
                                if let Some(Ok(previous)) = this.thumbnails.insert(key, Ok(image)) {
                                    cx.drop_image(previous, None);
                                }
                            }
                            Err(error) => {
                                this.thumbnails.entry(key).or_insert(Err(error));
                            }
                        }
                        this.trim_thumbnail_bytes(cx);
                    }
                    this.load_next_thumbnails(cx);
                    this.prefetch_first_row(cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    pub(super) fn prefetch_first_row(&mut self, cx: &mut Context<'_, Self>) {
        let Some(page) = self.page.as_ref() else {
            return;
        };
        let next = crate::feed::last_page(page) + 1;
        let query = (self.query_id, self.visible_columns, next);
        if !self.workspace_active
            || self.loading
            || matches!(
                self.extension_failure,
                Some(crate::feed::FeedFailure::Refresh)
            )
            || self.visible_columns == 0
            || self.prefetched_query == Some(query)
            || !self.queue.is_empty()
            || !self.fetching.is_empty()
            || page.items.is_empty()
            || next > page.pages
        {
            return;
        }
        self.prefetched_query = Some(query);
        let data = Arc::clone(&self.data);
        let mut filters = self.filters.clone();
        filters.page = next;
        let task = cx.background_spawn(async move { data.photos_blocking(&filters.query()) });
        cx.spawn(async move |this, cx| {
            let Ok(page) = task.await else { return };
            let _ = this.update(cx, |this, cx| {
                if this.query_id != query.0 || this.prefetched_query != Some(query) {
                    return;
                }
                this.previews.next_row = page
                    .items
                    .iter()
                    .take(query.1)
                    .map(crate::previews::preview_key)
                    .collect();
                this.prepare_thumbnails(cx);
                this.queue_nearby_previews(cx);
            });
        })
        .detach();
    }
}
