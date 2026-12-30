use crate::{PhotosPane, faces, photo_key};
use gpui::{AppContext as _, Context};
use std::collections::HashSet;
use std::sync::Arc;
use w2g_core::net::sina_cdn::ThumbSize;
use w2g_studio_core::locale::tr;
use w2g_studio_core::thumbnails::load_thumbnail;

pub(super) const THUMB_WORKERS: usize = 4;
pub(super) const MAX_THUMB_CACHE: usize = 256;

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
        self.face_attempted.retain(|key| window.contains(key));
        self.queue = self
            .page_items()
            .iter()
            .map(|photo| (photo_key(photo), photo.ext.clone()))
            .filter(|(key, _)| !self.fetching.contains(key) && !self.thumbnails.contains_key(key))
            .collect();
        self.load_next_thumbnails(cx);
        self.backfill_faces(cx);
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
            let stop = Arc::clone(&self.stop);
            let task = cx.background_spawn(async move {
                if stop.is_set() {
                    return Err(tr("Thumbnail request cancelled").to_owned());
                }
                load_thumbnail(&data, &remote, Some(&ext), ThumbSize::Grid)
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
                    this.backfill_faces(cx);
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

    pub(super) fn backfill_faces(&mut self, cx: &mut Context<'_, Self>) {
        if !self.workspace_active || self.face_busy || self.loading {
            return;
        }
        let work: Vec<_> = self
            .page_items()
            .iter()
            .filter_map(|photo| {
                if !photo.has_faces || photo.face_box_norm.is_some() {
                    return None;
                }
                let key = photo_key(photo);
                if self.face_attempted.contains(&key) {
                    return None;
                }
                let image = Arc::clone(self.thumbnails.get(&key)?.as_ref().ok()?);
                Some(faces::FacePreview {
                    key,
                    album: photo.album_name.clone(),
                    image,
                })
            })
            .take(8)
            .collect();
        if work.is_empty() {
            return;
        }
        self.face_attempted
            .extend(work.iter().map(|item| item.key.clone()));
        self.face_busy = true;
        let runtime = self.runtime.clone();
        let stop = Arc::clone(&self.stop);
        let task =
            cx.background_spawn(async move { faces::backfill_existing(&runtime, work, &stop) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.face_busy = false;
                if let Ok(saved) = result
                    && let Some(page) = &mut this.page
                {
                    for face in saved {
                        if let Some(photo) = page
                            .items
                            .iter_mut()
                            .find(|photo| photo.uid == face.uid && photo.pid == face.pid)
                        {
                            photo.face_box_norm = Some(face.bounds);
                        }
                    }
                }
                this.backfill_faces(cx);
                cx.notify();
            });
        })
        .detach();
    }
}
