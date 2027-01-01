use crate::{PhotosPane, photo_key};
use gpui::{AppContext as _, Context};
use std::collections::HashSet;
use std::sync::Arc;
use w2g_studio_core::locale::tr;
use w2g_studio_core::thumbnails::load_gallery_thumbnail;

pub(super) const THUMB_WORKERS: usize = 4;
// Four batches of at most 5 columns × 6 rows plus one prefetched row fit without churn.
pub(super) const MAX_THUMB_CACHE: usize = 128;

impl PhotosPane {
    fn prune_thumbnails(&mut self, keep: &HashSet<crate::PhotoKey>, cx: &mut Context<'_, Self>) {
        for (_, result) in self.thumbnails.extract_if(|key, _| !keep.contains(key)) {
            if let Ok(image) = result {
                cx.drop_image(image, None);
            }
        }
    }

    pub(super) fn prepare_thumbnails(&mut self, cx: &mut Context<'_, Self>) {
        let window: HashSet<_> = self.page_items().iter().map(photo_key).collect();
        let missing = window
            .iter()
            .filter(|key| !self.thumbnails.contains_key(*key))
            .count();
        if self.thumbnails.len() + missing >= MAX_THUMB_CACHE {
            self.prune_thumbnails(&window, cx);
        }
        self.queue = self
            .page_items()
            .iter()
            .map(|photo| (photo_key(photo), photo.ext.clone()))
            .filter(|(key, _)| !self.fetching.contains(key) && !self.thumbnails.contains_key(key))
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
            let task = cx.background_spawn(async move {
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
                    let wanted = this
                        .page_items()
                        .iter()
                        .any(|p| p.uid == key.0 && p.pid == key.1)
                        || this.previews.next_row.iter().any(|(next, _)| next == &key);
                    if wanted {
                        if this.thumbnails.len() >= MAX_THUMB_CACHE {
                            let keep = this
                                .page_items()
                                .iter()
                                .map(photo_key)
                                .chain(this.previews.next_row.iter().map(|(key, _)| key.clone()))
                                .collect();
                            this.prune_thumbnails(&keep, cx);
                        }
                        this.thumbnails.insert(key, result);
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
                    .into_iter()
                    .take(query.1)
                    .map(|photo| (photo_key(&photo), photo.ext))
                    .collect();
                this.queue.extend(
                    this.previews
                        .next_row
                        .iter()
                        .filter(|(key, _)| {
                            !this.thumbnails.contains_key(key) && !this.fetching.contains(key)
                        })
                        .cloned(),
                );
                this.load_next_thumbnails(cx);
                this.queue_nearby_previews(cx);
            });
        })
        .detach();
    }
}
