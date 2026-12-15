//! Album status diagnostics: per-album discovery summary and the status table render.
//!
//! Key items: `AlbumStatusCtx`, `render_album_status_table`, `summarize_album_diagnostics`.

use std::collections::HashMap;

use crate::desktop::types::AlbumConfigDto;
use egui::{Color32, FontId, Grid, RichText, ScrollArea, Ui};
use w2g_db::queries::UserRow;

use crate::desktop::ui::albums::{
    AlbumsEvent, AlbumsStageTab, AlbumsViewState, CoverGroups, cover_group,
};
use crate::desktop::ui::formatters::{Tone, format_db_stamp, format_int};
use crate::desktop::ui::state::PendingNavAction;
use crate::desktop::ui::theme::{
    Palette, card_frame, card_header, elide_to_width, render_empty_state, subtle_divider,
    tone_badge,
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

fn render_elided_label(ui: &mut Ui, text: &str, font: &FontId, max_width: f32, color: Color32) {
    let short = elide_to_width(ui.painter(), text, font, max_width);
    let resp = ui.label(RichText::new(&short).font(font.clone()).color(color));
    if short != text {
        resp.on_hover_text(text);
    }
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
            let icon = super::fonts::icons::regular::FOLDERS;
            render_empty_state(ui, pal, 48.0, icon, "No albums yet", None, |_| {});
            return;
        }
        let user_by_uid: HashMap<&str, &UserRow> =
            users.iter().map(|u| (u.uid.as_str(), u)).collect();
        ScrollArea::both()
            .id_salt("album_status_table_scroll")
            .max_height((stage_h - 90.0).max(180.0))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                Grid::new("album_status_grid")
                    .num_columns(ALBUM_STATUS_COLUMNS.len())
                    .striped(true)
                    .spacing([12.0, 6.0])
                    .show(ui, |ui| {
                        for label in ALBUM_STATUS_COLUMNS {
                            ui.label(RichText::new(label).strong().size(11.5).color(pal.ink_3));
                        }
                        ui.end_row();
                        for alb in albums {
                            let short_name = elide_to_width(
                                ui.painter(),
                                &alb.name,
                                &FontId::monospace(12.0),
                                150.0,
                            );
                            let mut link_resp = ui.link(
                                RichText::new(&short_name)
                                    .monospace()
                                    .size(12.0)
                                    .color(pal.ink),
                            );
                            if short_name != alb.name {
                                link_resp = link_resp.on_hover_text(&alb.name);
                            }
                            if link_resp.clicked() {
                                state.stage_tab = AlbumsStageTab::CoverSheet;
                                nav = Some(AlbumsEvent::Navigate(PendingNavAction::SelectAlbum(
                                    alb.name.clone(),
                                )));
                            }
                            let han = alb
                                .han
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or("—");
                            render_elided_label(
                                ui,
                                han,
                                &FontId::proportional(11.5),
                                90.0,
                                pal.ink_2,
                            );
                            let uids = alb.uids.join(", ");
                            render_elided_label(
                                ui,
                                &uids,
                                &FontId::monospace(11.0),
                                150.0,
                                pal.ink_2,
                            );
                            let uploaded =
                                uploaded_map.get(alb.name.as_str()).copied().unwrap_or(0);
                            ui.label(
                                RichText::new(format_int(uploaded))
                                    .monospace()
                                    .size(11.5)
                                    .color(pal.accent),
                            );
                            render_album_diagnostic_cells(ui, pal, alb, &user_by_uid);
                            let group = cover_group(cover_groups, &alb.name);
                            let all_picked = !group.is_empty() && group.iter().all(|p| p.picked);
                            let candidates: usize = group.iter().map(|p| p.cells.len()).sum();
                            if all_picked {
                                tone_badge(ui, pal, Tone::Ok, "Picked");
                            } else if candidates > 0 {
                                tone_badge(
                                    ui,
                                    pal,
                                    Tone::Warn,
                                    &format!("{candidates} candidates"),
                                );
                            } else {
                                ui.label(RichText::new("—").color(pal.ink_3));
                            }
                            let has_overrides = alb.overrides.has_overrides();
                            ui.label(
                                RichText::new(if has_overrides { "Yes" } else { "—" })
                                    .size(11.5)
                                    .color(if has_overrides { pal.accent } else { pal.ink_3 }),
                            );
                            ui.end_row();
                        }
                    });
            });
    });
    nav
}

/// Aggregated per-account discovery cells for one album (cursor lives on `users`, not albums).
fn render_album_diagnostic_cells(
    ui: &mut Ui,
    pal: &Palette,
    alb: &AlbumConfigDto,
    user_by_uid: &HashMap<&str, &UserRow>,
) {
    let diag = summarize_album_diagnostics(&alb.uids, user_by_uid);
    ui.label(
        RichText::new(format_int(diag.pending))
            .monospace()
            .size(11.5)
            .color(pal.ink_2),
    );
    ui.label(
        RichText::new(format_int(diag.posts))
            .monospace()
            .size(11.5)
            .color(pal.ink_2),
    );
    if let Some((label, tone)) = diag.discovery {
        tone_badge(ui, pal, tone, label);
    } else {
        ui.label(RichText::new("—").color(pal.ink_3));
    }
    if let Some(ref cursor) = diag.cursor {
        render_elided_label(ui, cursor, &FontId::monospace(11.0), 180.0, pal.ink_2);
    } else {
        ui.label(RichText::new("—").color(pal.ink_3));
    }
    ui.label(
        RichText::new(format_db_stamp(diag.last_full_sync))
            .monospace()
            .size(11.0)
            .color(pal.ink_3),
    );
}

#[cfg(test)]
mod tests {
    use crate::desktop::types::{AlbumConfigDto, AlbumOverrides};
    use w2g_sync::maint::cover_picker::{PickerAlbum, PickerCell};

    use super::super::albums::cover_groups;
    use super::*;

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
