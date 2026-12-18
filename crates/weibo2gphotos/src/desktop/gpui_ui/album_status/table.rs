//! Fixed-height rows with shared header tracks and one horizontal viewport.

use gpui::{
    Context, Div, FontWeight, IntoElement, Render, Role, SharedString, Stateful, Window, div,
    prelude::*, px, uniform_list,
};

use super::{
    AlbumStatusPane,
    data::{AlbumStatus, Discovery},
};
use crate::desktop::gpui_ui::theme::{Tone, paint_scope, tone};

pub(super) const ROW_H: f32 = 44.;

#[derive(Clone, Copy)]
enum Column {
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

const COLUMNS: [Column; 9] = [
    Column::Album,
    Column::Accounts,
    Column::Uploaded,
    Column::Pending,
    Column::Posts,
    Column::Discovery,
    Column::LastSync,
    Column::Covers,
    Column::Overrides,
];

impl Column {
    fn title(self) -> &'static str {
        match self {
            Self::Album => "Album",
            Self::Accounts => "Accounts",
            Self::Uploaded => "Uploaded",
            Self::Pending => "Pending",
            Self::Posts => "Posts",
            Self::Discovery => "Discovery",
            Self::LastSync => "Last full sync",
            Self::Covers => "Covers",
            Self::Overrides => "Overrides",
        }
    }

    fn min_width(self) -> f32 {
        match self {
            Self::Album => 152.,
            Self::Accounts | Self::Uploaded => 76.,
            Self::Pending => 70.,
            Self::Posts => 57.,
            Self::Discovery => 119.,
            Self::LastSync => 128.,
            Self::Covers => 63.,
            Self::Overrides => 68.,
        }
    }

    fn frame(self, role: Role) -> Stateful<Div> {
        let width = px(self.min_width());
        let flexible = matches!(self, Self::Album | Self::Discovery);
        div()
            .id(self.title())
            .role(role)
            .self_center()
            .px_2()
            .when_else(
                flexible,
                |cell| cell.flex_1().min_w(width),
                |cell| cell.flex_none().w(width),
            )
            .when(
                matches!(
                    self,
                    Self::Accounts | Self::Uploaded | Self::Pending | Self::Posts | Self::Covers
                ),
                Styled::text_right,
            )
    }

    fn header(self) -> Stateful<Div> {
        self.frame(Role::ColumnHeader)
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(tone(Tone::Muted))
            .truncate()
            .aria_label(if matches!(self, Self::Overrides) {
                "Custom settings overrides"
            } else {
                self.title()
            })
            .child(if matches!(self, Self::Overrides) {
                "Custom"
            } else {
                self.title()
            })
    }

    fn cell(self, row: &AlbumStatus) -> Stateful<Div> {
        let cell = self.frame(Role::Cell);
        match self {
            Self::Album => album_cell(cell, row),
            Self::Accounts => text_cell(
                cell,
                row.accounts.len().to_string(),
                if row.accounts.is_empty() {
                    "No accounts configured".to_owned()
                } else {
                    format!("Account IDs: {}", row.accounts.join(", "))
                },
            ),
            Self::Discovery => discovery_cell(cell, row),
            Self::Uploaded => number_cell(cell, row.uploaded),
            Self::Pending => number_cell(
                cell.text_color(if row.pending > 0 {
                    tone(Tone::Text)
                } else {
                    tone(Tone::Muted)
                }),
                row.pending,
            ),
            Self::Posts => number_cell(cell, row.posts),
            Self::LastSync => sync_cell(cell, row.last_full_sync.as_deref()),
            Self::Covers => {
                let (picked, targets) = row.covers;
                text_cell(
                    cell,
                    format!("{picked}/{targets}"),
                    format!("{picked} saved covers out of {targets} targets"),
                )
            }
            Self::Overrides => text_cell(
                cell,
                if row.overrides { "Yes" } else { "—" }.to_owned(),
                if row.overrides {
                    "Album-specific settings override the defaults"
                } else {
                    "Uses default album settings"
                }
                .to_owned(),
            ),
        }
    }
}

impl AlbumStatusPane {
    pub(super) fn render_table(&self, cx: &Context<'_, Self>) -> Stateful<Div> {
        let min_width = px(COLUMNS.iter().map(|column| column.min_width()).sum::<f32>());
        let mut rows = uniform_list(
            "status-rows",
            self.value.rows.len(),
            cx.processor(|view, range: std::ops::Range<usize>, _, cx| {
                let _palette = paint_scope(cx);
                range.map(|ix| view.render_row(ix, cx)).collect()
            }),
        )
        .track_scroll(&self.scroll)
        .w_full()
        .flex_1()
        .min_h_0();
        // GPUI otherwise treats horizontal wheel events as vertical in a Y-only list.
        rows.style().restrict_scroll_to_axis = Some(true);
        div()
            .id("status-scroll-x")
            .role(Role::Table)
            .aria_label("Album status table")
            .overflow_x_scroll()
            .overflow_y_hidden()
            .restrict_scroll_to_axis()
            .track_scroll(&self.horizontal_scroll)
            .flex_1()
            .min_w_0()
            .min_h_0()
            .rounded_lg()
            .border_1()
            .border_color(tone(Tone::Border))
            .bg(tone(Tone::Surface))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .min_w(min_width)
                    .child(
                        div()
                            .id("column-header")
                            .role(Role::Row)
                            .flex()
                            .flex_none()
                            .w_full()
                            .h(px(36.))
                            .border_b_1()
                            .border_color(tone(Tone::Border))
                            .bg(tone(Tone::Inset))
                            .children(COLUMNS.into_iter().map(Column::header)),
                    )
                    .child(rows),
            )
    }

    fn render_row(&self, ix: usize, cx: &Context<'_, Self>) -> Stateful<Div> {
        let row = &self.value.rows[ix];
        let selected = self.selected == ix;
        div()
            .id(SharedString::from(row.name.clone()))
            .role(Role::Row)
            .aria_selected(selected)
            .aria_label(row.name.clone())
            .flex()
            .items_center()
            .w_full()
            .h(px(ROW_H))
            .border_b_1()
            .border_color(tone(Tone::Border))
            .bg(tone(if selected {
                Tone::Selected
            } else {
                Tone::Surface
            }))
            .when(!selected, |row| {
                row.hover(|style| style.bg(tone(Tone::Hover)))
            })
            .cursor_pointer()
            .text_sm()
            .on_click(cx.listener(move |view, _, _, cx| {
                view.select(ix, cx);
                view.open_details(cx);
            }))
            .children(COLUMNS.into_iter().map(|column| column.cell(row)))
            .when(selected, StatefulInteractiveElement::aria_active_descendant)
    }
}

fn album_cell(cell: Stateful<Div>, row: &AlbumStatus) -> Stateful<Div> {
    let full = row
        .han
        .as_ref()
        .map_or_else(|| row.name.clone(), |han| format!("{} · {han}", row.name));
    with_tooltip(cell, full)
        .flex()
        .flex_col()
        .child(
            div()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .child(row.name.clone()),
        )
        .children(row.han.as_ref().map(|han| {
            div()
                .text_size(px(11.))
                .line_height(px(14.))
                .text_color(tone(Tone::Muted))
                .truncate()
                .child(han.clone())
        }))
}

fn discovery_cell(cell: Stateful<Div>, row: &AlbumStatus) -> Stateful<Div> {
    let (label, color) = match row.discovery {
        Discovery::NotStarted => ("Not started", Tone::Muted),
        Discovery::Partial => ("Partial", Tone::Warning),
        Discovery::Backfill => ("Older posts", Tone::Accent),
        Discovery::CatchingUp => ("Catching up", Tone::Accent),
        Discovery::Complete => ("Complete", Tone::Success),
    };
    let detail = if row.cursor.is_empty() {
        row.discovery.label().to_owned()
    } else {
        format!("{} · Cursor: {}", row.discovery.label(), row.cursor)
    };
    with_tooltip(cell, detail).flex().child(
        div()
            .px_2()
            .rounded_md()
            .border_1()
            .border_color(tone(Tone::Border))
            .bg(tone(Tone::Inset))
            .text_size(px(12.))
            .line_height(px(20.))
            .text_color(tone(color))
            .child(label),
    )
}

fn sync_cell(cell: Stateful<Div>, last_sync: Option<&str>) -> Stateful<Div> {
    let Some(raw) = last_sync else {
        return text_cell(cell, "—".to_owned(), "No full sync recorded".to_owned());
    };
    let (date, detail) = sync_date_labels(raw);
    text_cell(cell, date, detail)
}

fn sync_date_labels(raw: &str) -> (String, String) {
    let Some(stamp) = w2g_core::datetime::parse_stored_datetime(raw) else {
        return (raw.to_owned(), raw.to_owned());
    };
    let local = stamp.with_timezone(&chrono::Local);
    (
        local.format("%Y-%m-%d").to_string(),
        local.format("%Y-%m-%d %H:%M:%S%.f %:z").to_string(),
    )
}

fn number_cell(cell: Stateful<Div>, count: i64) -> Stateful<Div> {
    let value = count.to_string();
    text_cell(cell, value.clone(), value)
}

fn text_cell(cell: Stateful<Div>, label: String, tooltip: String) -> Stateful<Div> {
    with_tooltip(cell, tooltip).truncate().child(label)
}

pub(super) fn with_tooltip(cell: Stateful<Div>, message: String) -> Stateful<Div> {
    let message = SharedString::from(message);
    cell.aria_label(message.clone())
        .tooltip(move |_, cx| cx.new(|_| CellTooltip(message.clone())).into())
}

struct CellTooltip(SharedString);

impl Render for CellTooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        div()
            .max_w(px(480.))
            .p_2()
            .rounded_md()
            .bg(tone(Tone::Inset))
            .text_color(tone(Tone::Text))
            .child(self.0.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            ),
        );
    }
}
