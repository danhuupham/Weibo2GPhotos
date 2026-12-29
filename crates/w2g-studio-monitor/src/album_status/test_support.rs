//! Cross-workspace GPUI UI test hooks for `w2g-studio` integration tests.

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use gpui::{App, Bounds, Context, Pixels, Window};
use gpui_component::table::TableDelegate as _;

use super::{
    AlbumStatusPane, Detail,
    data::{AlbumStatus, Discovery, SavedDestination, Snapshot, StatusReader},
};

pub const FIXTURE_HAN: &str = "大叻山間午後人像攝影紀錄";

#[must_use]
pub fn fixture_name(ix: usize) -> String {
    format!("Ảnh chân dung Đà Lạt và những buổi chiều nhiều mây số {ix:03}")
}

#[derive(Default)]
struct CompactFixture {
    detail_attempts: AtomicUsize,
}

impl StatusReader for CompactFixture {
    fn status(&self) -> Result<Snapshot, String> {
        let rows = (0..560)
            .map(|ix| {
                let discovery = match ix % 5 {
                    0 => Discovery::NotStarted,
                    1 => Discovery::Partial,
                    2 => Discovery::Backfill,
                    3 => Discovery::CatchingUp,
                    _ => Discovery::Complete,
                };
                AlbumStatus {
                    name: fixture_name(ix),
                    han: Some(FIXTURE_HAN.to_owned()),
                    accounts: vec![format!("100000000{ix}")],
                    uploaded: (ix as i64) * 137,
                    pending: (ix as i64) % 29,
                    posts: (ix as i64) * 23,
                    discovery,
                    cursor: if ix == 2 {
                        "1000000002:fixture-cursor".to_owned()
                    } else {
                        String::new()
                    },
                    last_full_sync: (!ix.is_multiple_of(2))
                        .then(|| "2026-12-02 16:45:00".to_owned()),
                    covers: (ix % 3, 3),
                    overrides: ix.is_multiple_of(3),
                }
            })
            .collect::<Vec<_>>();
        Ok(Snapshot {
            rows: rows.into(),
            config_warning: None,
        })
    }

    fn destination(&self, album: &str) -> Result<SavedDestination, String> {
        if album == fixture_name(2) && self.detail_attempts.fetch_add(1, Ordering::Relaxed) == 0 {
            Err("temporary local fixture error".to_owned())
        } else {
            Ok(SavedDestination::Saved { shard_count: 1 })
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum DetailKind {
    Closed,
    Loading,
    Saved { shard_count: usize },
    YearsOnly { shard_count: usize },
    Conflicting,
    Unbound,
    Error,
}

#[derive(Debug)]
pub struct TableSnapshot {
    pub row_count: usize,
    pub selected_index: usize,
    pub selected_name: Option<String>,
    pub table_selected_row: Option<usize>,
    pub column_count: usize,
    pub first_cell_label: Option<String>,
    pub visible_rows: Range<usize>,
    pub horizontal_max_x: Pixels,
    pub horizontal_bounds: Bounds<Pixels>,
    pub col_widths_sum: f32,
    pub detail: DetailKind,
}

impl AlbumStatusPane {
    /// Construct a fixture-backed `AlbumStatusPane` with 560 synthetic rows.
    pub fn with_compact_fixture(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        Self::bind_keys(cx);
        Self::with_reader(Arc::new(CompactFixture::default()), window, cx)
    }

    /// Snapshot table geometry, selection, and detail panel state for UI assertions.
    #[must_use]
    pub fn test_snapshot(&self, app: &App) -> TableSnapshot {
        let table = self.table.read(app);
        let detail = match &self.detail {
            Detail::Closed => DetailKind::Closed,
            Detail::Loading => DetailKind::Loading,
            Detail::Ready(SavedDestination::Saved { shard_count }) => DetailKind::Saved {
                shard_count: *shard_count,
            },
            Detail::Ready(SavedDestination::YearsOnly { shard_count }) => DetailKind::YearsOnly {
                shard_count: *shard_count,
            },
            Detail::Ready(SavedDestination::Conflicting) => DetailKind::Conflicting,
            Detail::Ready(SavedDestination::Unbound) => DetailKind::Unbound,
            Detail::Error(_) => DetailKind::Error,
        };
        let col_widths_sum: f32 = (0..9)
            .filter_map(|i| table.col_width(i))
            .map(f32::from)
            .sum();
        TableSnapshot {
            row_count: self.value.rows.len(),
            selected_index: self.selected,
            selected_name: self.value.rows.get(self.selected).map(|r| r.name.clone()),
            table_selected_row: table.selected_row(),
            column_count: table.delegate().columns_count(app),
            first_cell_label: table
                .delegate()
                .cell_label(0, 0, app)
                .map(|label| label.to_string()),
            visible_rows: table.visible_range().rows().clone(),
            horizontal_max_x: self.horizontal_scroll.max_offset().x,
            horizontal_bounds: self.horizontal_scroll.bounds(),
            col_widths_sum,
            detail,
        }
    }
}
