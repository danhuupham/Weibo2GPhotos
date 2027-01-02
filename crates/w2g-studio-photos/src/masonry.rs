//! A sliding window of fixed-width columns with bounded, learned tile aspects.

use crate::{PhotoKey, PhotosPane, photo_key};
use gpui::{Bounds, Pixels, point, px, size};
use std::collections::{HashMap, HashSet};
use w2g_db::queries::PhotoItem;
use w2g_studio_core::thumbnails::MIN_TILE_ASPECT;

#[derive(Default)]
pub(super) struct Masonry {
    pub tiles: Vec<Bounds<Pixels>>,
    pub height: Pixels,
    columns: usize,
    width: Pixels,
    gap: Pixels,
}

const MAX_TILE_ASPECT: f32 = 2.;

pub(super) fn known_aspect(width: Option<i64>, height: Option<i64>) -> Option<f32> {
    match (width, height) {
        // Extremely thin strips still need room for a reachable selection control.
        (Some(w), Some(h)) if w > 0 && h > 0 => {
            Some((w as f32 / h as f32).clamp(MIN_TILE_ASPECT, MAX_TILE_ASPECT))
        }
        _ => None,
    }
}

pub(super) fn decoded_aspect(image: &gpui::RenderImage) -> Option<f32> {
    let size = image.size(0);
    known_aspect(
        Some(i64::from(size.width.0)),
        Some(i64::from(size.height.0)),
    )
}

fn aspect(item: &PhotoItem, learned: &HashMap<PhotoKey, f32>) -> f32 {
    known_aspect(item.width, item.height)
        .or_else(|| learned.get(&photo_key(item)).copied())
        .unwrap_or(1.)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Masonry {
    pub(super) fn neighbour(&self, index: usize, direction: Direction) -> Option<usize> {
        let current = self.tiles.get(index)?.center();
        self.tiles
            .iter()
            .enumerate()
            .filter_map(|(i, tile)| {
                let center = tile.center();
                let dx = center.x - current.x;
                let dy = center.y - current.y;
                // Vertical moves stay in-column. At either side, prefer a tile
                // intersecting the horizontal ray through the current center.
                match direction {
                    Direction::Up if dx == px(0.) && dy < px(0.) => {}
                    Direction::Down if dx == px(0.) && dy > px(0.) => {}
                    Direction::Left if dx < px(0.) => {}
                    Direction::Right if dx > px(0.) => {}
                    _ => return None,
                }
                let gap = (tile.top() - current.y)
                    .max(current.y - tile.bottom())
                    .max(px(0.));
                Some((dx.abs(), gap, dy.abs(), i))
            })
            .min()
            .map(|(_, _, _, i)| i)
    }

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
        learned: &HashMap<PhotoKey, f32>,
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
        self.extend(items, learned, false, 0);
    }

    /// Grow from the shortest end (or highest available start when scrolling back).
    /// Translate the retained tiles and scroll offset together when the origin moves.
    pub fn extend(
        &mut self,
        incoming: &[PhotoItem],
        learned: &HashMap<PhotoKey, f32>,
        before: bool,
        evict: usize,
    ) -> Pixels {
        self.extend_ratios(
            incoming.iter().map(|item| aspect(item, learned)),
            before,
            evict,
        )
    }

    pub(super) fn resize_aspects(
        &mut self,
        items: &[PhotoItem],
        learned: &HashMap<PhotoKey, f32>,
    ) -> bool {
        self.resize_ratios(items.iter().map(|item| aspect(item, learned)))
    }

    // Resize settled placeholders in place. The row order within each column
    // is top-to-bottom even after prepend/evict. Keep the existing column and
    // shift only what follows in that column; never repack underneath a user.
    fn resize_ratios(&mut self, ratios: impl Iterator<Item = f32>) -> bool {
        let step = self.width + self.gap;
        let mut shifts = vec![px(0.); self.columns];
        let mut height = px(0.);
        let mut changed = false;
        for (tile, ratio) in self.tiles.iter_mut().zip(ratios) {
            let column = (tile.left() / step).round() as usize;
            let tile_height = (self.width / ratio).round();
            let delta = tile_height - tile.size.height;
            changed |= delta != px(0.);
            tile.origin.y += shifts[column];
            shifts[column] += delta;
            tile.size.height = tile_height;
            height = height.max(tile.bottom());
        }
        if changed {
            self.height = height;
        }
        changed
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
            (Some(1), Some(100), 0.3),
            (Some(1024), Some(14080), 0.3),
            (Some(2), Some(5), 0.4),
            (Some(3), Some(4), 0.75),
        ] {
            assert_eq!(known_aspect(w, h).unwrap_or(1.), expected);
        }
    }

    #[test]
    fn resizing_unknown_aspects_keeps_columns_and_moves_only_following_tiles() {
        let mut layout = Masonry {
            columns: 2,
            width: px(120.),
            gap: px(4.),
            ..Masonry::default()
        };
        layout.extend_ratios([1.; 4].into_iter(), false, 0);
        let original = layout.tiles.clone();
        assert!(layout.resize_ratios([0.5, 2., 1., 1.].into_iter()));
        assert_eq!(layout.tiles[0].size.height, px(240.));
        assert_eq!(layout.tiles[1].size.height, px(60.));
        assert_eq!(layout.tiles[2].top(), original[2].top() + px(120.));
        assert_eq!(layout.tiles[3].top(), original[3].top() - px(60.));
        for (before, after) in original.iter().zip(&layout.tiles) {
            assert_eq!(before.left(), after.left());
        }
        let settled = layout.tiles.clone();
        assert!(!layout.resize_ratios([0.5, 2., 1., 1.].into_iter()));
        assert_eq!(
            layout.tiles, settled,
            "repeated decodes do not shift the wall"
        );
    }

    #[test]
    fn arrows_follow_staggered_columns_without_wrapping() {
        use Direction::{Down, Left, Right, Up};
        let mut layout = Masonry {
            columns: 3,
            width: px(120.),
            gap: px(4.),
            ..Masonry::default()
        };
        // The middle column has three short tiles beside the two tall ones.
        layout.extend_ratios([0.3, 1., 0.3, 1., 1.].into_iter(), false, 0);
        assert_eq!(layout.neighbour(0, Right), Some(3));
        assert_eq!(layout.neighbour(2, Left), Some(3));
        assert_eq!(layout.neighbour(3, Left), Some(0));
        assert_eq!(layout.neighbour(3, Right), Some(2));
        assert_eq!(layout.neighbour(3, Up), Some(1));
        assert_eq!(layout.neighbour(3, Down), Some(4));
        for (index, direction) in [(0, Left), (2, Right), (1, Up), (4, Down)] {
            assert_eq!(layout.neighbour(index, direction), None);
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
        let batch = [2., 0.3, 0.75, 1.5, 1., 2.];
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
                assert!((px(90.)..=px(600.)).contains(&tile.size.height));
                assert!(layout.tiles[..i].iter().all(|other| {
                    tile.left() != other.left()
                        || tile.bottom() + px(4.) <= other.top()
                        || other.bottom() + px(4.) <= tile.top()
                }));
            }
        }
    }
}
