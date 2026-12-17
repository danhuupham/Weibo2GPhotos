//! Album status diagnostics: per-album discovery summary and the status table render.
//!
//! Key items: `AlbumStatusCtx`, `render_album_status_table`, `summarize_album_diagnostics`.

use std::collections::HashMap;

use crate::desktop::types::AlbumConfigDto;
use egui::scroll_area::ScrollAreaOutput;
use egui::{
    Align, Label, Layout, Link, Rect, Response, RichText, ScrollArea, Sense, TextWrapMode, Ui,
    UiBuilder, pos2, vec2,
};
use w2g_db::queries::UserRow;

use crate::desktop::ui::albums::{
    AlbumsEvent, AlbumsStageTab, AlbumsViewState, CoverGroups, cover_group,
};
use crate::desktop::ui::fonts;
use crate::desktop::ui::formatters::{Tone, format_db_stamp, format_int};
use crate::desktop::ui::state::PendingNavAction;
use crate::desktop::ui::theme::{
    Palette, card_frame, card_header, render_empty_state, subtle_divider,
};

const ALBUM_STATUS_COLUMNS: [&str; 11] = [
    "Album",
    "Han",
    "Accounts",
    "Uploaded",
    "Pending",
    "Posts",
    "Discovery",
    "Cursor",
    "Last Full Sync",
    "Cover",
    "Overrides",
];

const COLUMN_GAP: f32 = 6.0;
const COLUMN_MIN_WIDTHS: [f32; 11] = [
    96.0, 40.0, 72.0, 58.0, 54.0, 44.0, 86.0, 47.0, 102.0, 76.0, 59.0,
];
const COLUMN_GROWTH: [f32; 11] = [4.0, 2.0, 3.0, 0.0, 0.0, 0.0, 0.0, 4.0, 1.0, 1.0, 0.0];

struct StatusLayout {
    widths: [f32; 11],
    row_height: f32,
}

impl StatusLayout {
    fn for_viewport(width: f32, row_height: f32) -> Self {
        let minimum = status_width(&COLUMN_MIN_WIDTHS);
        let spare = (width.floor() - minimum).max(0.0);
        let weight: f32 = COLUMN_GROWTH.iter().sum();
        Self {
            widths: std::array::from_fn(|i| {
                COLUMN_MIN_WIDTHS[i] + (spare * COLUMN_GROWTH[i] / weight).floor()
            }),
            row_height,
        }
    }
}

fn status_width(widths: &[f32; 11]) -> f32 {
    widths.iter().sum::<f32>() + COLUMN_GAP * (widths.len() - 1) as f32
}

fn show_status_rows(
    ui: &mut Ui,
    scroll: ScrollArea,
    row_count: usize,
    mut render: impl FnMut(&mut Ui, &StatusLayout, usize),
) -> ScrollAreaOutput<()> {
    let row_height = (ui.fonts_mut(|fonts| fonts.row_height(&fonts::BODY)).ceil() + 6.0).max(24.0);
    scroll.show_rows(ui, row_height, row_count, |ui, rows| {
        // ScrollArea already accounts for the vertical scrollbar in its content rectangle.
        let width = ui.max_rect().width().min(ui.clip_rect().width());
        let layout = StatusLayout::for_viewport(width, row_height);
        for row in rows {
            render(ui, &layout, row);
        }
    })
}

fn render_status_row(
    ui: &mut Ui,
    pal: &Palette,
    layout: &StatusLayout,
    row: usize,
    cells: [RichText; 11],
    album_name: Option<&str>,
) -> Option<Response> {
    let (rect, _) = ui.allocate_exact_size(
        vec2(status_width(&layout.widths), layout.row_height),
        Sense::hover(),
    );
    if row.is_multiple_of(2) {
        ui.painter().rect_filled(rect, 2.0, pal.surface_2);
    }
    let mut album_link = None;
    let mut x = rect.left();
    for (col, (width, text)) in layout.widths.into_iter().zip(cells).enumerate() {
        let cell_rect =
            Rect::from_min_size(pos2(x + 2.0, rect.top()), vec2(width - 4.0, rect.height()));
        x += width + COLUMN_GAP;
        // The row owns the size. Text (including CJK fallbacks) must not grow its columns.
        let cell_id = ui.make_persistent_id(("album_status_cell", album_name, col));
        let mut cell = ui.new_child(
            UiBuilder::new()
                .scope_id(cell_id)
                .max_rect(cell_rect)
                .layout(Layout::left_to_right(Align::Center)),
        );
        cell.set_clip_rect(cell_rect.intersect(ui.clip_rect()));
        if col == 0
            && let Some(name) = album_name
        {
            cell.style_mut().wrap_mode = Some(TextWrapMode::Truncate);
            let response = cell
                .add(Link::new(text))
                .accessible_name(name)
                .on_hover_text(name);
            if response.gained_focus() {
                let keyboard = matches!(
                    response.focused_via(),
                    Some(egui::FocusDirection::Next | egui::FocusDirection::Previous)
                );
                response.scroll_to_me(keyboard.then_some(Align::Center));
            }
            album_link = Some(response);
        } else {
            cell.add(Label::new(text).truncate());
        }
    }
    album_link
}

#[derive(Debug, PartialEq, Eq)]
struct AlbumDiagnostics<'a> {
    pending: i64,
    posts: i64,
    discovery: Option<(&'static str, Tone)>,
    cursor: Option<String>,
    last_full_sync: Option<&'a str>,
}

fn summarize_album_diagnostics<'a>(
    uids: &[String],
    user_by_uid: &HashMap<&str, &'a UserRow>,
) -> AlbumDiagnostics<'a> {
    let rows: Vec<&UserRow> = uids
        .iter()
        .filter_map(|uid| user_by_uid.get(uid.as_str()).copied())
        .collect();
    let pending: i64 = rows.iter().map(|u| u.photos_pending).sum();
    let posts: i64 = rows.iter().map(|u| u.posts_total).sum();
    let missing = uids.len().saturating_sub(rows.len());
    let discovery = if rows.is_empty() {
        None
    } else if missing > 0 {
        Some(("Partial", Tone::Warn))
    } else if rows.iter().all(|u| u.full_sync_completed != 0) && pending == 0 {
        Some(("Complete", Tone::Ok))
    } else if rows.iter().all(|u| u.discovery_completed != 0) {
        Some(("Catching up", Tone::Info))
    } else {
        Some(("Backfill", Tone::Warn))
    };
    let cursor_str = rows
        .iter()
        .filter_map(|u| {
            u.discovery_cursor
                .as_deref()
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(|c| format!("{}:{c}", u.uid))
        })
        .collect::<Vec<_>>()
        .join(", ");
    let last_full_sync = rows
        .iter()
        .filter_map(|u| {
            u.full_synced_at
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .max();
    AlbumDiagnostics {
        pending,
        posts,
        discovery,
        cursor: (!cursor_str.is_empty()).then_some(cursor_str),
        last_full_sync,
    }
}

/// Config, upload, cover, and user slices joined by the album status table.
#[derive(Clone, Copy)]
pub(super) struct AlbumStatusCtx<'a, 'k> {
    pub(super) albums: &'a [AlbumConfigDto],
    pub(super) uploaded_map: &'a HashMap<&'k str, i64>,
    pub(super) cover_groups: &'a CoverGroups<'k>,
    pub(super) users: &'a [UserRow],
    pub(super) stage_h: f32,
}

pub(super) fn render_album_status_table(
    ui: &mut Ui,
    pal: &Palette,
    state: &mut AlbumsViewState,
    ctx: AlbumStatusCtx<'_, '_>,
) -> Option<AlbumsEvent> {
    let AlbumStatusCtx {
        albums,
        uploaded_map,
        cover_groups,
        users,
        stage_h,
    } = ctx;
    let mut nav = None;
    card_frame(pal).show(ui, |ui| {
        ui.set_min_height(stage_h - 30.0);
        card_header(
            ui,
            pal,
            "Album Status",
            Some("Uploaded, discovery, cursor, cover, and overrides at a glance"),
        );
        subtle_divider(ui, pal);
        if albums.is_empty() {
            let icon = fonts::icons::regular::FOLDERS;
            render_empty_state(ui, pal, 48.0, icon, "No albums yet", None, |_| {});
            return;
        }
        let user_by_uid: HashMap<&str, &UserRow> =
            users.iter().map(|u| (u.uid.as_str(), u)).collect();
        let scroll = ScrollArea::both()
            .id_salt("album_status_table_scroll")
            .max_height((stage_h - 90.0).max(180.0))
            .auto_shrink([false, false]);
        show_status_rows(ui, scroll, albums.len() + 1, |ui, layout, row| {
            if row == 0 {
                let cells = ALBUM_STATUS_COLUMNS.map(|label| {
                    RichText::new(label)
                        .font(fonts::CAPTION)
                        .strong()
                        .color(pal.ink_3)
                });
                let _ = render_status_row(ui, pal, layout, row, cells, None);
                return;
            }
            let alb = &albums[row - 1];
            let uploaded = uploaded_map.get(alb.name.as_str()).copied().unwrap_or(0);
            let diag = summarize_album_diagnostics(&alb.uids, &user_by_uid);
            let group = cover_group(cover_groups, &alb.name);
            let cells = album_status_cells(pal, alb, uploaded, diag, group);
            if render_status_row(ui, pal, layout, row, cells, Some(&alb.name))
                .is_some_and(|response| response.clicked())
            {
                state.stage_tab = AlbumsStageTab::CoverSheet;
                nav = Some(AlbumsEvent::Navigate(PendingNavAction::SelectAlbum(
                    alb.name.clone(),
                )));
            }
        });
    });
    nav
}

fn album_status_cells(
    pal: &Palette,
    alb: &AlbumConfigDto,
    uploaded: i64,
    diag: AlbumDiagnostics<'_>,
    group: &[&w2g_sync::maint::cover_picker::PickerAlbum],
) -> [RichText; 11] {
    let han = alb
        .han
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("—");
    let discovery = diag.discovery.map_or_else(
        || RichText::new("—").color(pal.ink_3),
        |(label, tone)| RichText::new(label).strong().color(pal.tone_colors(tone).0),
    );
    let cover = if !group.is_empty() && group.iter().all(|p| p.picked) {
        RichText::new("Picked").strong().color(pal.ok)
    } else {
        let candidates: usize = group.iter().map(|p| p.cells.len()).sum();
        if candidates > 0 {
            RichText::new(format!("{candidates} candidates"))
                .strong()
                .color(pal.warn)
        } else {
            RichText::new("—").color(pal.ink_3)
        }
    };
    let overrides = if alb.overrides.has_overrides() {
        RichText::new("Yes").color(pal.accent)
    } else {
        RichText::new("—").color(pal.ink_3)
    };
    [
        RichText::new(&alb.name).font(fonts::BODY),
        RichText::new(han).font(fonts::CAPTION).color(pal.ink_2),
        RichText::new(alb.uids.join(", "))
            .font(fonts::MONO)
            .color(pal.ink_2),
        RichText::new(format_int(uploaded))
            .font(fonts::MONO)
            .color(pal.accent),
        RichText::new(format_int(diag.pending))
            .font(fonts::MONO)
            .color(pal.ink_2),
        RichText::new(format_int(diag.posts))
            .font(fonts::MONO)
            .color(pal.ink_2),
        discovery.font(fonts::CAPTION),
        RichText::new(diag.cursor.unwrap_or_else(|| "—".to_owned()))
            .font(fonts::MONO)
            .color(pal.ink_2),
        RichText::new(format_db_stamp(diag.last_full_sync))
            .font(fonts::MONO)
            .color(pal.ink_3),
        cover.font(fonts::CAPTION),
        overrides.font(fonts::CAPTION),
    ]
}

#[cfg(test)]
mod tests {
    use crate::desktop::types::{AlbumConfigDto, AlbumOverrides};
    use w2g_sync::maint::cover_picker::{PickerAlbum, PickerCell};

    use super::super::albums::cover_groups;
    use super::*;

    #[test]
    fn status_width_includes_gaps_without_overflow_at_ordinary_sizes() {
        let minimum = status_width(&COLUMN_MIN_WIDTHS);
        let narrow = StatusLayout::for_viewport(minimum - 40.0, 24.0);
        assert!(
            narrow
                .widths
                .into_iter()
                .zip(COLUMN_MIN_WIDTHS)
                .all(|(actual, min)| (actual - min).abs() < f32::EPSILON)
        );
        for width in [minimum, minimum + 0.7, 900.0, 1_325.4] {
            let layout = StatusLayout::for_viewport(width, 24.0);
            let used = status_width(&layout.widths);
            assert!(used <= width && width - used < 8.0, "{used} of {width}");
        }
    }

    fn synthetic_scroll(
        width: f32,
        offset: f32,
        focus: Option<egui::Id>,
    ) -> (Vec<(usize, egui::Id)>, ScrollAreaOutput<()>) {
        let ctx = egui::Context::default();
        let mut visible = Vec::new();
        let mut snapshot = None;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 300.0))),
            ..egui::RawInput::default()
        };
        let mut frame = ctx.run_ui(input, |ui| {
            visible.clear();
            if let Some(id) = focus {
                ui.memory_mut(|memory| memory.request_focus(id));
            }
            let pal = Palette::for_ui(ui);
            let scroll = ScrollArea::both()
                .animated(false)
                .max_height(240.0)
                .vertical_scroll_offset(offset);
            let out = show_status_rows(ui, scroll, 560, |ui, layout, row| {
                let name = format!("Ảnh sự kiện {row}");
                let cells = std::array::from_fn(|_| {
                    RichText::new("Ảnh sự kiện · 活動照片 · A very long album status value")
                        .font(fonts::BODY)
                });
                if let Some(link) = render_status_row(ui, &pal, layout, row, cells, Some(&name)) {
                    visible.push((row, link.id));
                }
            });
            snapshot = Some(out);
        });
        frame.textures_delta.clear();
        (visible, snapshot.unwrap())
    }

    #[test]
    fn status_scroll_builds_only_visible_rows_and_preserves_narrow_scroll() {
        let (top, wide) = synthetic_scroll(920.0, 0.0, None);
        assert_eq!(top.first().map(|&(row, _)| row), Some(0));
        assert!(top.len() < 20, "built {top:?} out of 560 rows");
        let content = wide.content_size.x;
        let viewport = wide.inner_rect.width();
        assert!(content <= viewport + 0.5, "{content} over {viewport}");

        let (scrolled, _) = synthetic_scroll(920.0, 10_000.0, None);
        assert!(scrolled.first().is_some_and(|&(row, _)| row > 200));
        assert!(scrolled.len() < 20, "built {scrolled:?} out of 560 rows");

        let (_, narrow) = synthetic_scroll(620.0, 0.0, None);
        let content = narrow.content_size.x;
        let viewport = narrow.inner_rect.width();
        assert!(content > viewport + 100.0, "{content} within {viewport}");
    }

    #[test]
    fn status_album_link_identity_survives_scrolling() {
        let (top, _) = synthetic_scroll(920.0, 0.0, None);
        let (scrolled, _) = synthetic_scroll(920.0, 90.0, None);
        let &(first_row, first_id) = scrolled.first().unwrap();
        assert!(first_row > 0);
        assert!(
            top.contains(&(first_row, first_id)),
            "link ID changed for row {first_row}"
        );
    }

    #[test]
    fn status_focus_reveals_the_album_at_the_viewport_edge() {
        let (top, _) = synthetic_scroll(920.0, 0.0, None);
        let &(_, id) = top.last().unwrap();
        let (_, focused) = synthetic_scroll(920.0, 0.0, Some(id));
        assert!(focused.state.clamped_offset().y > 0.0);
    }

    fn sample_user(
        uid: &str,
        discovery_completed: i64,
        full_sync_completed: i64,
        discovery_cursor: Option<&str>,
        full_synced_at: Option<&str>,
        posts_total: i64,
        photos_pending: i64,
    ) -> UserRow {
        UserRow {
            uid: uid.to_owned(),
            screen_name: None,
            discovery_completed,
            full_sync_completed,
            discovery_cursor: discovery_cursor.map(str::to_owned),
            batches_synced: 0,
            updated_at: "2026-12-01 00:00:00".to_owned(),
            full_synced_at: full_synced_at.map(str::to_owned),
            posts_total,
            posts_pending: 0,
            photos_pending,
            photos_uploaded: 0,
            albums: None,
        }
    }

    #[test]
    fn summarize_album_diagnostics_covers_all_states_cursors_and_stamps() {
        let u_complete = sample_user("100", 1, 1, None, Some("2026-12-01 05:00:00"), 120, 0);
        let u_complete_newer = sample_user("101", 1, 1, None, Some("2026-12-01 11:30:00"), 80, 0);
        let u_catching_pending = sample_user("102", 1, 1, None, Some(""), 40, 3);
        let u_catching_disc = sample_user("103", 1, 0, Some("   "), None, 50, 0);
        let u_backfill_a = sample_user(
            "104",
            0,
            0,
            Some("1000000000000001_1000000000000001|1034:1000000000000001_20220114_-1"),
            Some("   "),
            300,
            12,
        );
        let u_backfill_b = sample_user("105", 0, 0, Some("cur_b"), None, 200, 8);

        let all_rows = [
            &u_complete,
            &u_complete_newer,
            &u_catching_pending,
            &u_catching_disc,
            &u_backfill_a,
            &u_backfill_b,
        ];
        let map: HashMap<&str, &UserRow> = all_rows.iter().map(|u| (u.uid.as_str(), *u)).collect();

        // Empty / all UIDs missing -> None discovery, zero totals.
        let empty = summarize_album_diagnostics(&["999".to_owned()], &map);
        assert_eq!(
            empty,
            AlbumDiagnostics {
                pending: 0,
                posts: 0,
                discovery: None,
                cursor: None,
                last_full_sync: None,
            }
        );

        // Partial when at least one UID exists and another is missing.
        let partial = summarize_album_diagnostics(&["100".to_owned(), "999".to_owned()], &map);
        assert_eq!(partial.discovery, Some(("Partial", Tone::Warn)));
        assert_eq!(partial.posts, 120);

        // Complete when all UIDs have full_sync_completed != 0 and pending == 0; picks max stamp.
        let complete = summarize_album_diagnostics(&["100".to_owned(), "101".to_owned()], &map);
        assert_eq!(complete.discovery, Some(("Complete", Tone::Ok)));
        assert_eq!(complete.posts, 200);
        assert_eq!(complete.pending, 0);
        assert_eq!(complete.last_full_sync, Some("2026-12-01 11:30:00"));

        // Catching up when full_sync_completed != 0 but pending > 0.
        let catching_pending = summarize_album_diagnostics(&["102".to_owned()], &map);
        assert_eq!(
            catching_pending.discovery,
            Some(("Catching up", Tone::Info))
        );
        assert_eq!(catching_pending.last_full_sync, None);

        // Catching up when discovery_completed != 0 and full_sync_completed == 0; ignores blank cursor.
        let catching_disc = summarize_album_diagnostics(&["103".to_owned()], &map);
        assert_eq!(catching_disc.discovery, Some(("Catching up", Tone::Info)));
        assert_eq!(catching_disc.cursor, None);

        // Backfill with multi-UID cursors attributed as `uid:cursor`, skipping whitespace stamps.
        let backfill = summarize_album_diagnostics(&["104".to_owned(), "105".to_owned()], &map);
        assert_eq!(backfill.discovery, Some(("Backfill", Tone::Warn)));
        assert_eq!(backfill.pending, 20);
        assert_eq!(backfill.posts, 500);
        assert_eq!(
            backfill.cursor.as_deref(),
            Some(
                "104:1000000000000001_1000000000000001|1034:1000000000000001_20220114_-1, 105:cur_b"
            )
        );
        assert_eq!(backfill.last_full_sync, None);
    }

    #[test]
    fn render_album_status_table_renders_headlessly_for_empty_albums() {
        let ctx = egui::Context::default();
        let mut state = AlbumsViewState {
            stage_tab: AlbumsStageTab::Status,
            ..AlbumsViewState::default()
        };

        let mut empty_out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let pal = Palette::for_ui(ui);
            let uploaded = HashMap::new();
            let groups = CoverGroups::new();
            assert!(
                render_album_status_table(
                    ui,
                    &pal,
                    &mut state,
                    AlbumStatusCtx {
                        albums: &[],
                        uploaded_map: &uploaded,
                        cover_groups: &groups,
                        users: &[],
                        stage_h: 500.0,
                    },
                )
                .is_none()
            );
        });
        empty_out.textures_delta.clear();
        assert_ne!(empty_out.shapes.len(), 0);
    }

    #[test]
    fn render_album_status_table_renders_headlessly_for_populated_albums() {
        let ctx = egui::Context::default();
        let mut state = AlbumsViewState {
            stage_tab: AlbumsStageTab::Status,
            ..AlbumsViewState::default()
        };

        let albums = vec![
            AlbumConfigDto {
                name: "Album Mẫu Studio Official".to_owned(),
                han: Some("示例艺人".to_owned()),
                uids: vec!["1000000002".to_owned()],
                overrides: AlbumOverrides {
                    solo_only: Some(true),
                    ..AlbumOverrides::default()
                },
            },
            AlbumConfigDto {
                name: "Album Mẫu".to_owned(),
                han: None,
                uids: vec!["1000000001".to_owned()],
                overrides: AlbumOverrides::default(),
            },
            AlbumConfigDto {
                name: "Unindexed".to_owned(),
                han: Some(String::new()),
                uids: vec!["9999999999".to_owned()],
                overrides: AlbumOverrides::default(),
            },
        ];
        let users = vec![
            sample_user(
                "1000000002",
                0,
                0,
                Some("1000000000000001_1000000000000001|1034:1000000000000001_20220114_-1"),
                None,
                420,
                15,
            ),
            sample_user(
                "1000000001",
                1,
                1,
                None,
                Some("2026-12-01 05:30:00"),
                110,
                0,
            ),
        ];
        let picked_album = PickerAlbum {
            album_num: 1,
            start_year: i32::MIN,
            end_year: i32::MAX,
            album_name: "Album Mẫu Studio Official".to_owned(),
            cells: vec![PickerCell {
                cell: 1,
                uid: "u1".to_owned(),
                pid: "pid01".to_owned(),
                ext: ".jpg".to_owned(),
                media_key: Some("mk01".to_owned()),
            }],
            cover: Some("mk01".to_owned()),
            picked: true,
        };
        let candidate_album = PickerAlbum {
            album_num: 2,
            start_year: i32::MIN,
            end_year: i32::MAX,
            album_name: "Album Mẫu".to_owned(),
            cells: vec![PickerCell {
                cell: 1,
                uid: "u1".to_owned(),
                pid: "pid02".to_owned(),
                ext: ".jpg".to_owned(),
                media_key: Some("mk02".to_owned()),
            }],
            cover: None,
            picked: false,
        };

        let picker = [picked_album, candidate_album];
        let groups = cover_groups(&picker);

        let mut pop_out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let pal = Palette::for_ui(ui);
            let uploaded = HashMap::from([
                ("Album Mẫu Studio Official", 1200_i64),
                ("Album Mẫu", 340_i64),
            ]);
            assert!(
                render_album_status_table(
                    ui,
                    &pal,
                    &mut state,
                    AlbumStatusCtx {
                        albums: &albums,
                        uploaded_map: &uploaded,
                        cover_groups: &groups,
                        users: &users,
                        stage_h: 500.0,
                    },
                )
                .is_none()
            );
        });
        pop_out.textures_delta.clear();
        assert_ne!(pop_out.shapes.len(), 0);
    }
}
