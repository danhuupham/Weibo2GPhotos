//! Keep decoded Loupe previews in RAM; only the viewer owns their GPU lifetime.

use crate::{PhotoKey, PhotosPane, photo_key};
use gpui::{AppContext as _, Context, RenderImage};
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use w2g_core::net::sina_cdn::ThumbSize;
use w2g_studio_core::thumbnails::load_thumbnail;

// The decoder caps each single-frame preview at 1280² BGRA pixels (50 MiB for eight).
pub(super) const MAX_PREVIEWS: usize = 8;
type PreviewKey = (PhotoKey, String);

#[derive(Default)]
pub(super) struct Previews {
    cache: VecDeque<(PreviewKey, Arc<RenderImage>)>,
    fetching: HashSet<PreviewKey>,
    pub(super) nearby: VecDeque<PreviewKey>,
    pub(super) next_row: Vec<PreviewKey>,
    #[cfg(test)]
    pub(super) fetch_gate: Option<async_channel::Receiver<()>>,
}

impl Previews {
    fn cached(&mut self, key: &PreviewKey) -> Option<Arc<RenderImage>> {
        let index = self.cache.iter().position(|(cached, _)| cached == key)?;
        let entry = self.cache.remove(index)?;
        let image = Arc::clone(&entry.1);
        self.cache.push_front(entry);
        Some(image)
    }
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
                    Some((photo_key(item), item.ext.clone()))
                } else {
                    self.previews.next_row.get(i - items.len()).cloned()
                }
            })
            .collect();
        self.drive_previews(cx);
    }

    fn drive_previews(&mut self, cx: &mut Context<'_, Self>) {
        let Some(detail) = &self.loupe.detail else {
            return;
        };
        if !self.workspace_active || self.loupe.pending_offset.is_some() {
            return;
        }
        if self.loupe.preview.is_none() {
            let key = (photo_key(&detail.item), detail.item.ext.clone());
            if let Some(image) = self.previews.cached(&key) {
                self.loupe.preview = Some(Ok(image));
                cx.notify();
            } else {
                // Only fade in a preview that was not ready when the photo opened.
                self.loupe.fade_preview = true;
                // One spare slot lets a user request overtake a speculative download.
                if self.previews.fetching.len() < 2 {
                    self.fetch_preview(key, Some(self.loupe.version), cx);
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
            if !self.previews.cache.iter().any(|(cached, _)| cached == &key) {
                self.fetch_preview(key, None, cx);
                break;
            }
        }
    }

    fn fetch_preview(&mut self, key: PreviewKey, version: Option<u64>, cx: &mut Context<'_, Self>) {
        if !self.previews.fetching.insert(key.clone()) {
            return;
        }
        let data = Arc::clone(&self.data);
        #[cfg(test)]
        let gate = self.previews.fetch_gate.take();
        let task = cx.background_spawn(async move {
            #[cfg(test)]
            if let Some(gate) = gate {
                let _ = gate.recv().await;
            }
            let ((_, pid), ext) = &key;
            let result = load_thumbnail(&data, pid, Some(ext), ThumbSize::Preview);
            (key, result)
        });
        cx.spawn(async move |this, cx| {
            let (key, result) = task.await;
            let _ = this.update(cx, |this, cx| {
                this.previews.fetching.remove(&key);
                match result {
                    Ok(image) => {
                        this.previews.cache.push_front((key, image));
                        this.previews.cache.truncate(MAX_PREVIEWS);
                    }
                    Err(error) if version == Some(this.loupe.version) => {
                        this.loupe.preview = Some(Err(error));
                        cx.notify();
                    }
                    Err(_) => {}
                }
                this.drive_previews(cx);
            });
        })
        .detach();
    }
}
