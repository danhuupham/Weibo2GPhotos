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

pub(super) const MAX_TILE_ASPECT: f32 = 2.;

fn aspect(width: Option<i64>, height: Option<i64>) -> f32 {
    match (width, height) {
        // Extremely thin strips still need room for a reachable selection control.
        (Some(w), Some(h)) if w > 0 && h > 0 => {
            (w as f32 / h as f32).clamp(1. / MAX_TILE_ASPECT, MAX_TILE_ASPECT)
        }
        _ => 1.,
    }
}

impl Masonry {
    pub(super) fn geometry_changed(&self, columns: usize, width: Pixels, gap: Pixels) -> bool {
        (self.columns, self.width, self.gap) != (columns, width, gap)
    }

    pub fn fit(
        &mut self,
        items: &[PhotoItem],
        columns: usize,
        width: Pixels,
        gap: Pixels,
        at_origin: bool,
    ) {
        if !self.geometry_changed(columns, width, gap) && self.tiles.len() == items.len()
            // Reverse packing preserves the visible tiles but can leave leading
            // space in some columns. Only at the physical start of the first
            // batch, restore the same first row as a freshly opened gallery.
            && (!at_origin || self.tiles.iter().take(columns).enumerate().all(|(i, tile)| {
                tile.origin == point((width + gap) * i as f32, px(0.))
            }))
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
        self.extend_ratios(
            incoming.iter().map(|item| aspect(item.width, item.height)),
            before,
            evict,
        )
    }

    fn extend_ratios(
        &mut self,
        incoming: impl DoubleEndedIterator<Item = f32>,
        before: bool,
        evict: usize,
    ) -> Pixels {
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
        let mut add = |ratio: f32| {
            let col = if before {
                (0..self.columns).max_by(|&a, &b| ends[a].cmp(&ends[b]))
            } else {
                (0..self.columns).min_by(|&a, &b| ends[a].cmp(&ends[b]))
            }
            .expect("a gallery always has columns");
            let height = (self.width / ratio).round();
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
            let mut previous = incoming.rev().map(add).collect::<Vec<_>>();
            previous.reverse();
            self.tiles.splice(..0, previous);
        } else {
            self.tiles.drain(..evict);
            self.tiles.extend(incoming.map(&mut add));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_and_extreme_dimensions_have_bounded_fallbacks() {
        for (w, h, expected) in [
            (None, Some(1), 1.),
            (Some(0), None, 1.),
            (Some(1), Some(-1), 1.),
            (Some(100), Some(1), 2.),
            (Some(1), Some(100), 0.5),
            (Some(3), Some(4), 0.75),
        ] {
            assert_eq!(aspect(w, h), expected);
        }
    }

    #[test]
    fn bidirectional_eviction_keeps_retained_tiles_fixed_on_screen() {
        let mut layout = Masonry {
            columns: 3,
            width: px(180.),
            gap: px(4.),
            ..Masonry::default()
        };
        let batch = [2., 0.5, 0.75, 1.5, 1., 2.];
        let initial = layout.extend_ratios(batch.repeat(4).into_iter(), false, 0);
        assert_eq!(initial, px(0.));
        for before in [false, false, true, true] {
            let old = layout.tiles.clone();
            let origin = layout.extend_ratios(batch.into_iter(), before, batch.len());
            let retained = if before { &old[..18] } else { &old[6..] };
            let now = if before {
                &layout.tiles[6..]
            } else {
                &layout.tiles[..18]
            };
            for (previous, current) in retained.iter().zip(now) {
                // GPUI adds the negative scroll offset; shifting it by origin preserves the pixels.
                assert_eq!(current.top() + origin, previous.top());
                assert_eq!(current.left(), previous.left());
                assert_eq!(current.size, previous.size);
            }
            assert_eq!(layout.tiles.len(), 24);
            assert_eq!(layout.tiles.iter().map(Bounds::top).min(), Some(px(0.)));
            assert_eq!(
                layout.tiles.iter().map(Bounds::bottom).max(),
                Some(layout.height)
            );
            for (i, tile) in layout.tiles.iter().enumerate() {
                assert_eq!(tile.size.width, px(180.));
                assert!((px(90.)..=px(360.)).contains(&tile.size.height));
                assert!(layout.tiles[..i].iter().all(|other| {
                    tile.left() != other.left()
                        || tile.bottom() + px(4.) <= other.top()
                        || other.bottom() + px(4.) <= tile.top()
                }));
            }
        }
    }
}
