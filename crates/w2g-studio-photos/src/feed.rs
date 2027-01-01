//! Incremental, bounded reads for the scrolling Photos gallery.

use crate::masonry::Direction;
use crate::{Filters, PhotoKey, PhotosPane, photo_key};
use gpui::{AppContext as _, Context, Pixels, Window, point, px};
use std::collections::HashSet;
use std::sync::Arc;
use w2g_db::queries::PhotosPage;
use w2g_desktop::dashboard_cache::DashboardState;

pub(super) fn last_page(page: &PhotosPage) -> i64 {
    page.page + (page.items.len() as i64 - 1).max(0) / page.per_page.max(1)
}

pub(super) struct ViewportAnchor {
    key: PhotoKey,
    pub index: i64,
    screen_y: Pixels,
    old_height: Pixels,
    first: i64,
    last: i64,
    batch_size: i64,
}

impl ViewportAnchor {
    pub fn page(&self, size: i64) -> i64 {
        self.index / size.max(1) + 1
    }

    pub fn range(&self, size: i64) -> (i64, i64) {
        if size == self.batch_size {
            (self.first, self.last)
        } else {
            // Reflow changes the column packing and batch size. Read enough on
            // both sides to place the anchor, even in a short final batch.
            let page = self.page(size);
            ((page - 1).max(1), page.saturating_add(1))
        }
    }
}

/// Always read the anchor batch first. If a changing DB invalidates an adjacent
/// boundary, retain only this coherent batch and let the normal edge loader retry.
pub(super) fn read_window(
    data: &DashboardState,
    filters: &Filters,
    range: Option<(i64, i64)>,
) -> Result<PhotosPage, String> {
    let version = range.map(|_| w2g_db::db_version_token(&data.db_path));
    let middle = data
        .photos_blocking(&filters.query())
        .map_err(|error| error.to_string())?;
    let Some((first, last)) = range else {
        return Ok(middle);
    };
    let first = first.min(middle.page).max(1);
    let last = last.max(middle.page).min(middle.pages);
    if first == last || last.saturating_sub(first) >= MAX_BATCHES as i64 {
        return Ok(middle);
    }
    let mut seen: HashSet<_> = middle.items.iter().map(photo_key).collect();
    let mut before = Vec::new();
    let mut after = Vec::new();
    let mut query = filters.query();
    for n in (first..=last).filter(|n| *n != middle.page) {
        query.page = n;
        let extra = data
            .photos_blocking(&query)
            .map_err(|error| error.to_string())?;
        if extra.page != n
            || extra.pages != middle.pages
            || extra.total != middle.total
            || extra.per_page != middle.per_page
            || extra.items.is_empty()
            || extra.items.iter().any(|item| !seen.insert(photo_key(item)))
        {
            return Ok(middle);
        }
        if n < middle.page {
            before.extend(extra.items);
        } else {
            after.extend(extra.items);
        }
    }
    if version.is_some_and(|initial| initial != w2g_db::db_version_token(&data.db_path)) {
        return Ok(middle);
    }
    let mut result = middle;
    before.append(&mut result.items);
    before.append(&mut after);
    result.items = before;
    result.page = first;
    Ok(result)
}

const MAX_BATCHES: usize = 4;

#[derive(Clone, Copy)]
pub(super) enum FeedFailure {
    // Retry owns the read direction, not the original tile's keyboard focus.
    Read(Option<Direction>),
    Changed,
    Refresh,
}

#[derive(Clone, Copy)]
pub(super) struct Edges {
    before: Option<i64>,
    after: Option<i64>,
    // A full window may evict only tiles entirely outside the actual viewport.
    // These two bounds are sufficient; no photo collection is captured by prepaint.
    prepend_limit: Option<Pixels>,
    append_limit: Option<Pixels>,
}

impl Edges {
    pub fn for_page(page: &PhotosPage, layout: &crate::masonry::Masonry) -> Self {
        let last = last_page(page);
        let step = page.per_page.max(1) as usize;
        let len = layout.tiles.len();
        let full = len.div_ceil(step) >= MAX_BATCHES;
        Self {
            prepend_limit: full
                .then(|| {
                    layout.tiles[(len - 1) / step * step..]
                        .iter()
                        .map(gpui::Bounds::top)
                        .min()
                })
                .flatten(),
            append_limit: full
                .then(|| layout.tiles[..step].iter().map(gpui::Bounds::bottom).max())
                .flatten(),
            before: (page.page > 1).then(|| page.page - 1),
            after: (last < page.pages).then(|| last + 1),
        }
    }
}

pub(super) fn neighbour_batch(
    edges: Edges,
    height: Pixels,
    view: Pixels,
    start: Pixels,
    edge_lock: Option<(i64, Pixels)>,
) -> Option<i64> {
    if view <= px(0.) {
        return None;
    }
    let max = (height - view).max(px(0.));
    let start = start.clamp(px(0.), max);
    let end = max - start;
    let allowed = |next| {
        !edge_lock.is_some_and(|(blocked, top)| {
            blocked == next && (top.clamp(px(0.), max) - start).abs() < px(1.)
        })
    };
    // A short first batch may be completely visible. Fill forward without a scroll,
    // but never bounce a four-batch window backwards solely because the origin moved.
    edges
        .before
        .filter(|&prev| {
            start < view * 0.35
                && start <= end
                && allowed(prev)
                && edges
                    .prepend_limit
                    .is_none_or(|limit| start + view <= limit)
        })
        .or_else(|| {
            edges.after.filter(|&next| {
                (end <= px(1.) || start > px(0.) && end < view * 0.75)
                    && allowed(next)
                    && edges.append_limit.is_none_or(|limit| start >= limit)
            })
        })
}

impl PhotosPane {
    pub(super) fn remember_viewport(&mut self) {
        if self.viewport_anchor.is_some() || self.loupe.pending_offset.is_some() {
            return;
        }
        let Some(page) = &self.page else {
            return;
        };
        let top = -self.gallery_scroll.offset().y;
        if page.items.len() as i64 <= page.per_page && top <= px(0.) {
            return;
        }
        let end = top + self.gallery_scroll.bounds().size.height;
        if let Some((i, (photo, tile))) = page
            .items
            .iter()
            .zip(&self.layout.tiles)
            .enumerate()
            .find(|(_, (_, tile))| tile.bottom() > top && tile.top() < end)
        {
            self.viewport_anchor = Some(ViewportAnchor {
                key: photo_key(photo),
                index: (page.page - 1)
                    .saturating_mul(page.per_page)
                    .saturating_add(i as i64),
                screen_y: tile.top() - top,
                old_height: tile.size.height,
                first: page.page,
                last: last_page(page),
                batch_size: page.per_page,
            });
        }
    }

    pub(super) fn restore_viewport(&mut self) {
        let Some(anchor) = self.viewport_anchor.take() else {
            return;
        };
        let Some(page) = &self.page else {
            return;
        };
        let index = page
            .items
            .iter()
            .position(|p| p.uid == anchor.key.0 && p.pid == anchor.key.1)
            .or_else(|| {
                // The photo may genuinely have disappeared; retain the nearest rank.
                (!page.items.is_empty()).then(|| {
                    (anchor.index - (page.page - 1).saturating_mul(page.per_page))
                        .clamp(0, page.items.len() as i64 - 1) as usize
                })
            });
        if let Some(tile) = index.and_then(|i| self.layout.tiles.get(i)) {
            let y = if anchor.screen_y < px(0.) && anchor.old_height > px(0.) {
                tile.size.height * (anchor.screen_y / anchor.old_height)
            } else {
                anchor.screen_y
            };
            self.gallery_scroll
                .set_offset(point(px(0.), (y - tile.top()).min(px(0.))));
        }
    }

    pub(super) fn scroll_intent(&mut self, delta_y: Pixels, cx: &mut Context<'_, Self>) {
        self.pending_arrow = None;
        if self.marquee.cancel() {
            cx.notify();
        }
        if let (Some((locked, _)), Some(page)) = (self.edge_lock, &self.page)
            && (delta_y > px(0.) && locked < page.page
                || delta_y < px(0.) && locked > last_page(page))
        {
            self.edge_lock = None;
            cx.notify();
        }
    }

    pub(super) fn viewport_page(&self) -> i64 {
        let Some(page) = self.page.as_ref().filter(|_| !self.loading) else {
            return self.filters.page;
        };
        let top = -self.gallery_scroll.offset().y;
        if top <= px(0.) || self.layout.tiles.is_empty() {
            return page.page;
        }
        if top >= self.gallery_scroll.max_offset().y - px(1.) {
            return last_page(page);
        }
        let index = self
            .layout
            .tiles
            .iter()
            .position(|tile| tile.center().y >= top)
            .unwrap_or(page.items.len().saturating_sub(1));
        page.page + index as i64 / page.per_page.max(1)
    }

    /// The adjacent batch and the nearest scroll position that allows safe eviction.
    fn needed_batch(
        &self,
        retry: Option<Direction>,
        window: &Window,
        cx: &Context<'_, Self>,
    ) -> Option<(i64, Pixels)> {
        let page = self.page.as_ref()?;
        if !self.workspace_active
            || self.busy
            || self.dialog_is_open()
            || self.results_loading(cx)
            || self.marquee.tracking()
            || self.extending.is_some()
            || self.extension_failure.is_some()
            || self.layout.tiles.len() != page.items.len()
            || page.items.is_empty()
        {
            return None;
        }
        let edges = Edges::for_page(page, &self.layout);
        let view = self.gallery_scroll.bounds().size.height;
        let start = -self.gallery_scroll.offset().y;
        let direction = match &self.pending_arrow {
            Some((origin, _)) if !origin.is_focused(window) => return None,
            Some((_, direction)) => Some(*direction),
            None => retry,
        };
        if let Some(direction) = direction {
            // A short column can end while part of the opposite batch is still visible.
            return Some(match direction {
                Direction::Up => (
                    edges.before?,
                    edges.prepend_limit.map_or(start, |y| start.min(y - view)),
                ),
                Direction::Down => (
                    edges.after?,
                    edges.append_limit.map_or(start, |y| start.max(y)),
                ),
                _ => return None,
            });
        }
        neighbour_batch(edges, self.layout.height, view, start, self.edge_lock)
            .map(|next| (next, start))
    }

    pub(super) fn retry_feed(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        match self.extension_failure.take() {
            Some(FeedFailure::Read(direction)) => {
                self.extend_gallery(direction, window, cx);
                if self.extending.is_none() && direction.is_some() {
                    // Keep an explicit retry available if the pane cannot load yet.
                    self.extension_failure = Some(FeedFailure::Read(direction));
                }
                cx.notify();
            }
            Some(FeedFailure::Changed | FeedFailure::Refresh) => {
                // Counts, identities, or boundaries moved: reconcile from the current batch.
                let displayed = self.viewport_page();
                self.filters.page = self.page.as_ref().map_or(displayed, |page| {
                    (displayed - 1).saturating_mul(page.per_page) / self.filters.per_page.max(1) + 1
                });
                self.refresh(window, cx);
            }
            None => {}
        }
    }

    pub(super) fn extend_gallery(
        &mut self,
        retry: Option<Direction>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some((next, top)) = self.needed_batch(retry, window, cx) else {
            return;
        };
        if w2g_studio_core::input::modal_open(window, cx) {
            return;
        }
        // The safe boundary can lie beyond the loaded wall. Reveal what fits now,
        // then finish the scroll atomically with the incoming layout.
        let reveal = top.clamp(px(0.), self.gallery_scroll.max_offset().y);
        if reveal != -self.gallery_scroll.offset().y {
            self.gallery_scroll.set_offset(point(px(0.), -reveal));
        }
        let query = self.query_id;
        let mut filters = self.filters.clone();
        filters.page = next;
        self.extending = Some(next);
        let generation = self.workspace_generation;
        let data = Arc::clone(&self.data);
        #[cfg(test)]
        let gate = self.page_gate.take();
        let read = cx.background_spawn(async move {
            #[cfg(test)]
            if let Some(gate) = gate
                && gate.recv().await.is_err()
            {
                return None;
            }
            data.photos_blocking(&filters.query()).ok()
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.query_id != query || this.extending != Some(next) {
                    return;
                }
                this.extending = None;
                if this.workspace_generation == generation
                    && !w2g_studio_core::input::modal_open(window, cx)
                    && let Some((needed, top)) = this.needed_batch(retry, window, cx)
                    && needed == next
                    && top.clamp(px(0.), this.gallery_scroll.max_offset().y)
                        == -this.gallery_scroll.offset().y
                {
                    if let Some(page) = result {
                        if page.page == next && this.join_batch(page, top) {
                            this.previews.next_row.clear();
                            this.prefetched_query = None;
                            this.prepare_thumbnails(cx);
                        } else {
                            this.extension_failure = Some(FeedFailure::Changed);
                        }
                    } else {
                        let direction = this.pending_arrow.take().map(|(_, dir)| dir).or(retry);
                        this.extension_failure = Some(FeedFailure::Read(direction));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn join_batch(&mut self, batch: PhotosPage, top: Pixels) -> bool {
        let Some(page) = &mut self.page else {
            return false;
        };
        let before = batch.page < page.page;
        if page.per_page <= 0
            || batch.page
                != if before {
                    page.page - 1
                } else {
                    last_page(page) + 1
                }
            || !(1..=page.pages).contains(&batch.page)
            || batch.pages != page.pages
            || batch.total != page.total
            || batch.per_page != page.per_page
            || batch.items.is_empty()
            || self.layout.tiles.len() != page.items.len()
        {
            return false;
        }
        // A changing library can shift the query boundary. Never render the same key twice.
        let mut keys: HashSet<_> = page.items.iter().map(photo_key).collect();
        if batch.items.iter().any(|item| !keys.insert(photo_key(item))) {
            return false;
        }
        let len = page.items.len();
        let step = page.per_page as usize;
        let evict = if len.div_ceil(step) >= MAX_BATCHES {
            if before { (len - 1) % step + 1 } else { step }
        } else {
            0
        };
        let origin = self.layout.extend(&batch.items, before, evict);
        self.selection.update_statuses(&batch.items);
        if before {
            page.items.truncate(len - evict);
            page.items.splice(..0, batch.items);
            page.page = batch.page;
        } else {
            if evict > 0 {
                page.items.drain(..evict);
                page.page += 1;
            }
            page.items.extend(batch.items);
        }
        self.filters.page = page.page;
        let y = origin - top;
        if !before && evict > 0 {
            // A partial last batch may be too short to hold the safe offset.
            // Reserve only the missing tail until the next reflow or batch change.
            self.layout.height = self
                .layout
                .height
                .max(self.gallery_scroll.bounds().size.height - y);
        }
        self.gallery_scroll.set_offset(point(px(0.), y));
        let reverse = if before {
            last_page(page) + 1
        } else {
            page.page - 1
        };
        self.edge_lock = Some((reverse, -y));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stationary_short_feed_never_reverses_or_evicts_visible_tiles() {
        let both = Edges {
            before: Some(4),
            after: Some(9),
            prepend_limit: None,
            append_limit: None,
        };
        let choose = |edges, lock| neighbour_batch(edges, px(180.), px(250.), px(0.), lock);
        assert_eq!(choose(both, Some((4, px(0.)))), Some(9));
        assert_eq!(
            choose(
                Edges {
                    after: None,
                    ..both
                },
                Some((4, px(0.)))
            ),
            None
        );
        let full = Edges {
            prepend_limit: Some(px(160.)),
            append_limit: Some(px(22.)),
            ..both
        };
        assert_eq!(choose(full, None), None);
        assert_eq!(
            neighbour_batch(both, px(1000.), px(250.), px(21.), Some((4, px(100.)))),
            Some(4)
        );
    }
}
