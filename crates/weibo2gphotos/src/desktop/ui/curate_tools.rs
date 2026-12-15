//! `Albums -> Album Studio` editor, Sino-Vietnamese dictionary card, and Weibo UID Finder card.

use std::collections::HashSet;

use crate::desktop::types::{
    FindUidReq, FindUidRespDto, HanMode, SinoLookupReq, SinoLookupRespDto,
};
use egui::{ComboBox, Key, RichText, ScrollArea, TextEdit, Ui};
use w2g_weibo::find_uid::DEFAULT_FIND_UID_LIMIT;

use crate::desktop::ui::albums::{AlbumsEvent, AlbumsViewState};
use crate::desktop::ui::fonts::CHECK;
use crate::desktop::ui::formatters::{Tone, format_u64, split_comma_tokens};
use crate::desktop::ui::state::{ConfirmAction, ConfirmDialog, TriBool};
use crate::desktop::ui::theme::{
    Palette, SaveRevertAction, card_frame, card_header, eyebrow_label, field_label,
    ghost_danger_button, primary_button, render_save_revert_bar, segmented_tab, segmented_track,
    subtle_divider, subtle_frame, tone_badge,
};
use crate::desktop::ui::worker::{DataCommand, SinoTarget, StudioWorker};

/// Han candidate buttons shown per syllable in the dictionary card.
const HAN_CANDIDATE_BUTTON_LIMIT: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum SinoDirection {
    #[default]
    HanToViet,
    VietToHan,
}

/// State for the Sino-Vietnamese translator and Weibo UID Finder side cards.
#[derive(Debug)]
pub(crate) struct AlbumsToolsState {
    pub(crate) sino_query: String,
    pub(crate) sino_dir: SinoDirection,
    pub(crate) han_mode: HanMode,
    pub(crate) sino_seq: u64,
    pub(crate) sino_busy: bool,
    pub(crate) sino_result: Option<SinoLookupRespDto>,
    pub(crate) sino_error: Option<String>,
    pub(crate) uid_query: String,
    pub(crate) uid_org_only: bool,
    pub(crate) uid_seq: u64,
    pub(crate) uid_busy: bool,
    pub(crate) uid_result: Option<FindUidRespDto>,
    pub(crate) uid_error: Option<String>,
}

impl Default for AlbumsToolsState {
    fn default() -> Self {
        Self {
            sino_query: String::new(),
            sino_dir: SinoDirection::HanToViet,
            han_mode: HanMode::Simp,
            sino_seq: 0,
            sino_busy: false,
            sino_result: None,
            sino_error: None,
            uid_query: String::new(),
            uid_org_only: false,
            uid_seq: 0,
            uid_busy: false,
            uid_result: None,
            uid_error: None,
        }
    }
}

/// Render the two-column `Edit Album` + lookup tools pane with matched card heights.
pub(crate) fn render_album_studio_pane(
    ui: &mut Ui,
    pal: &Palette,
    state: &mut AlbumsViewState,
    stage_h: f32,
    worker: &StudioWorker,
) -> Option<AlbumsEvent> {
    let mut out_event = None;
    let card_inner_h = (stage_h - 32.0).max(420.0);
    ScrollArea::vertical()
        .id_salt("album_studio_pane")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.columns(2, |cols| {
                if let Some(ev) =
                    render_album_form_card(&mut cols[0], pal, state, card_inner_h, worker)
                {
                    out_event = Some(ev);
                }
                render_sino_lookup_card(&mut cols[1], pal, state, worker);
                cols[1].add_space(12.0);
                let rem_h = (cols[1].available_height() - 30.0).max(220.0);
                render_uid_finder_card(&mut cols[1], pal, state, rem_h, worker);
            });
        });
    out_event
}

fn render_album_form_card(
    ui: &mut Ui,
    pal: &Palette,
    state: &mut AlbumsViewState,
    min_inner_h: f32,
    worker: &StudioWorker,
) -> Option<AlbumsEvent> {
    let mut out_event = None;
    let is_dirty = state.is_dirty();
    let save_requested = state.save_requested;
    state.save_requested = false;

    card_frame(pal).show(ui, |ui| {
        ui.set_min_height(min_inner_h);
        ui.horizontal(|ui| {
            let title = match state.draft.original_name.as_deref() {
                Some(orig) if !state.creating_new => format!("Edit \"{orig}\""),
                _ => "Create Album Profile".to_owned(),
            };
            card_header(ui, pal, &title, None);
            if is_dirty {
                tone_badge(ui, pal, Tone::Warn, "Unsaved");
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !state.creating_new
                    && let Some(ref orig) = state.draft.original_name
                    && ui.add(ghost_danger_button(pal, "Delete")).clicked()
                {
                    out_event = Some(AlbumsEvent::Confirm(ConfirmDialog {
                        title: format!("Delete album \"{orig}\"?"),
                        description: format!(
                            "Removes configured album \"{orig}\" from state.sqlite3 (uploaded history and Google Photos items remain untouched)."
                        ),
                        confirm_label: "Delete Album".to_owned(),
                        destructive: true,
                        action: ConfirmAction::DeleteAlbum(orig.clone()),
                    }));
                }
            });
        });
        subtle_divider(ui, pal);

        field_label(ui, pal, "Album Name (Sino-Vietnamese)");
        ui.add(
            TextEdit::singleline(&mut state.draft.name)
                .hint_text("e.g. Album Mẫu")
                .desired_width(f32::INFINITY),
        );
        ui.add_space(4.0);

        field_label(ui, pal, "Han Name (optional)");
        ui.add(
            TextEdit::singleline(&mut state.draft.han)
                .hint_text("e.g. 示例艺人")
                .desired_width(f32::INFINITY),
        );
        ui.add_space(4.0);

        field_label(ui, pal, "Weibo UIDs (comma-separated, primary first)");
        ui.add(
            TextEdit::singleline(&mut state.draft.uids_text)
                .hint_text("e.g. 1000000001, 1000000002")
                .desired_width(f32::INFINITY),
        );

        subtle_divider(ui, pal);
        eyebrow_label(ui, pal, "PER-ALBUM SCREENING & FAVORITE OVERRIDES");
        ui.add_space(4.0);
        render_overrides_fields(ui, pal, state);

        if let Some(ref err) = state.draft_error {
            ui.add_space(4.0);
            ui.label(RichText::new(err).color(pal.danger).size(11.5));
        }

        subtle_divider(ui, pal);
        ui.horizontal(|ui| {
            let save_lbl = if state.creating_new || state.draft.original_name.is_none() {
                "Create Album"
            } else {
                "Save Album Changes"
            };
            let revert_lbl = if state.creating_new {
                Some("Cancel")
            } else if is_dirty {
                Some("Revert")
            } else {
                None
            };
            let bar_action = render_save_revert_bar(ui, pal, state.saving_album, save_lbl, revert_lbl);
            let action = if save_requested && is_dirty && !state.saving_album {
                SaveRevertAction::Save
            } else {
                bar_action
            };
            match action {
                SaveRevertAction::Save => match state.draft.to_upsert_req() {
                    Ok(req) => {
                        state.draft_error = None;
                        state.saving_album = true;
                        worker.send(DataCommand::UpsertAlbum(req));
                    }
                    Err(msg) => state.draft_error = Some(msg),
                },
                SaveRevertAction::Revert => {
                    if state.creating_new {
                        state.creating_new = false;
                    }
                    state.revert_draft();
                }
                SaveRevertAction::None => {}
            }
        });
    });

    out_event
}

fn render_overrides_fields(ui: &mut Ui, pal: &Palette, state: &mut AlbumsViewState) {
    ui.columns(2, |cols| {
        field_label(&mut cols[0], pal, "Solo Only");
        ComboBox::from_id_salt("ov_solo_only")
            .selected_text(state.draft.solo_only.label())
            .width(cols[0].available_width().min(200.0))
            .show_ui(&mut cols[0], |ui| {
                for opt in [TriBool::Inherit, TriBool::True, TriBool::False] {
                    ui.selectable_value(&mut state.draft.solo_only, opt, opt.label());
                }
            });

        field_label(&mut cols[1], pal, "Favorite Best Photos");
        ComboBox::from_id_salt("ov_fav_best")
            .selected_text(state.draft.favorite_best_photos.label())
            .width(cols[1].available_width().min(200.0))
            .show_ui(&mut cols[1], |ui| {
                for opt in [TriBool::Inherit, TriBool::True, TriBool::False] {
                    ui.selectable_value(&mut state.draft.favorite_best_photos, opt, opt.label());
                }
            });
    });

    ui.add_space(4.0);
    ui.columns(2, |cols| {
        field_label(&mut cols[0], pal, "Face Confidence (0–1)");
        cols[0].add(
            TextEdit::singleline(&mut state.draft.face_confidence)
                .hint_text("Inherit")
                .desired_width(f32::INFINITY),
        );
        field_label(&mut cols[1], pal, "Min Face Ratio (0–1)");
        cols[1].add(
            TextEdit::singleline(&mut state.draft.min_face_ratio)
                .hint_text("Inherit")
                .desired_width(f32::INFINITY),
        );
    });

    ui.add_space(4.0);
    ui.columns(2, |cols| {
        field_label(&mut cols[0], pal, "Multi-Face Confidence (0–1)");
        cols[0].add(
            TextEdit::singleline(&mut state.draft.multi_face_confidence)
                .hint_text("Inherit")
                .desired_width(f32::INFINITY),
        );
        field_label(&mut cols[1], pal, "Favorite Min Score (0–100)");
        cols[1].add(
            TextEdit::singleline(&mut state.draft.favorite_min_score)
                .hint_text("Inherit")
                .desired_width(f32::INFINITY),
        );
    });

    ui.add_space(4.0);
    field_label(
        ui,
        pal,
        "Aspect Ratios Override (comma-separated, e.g. 2:3, 3:4)",
    );
    ui.add(
        TextEdit::singleline(&mut state.draft.aspect_ratios)
            .hint_text("Inherit global ratios")
            .desired_width(f32::INFINITY),
    );
}

fn render_sino_lookup_card(
    ui: &mut Ui,
    pal: &Palette,
    state: &mut AlbumsViewState,
    worker: &StudioWorker,
) {
    card_frame(pal).show(ui, |ui| {
        ui.horizontal(|ui| {
            card_header(
                ui,
                pal,
                "Sino-Vietnamese Lookup",
                Some("Offline Han <-> Hán-Việt name dictionary"),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                segmented_track(ui, pal, |ui| {
                    if segmented_tab(
                        ui,
                        pal,
                        state.tools.sino_dir == SinoDirection::VietToHan,
                        "Việt → Han",
                    ) {
                        state.tools.sino_dir = SinoDirection::VietToHan;
                    }
                    if segmented_tab(
                        ui,
                        pal,
                        state.tools.sino_dir == SinoDirection::HanToViet,
                        "Han → Việt",
                    ) {
                        state.tools.sino_dir = SinoDirection::HanToViet;
                    }
                });
            });
        });
        subtle_divider(ui, pal);

        let is_reverse = state.tools.sino_dir == SinoDirection::VietToHan;
        ui.horizontal(|ui| {
            let hint = if is_reverse {
                "Enter Hán-Việt, e.g. han viet"
            } else {
                "Enter Han name, e.g. 示例艺人"
            };
            let edit = ui.add(
                TextEdit::singleline(&mut state.tools.sino_query)
                    .hint_text(hint)
                    .desired_width(210.0),
            );
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));

            if is_reverse {
                ComboBox::from_id_salt("sino_han_script")
                    .selected_text(match state.tools.han_mode {
                        HanMode::Simp => "Simp",
                        HanMode::Trad => "Trad",
                    })
                    .width(66.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut state.tools.han_mode, HanMode::Simp, "Simp");
                        ui.selectable_value(&mut state.tools.han_mode, HanMode::Trad, "Trad");
                    });
            }

            let btn_lbl = if state.tools.sino_busy {
                "Looking up..."
            } else {
                "Lookup (↵)"
            };
            if (ui
                .add_enabled(!state.tools.sino_busy, primary_button(pal, btn_lbl))
                .clicked()
                || enter)
                && !state.tools.sino_query.trim().is_empty()
            {
                state.tools.sino_seq = state.tools.sino_seq.wrapping_add(1);
                state.tools.sino_busy = true;
                state.tools.sino_error = None;
                worker.lookup_sino(
                    state.tools.sino_seq,
                    SinoTarget::AlbumsCard,
                    SinoLookupReq {
                        text: state.tools.sino_query.trim().to_owned(),
                        reverse: is_reverse,
                        hanmode: is_reverse.then_some(state.tools.han_mode),
                    },
                );
            }
        });

        if let Some(ref err) = state.tools.sino_error {
            ui.label(RichText::new(err).color(pal.danger).size(11.5));
        }
        if let Some(res) = state.tools.sino_result.clone() {
            ui.add_space(6.0);
            render_sino_result_box(ui, pal, state, &res);
        }
    });
}

fn render_sino_result_box(
    ui: &mut Ui,
    pal: &Palette,
    state: &mut AlbumsViewState,
    res: &SinoLookupRespDto,
) {
    subtle_frame(pal).show(ui, |ui| match res {
        SinoLookupRespDto::Forward(fwd) => {
            ui.horizontal(|ui| {
                ui.label(RichText::new(&fwd.text).strong().size(13.5).color(pal.ink));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(primary_button(pal, "Apply Name").small()).clicked() {
                        state.draft.name.clone_from(&fwd.text);
                        if state.draft.han.trim().is_empty() {
                            state.draft.han.clone_from(&fwd.input);
                        }
                    }
                });
            });
            if !fwd.unmatched.is_empty() {
                ui.label(
                    RichText::new(format!("Unmatched: {}", fwd.unmatched.join(", ")))
                        .size(11.0)
                        .color(pal.warn),
                );
            }
        }
        SinoLookupRespDto::Reverse(rev) => {
            ui.label(
                RichText::new("Click any Han character to append to Han Name:")
                    .size(11.0)
                    .color(pal.ink_3),
            );
            for tok in &rev.result {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!("{}:", tok.syllable))
                            .monospace()
                            .strong(),
                    );
                    for ch in tok.candidates.iter().take(HAN_CANDIDATE_BUTTON_LIMIT) {
                        if ui.small_button(ch).clicked() {
                            state.draft.han.push_str(ch);
                        }
                    }
                });
            }
            if !rev.unmatched.is_empty() {
                ui.label(
                    RichText::new(format!("Unmatched: {}", rev.unmatched.join(", ")))
                        .size(11.0)
                        .color(pal.warn),
                );
            }
        }
    });
}

fn render_uid_finder_card(
    ui: &mut Ui,
    pal: &Palette,
    state: &mut AlbumsViewState,
    min_inner_h: f32,
    worker: &StudioWorker,
) {
    let draft_uids: HashSet<String> = split_comma_tokens(&state.draft.uids_text)
        .into_iter()
        .collect();

    card_frame(pal).show(ui, |ui| {
        ui.set_min_height(min_inner_h);
        ui.horizontal(|ui| {
            card_header(
                ui,
                pal,
                "Weibo UID Finder",
                Some("Resolve official accounts and studio UIDs"),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                ui.checkbox(&mut state.tools.uid_org_only, "Org Only");
            });
        });
        subtle_divider(ui, pal);

        ui.horizontal(|ui| {
            let edit = ui.add(
                TextEdit::singleline(&mut state.tools.uid_query)
                    .hint_text("Search Weibo name or numeric UID...")
                    .desired_width(230.0),
            );
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            let lbl = if state.tools.uid_busy {
                "Searching..."
            } else {
                "Search (↵)"
            };
            if (ui
                .add_enabled(!state.tools.uid_busy, primary_button(pal, lbl))
                .clicked()
                || enter)
                && !state.tools.uid_query.trim().is_empty()
            {
                let q = state.tools.uid_query.trim().to_owned();
                let is_numeric = q.bytes().all(|b| b.is_ascii_digit());
                state.tools.uid_seq = state.tools.uid_seq.wrapping_add(1);
                state.tools.uid_busy = true;
                state.tools.uid_error = None;
                worker.lookup_find_uid(
                    state.tools.uid_seq,
                    FindUidReq {
                        query: (!is_numeric).then_some(q.clone()),
                        uid: is_numeric.then_some(q),
                        org_only: state.tools.uid_org_only,
                        limit: DEFAULT_FIND_UID_LIMIT,
                    },
                );
            }
        });

        if let Some(ref err) = state.tools.uid_error {
            ui.label(RichText::new(err).color(pal.danger).size(11.5));
        }

        if let Some(ref resp) = state.tools.uid_result {
            ui.add_space(6.0);
            for e in &resp.errors {
                ui.label(
                    RichText::new(format!("{}: {}", e.target, e.error))
                        .size(11.0)
                        .color(pal.warn),
                );
            }
            if resp.users.is_empty() && resp.errors.is_empty() {
                ui.label(RichText::new("No users found for this query.").color(pal.ink_3));
            } else {
                ScrollArea::vertical()
                    .id_salt("curate_uid_finder_scroll")
                    .max_height(230.0)
                    .show(ui, |ui| {
                        for u in &resp.users {
                            subtle_frame(pal).show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(&u.screen_name).strong().color(pal.ink));
                                    if let Some(ref alb) = u.album {
                                        tone_badge(ui, pal, Tone::Info, alb);
                                    }
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if draft_uids.contains(&u.uid) {
                                                tone_badge(
                                                    ui,
                                                    pal,
                                                    Tone::Ok,
                                                    &format!("{CHECK} Added"),
                                                );
                                            } else if ui.small_button("+ Add UID").clicked() {
                                                state.draft.append_uid(&u.uid);
                                            }
                                        },
                                    );
                                });
                                ui.label(
                                    RichText::new(format!(
                                        "{} · {} followers{}",
                                        u.uid,
                                        format_u64(u.followers_count),
                                        if u.following { " · following" } else { "" }
                                    ))
                                    .monospace()
                                    .size(11.0)
                                    .color(pal.ink_3),
                                );
                                if !u.verified_reason.is_empty() {
                                    ui.label(
                                        RichText::new(&u.verified_reason)
                                            .size(11.0)
                                            .color(pal.ink_2),
                                    );
                                }
                            });
                            ui.add_space(4.0);
                        }
                    });
            }
        }
    });
}
