//! A sliding window of fixed-width columns. Thumbnail completion never changes geometry.

use crate::{PhotoKey, PhotosPane, photo_key};
use gpui::{Bounds, Pixels, point, px, size};
use std::collections::HashSet;
use w2g_db::queries::PhotoItem;

#[derive(Default)]
pub(super) struct Masonry {
    pub tiles: Vec<Bounds<Pixels>>,
    pub height: Pixels,
    columns: usize,
    width: Pixels,
    gap: Pixels,
}

fn aspect(photo: &PhotoItem) -> f32 {
    match (photo.width, photo.height) {
        // Extremely thin strips still need room for a reachable selection control.
        (Some(w), Some(h)) if w > 0 && h > 0 => (w as f32 / h as f32).clamp(0.5, 2.),
        _ => 1.,
    }
}

impl Masonry {
    pub fn fit(&mut self, items: &[PhotoItem], columns: usize, width: Pixels, gap: Pixels) {
        if (self.columns, self.width, self.gap, self.tiles.len())
            == (columns, width, gap, items.len())
        {
            return;
        }
        self.columns = columns;
        self.width = width;
        self.gap = gap;
        self.tiles.clear();
        self.extend(items, false, 0);
    }

    /// Grow from the shortest end (or highest available start when scrolling back).
    /// Translate the retained tiles and scroll offset together when the origin moves.
    pub fn extend(&mut self, incoming: &[PhotoItem], before: bool, evict: usize) -> Pixels {
        let step = self.width + self.gap;
        let mut ends = vec![None::<Pixels>; self.columns];
        for tile in &self.tiles {
            let column = (tile.left() / step).round() as usize;
            ends[column] = Some(if before {
                tile.top().min(ends[column].unwrap_or(tile.top()))
            } else {
                tile.bottom() + self.gap
            });
        }
        let mut ends = ends
            .into_iter()
            .map(Option::unwrap_or_default)
            .collect::<Vec<_>>();
        let mut add = |photo: &PhotoItem| {
            let col = if before {
                (0..self.columns).max_by(|&a, &b| ends[a].cmp(&ends[b]))
            } else {
                (0..self.columns).min_by(|&a, &b| ends[a].cmp(&ends[b]))
            }
            .expect("a gallery always has columns");
            let height = (self.width / aspect(photo)).round();
            let y = if before {
                ends[col] - height - self.gap
            } else {
                ends[col]
            };
            ends[col] = if before { y } else { y + height + self.gap };
            Bounds::new(point(step * col as f32, y), size(self.width, height))
        };
        if before {
            self.tiles.truncate(self.tiles.len() - evict);
            let mut previous = incoming.iter().rev().map(add).collect::<Vec<_>>();
            previous.reverse();
            self.tiles.splice(..0, previous);
        } else {
            self.tiles.drain(..evict);
            self.tiles.extend(incoming.iter().map(&mut add));
        }
        let origin = self.tiles.iter().map(Bounds::top).min().unwrap_or_default();
        self.height = px(0.);
        for tile in &mut self.tiles {
            tile.origin.y -= origin;
            self.height = self.height.max(tile.bottom());
        }
        origin
    }
}

impl PhotosPane {
    pub(super) fn visible_photos(&self) -> HashSet<PhotoKey> {
        let start = -self.gallery_scroll.offset().y;
        let end = start + self.gallery_scroll.bounds().size.height;
        self.page_items()
            .iter()
            .zip(&self.layout.tiles)
            .filter(|(_, tile)| (start..end).contains(&tile.center().y))
            .map(|(photo, _)| photo_key(photo))
            .collect()
    }
}
