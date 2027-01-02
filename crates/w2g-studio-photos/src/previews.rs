//! Keep decoded Loupe previews in RAM; only the viewer owns their GPU lifetime.

use crate::{PhotoKey, PhotosPane, photo_key};
use gpui::{AppContext as _, Context, RenderImage};
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use w2g_studio_core::thumbnails::{LOUPE_MAX_PIXELS, LoupeSize, load_loupe_preview};

// One long still can take as much RAM as several ordinary previews.
pub(super) const MAX_PREVIEWS: usize = 8;
const MAX_PREVIEW_BYTES: usize = LOUPE_MAX_PIXELS as usize * 4;
type PreviewKey = (PhotoKey, String, LoupeSize);

pub(super) fn preview_key(photo: &w2g_db::queries::PhotoItem) -> PreviewKey {
    (
        photo_key(photo),
        photo.ext.clone(),
        LoupeSize::from_record(&photo.pid, photo.width, photo.height),
    )
}

#[derive(Default)]
pub(super) struct Previews {
    cache: VecDeque<(PreviewKey, Arc<RenderImage>)>,
    fetching: HashSet<PreviewKey>,
    // Negative entries must not evict decoded previews or block a selected read.
    pub(super) deferred: VecDeque<PreviewKey>,
    pub(super) pending_failures: Vec<(PreviewKey, String)>,
    gif_job: Option<Arc<AtomicBool>>,
    pub(super) nearby: VecDeque<PreviewKey>,
    pub(super) next_row: Vec<PreviewKey>,
    #[cfg(test)]
    pub(super) fetch_gate: Option<async_channel::Receiver<()>>,
}

impl Drop for Previews {
    fn drop(&mut self) {
        self.cancel_selected_gif();
    }
}

impl Previews {
    pub(super) fn cancel_selected_gif(&self) {
        if let Some(cancelled) = &self.gif_job {
            cancelled.store(true, Ordering::Relaxed);
        }
    }

    fn insert(&mut self, key: PreviewKey, image: Arc<RenderImage>) {
        self.cache.push_front((key, image));
        let mut bytes = 0;
        let keep = self
            .cache
            .iter()
            .take(MAX_PREVIEWS)
            .take_while(|(_, image)| {
                bytes += image.as_bytes(0).map_or(0, <[u8]>::len);
                bytes <= MAX_PREVIEW_BYTES
            })
            .count();
        self.cache.truncate(keep);
    }

    fn cached(&mut self, key: &PreviewKey) -> Option<Arc<RenderImage>> {
        let index = self.cache.iter().position(|(cached, _)| cached == key)?;
        let entry = self.cache.remove(index)?;
        let image = Arc::clone(&entry.1);
        self.cache.push_front(entry);
        Some(image)
    }

    #[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
    pub(super) fn cached_len(&self) -> usize {
        self.cache.len()
    }
}

#[cfg(test)]
#[test]
fn large_previews_evict_the_least_recently_used_image_before_the_count_limit() {
    let mut previews = Previews::default();
    let key = |pid: u32| {
        (
            (String::from("100"), pid.to_string()),
            String::from(".jpg"),
            LoupeSize::Standard,
        )
    };
    let image = Arc::new(RenderImage::new([image::Frame::new(
        image::RgbaImage::new(2048, 2048),
    )]));
    for pid in 0..4 {
        previews.insert(key(pid), Arc::clone(&image));
    }
    assert!(previews.cached(&key(0)).is_some());
    previews.insert(key(4), image);
    assert_eq!(previews.cache.len(), 4);
    assert!(previews.cached(&key(1)).is_none());
    assert!(previews.cached(&key(0)).is_some());
    assert!(previews.cached(&key(4)).is_some());
}

impl PhotosPane {
    pub(super) fn queue_nearby_previews(&mut self, cx: &mut Context<'_, Self>) {
        let Some(detail) = &self.loupe.detail else {
            return;
        };
        let items = self.page_items();
        let current = &detail.item;
        let direction = if self.loupe.step_direction < 0 { -1 } else { 1 };
        let index = items
            .iter()
            .position(|item| item.uid == current.uid && item.pid == current.pid);
        // Reuse the grid's next row at page boundaries, without a second database read.
        self.previews.nearby = [direction, -direction, direction * 2]
            .into_iter()
            .filter_map(|delta| {
                let i = index?.checked_add_signed(delta)?;
                if let Some(item) = items.get(i) {
                    Some(preview_key(item))
                } else {
                    self.previews.next_row.get(i - items.len()).cloned()
                }
            })
            .collect();
        self.drive_previews(cx);
    }

    fn drive_previews(&mut self, cx: &mut Context<'_, Self>) {
        if !self.workspace_active || self.loupe.pending_offset.is_some() {
            return;
        }
        self.load_selected_gif(cx);
        let Some(detail) = &self.loupe.detail else {
            return;
        };
        if self.loupe.preview.is_none() {
            let key = preview_key(&detail.item);
            if let Some((_, error)) = self
                .previews
                .pending_failures
                .drain(..)
                .find(|(failed, _)| failed == &key)
            {
                self.loupe.preview = Some(Err(error));
                cx.notify();
                return;
            }
            if let Some(image) = self.previews.cached(&key) {
                self.loupe.preview = Some(Ok(image));
                cx.notify();
            } else {
                // Only fade in a preview that was not ready when the photo opened.
                self.loupe.fade_preview = true;
                // One spare slot lets a user request overtake a speculative download.
                if self.previews.fetching.len() < 2 {
                    self.fetch_preview(key, cx);
                }
                return;
            }
        }
        if self.loading
            || !self.previews.fetching.is_empty()
            || !matches!(self.loupe.preview, Some(Ok(_)))
        {
            return;
        }
        while let Some(key) = self.previews.nearby.pop_front() {
            if !self.previews.deferred.contains(&key)
                && !self.previews.cache.iter().any(|(cached, _)| cached == &key)
            {
                self.fetch_preview(key, cx);
                break;
            }
        }
    }

    fn load_selected_gif(&mut self, cx: &mut Context<'_, Self>) {
        use w2g_core::net::sina_cdn::SelectedGifSource;
        if self.previews.gif_job.is_some() || self.loupe.gif_requested || cx.reduce_motion() {
            return;
        }
        let Some(detail) = &self.loupe.detail else {
            return;
        };
        let item = &detail.item;
        let Some(source) = SelectedGifSource::from_record(&item.pid, &item.ext, &item.status)
        else {
            return;
        };
        self.loupe.gif_requested = true;
        let version = self.loupe.version;
        let cdn = Arc::clone(&self.data.cdn);
        let cancelled = Arc::new(AtomicBool::new(false));
        self.previews.gif_job = Some(Arc::clone(&cancelled));
        // Never run two original GIF fetches/decoders. A superseded blocking HTTP request
        // finishes under the CDN timeout, but never publishes or decodes stale frames.
        let task = cx.background_spawn(async move {
            if cancelled.load(Ordering::Relaxed) {
                return None;
            }
            w2g_studio_core::gif_preview::load_selected_gif(cdn.as_ref(), &source, &cancelled)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.previews.gif_job = None;
                if this.loupe.version == version {
                    if cx.reduce_motion() {
                        this.loupe.gif_requested = false;
                    } else {
                        this.loupe.gif_failed =
                            result.as_ref().is_none_or(|image| image.frame_count() <= 1);
                        this.loupe.gif_preview = result;
                        cx.notify();
                    }
                } else {
                    this.drive_previews(cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn fetch_preview(&mut self, key: PreviewKey, cx: &mut Context<'_, Self>) {
        if !self.previews.fetching.insert(key.clone()) {
            return;
        }
        let selected = self.loupe.target.as_ref() == Some(&key.0);
        let query = self.query_id;
        if selected {
            self.previews.deferred.retain(|deferred| deferred != &key);
        }
        let data = Arc::clone(&self.data);
        #[cfg(test)]
        let gate = self.previews.fetch_gate.take();
        let task = cx.background_spawn(async move {
            #[cfg(test)]
            if let Some(gate) = gate {
                let _ = gate.recv().await;
            }
            let ((_, pid), ext, size) = &key;
            let result = load_loupe_preview(&data, pid, ext, *size, selected);
            (key, result)
        });
        cx.spawn(async move |this, cx| {
            let (key, result) = task.await;
            let _ = this.update(cx, |this, cx| {
                this.previews.fetching.remove(&key);
                match result {
                    Ok(None) => {
                        // Rebuilding the nearby queue must not retry the same oversized
                        // response. A superseded read must not mark the new query.
                        if this.query_id == query {
                            this.previews.deferred.push_front(key);
                            this.previews.deferred.truncate(MAX_PREVIEWS);
                        }
                    }
                    Ok(Some(image)) => {
                        this.previews.insert(key, image);
                    }
                    Err(error) if this.loupe.target.as_ref() == Some(&key.0) => {
                        // A speculative request may have become the selected photo.
                        // Preserve its exact rendition failure even if local details
                        // have not finished loading yet; do not retry a denial/throttle.
                        // At most two fetches can be in flight. Keep both
                        // exact extensions until the selected record resolves.
                        this.previews
                            .pending_failures
                            .retain(|(failed, _)| failed != &key);
                        this.previews.pending_failures.push((key, error));
                        if this.previews.pending_failures.len() > 2 {
                            this.previews.pending_failures.remove(0);
                        }
                    }
                    Err(_) => {}
                }
                this.drive_previews(cx);
            });
        })
        .detach();
    }
}
