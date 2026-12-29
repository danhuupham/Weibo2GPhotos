use super::COVER_PAGE_SIZE;
use crate::{AlbumsPane, album_read_status, button};
use gpui::prelude::*;
use gpui::{
    Context, Div, ElementId, ObjectFit, RenderImage, Role, SharedString, Stateful, Window, div,
    img, px, size,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::skeleton::Skeleton;
use gpui_component::tooltip::Tooltip;
use gpui_component::{
    ActiveTheme as _, Disableable as _, ElementExt as _, Icon, IconName, Selectable as _,
    Sizable as _,
};
use std::sync::Arc;
use w2g_db::records::CoverSlotKey;
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::theme::{media_selection_mark, paint_scope, recessed_well_surface};
use w2g_sync::maint::cover_picker::{COVER_CELL_LIMIT, PickerAlbum, PickerCell};

impl AlbumsPane {
    pub(crate) fn render_covers(
        &self,
        compact: bool,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let current = self.covers.current();
        let gallery = current.filter(|album| !album.cells.is_empty());
        let (page, total_pages, visible) =
            current.map_or((0, 1, &[][..]), |album| self.covers.page_slice(album));
        let pagination = self.render_cover_pagination(page, total_pages, cx);
        let current_cover =
            current.and_then(|album| self.render_current_cover_pill(album, visible, cx));
        let prior = self.covers.grid_size;
        let stage = self.stage_scroll.clone();
        let budget = prior.unwrap_or_else(|| stage.bounds().size);
        let available = (f32::from(budget.width), f32::from(budget.height));
        let pane = cx.weak_entity();
        let grid = div()
            .relative()
            .w_full()
            .on_prepaint(move |bounds, _, cx| {
                // Sample below the actual target strip, in unscrolled coordinates.
                let height = stage.bounds().bottom() - bounds.top() + stage.offset().y;
                let measured = size(bounds.size.width, height.max(px(0.)));
                if prior != Some(measured) {
                    cx.defer(move |cx| {
                        let _ = pane.update(cx, |pane, cx| {
                            if pane.covers.grid_size == prior {
                                pane.covers.grid_size = Some(measured);
                                cx.notify();
                            }
                        });
                    });
                }
            })
            .child(if let Some(album) = gallery {
                self.render_cover_grid(album, visible, available, cx)
            } else if self.reading_first_binding() && !self.creating && self.selected.is_some() {
                cover_grid_placeholder(available, cx)
            } else {
                self.render_cover_empty(cx)
            });
        div()
            .relative()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            // Leave focus clearance when the saved-cover shortcut crowds a full compact page.
            .when(
                compact && current_cover.is_some() && visible.len() == COVER_PAGE_SIZE,
                |body| {
                    body.min_h(self.stage_scroll.bounds().size.height + window.rem_size() * 0.25)
                },
            )
            .when(
                (self.loading || self.covers.loading) && self.covers.focused.album_num.is_some(),
                |body| {
                    body.child(
                        album_read_status("cover-refresh-loading", tr("Loading cover candidates…"))
                            .absolute()
                            .size_1(),
                    )
                },
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .min_h_8()
                    .items_center()
                    .gap_x_2()
                    .gap_y_1()
                    .child(self.render_cover_targets(compact, cx))
                    .when_some(current_cover, ParentElement::child)
                    .child(self.render_cover_binding_badge(cx))
                    .when_some(pagination, ParentElement::child),
            )
            .child(grid)
    }

    fn render_cover_pagination(
        &self,
        page: usize,
        total_pages: usize,
        cx: &mut Context<'_, Self>,
    ) -> Option<Div> {
        if total_pages <= 1 {
            return None;
        }
        let prev_page = page.saturating_sub(1);
        let next_page = (page + 1).min(total_pages - 1);
        let enabled = !self.cover_review_open();
        let prev_enabled = enabled && page > 0;
        let next_enabled = enabled && page + 1 < total_pages;
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .ml_auto()
                // Keep Next clear of the stage scrollbar's hit area.
                .mr_3()
                .child(
                    div()
                        .id("cover-page-summary")
                        .debug_selector(|| "cover-page-summary".to_owned())
                        .role(Role::Status)
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(message("Page {} of {}", &[&(page + 1), &total_pages])),
                )
                .child(
                    Button::new("cover-page-prev")
                        .small()
                        .icon(IconName::ChevronLeft)
                        .accessibility_label(tr("Previous"))
                        .tooltip(tr("Previous"))
                        .disabled(!prev_enabled)
                        .when(!prev_enabled, |item| item.role(Role::Label).tab_stop(false))
                        .debug_selector(|| "cover-page-prev".to_owned())
                        .when(prev_enabled, |item| {
                            item.on_click(cx.listener(move |pane, _, _, cx| {
                                pane.set_cover_page(prev_page, cx);
                            }))
                        }),
                )
                .child(
                    Button::new("cover-page-next")
                        .small()
                        .icon(IconName::ChevronRight)
                        .accessibility_label(tr("Next"))
                        .tooltip(tr("Next"))
                        .disabled(!next_enabled)
                        .when(!next_enabled, |item| item.role(Role::Label).tab_stop(false))
                        .debug_selector(|| "cover-page-next".to_owned())
                        .when(next_enabled, |item| {
                            item.on_click(cx.listener(move |pane, _, _, cx| {
                                pane.set_cover_page(next_page, cx);
                            }))
                        }),
                ),
        )
    }

    fn render_current_cover_pill(
        &self,
        album: &PickerAlbum,
        visible_cells: &[PickerCell],
        cx: &mut Context<'_, Self>,
    ) -> Option<Stateful<Div>> {
        let saved = album.cover_cell.as_ref()?;
        if visible_cells
            .iter()
            .any(|cell| cell_matches_saved_cover(album, cell))
        {
            return None;
        }
        let saved_rank = album
            .cells
            .iter()
            .position(|cell| cell_matches_saved_cover(album, cell));
        let jump_page = saved_rank.map(|rank_idx| rank_idx / COVER_PAGE_SIZE);
        let thumbnail = self.covers.thumbnails.get(&saved.pid);
        let unavailable = matches!(thumbnail, Some(None));
        let (pill_label, caption) =
            current_cover_pill_labels(album.cells.len(), &saved.pid, saved_rank, unavailable);
        let tooltip_caption = SharedString::from(caption.clone());
        let tooltip_image = thumbnail.and_then(|entry| entry.as_ref().map(Arc::clone));
        let content = div()
            .flex()
            .items_center()
            .gap_1p5()
            .child(
                div()
                    .debug_selector(|| "cover-current-saved-preview".to_owned())
                    .size_5()
                    .flex_none()
                    .overflow_hidden()
                    .rounded_sm()
                    .border_1()
                    .border_color(cx.theme().primary)
                    .bg(cx.theme().muted)
                    .child(current_cover_thumbnail(thumbnail, cx)),
            )
            .child(
                div()
                    .debug_selector(|| "cover-picked-badge".to_owned())
                    .flex_none()
                    .text_color(cx.theme().primary)
                    .child(Icon::new(IconName::Check).size_3()),
            )
            .child(
                div()
                    .text_xs()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(cx.theme().foreground)
                    .whitespace_nowrap()
                    .child(pill_label),
            );
        let pill = if let Some(target_page) = jump_page {
            let enabled = !self.cover_review_open();
            Button::new("cover-jump-saved")
                .compact()
                .h_7()
                .selected(true)
                .disabled(!enabled)
                .when(!enabled, |pill| pill.role(Role::Label).tab_stop(false))
                .accessibility_label(caption)
                .debug_selector(|| "cover-jump-saved".to_owned())
                .when(enabled, |pill| {
                    pill.on_click(cx.listener(move |pane, _, _, cx| {
                        pane.set_cover_page(target_page, cx);
                    }))
                })
                .child(content)
                .into_any_element()
        } else {
            div()
                .id("cover-current-saved")
                .debug_selector(|| "cover-current-saved".to_owned())
                .role(Role::Status)
                .aria_label(caption)
                .flex()
                .items_center()
                .h_7()
                .px_1p5()
                .rounded_md()
                .border_1()
                .border_color(cx.theme().primary)
                .bg(cx.theme().list_active)
                .child(content)
                .into_any_element()
        };
        Some(
            div()
                .id("cover-current-saved-host")
                .when(jump_page.is_some(), |wrap| {
                    wrap.debug_selector(|| "cover-current-saved".to_owned())
                })
                .tooltip(move |window, cx| {
                    current_cover_tooltip(
                        tooltip_image.clone(),
                        tooltip_caption.clone(),
                        window,
                        cx,
                    )
                })
                .child(pill),
        )
    }

    fn render_cover_targets(&self, compact: bool, cx: &mut Context<'_, Self>) -> Div {
        let reviewing = self.cover_review_open();
        div()
            .flex()
            .flex_wrap()
            .gap_1()
            .max_w_full()
            .when(self.reading_first_binding(), |row| {
                // Reserve one target row at the active text size until the bindings arrive.
                row.child(div().h_7().invisible())
            })
            .children(
                self.covers
                    .focused
                    .targets()
                    .enumerate()
                    .map(|(idx, entry)| {
                        let year = entry.start_year;
                        let label = if year == i32::MIN {
                            tr("Main").to_owned()
                        } else if year == entry.end_year {
                            year.to_string()
                        } else {
                            format!("{year}–{}", entry.end_year)
                        };
                        let picked_label =
                            entry.picked.then(|| message("{} · local pick", &[&label]));
                        let active = self.covers.target == Some(year);
                        button(
                            ("cover-target", idx),
                            label,
                            !reviewing && !self.covers.picking,
                            active,
                            cx,
                            move |pane, _, cx| pane.set_cover_target(year, cx),
                        )
                        .small()
                        .h_7()
                        .when_some(picked_label, |item, label| {
                            if compact {
                                item.icon(IconName::Check)
                                    .accessibility_label(label.clone())
                                    .tooltip(label)
                            } else {
                                item.label(label)
                            }
                        })
                        .debug_selector(move || format!("cover-target-{idx}"))
                        .when_else(
                            reviewing,
                            |item| item.role(Role::Label).tab_stop(false),
                            |item| item.toggled(active),
                        )
                    }),
            )
    }

    fn render_cover_empty(&self, cx: &mut Context<'_, Self>) -> Div {
        let card = if self.is_settled_empty_library() {
            div()
                .id("album-cover-status")
                .role(Role::Status)
                .rounded_lg()
                .border_1()
                .border_color(cx.theme().border)
                .child(self.render_empty_library_cta(cx))
        } else if self.creating || self.selected.is_none() {
            div()
                .id("album-cover-status")
                .role(Role::Status)
                .rounded_lg()
                .border_1()
                .border_color(cx.theme().border)
                .child(w2g_studio_core::theme::empty_state(
                    IconName::FolderOpen,
                    tr("No album selected"),
                    tr("Choose a saved album from the library to view its cover candidates."),
                    cx,
                ))
        } else if let Some(error) = &self.covers.focus_error {
            use gpui_component::empty::{
                Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyMediaVariant, EmptyTitle,
            };
            div()
                .id("album-cover-status")
                .role(Role::Status)
                .rounded_lg()
                .border_1()
                .border_color(cx.theme().border)
                .child(
                    Empty::new().flex_none().py_6().header(
                        EmptyHeader::new()
                            .media(
                                EmptyMedia::new()
                                    .with_variant(EmptyMediaVariant::Icon)
                                    .bg(cx.theme().secondary)
                                    .text_color(cx.theme().danger)
                                    .child(IconName::TriangleAlert),
                            )
                            .title(
                                EmptyTitle::new().child(tr("Cover candidates could not be read")),
                            )
                            .description(
                                EmptyDescription::new()
                                    .text_color(cx.theme().danger)
                                    .child(error.clone()),
                            ),
                    ),
                )
        } else {
            div()
                .id("album-cover-status")
                .role(Role::Status)
                .rounded_lg()
                .border_1()
                .border_color(cx.theme().border)
                .child(w2g_studio_core::theme::empty_state(
                    IconName::GalleryVerticalEnd,
                    tr("No uploaded cover candidates"),
                    tr(
                        "Uploaded photos with a saved media key can be picked here. You can check this album in Photos.",
                    ),
                    cx,
                ))
        };
        div().child(card)
    }

    fn render_cover_grid(
        &self,
        album: &PickerAlbum,
        visible_cells: &[PickerCell],
        available: (f32, f32),
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let expected_slot = CoverSlotKey {
            album_num: album.album_num,
            start_year: album.start_year,
        };
        let (cols, tile_size) = cover_grid_metrics(available.0, available.1, visible_cells.len());
        let grid_width =
            cols as f32 * tile_size.width + cols.saturating_sub(1) as f32 * COVER_GRID_GAP;
        let pending = visible_cells
            .iter()
            .position(|cell| !self.covers.thumbnails.contains_key(&cell.pid));
        div()
            .relative()
            .w_full()
            .flex()
            .justify_center()
            .when(pending.is_some(), |outer| {
                outer.child(
                    album_read_status("cover-thumbnails-loading", tr("Loading cover candidates…"))
                        .absolute()
                        .size_1(),
                )
            })
            .child(
                div()
                    .w(px(grid_width))
                    .max_w_full()
                    .flex()
                    .flex_wrap()
                    .gap(px(COVER_GRID_GAP))
                    .children(visible_cells.iter().enumerate().map(|(idx, cell)| {
                        self.render_cover_tile(
                            album,
                            cell,
                            expected_slot,
                            tile_size,
                            pending == Some(idx),
                            cx,
                        )
                    })),
            )
    }

    fn render_cover_tile(
        &self,
        album: &PickerAlbum,
        cell: &PickerCell,
        expected_slot: CoverSlotKey,
        tile_size: gpui::Size<f32>,
        pulse: bool,
        cx: &mut Context<'_, Self>,
    ) -> gpui::AnyElement {
        let picked = cell_matches_saved_cover(album, cell);
        let reviewing = self.cover_review_open();
        let can_pick = !reviewing
            && !self.covers.picking
            && !self.covers.applying
            && !self.covers.loading
            && cell.media_key.as_ref().is_some_and(|key| !key.is_empty());
        let cell_num = cell.cell;
        // Key by target slot + photo identity so advancing shards/albums or replacing
        // cells drops stale pointer/keyboard state rather than activating another photo.
        let tile_id = cover_tile_id(expected_slot, cell);
        let focus = self.covers.tile_focus.get(&tile_id);
        let label = if picked {
            message("Cover candidate {}: local pick", &[&cell_num])
        } else {
            message("Cover candidate {}: pick locally", &[&cell_num])
        };
        let tile = div()
            .relative()
            .size_full()
            .flex_none()
            .overflow_hidden()
            .rounded_lg()
            .bg(recessed_well_surface(cx))
            .when_else(
                picked,
                |el| el.border_2().border_color(cx.theme().primary),
                |el| el.border_1().border_color(cx.theme().border).p(px(1.)),
            )
            .child(cover_candidate_preview(
                self.covers.thumbnails.get(&cell.pid),
                pulse,
                cx,
            ))
            .when(picked, |el| {
                el.child(
                    media_selection_mark(true, cx)
                        .debug_selector(|| "cover-picked-badge".to_owned())
                        .absolute()
                        .top_1p5()
                        .right_1p5(),
                )
            });
        if reviewing {
            // The open modal owns interaction and accessibility; do not expose
            // background pick controls until the exact review closes.
            return div()
                .id(tile_id)
                .debug_selector(move || format!("cover-candidate-{cell_num}"))
                .w(px(tile_size.width))
                .h(px(tile_size.height))
                .flex_none()
                .child(tile)
                .into_any_element();
        }
        let focus = focus.cloned().map(|focus| focus.tab_stop(true));
        let item = cell.clone();
        // Kit disables the existing named/toggled button during a read or
        // write while retaining its focus if it was already focused.
        Button::new(tile_id.clone())
            .when_some(focus.as_ref(), Button::track_focus)
            .disabled(!can_pick || focus.is_none())
            .ghost()
            .rounded_lg()
            .w(px(tile_size.width))
            .h(px(tile_size.height))
            .p_0()
            .flex_none()
            .toggled(picked)
            .accessibility_label(label.clone())
            .tooltip(label)
            .debug_selector(move || format!("cover-candidate-{cell_num}"))
            .child(tile)
            .on_click(cx.listener(move |pane, _, window, cx| {
                // Kit intentionally does not focus a button on pointer-down.
                // Transfer focus only after a complete, valid activation.
                if let Some(focus) = &focus
                    && pane.covers.tile_focus.get(&tile_id) == Some(focus)
                    && !pane.cover_review_open()
                    && !pane.covers.picking
                    && !pane.covers.loading
                    && !pane.covers.applying
                {
                    focus.focus(window, cx);
                    pane.pick_cover(item.clone(), expected_slot, window, cx);
                }
            }))
            .into_any_element()
    }
}

pub(super) fn cover_tile_id(slot: CoverSlotKey, cell: &PickerCell) -> ElementId {
    let slot_id = ElementId::from((
        ElementId::from(SharedString::from(format!(
            "cover-candidate:{}:{}",
            slot.album_num, slot.start_year
        ))),
        cell.uid.clone(),
    ));
    ElementId::from((slot_id, cell.pid.clone()))
}

pub(crate) const COVER_GRID_GAP: f32 = 8.;
pub(crate) const MIN_COVER_TILE: f32 = 72.;
const FALLBACK_COVER_TILE: f32 = 96.;
// The small cover thumbnails are decoded at up to 300 pixels per side.
pub(crate) const MAX_COVER_TILE: f32 = 300.;
pub(crate) const MAX_COVER_COLUMNS: usize = 8;

/// Match the exact saved source photo `(uid, pid)` when `cover_cell` is present;
/// fall back to matching by Google Photos `media_key` only for legacy payloads without `cover_cell`.
pub(crate) fn cell_matches_saved_cover(album: &PickerAlbum, cell: &PickerCell) -> bool {
    if let Some(saved) = &album.cover_cell {
        cell.uid == saved.uid && cell.pid == saved.pid
    } else {
        album.cover.is_some() && cell.media_key == album.cover
    }
}

fn current_cover_tooltip(
    image: Option<Arc<RenderImage>>,
    caption: SharedString,
    window: &mut Window,
    cx: &mut gpui::App,
) -> gpui::AnyView {
    Tooltip::element(move |_, cx| {
        let _palette = paint_scope(cx);
        div()
            .flex()
            .flex_col()
            .gap_1p5()
            .p_1()
            .max_w(px(220.))
            .when_some(image.as_ref(), |el, image| {
                el.child(
                    div()
                        .size(px(140.))
                        .self_center()
                        .overflow_hidden()
                        .rounded_md()
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(
                            img(Arc::clone(image))
                                .size_full()
                                .aspect_square()
                                .object_fit(ObjectFit::Cover),
                        ),
                )
            })
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().popover_foreground)
                    .whitespace_normal()
                    .child(caption.clone()),
            )
    })
    .build(window, cx)
}

pub(crate) fn cover_grid_metrics(
    width: f32,
    height: f32,
    count: usize,
) -> (usize, gpui::Size<f32>) {
    let count = count.max(1);
    let max_cols = count.min(MAX_COVER_COLUMNS);
    let mut best: Option<(usize, gpui::Size<f32>)> = None;
    for cols in 1..=max_cols {
        let rows = count.div_ceil(cols);
        let tile_w = ((width - COVER_GRID_GAP * (cols - 1) as f32) / cols as f32).floor();
        let tile_h = ((height - COVER_GRID_GAP * (rows - 1) as f32) / rows as f32).floor();
        let short = tile_w.min(tile_h);
        if short < MIN_COVER_TILE {
            continue;
        }
        // Maximize preview area, but keep center crops between 3:4 and 4:3.
        let long = (short * 4. / 3.).floor().min(MAX_COVER_TILE);
        let tile = size(tile_w.min(long), tile_h.min(long));
        if best.is_none_or(|(_, prior)| tile.width * tile.height >= prior.width * prior.height) {
            best = Some((cols, tile));
        }
    }
    if let Some(found) = best {
        return found;
    }
    let cols = (((width + COVER_GRID_GAP) / (FALLBACK_COVER_TILE + COVER_GRID_GAP)).floor()
        as usize)
        .clamp(2.min(max_cols), max_cols);
    let tile = ((width - COVER_GRID_GAP * (cols - 1) as f32) / cols as f32)
        .floor()
        .clamp(MIN_COVER_TILE, MAX_COVER_TILE);
    (cols, size(tile, tile))
}

pub(crate) const COVER_PREVIEW_IMAGE_SELECTOR: &str = "cover-preview-image";

fn current_cover_pill_labels(
    cell_count: usize,
    saved_pid: &str,
    saved_rank: Option<usize>,
    unavailable: bool,
) -> (String, String) {
    let pill_label = match saved_rank {
        Some(rank_idx) => message(
            "Current cover · Page {}",
            &[&(rank_idx / COVER_PAGE_SIZE + 1)],
        ),
        None if cell_count >= COVER_CELL_LIMIT => {
            message("Current cover · outside top {}", &[&COVER_CELL_LIMIT])
        }
        None => tr("Current cover · saved").to_owned(),
    };
    let mut caption = match saved_rank {
        Some(rank_idx) => message(
            "Current cover · Rank #{} on page {} (click to view)",
            &[&(rank_idx + 1), &(rank_idx / COVER_PAGE_SIZE + 1)],
        ),
        None if cell_count >= COVER_CELL_LIMIT => message(
            "Current cover · outside top {} · {}",
            &[&COVER_CELL_LIMIT, &saved_pid],
        ),
        None => message("Current cover · {}", &[&saved_pid]),
    };
    if unavailable {
        caption.push_str(tr(" · preview unavailable"));
    }
    (pill_label, caption)
}

fn current_cover_thumbnail(thumbnail: Option<&Option<Arc<RenderImage>>>, cx: &gpui::App) -> Div {
    let content = match thumbnail {
        Some(Some(image)) => div().child(
            img(Arc::clone(image))
                .size_full()
                .aspect_square()
                .object_fit(ObjectFit::Cover),
        ),
        _ => div().flex().items_center().justify_center().child(
            Icon::new(IconName::GalleryVerticalEnd)
                .size_3()
                .text_color(cx.theme().muted_foreground),
        ),
    };
    content
        .size_full()
        .flex_none()
        .overflow_hidden()
        .bg(cx.theme().list_hover)
}

fn cover_grid_placeholder(available: (f32, f32), cx: &gpui::App) -> Div {
    let (columns, tile) = cover_grid_metrics(available.0, available.1, COVER_PAGE_SIZE);
    let color = cx.theme().skeleton;
    div().w_full().child(
        album_read_status("cover-candidates-loading", tr("Loading cover candidates…"))
            .w_full()
            .overflow_hidden()
            .flex()
            .justify_center()
            .gap(px(COVER_GRID_GAP))
            .children((0..columns).map(|column| {
                div()
                    .flex_none()
                    .w(px(tile.width))
                    .h(px(tile.height))
                    .rounded_lg()
                    .overflow_hidden()
                    .when_else(
                        column == 0,
                        |tile| tile.child(Skeleton::new().size_full().rounded_lg()),
                        |tile| tile.bg(color),
                    )
            })),
    )
}

pub(crate) fn cover_candidate_preview(
    thumbnail: Option<&Option<Arc<RenderImage>>>,
    pulse: bool,
    cx: &gpui::App,
) -> Div {
    let content = match thumbnail {
        Some(Some(image)) => {
            let image = Arc::clone(image);
            // Resolve the well before GPUI applies the image's intrinsic aspect ratio.
            div().child(gpui::container_query(move |well, _, _| {
                img(image)
                    .size_full()
                    .aspect_ratio(well.width / well.height)
                    .object_fit(ObjectFit::Cover)
                    .rounded_md()
                    .debug_selector(|| COVER_PREVIEW_IMAGE_SELECTOR.to_owned())
            }))
        }
        Some(None) => div()
            .flex()
            .items_center()
            .justify_center()
            .child(tr("Image unavailable")),
        None => div().child(
            div()
                .id("cover-thumbnail-placeholder")
                .size_full()
                .rounded_md()
                .when_else(
                    pulse,
                    |tile| {
                        tile.debug_selector(|| "cover-thumbnail-pulse".to_owned())
                            .child(Skeleton::new().size_full().rounded_md())
                    },
                    |tile| tile.bg(cx.theme().skeleton),
                ),
        ),
    };
    content
        .size_full()
        .flex_none()
        .overflow_hidden()
        .rounded_md()
        .text_center()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .bg(recessed_well_surface(cx))
}
