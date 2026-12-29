//! The Album Status report as a virtual stock GPUI Kit data table.

use std::sync::Arc;
use w2g_studio_core::locale::{message, tr};

use gpui::{
    App, Context, Div, Edges, FontWeight, IntoElement, SharedString, Stateful, WeakEntity, Window,
    div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme, Size,
    table::{Column, TableDelegate, TableState},
    tooltip::Tooltip,
};

use w2g_studio_core::{
    input::number,
    motion::{self, MotionOffset, SlideFadeSample},
    preferences::{Language, Style},
    theme::{numeric_font_in, paint_scope},
};

use super::{
    AlbumStatusPane,
    data::{AlbumStatus, Discovery},
};

pub(crate) const ROW_H: f32 = 44.;
pub(super) const TABLE_SIZE: Size = Size::Size(px(ROW_H));

#[derive(Clone, Copy)]
enum StatusColumn {
    Album,
    Accounts,
    Uploaded,
    Pending,
    Posts,
    Discovery,
    LastSync,
    Covers,
    Overrides,
}

const COLUMNS: [StatusColumn; 9] = [
    StatusColumn::Album,
    StatusColumn::Accounts,
    StatusColumn::Uploaded,
    StatusColumn::Pending,
    StatusColumn::Posts,
    StatusColumn::Discovery,
    StatusColumn::LastSync,
    StatusColumn::Covers,
    StatusColumn::Overrides,
];

impl StatusColumn {
    fn spec(self) -> (&'static str, &'static str, f32) {
        match self {
            Self::Album => ("album", tr("Album"), 140.),
            Self::Accounts => ("accounts", tr("Accounts"), 78.),
            Self::Uploaded => ("uploaded", tr("Uploaded"), 86.),
            Self::Pending => ("pending", tr("Pending"), 78.),
            Self::Posts => ("posts", tr("Posts"), 60.),
            Self::Discovery => ("discovery", tr("Discovery"), 116.),
            Self::LastSync => ("last-sync", tr("Last full sync"), 114.),
            Self::Covers => ("covers", tr("Covers"), 62.),
            Self::Overrides => ("overrides", tr("Custom settings overrides"), 72.),
        }
    }

    fn numeric(self) -> bool {
        matches!(
            self,
            Self::Accounts | Self::Uploaded | Self::Pending | Self::Posts | Self::Covers
        )
    }

    fn kit(self, scale: f32) -> Column {
        let (key, title, width) = self.spec();
        let mut padding = Edges::all(px(4.));
        if self.numeric() {
            // Match the inset Kit reserves for header sort icons, even when sorting is off.
            padding.right = TABLE_SIZE.table_cell_padding().right;
        } else if scale > 1.2 && matches!(self, Self::Album | Self::Discovery | Self::Overrides) {
            padding.left = px(16.);
        }
        let column = Column::new(key, title)
            .width(px((width * scale).floor()))
            .paddings(padding);
        if self.numeric() {
            column.text_right()
        } else {
            column
        }
    }

    fn labels(self, row: &AlbumStatus) -> (String, String) {
        match self {
            Self::Album => (
                row.name.clone(),
                row.han
                    .as_ref()
                    .map_or_else(|| row.name.clone(), |han| format!("{} · {han}", row.name)),
            ),
            Self::Accounts => (
                row.accounts.len().to_string(),
                if row.accounts.is_empty() {
                    tr("No accounts configured").to_owned()
                } else {
                    message("Account IDs: {}", &[&(row.accounts.join(", "))])
                },
            ),
            Self::Uploaded => count_labels(row.uploaded),
            Self::Pending => count_labels(row.pending),
            Self::Posts => count_labels(row.posts),
            Self::Discovery => (
                if row.discovery == Discovery::Backfill {
                    tr("Older posts").to_owned()
                } else {
                    row.discovery.label().to_owned()
                },
                if row.cursor.is_empty() {
                    row.discovery.label().to_owned()
                } else {
                    message("{} · Cursor: {}", &[&row.discovery.label(), &row.cursor])
                },
            ),
            Self::LastSync => row.last_full_sync.as_deref().map_or_else(
                || ("—".to_owned(), tr("No full sync recorded").to_owned()),
                sync_date_labels,
            ),
            Self::Covers => {
                let (picked, targets) = row.covers;
                (
                    format!("{picked}/{targets}"),
                    message("{} saved covers out of {} targets", &[&picked, &targets]),
                )
            }
            Self::Overrides => {
                let (value, detail) = if row.overrides {
                    (
                        tr("Yes"),
                        tr("Album-specific settings override the defaults"),
                    )
                } else {
                    ("—", tr("Uses default album settings"))
                };
                (value.to_owned(), detail.to_owned())
            }
        }
    }

    fn cell(self, row: &AlbumStatus, cx: &App) -> Stateful<Div> {
        let (label, tooltip) = self.labels(row);
        let cell = with_tooltip(div().id("status-cell"), tooltip)
            .w_full()
            .min_w_0()
            .text_sm()
            .when(self.numeric(), |cell| numeric_font_in(cell, cx));
        match self {
            Self::Album => cell
                .flex()
                .flex_col()
                .child(
                    div()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(label),
                )
                .children(row.han.as_ref().map(|han| {
                    div()
                        .text_xs()
                        .line_height(px(14.))
                        .text_color(cx.theme().muted_foreground)
                        .truncate()
                        .child(han.clone())
                })),
            Self::Discovery => {
                let color = match row.discovery {
                    Discovery::Complete => cx.theme().success,
                    Discovery::NotStarted => cx.theme().muted_foreground,
                    Discovery::Backfill | Discovery::CatchingUp => cx.theme().info,
                    Discovery::Partial => cx.theme().warning,
                };
                cell.flex()
                    .items_center()
                    .gap_1p5()
                    .child(div().size_2().rounded_full().flex_none().bg(color))
                    .child(div().text_sm().child(label))
            }
            _ => cell
                .truncate()
                .when(matches!(self, Self::Pending) && row.pending == 0, |cell| {
                    cell.text_color(cx.theme().muted_foreground)
                })
                .child(label),
        }
    }
}

pub(crate) struct StatusTable {
    pub(super) rows: Arc<[AlbumStatus]>,
    pane: WeakEntity<AlbumStatusPane>,
    scale: f32,
    pub(crate) language: Language,
}

impl StatusTable {
    pub(super) fn new(pane: WeakEntity<AlbumStatusPane>, cx: &App) -> Self {
        Self {
            rows: Arc::default(),
            pane,
            scale: 1.,
            language: Style::current(cx).language.resolved(),
        }
    }

    fn entrance(&self, ix: usize, cx: &App) -> Option<SlideFadeSample> {
        if ix >= motion::STAGGER_CAP_LIST || ix >= self.rows.len() {
            return None;
        }
        self.pane.upgrade()?.read(cx).entrance.slot(ix)
    }

    pub(super) fn sync_language(table: &gpui::Entity<TableState<Self>>, cx: &mut App) {
        let language = Style::current(cx).language.resolved();
        if table.read(cx).delegate().language != language {
            let table = table.clone();
            cx.defer(move |cx| {
                table.update(cx, |state, cx| {
                    state.delegate_mut().language = language;
                    state.refresh(cx);
                    cx.notify();
                });
            });
        }
    }

    pub(super) fn fit_columns(
        table: &gpui::Entity<TableState<Self>>,
        width: gpui::Pixels,
        cx: &mut App,
    ) {
        let minimum: f32 = COLUMNS.iter().map(|column| column.spec().2).sum();
        // Leave one pixel for each outer border. Kit scrolls below the minimum width.
        let text_scale = (f32::from(cx.theme().font_size) / 16.).max(1.);
        let scale = ((f32::from(width) - 2.) / minimum).max(text_scale);
        if (table.read(cx).delegate().scale - scale).abs() > f32::EPSILON {
            let table = table.clone();
            cx.defer(move |cx| {
                table.update(cx, |state, cx| {
                    state.delegate_mut().scale = scale;
                    state.refresh(cx);
                    cx.notify();
                });
            });
        }
    }
}

impl TableDelegate for StatusTable {
    fn columns_count(&self, _: &App) -> usize {
        COLUMNS.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, cx: &App) -> Column {
        let _palette = paint_scope(cx);
        COLUMNS[col_ix].kit(self.scale)
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<'_, TableState<Self>>,
    ) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let column = COLUMNS[col_ix];
        let full_label = SharedString::from(column.spec().1);
        let label = match column {
            StatusColumn::LastSync => SharedString::from(tr("Full sync")),
            StatusColumn::Overrides => SharedString::from(tr("Custom")),
            _ => full_label.clone(),
        };
        with_tooltip(div().id(("status-column", col_ix)), full_label.to_string())
            .debug_selector(move || format!("status-header-{}", column.spec().0))
            .w_full()
            .when(column.numeric(), Styled::text_right)
            .min_w_0()
            .text_sm()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(cx.theme().foreground)
            .truncate()
            .child(label)
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _: &mut Window,
        cx: &mut Context<'_, TableState<Self>>,
    ) -> Stateful<Div> {
        let pane = self.pane.clone();
        div()
            .id(("status-row", row_ix))
            .debug_selector(move || format!("status-row-{row_ix}"))
            .when_some(self.entrance(row_ix, cx), |row, sample| {
                row.opacity(sample.opacity)
            })
            .when(row_ix < self.rows.len(), |row| {
                // DataTable's own striping also fills the space below the last album.
                let row = row.when(!row_ix.is_multiple_of(2), |row| {
                    row.bg(cx.theme().tokens.table_even)
                });
                // Preserve single-click inspection. Kit owns row selection and
                // its keyboard events; moving selection alone must not load details.
                row.on_click(move |_, _, cx| {
                    let _ = pane.update(cx, |view, cx| view.open_row(row_ix, cx));
                })
            })
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<'_, TableState<Self>>,
    ) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let column = COLUMNS[col_ix];
        let cell = column
            .cell(&self.rows[row_ix], cx)
            .debug_selector(move || format!("status-cell-{row_ix}-{}", column.spec().0));
        // Kit owns the Stateful<Div> row and its selection bounds. Move all its
        // cell contents together without changing the virtual row measurement.
        match self.entrance(row_ix, cx) {
            Some(sample) => MotionOffset::new(cell, sample.offset).into_any_element(),
            None => cell.into_any_element(),
        }
    }

    fn row_label(&self, row_ix: usize, cx: &App) -> Option<SharedString> {
        let _palette = paint_scope(cx);
        Some(StatusColumn::Album.labels(self.rows.get(row_ix)?).1.into())
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, cx: &App) -> Option<SharedString> {
        let _palette = paint_scope(cx);
        Some(COLUMNS.get(col_ix)?.labels(self.rows.get(row_ix)?).1.into())
    }

    fn cell_text(&self, row_ix: usize, col_ix: usize, cx: &App) -> String {
        let _palette = paint_scope(cx);
        COLUMNS
            .get(col_ix)
            .zip(self.rows.get(row_ix))
            .map_or_else(String::new, |(column, row)| column.labels(row).0)
    }

    // This read-only table has no trailing action column. The default Kit
    // spacer would create a small extra horizontal extent by itself.
    fn render_last_empty_col(
        &mut self,
        _: &mut Window,
        _: &mut Context<'_, TableState<Self>>,
    ) -> impl IntoElement {
        div().w(px(0.)).flex_none()
    }
}

fn count_labels(count: i64) -> (String, String) {
    let value = number(count);
    (value.clone(), value)
}

fn sync_date_labels(raw: &str) -> (String, String) {
    let Some(stamp) = w2g_core::datetime::parse_stored_datetime(raw)
        .and_then(w2g_core::datetime::ArchiveTimestamp::in_local_zone)
    else {
        return (raw.to_owned(), raw.to_owned());
    };
    stamp.date_and_tooltip()
}

pub(super) fn with_tooltip(cell: Stateful<Div>, message: String) -> Stateful<Div> {
    let message = SharedString::from(message);
    cell.aria_label(message.clone())
        .tooltip(move |_, cx| cx.new(|_| Tooltip::new(message.clone())).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "gpui-ui-test")]
    #[gpui::test]
    fn numeric_cells_request_tabular_digits_without_changing_text_cells(
        cx: &mut gpui::TestAppContext,
    ) {
        use w2g_studio_core::{preferences::Typeface, theme};
        cx.update(|cx| {
            gpui_component::init(cx);
            let mut style = Style::default();
            style.font = Typeface::Serif;
            theme::update(cx, style, gpui::WindowAppearance::Dark);
            assert_eq!(
                gpui_component::Theme::global(cx).font_family.as_ref(),
                "IBM Plex Serif"
            );
            let _palette = paint_scope(cx);
            let row = AlbumStatus {
                name: "Synthetic album".into(),
                han: Some("漢字".into()),
                accounts: vec![],
                uploaded: 111,
                pending: 888,
                posts: 99,
                discovery: Discovery::NotStarted,
                cursor: String::new(),
                last_full_sync: None,
                covers: (1, 2),
                overrides: false,
            };
            for (column, numeric) in COLUMNS
                .into_iter()
                .zip([false, true, true, true, true, false, false, true, false])
            {
                let mut cell = column.cell(&row, cx);
                let text = cell.text_style();
                if numeric {
                    assert_eq!(text.font_family.as_deref(), Some("IBM Plex Serif"));
                } else {
                    assert_eq!(text.font_family, None);
                }
                let tabular = text.font_features.as_ref().is_some_and(|features| {
                    features
                        .tag_value_list()
                        .iter()
                        .any(|(tag, value)| tag == "tnum" && *value == 1)
                });
                assert_eq!(tabular, numeric);
            }
        });
    }

    #[test]
    fn sync_date_keeps_fractional_seconds_in_the_tooltip() {
        let (date, detail) = sync_date_labels("2026-12-18T12:34:56.789+00:00");
        assert_eq!(date.len(), 10);
        assert!(detail.starts_with(&date));
        assert!(detail.contains(":56.789 "));
        assert_eq!(
            sync_date_labels("unrecognized time"),
            (
                "unrecognized time".to_owned(),
                "unrecognized time".to_owned()
            )
        );
    }
}
