//! `Photo Loupe` modal (`mw1024` preview, `PhotoDetail` ledger, Weibo link, `ArrowLeft`/`ArrowRight`).

use egui::{
    Align, Color32, Context, CornerRadius, Grid, Id, Key, Layout, Modal, RichText, ScrollArea,
    Sense, Stroke, StrokeKind, Ui, vec2,
};
use w2g_core::net::sina_cdn::ThumbSize;
use w2g_db::queries::{PhotoDetail, PhotoItem};

use crate::cli::photo::format_weibo_url;
use crate::desktop::ui::fonts::{self, ARROW_UP_RIGHT, CARET_LEFT, CARET_RIGHT, STAR, X};
use crate::desktop::ui::formatters::{
    Tone, format_bytes_i64, format_db_stamp, format_weibo_stamp, status_meta,
};
use crate::desktop::ui::media_tile::{
    TextureMode, TextureSlotCtx, paint_skeleton, render_texture_slot,
};
use crate::desktop::ui::texture_cache::{StudioTextureCache, grid_key};
use crate::desktop::ui::theme::{
    CONTROL_H, Palette, eyebrow_label, subtle_divider, subtle_frame, tone_badge,
};
use crate::desktop::ui::thumb_loader::{ThumbJobSource, ThumbPriority};
use crate::desktop::ui::worker::{CoverPickOrigin, DataCommand, StudioWorker};

/// Chars of a copyable grid value shown inline; full value on hover/copy.
const GRID_VALUE_PREVIEW_CHARS: usize = 22;

/// State for the `Photo Loupe` single-photo inspection modal.
#[derive(Debug, Default)]
pub(crate) struct PhotoLoupeState {
    pub(crate) open: bool,
    pub(crate) target: Option<(String, String)>,
    pub(crate) detail_seq: u64,
    pub(crate) loading: bool,
    pub(crate) detail: Option<PhotoDetail>,
    pub(crate) error: Option<String>,
    /// A cover pick of this loupe is waiting for its `CoverPicked` result.
    cover_picking: bool,
    /// Last cover pick result of this session, keyed by `pid`.
    cover_pick: Option<(String, Result<(), String>)>,
}

impl PhotoLoupeState {
    pub(crate) fn open_photo(&mut self, uid: String, pid: String, worker: &StudioWorker) {
        self.open = true;
        self.detail_seq = self.detail_seq.wrapping_add(1);
        self.loading = true;
        self.detail = None;
        self.error = None;
        self.cover_picking = false;
        self.cover_pick = None;
        self.target = Some((uid.clone(), pid.clone()));
        worker.send(DataCommand::LoadPhotoDetail {
            seq: self.detail_seq,
            uid,
            pid,
        });
    }

    pub(crate) fn close(&mut self) {
        self.open = false;
        self.target = None;
        self.detail = None;
        self.error = None;
        self.loading = false;
        self.cover_picking = false;
        self.cover_pick = None;
    }

    /// Record the outcome of a cover pick when it belongs to the photo on screen.
    pub(crate) fn cover_pick_done(&mut self, pid: &str, result: Result<(), String>) {
        if self.target.as_ref().is_some_and(|(_, p)| p == pid) {
            self.cover_picking = false;
            self.cover_pick = Some((pid.to_owned(), result));
        }
    }

    pub(crate) fn apply_loaded(&mut self, seq: u64, result: Result<Option<PhotoDetail>, String>) {
        if seq != self.detail_seq {
            return;
        }
        self.loading = false;
        match result {
            Ok(Some(d)) => {
                self.detail = Some(d);
                self.error = None;
            }
            Ok(None) => {
                self.detail = None;
                self.error = Some("Photo record not found in state database.".to_owned());
            }
            Err(err) => {
                self.detail = None;
                self.error = Some(err);
            }
        }
    }
}

/// Render the `Photo Loupe` modal and handle `ArrowLeft`/`ArrowRight` navigation.
pub(crate) fn render_photo_loupe(
    ctx: &Context,
    state: &mut PhotoLoupeState,
    page_items: &[PhotoItem],
    textures: &mut StudioTextureCache,
    worker: &StudioWorker,
) {
    if !state.open {
        return;
    }
    let Some((account_uid, photo_id)) = state.target.clone() else {
        state.close();
        return;
    };

    let cur_idx = page_items
        .iter()
        .position(|p| p.uid == account_uid && p.pid == photo_id);
    let prev_item = cur_idx
        .and_then(|idx| idx.checked_sub(1))
        .and_then(|i| page_items.get(i))
        .map(|p| (p.uid.clone(), p.pid.clone()));
    let next_item = cur_idx
        .and_then(|idx| page_items.get(idx + 1))
        .map(|p| (p.uid.clone(), p.pid.clone()));

    let mut step_to = if ctx.egui_wants_keyboard_input() {
        None
    } else if ctx.input(|i| i.key_pressed(Key::ArrowLeft)) {
        prev_item.clone()
    } else if ctx.input(|i| i.key_pressed(Key::ArrowRight)) {
        next_item.clone()
    } else {
        None
    };
    let mut close_clicked = false;
    let mut pick_clicked = false;

    let modal_resp = Modal::new(Id::unique("studio_photo_loupe")).show(ctx, |ui| {
        let pal = Palette::for_ui(ui);
        let max_w = (ctx.content_rect().width() - 48.0).max(640.0);
        ui.set_width(1280.0_f32.min(max_w));

        render_loupe_header(
            ui,
            &pal,
            state,
            &account_uid,
            &photo_id,
            &mut close_clicked,
            &mut pick_clicked,
        );
        subtle_divider(ui, &pal);

        // A grid item already has the CDN extension and dimensions while the ledger loads.
        let item = state
            .detail
            .as_ref()
            .map(|d| &d.item)
            .or_else(|| cur_idx.and_then(|idx| page_items.get(idx)));

        ui.horizontal(|ui| {
            let gap = ui.spacing().item_spacing.x;
            let col_w = ui.available_width() - gap;
            let left_w = col_w * 0.46;
            let stage_h = (ctx.content_rect().height() - 140.0).clamp(320.0, 680.0);
            ui.allocate_ui_with_layout(vec2(left_w, stage_h), Layout::top_down(Align::Min), |ui| {
                ui.set_min_size(vec2(left_w, stage_h));
                if let Some(item) = item {
                    render_preview_stage(
                        ui,
                        &pal,
                        PreviewStageCtx {
                            item,
                            prev_item: prev_item.as_ref(),
                            next_item: next_item.as_ref(),
                            textures,
                            worker,
                            step_to: &mut step_to,
                        },
                    );
                } else if state.loading {
                    paint_skeleton(ui.painter(), &pal, ui.available_rect_before_wrap());
                }
            });
            ui.allocate_ui_with_layout(
                vec2(col_w - left_w, stage_h),
                Layout::top_down(Align::Min),
                |ui| {
                    if let Some(detail) = &state.detail {
                        render_detail_ledger(ui, &pal, detail);
                    } else if let Some(err) = &state.error {
                        ui.label(
                            RichText::new(format!("Failed to load photo metadata: {err}"))
                                .color(pal.danger),
                        );
                    } else {
                        for (width, height) in
                            [(1.0, 68.0), (0.55, 14.0), (0.82, 14.0), (0.7, 14.0)]
                        {
                            let (rect, _) = ui.allocate_exact_size(
                                vec2(ui.available_width() * width, height),
                                Sense::hover(),
                            );
                            paint_skeleton(ui.painter(), &pal, rect);
                            ui.add_space(6.0);
                        }
                    }
                },
            );
        });
    });

    if modal_resp.backdrop_response.clicked() || close_clicked {
        state.close();
    } else if pick_clicked {
        state.cover_picking = true;
        state.cover_pick = None;
        worker.send(DataCommand::PickCover {
            uid: account_uid,
            pid: photo_id,
            origin: CoverPickOrigin::Loupe,
        });
    } else if let Some((u, p)) = step_to {
        state.open_photo(u, p, worker);
        ctx.request_repaint();
    }
}

fn render_loupe_header(
    ui: &mut Ui,
    pal: &Palette,
    state: &PhotoLoupeState,
    account_uid: &str,
    photo_id: &str,
    close_clicked: &mut bool,
    pick_clicked: &mut bool,
) {
    let mut cover_error = None;
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), CONTROL_H),
        Layout::right_to_left(Align::Center),
        |ui| {
            if ui.button(format!("{X} Close (Esc)")).clicked() {
                *close_clicked = true;
            }
            if let Some(ref d) = state.detail
                && let Some(ref album) = d.item.album_name
            {
                let has_key = d.media_key.as_deref().is_some_and(|k| !k.trim().is_empty());
                let can_cover = d.item.status == "uploaded" && has_key;
                let pick_state = state
                    .cover_pick
                    .as_ref()
                    .filter(|(pid, _)| pid == &d.item.pid)
                    .map(|(_, result)| result);
                let label = if state.cover_picking {
                    "Setting cover…"
                } else {
                    "Set as cover"
                };
                let resp =
                    ui.add_enabled(can_cover && !state.cover_picking, egui::Button::new(label));
                let resp = if can_cover {
                    resp.on_hover_text(format!("Set as the cover of {album}"))
                } else if has_key {
                    resp.on_disabled_hover_text("Only uploaded photos can be an album cover")
                } else {
                    resp.on_disabled_hover_text(
                        "This photo has no media key in state.sqlite3 yet; run a sync to record it",
                    )
                };
                if resp.clicked() {
                    *pick_clicked = true;
                }
                match pick_state {
                    Some(Ok(())) => tone_badge(ui, pal, Tone::Ok, "Cover picked"),
                    Some(Err(err)) => cover_error = Some(err),
                    None => {}
                }
            }
            let (title, subtitle) = if let Some(d) = &state.detail {
                if d.item.live_video_url.is_some() {
                    let label = if d.item.live_embedded != 0 {
                        "LIVE Muxed"
                    } else {
                        "LIVE Clip"
                    };
                    tone_badge(ui, pal, Tone::Info, label);
                }
                if d.item.is_favorite == 1 {
                    tone_badge(ui, pal, Tone::Accent, &format!("{STAR} Favorite"));
                }
                let meta = status_meta(&d.item.status);
                tone_badge(ui, pal, meta.tone, &meta.label);
                let sub = format!(
                    "{} · {}",
                    d.item.album_name.as_deref().unwrap_or("Unassigned"),
                    d.screen_name.as_deref().unwrap_or(&d.item.uid)
                );
                (
                    d.item.filename.as_deref().unwrap_or(photo_id),
                    RichText::new(sub).small(),
                )
            } else {
                (
                    photo_id,
                    RichText::new(format!("UID {account_uid} · PID {photo_id}")).monospace(),
                )
            };
            ui.vertical(|ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.add(egui::Label::new(RichText::new(title).heading().color(pal.ink)).truncate());
                ui.add(egui::Label::new(subtitle.color(pal.ink_3)).truncate());
            });
        },
    );
    if let Some(err) = cover_error {
        ui.add(egui::Label::new(RichText::new(err).small().color(pal.danger)).truncate());
    }
}

/// Preview stage inputs: the selected item, page neighbours, shared services, and pending step.
struct PreviewStageCtx<'a> {
    item: &'a PhotoItem,
    prev_item: Option<&'a (String, String)>,
    next_item: Option<&'a (String, String)>,
    textures: &'a mut StudioTextureCache,
    worker: &'a StudioWorker,
    step_to: &'a mut Option<(String, String)>,
}

fn render_preview_stage(ui: &mut Ui, pal: &Palette, ctx: PreviewStageCtx<'_>) {
    let PreviewStageCtx {
        item,
        prev_item,
        next_item,
        textures,
        worker,
        step_to,
    } = ctx;
    let stage_w = ui.available_width().max(260.0);
    let has_nav = prev_item.is_some() || next_item.is_some();
    let nav_h = if has_nav { CONTROL_H + 8.0 } else { 0.0 };
    let max_h = (ui.available_height() - nav_h).max(180.0);
    let (src_w, src_h) = item
        .width
        .zip(item.height)
        .filter(|(w, h)| *w > 0 && *h > 0)
        .unwrap_or((3, 4));
    let scale = (stage_w / src_w as f32).min(max_h / src_h as f32);
    let size = vec2(src_w as f32 * scale, src_h as f32 * scale);

    ui.vertical_centered(|ui| {
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect(
            rect,
            CornerRadius::same(8),
            Color32::TRANSPARENT,
            Stroke::new(1.0, pal.line),
            StrokeKind::Inside,
        );

        let preview_key = format!("preview:{}:{}", item.uid, item.pid);
        render_texture_slot(
            TextureSlotCtx {
                painter: &painter,
                draw_rect: rect.shrink(1.0),
                tex_key: preview_key,
                pal,
                priority: ThumbPriority::Loupe,
                failed: "Preview unavailable from Sina CDN",
                textures,
                worker,
                mode: TextureMode::Loupe {
                    grid_key: grid_key(&item.uid, &item.pid),
                },
            },
            || ThumbJobSource {
                size: ThumbSize::Preview,
                pid: item.pid.clone(),
                ext: Some(item.ext.clone()),
            },
        );
    });

    if has_nav {
        ui.add_space(8.0);
        ui.vertical_centered(|ui| {
            ui.allocate_ui(vec2(size.x.max(320.0).min(stage_w), CONTROL_H), |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            prev_item.is_some(),
                            egui::Button::new(format!("{CARET_LEFT} Previous (←)")),
                        )
                        .clicked()
                        && let Some(p) = prev_item
                    {
                        *step_to = Some(p.clone());
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                next_item.is_some(),
                                egui::Button::new(format!("Next (→) {CARET_RIGHT}")),
                            )
                            .clicked()
                            && let Some(n) = next_item
                        {
                            *step_to = Some(n.clone());
                        }
                    });
                });
            });
        });
    }
}

fn render_detail_ledger(ui: &mut Ui, pal: &Palette, detail: &PhotoDetail) {
    ScrollArea::vertical()
        .id_salt("loupe_detail_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.columns(2, |cols| {
                subtle_frame(pal).show(&mut cols[0], |ui| {
                    eyebrow_label(ui, pal, "PHOTO SCORE");
                    ui.label(
                        RichText::new(format!("{:.1}", detail.item.photo_score))
                            .font(fonts::title())
                            .strong()
                            .color(pal.accent),
                    );
                });
                subtle_frame(pal).show(&mut cols[1], |ui| {
                    eyebrow_label(ui, pal, "YUNET FACE");
                    let fc = detail
                        .item
                        .face_confidence
                        .map_or_else(|| "—".to_owned(), |v| format!("{:.1}%", v * 100.0));
                    let count_sfx = detail
                        .face_count
                        .map_or_else(String::new, |n| format!(" ({n})"));
                    ui.label(
                        RichText::new(format!("{fc}{count_sfx}"))
                            .font(fonts::title())
                            .strong()
                            .color(pal.ink),
                    );
                });
            });

            ui.add_space(8.0);
            render_detail_metadata_box(ui, pal, detail);

            if let Some(ref last_err) = detail.item.last_error {
                ui.add_space(8.0);
                subtle_frame(pal)
                    .fill(pal.danger_soft)
                    .stroke(Stroke::new(1.0, pal.danger.gamma_multiply(0.5)))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(format!("Last Error (attempt {})", detail.item.attempts))
                                .strong()
                                .color(pal.danger),
                        );
                        ui.label(RichText::new(last_err).monospace().color(pal.danger));
                    });
            }

            ui.add_space(8.0);
            let weibo_url = format_weibo_url(detail);
            subtle_frame(pal).show(ui, |ui| {
                ui.horizontal(|ui| {
                    eyebrow_label(ui, pal, "WEIBO POST");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .small_button(format!("Open on Weibo {ARROW_UP_RIGHT}"))
                            .clicked()
                        {
                            let _ = webbrowser::open(&weibo_url);
                        }
                    });
                });
                if let Some(ref content) = detail.post_content
                    && !content.trim().is_empty()
                {
                    ui.add_space(4.0);
                    ui.label(RichText::new(content).small().color(pal.ink));
                }
            });
        });
}

fn render_detail_metadata_box(ui: &mut Ui, pal: &Palette, detail: &PhotoDetail) {
    subtle_frame(pal).show(ui, |ui| {
        eyebrow_label(ui, pal, "METADATA LEDGER");
        ui.add_space(4.0);
        let dims = match (detail.item.width, detail.item.height) {
            (Some(w), Some(h)) => format!("{w} × {h}"),
            _ => "—".to_owned(),
        };
        let cap_status = if detail.item.caption_status.is_empty() {
            "pending"
        } else {
            detail.item.caption_status.as_str()
        };
        Grid::new("loupe_metadata_grid")
            .num_columns(2)
            .spacing([12.0, 5.0])
            .show(ui, |ui| {
                ledger_grid_row(
                    ui,
                    pal,
                    "Dimensions",
                    &format!("{dims} · {}", format_bytes_i64(detail.item.final_bytes)),
                );
                ledger_grid_row(
                    ui,
                    pal,
                    "Taken (UTC+8)",
                    &format_weibo_stamp(detail.item.taken_at.as_deref()),
                );
                ledger_grid_row(
                    ui,
                    pal,
                    "Uploaded (local)",
                    &format_db_stamp(detail.item.uploaded_at.as_deref()),
                );
                ledger_grid_row(
                    ui,
                    pal,
                    "Post Frame",
                    &format!(
                        "{} / {} ({})",
                        detail.item.pic_idx, detail.item.total_pics, detail.item.ext
                    ),
                );
                ledger_grid_row(
                    ui,
                    pal,
                    "Caption",
                    &format!("{cap_status} ({} attempts)", detail.caption_attempts),
                );
                ledger_grid_row(ui, pal, "pHash", detail.phash.as_deref().unwrap_or("—"));
                copyable_grid_row(ui, pal, "PID", &detail.item.pid);
                copyable_grid_row(ui, pal, "Post ID", &detail.item.post_id);
                if let Some(ref mk) = detail.media_key {
                    copyable_grid_row(ui, pal, "Media Key", mk);
                }
            });
    });
}

fn ledger_grid_row(ui: &mut Ui, pal: &Palette, label: &str, value: &str) {
    ui.label(RichText::new(label).small().color(pal.ink_3));
    ui.label(RichText::new(value).monospace().color(pal.ink));
    ui.end_row();
}

fn copyable_grid_row(ui: &mut Ui, pal: &Palette, label: &str, value: &str) {
    ui.label(RichText::new(label).small().color(pal.ink_3));
    ui.horizontal(|ui| {
        let short: String = value.chars().take(GRID_VALUE_PREVIEW_CHARS).collect();
        ui.label(RichText::new(short).monospace().color(pal.ink))
            .on_hover_text(value);
        if ui.small_button("Copy").clicked() {
            ui.ctx().copy_text(value.to_owned());
        }
    });
    ui.end_row();
}
