//! Incremental, bounded reads for the scrolling Photos gallery.

use crate::{PhotosPane, photo_key};
use gpui::{AppContext as _, Context, Window, point, px};
use std::collections::HashSet;
use std::sync::Arc;
use w2g_db::queries::PhotosPage;

pub(super) fn last_page(page: &PhotosPage) -> i64 {
    page.page + (page.items.len() as i64 - 1).max(0) / page.per_page.max(1)
}

impl PhotosPane {
    pub(super) fn needed_batch(&self, cx: &Context<'_, Self>) -> Option<i64> {
        let page = self.page.as_ref()?;
        if !self.workspace_active
            || self.busy
            || self.dialog_is_open()
            || self.results_loading(cx)
            || self.extending.is_some()
            || self.extension_failed
            || page.items.is_empty()
        {
            return None;
        }
        let view = self.gallery_scroll.bounds().size.height;
        if view <= px(0.) {
            return None;
        }
        let start = -self.gallery_scroll.offset().y;
        let end = self.layout.height - start - view;
        // A non-overflowing first batch must not trap users on a short row of landscapes.
        if page.page > 1 && start < view * 0.35 && start <= end.max(px(0.)) {
            Some(page.page - 1)
        } else if last_page(page) < page.pages
            && (end <= px(1.) || start > px(0.) && end < view * 0.75)
        {
            Some(last_page(page) + 1)
        } else {
            None
        }
    }

    pub(super) fn extend_gallery(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(next) = self.needed_batch(cx) else {
            return;
        };
        if w2g_studio_core::input::modal_open(window, cx) {
            return;
        }
        let query = self.query_id;
        let mut filters = self.filters.clone();
        filters.page = next;
        self.extending = Some(next);
        let data = Arc::clone(&self.data);
        let read = cx.background_spawn(async move { data.photos_blocking(&filters.query()) });
        cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.query_id != query || this.extending != Some(next) {
                    return;
                }
                this.extending = None;
                if this.needed_batch(cx) == Some(next) {
                    if let Ok(page) = result
                        && page.page == next
                        && this.join_batch(page)
                    {
                        this.previews.next_row.clear();
                        this.prefetched_query = None;
                        this.prepare_thumbnails(cx);
                    } else {
                        // Keep the current photos usable; a manual refresh restarts the query.
                        this.extension_failed = true;
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn join_batch(&mut self, batch: PhotosPage) -> bool {
        let Some(page) = &mut self.page else {
            return false;
        };
        if batch.total != page.total
            || batch.per_page != page.per_page
            || batch.items.is_empty()
            || self.layout.tiles.len() != page.items.len()
        {
            return false;
        }
        // A changing library can shift the query boundary. Never render the same key twice.
        let keys: HashSet<_> = page.items.iter().map(photo_key).collect();
        if batch
            .items
            .iter()
            .any(|item| keys.contains(&photo_key(item)))
        {
            return false;
        }
        let before = batch.page < page.page;
        let len = page.items.len();
        let step = page.per_page as usize;
        let evict = if len.div_ceil(step) >= 4 {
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
        let y = self.gallery_scroll.offset().y + origin;
        self.gallery_scroll.set_offset(point(px(0.), y));
        true
    }
}
