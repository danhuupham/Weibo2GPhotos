use super::MAX_COVER_PAGE_SIZE;
use crate::{AlbumsPane, album_read_status, button};
use gpui::prelude::*;
use gpui::{
    Context, Div, ElementId, ObjectFit, RenderImage, Role, SharedString, Window, div, img, point,
    px, size,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::pagination::Pagination;
use gpui_component::skeleton::Skeleton;
use gpui_component::tooltip::Tooltip;
use gpui_component::{
    ActiveTheme as _, Disableable as _, ElementExt as _, Icon, IconName, Selectable as _,
    Sizable as _,
};
use std::sync::Arc;
use w2g_db::records::CoverSlotKey;
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::motion::{self, MotionOffset};
use w2g_studio_core::theme::{media_selection_mark, paint_scope, recessed_well_surface};
use w2g_sync::maint::cover_picker::{PickerAlbum, PickerCell};

impl AlbumsPane {
    pub(crate) fn render_covers(
        &self,
        compact: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let current = self.covers.current();
        let gallery = current.filter(|album| !album.cells.is_empty());
        let (page, total_pages, visible) =
            current.map_or((0, 1, &[][..]), |album| self.covers.page_slice(album));
        let current_cover =
            current.and_then(|album| self.render_current_cover_pill(album, compact, window, cx));
        let prior = self.covers.grid;
        let stage = self.stage_scroll.clone();
        let gap = f32::from(window.rem_size()) * if compact { 0.5 } else { 0.75 };
        let available = prior.unwrap_or_else(|| CoverGrid::new(stage.bounds().size, gap));
        let compact_pager = available.width < f32::from(window.rem_size()) * 50.;
        let pagination = self.render_cover_pagination(page, total_pages, compact_pager, cx);
        let pane = cx.weak_entity();
        let grid = div()
            .relative()
            .w_full()
            .on_prepaint(move |bounds, window, cx| {
                // Sample below the actual target strip, in unscrolled coordinates.
                let height = stage.bounds().bottom() - bounds.top() + stage.offset().y;
                let measured = CoverGrid::new(size(bounds.size.width, height.max(px(0.))), gap);
                if prior != Some(measured) {
                    // Count a single toolbar row and gap for paging. Wrapped controls may
                    // shrink the squares, but must not move a saved photo between pages.
                    let budget = stage.bounds().size.height - window.rem_size() * 2.5;
                    let capacity = CoverGrid::new(size(bounds.size.width, budget), gap).page_size();
                    window.defer(cx, move |window, cx| {
                        let _ = pane.update(cx, |pane, cx| {
                            if pane.covers.grid == prior {
                                pane.covers.grid = Some(measured);
                                pane.reflow_cover_page(capacity, window, cx);
                                cx.notify();
                            }
                        });
                    });
                }
            })
            .child(if let Some(album) = gallery {
                self.render_cover_grid(album, visible, available, window, cx)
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

    fn reflow_cover_page(&mut self, page_size: usize, window: &Window, cx: &mut Context<'_, Self>) {
        let old_size = self.covers.page_size;
        if page_size == old_size {
            return;
        }
        // Only the mounted page can have keyboard focus when a preset or text size changes.
        let focused = self.covers.current().and_then(|album| {
            let slot = CoverSlotKey {
                album_num: album.album_num,
                start_year: album.start_year,
            };
            let (page, _, visible) = self.covers.page_slice(album);
            visible
                .iter()
                .position(|cell| {
                    self.covers
                        .tile_focus
                        .get(&cover_tile_id(slot, cell))
                        .is_some_and(|focus| focus.is_focused(window))
                })
                .map(|offset| page * old_size + offset)
        });
        self.covers.page_size = page_size;
        if self
            .covers
            .current()
            .is_none_or(|album| album.cells.len() <= old_size.min(page_size))
        {
            return;
        }
        let page = focused.map_or_else(
            || self.covers.page.min(self.covers.max_page()),
            |rank| rank / page_size,
        );
        if page != self.covers.page {
            self.covers.page = page;
            self.cover_page_changed();
        }
        self.queue_thumbnails(cx);
    }

    fn render_cover_pagination(
        &self,
        page: usize,
        total_pages: usize,
        compact: bool,
        cx: &mut Context<'_, Self>,
    ) -> Option<Div> {
        if total_pages <= 1 {
            return None;
        }
        Some(
            div()
                .debug_selector(|| "cover-pagination".into())
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .ml_auto()
                // Keep Next clear of the stage scrollbar's hit area.
                .mr_3()
                .when(compact, |pager| {
                    pager.child(
                        div()
                            .id("cover-page-summary")
                            .role(Role::Status)
                            .aria_label(message("Page {} of {}", &[&(page + 1), &total_pages]))
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{} / {total_pages}", page + 1)),
                    )
                })
                .child(
                    Pagination::new("cover-pages")
                        .current_page(page + 1)
                        .total_pages(total_pages)
                        .small()
                        .p_0()
                        .when(compact, Pagination::compact)
                        .disabled(self.cover_review_open())
                        .on_click(cx.listener(|pane, page: &usize, _, cx| {
                            pane.set_cover_page(*page - 1, cx);
                        })),
                ),
        )
    }

    fn render_current_cover_pill(
        &self,
        album: &PickerAlbum,
        compact: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Option<MotionOffset> {
        let saved = album.cover_cell.as_ref()?;
        let jump_page = saved
            .cell
            .checked_sub(1)
            .map(|rank| rank / self.covers.page_size);
        if jump_page == Some(self.covers.page) {
            return None;
        }
        let id = cover_tile_id(
            CoverSlotKey {
                album_num: album.album_num,
                start_year: album.start_year,
            },
            saved,
        );
        let enter = motion::enter_slide_fade(
            (id.clone(), "current-cover"),
            point(px(0.), window.rem_size() * 0.2),
            motion::fast_enter_transition(cx),
            window,
            cx,
        );
        let thumbnail = self.covers.thumbnails.get(&saved.pid);
        let opacity = thumbnail_opacity(&id, thumbnail, window, cx);
        let unavailable = matches!(thumbnail, Some(None));
        let (pill_label, caption) = current_cover_pill_labels(saved, jump_page, unavailable);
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
                    .child(current_cover_thumbnail(thumbnail, opacity, cx)),
            )
            .child(
                div()
                    .debug_selector(|| "cover-picked-badge".to_owned())
                    .flex_none()
                    .text_color(cx.theme().primary)
                    .child(Icon::new(IconName::Check).size_3()),
            )
            .when(!compact, |content| {
                content.child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(cx.theme().foreground)
                        .whitespace_nowrap()
                        .child(pill_label),
                )
            });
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
        Some(MotionOffset::new(
            div()
                .id("cover-current-saved-host")
                .opacity(enter.opacity)
                .when(jump_page.is_some(), |wrap| {
                    wrap.debug_selector(|| "cover-current-saved".to_owned())
                })
                .when_some(tooltip_image, |host, image| {
                    host.tooltip(move |window, cx| {
                        current_cover_tooltip(Arc::clone(&image), window, cx)
                    })
                })
                .child(pill),
            enter.offset,
        ))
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
                        let picked_label = entry
                            .picked
                            .then(|| message("{} · cover selected", &[&label]));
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
        available: CoverGrid,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let expected_slot = CoverSlotKey {
            album_num: album.album_num,
            start_year: album.start_year,
        };
        // Hold the previous endpoint until the refreshed cover can show its badge.
        // Always resetting to zero would consume every second pick's alternating target.
        let (target, confirmed) = match &self.cover_pick_pulse {
            Some((pid, generation)) => {
                let target = (generation % 2) as f32;
                let picked = album
                    .cover_cell
                    .as_ref()
                    .is_some_and(|cell| cell.pid == *pid);
                (if picked { target } else { 1. - target }, picked)
            }
            None => (0., false),
        };
        let pop = if cx.reduce_motion() {
            0.
        } else {
            let progress = motion::spring(
                ElementId::from(("cover-pick-pop", self.cover_page_epoch)),
                target,
                motion::spring_tactile(cx).with_travel(confirmed),
                window,
                cx,
            );
            (target - progress).abs().min(1.)
        };
        let (cols, tile_edge) = available.metrics(visible_cells.len());
        let grid_width = cols as f32 * tile_edge + (cols - 1) as f32 * available.gap;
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
                    .gap(px(available.gap))
                    .when(visible_cells.len() > cols, |grid| {
                        grid.min_h(px(available.height)).content_center()
                    })
                    .children(visible_cells.iter().enumerate().map(|(idx, cell)| {
                        self.render_cover_tile(
                            album,
                            cell,
                            expected_slot,
                            tile_edge,
                            idx,
                            pending == Some(idx),
                            pop,
                            window,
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
        tile_edge: f32,
        index: usize,
        pulse: bool,
        pop: f32,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> MotionOffset {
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
        let hovered = can_pick && self.hovered_cover.as_ref() == Some(&tile_id);
        let mut enter = motion::stagger_enter(
            format!("cover-card-{}-{index}", self.cover_page_epoch),
            index,
            motion::STAGGER_CAP_GRID,
            motion::STAGGER_STEP_GRID,
            point(px(0.), window.rem_size() * 0.25),
            motion::fast_enter_transition(cx),
            window,
            cx,
        );
        if !cx.reduce_motion() {
            let lift = motion::transition(
                (tile_id.clone(), "hover"),
                if hovered { 1_f32 } else { 0. },
                motion::fast_enter_transition(cx),
                window,
                cx,
            );
            enter.offset.y -= window.rem_size() * motion::HOVER_LIFT_REM * lift;
        }
        let thumbnail = self.covers.thumbnails.get(&cell.pid);
        let opacity = thumbnail_opacity(&tile_id, thumbnail, window, cx);
        let confirmation = self
            .cover_pick_pulse
            .as_ref()
            .filter(|(pid, _)| picked && *pid == cell.pid);
        let pop = if confirmation.is_some() { pop } else { 0. };
        let label = if picked {
            message("Cover candidate {}: selected", &[&cell_num])
        } else {
            message("Cover candidate {}: select as cover", &[&cell_num])
        };
        let tile = div()
            .relative()
            .size_full()
            .flex_none()
            .overflow_hidden()
            .rounded_lg()
            .child(cover_candidate_preview(thumbnail, pulse, opacity, cx).when(
                matches!(thumbnail, Some(Some(_))),
                |preview| {
                    preview.debug_selector(move || {
                        let phase = if opacity == 0. {
                            "start"
                        } else if opacity < 1. {
                            "fading"
                        } else {
                            "visible"
                        };
                        format!("cover-thumb-{cell_num}-{phase}")
                    })
                },
            ))
            .when(hovered || picked, |el| {
                el.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded_lg()
                        .when_else(picked, Styled::border_2, Styled::border_1)
                        .border_color(cx.theme().primary),
                )
            })
            .when(picked, |el| {
                el.child(motion::offset(
                    media_selection_mark(true, cx)
                        .debug_selector(|| "cover-picked-badge".to_owned())
                        .absolute()
                        .top_2()
                        .right_2()
                        .opacity(1. - 0.5 * pop),
                    px(0.),
                    window.rem_size() * 0.25 * pop,
                ))
            })
            .when_some(confirmation, |tile, (_, generation)| {
                tile.children(cover_pick_ring(&tile_id, *generation, window, cx))
            });
        if reviewing {
            // The open modal owns interaction and accessibility; do not expose
            // background pick controls until the exact review closes.
            return MotionOffset::new(
                div()
                    .id(tile_id)
                    .debug_selector(move || format!("cover-candidate-{cell_num}"))
                    .size(px(tile_edge))
                    .flex_none()
                    .opacity(enter.opacity)
                    .child(tile),
                enter.offset,
            );
        }
        let focus = focus.cloned().map(|focus| focus.tab_stop(true));
        let item = cell.clone();
        let hover_id = tile_id.clone();
        let epoch = self.cover_page_epoch;
        // Kit disables the existing named/toggled button during a read or
        // write while retaining its focus if it was already focused.
        let button = Button::new(tile_id.clone())
            .opacity(enter.opacity)
            .when_some(focus.as_ref(), Button::track_focus)
            .disabled(!can_pick || focus.is_none())
            .ghost()
            .rounded_lg()
            .size(px(tile_edge))
            .p_0()
            .flex_none()
            .toggled(picked)
            .accessibility_label(label)
            .debug_selector(move || format!("cover-candidate-{cell_num}"))
            .child(tile)
            .on_hover(cx.listener(move |pane, inside: &bool, _, cx| {
                if pane.workspace_active
                    && pane.stage == crate::Stage::Covers
                    && pane.cover_page_epoch == epoch
                    && (*inside || pane.hovered_cover.as_ref() == Some(&hover_id))
                {
                    pane.hovered_cover = inside.then(|| hover_id.clone());
                    cx.notify();
                }
            }))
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
            }));
        MotionOffset::new(button, enter.offset)
    }
}

fn cover_pick_ring(
    tile_id: &ElementId,
    generation: u64,
    window: &mut Window,
    cx: &mut gpui::App,
) -> Option<Div> {
    let tokens = cx.theme().motion_tokens();
    let transition =
        motion::Transition::new(tokens.duration_slow).easing(tokens.easing_exit.clone());
    let alpha = motion::Sequence::new(
        (tile_id.clone(), format!("pick-ring-{generation}")),
        0.9_f32,
    )
    .with_step(0., transition)
    .sample(window, cx)
    .into_value();
    (alpha > 0.).then(|| {
        div()
            .debug_selector(|| "cover-pick-ring".into())
            .absolute()
            .inset_1()
            .rounded_md()
            .border_2()
            .border_color(cx.theme().primary.opacity(alpha))
    })
}

fn thumbnail_opacity(
    tile_id: &ElementId,
    thumbnail: Option<&Option<Arc<RenderImage>>>,
    window: &mut Window,
    cx: &mut gpui::App,
) -> f32 {
    if matches!(thumbnail, Some(Some(_))) {
        motion::thumb_fade_opacity((tile_id.clone(), "thumbnail"), window, cx)
    } else {
        1.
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

const MIN_COVER_PAGE_SIZE: usize = 12;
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
    image: Arc<RenderImage>,
    window: &mut Window,
    cx: &mut gpui::App,
) -> gpui::AnyView {
    Tooltip::element(move |_, cx| {
        let _palette = paint_scope(cx);
        div()
            .size(px(140.))
            .overflow_hidden()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .child(
                img(Arc::clone(&image))
                    .size_full()
                    .aspect_square()
                    .object_fit(ObjectFit::Cover),
            )
    })
    .build(window, cx)
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct CoverGrid {
    width: f32,
    height: f32,
    gap: f32,
}

impl CoverGrid {
    pub(crate) fn new(size: gpui::Size<gpui::Pixels>, gap: f32) -> Self {
        Self {
            width: size.width.into(),
            height: size.height.into(),
            gap,
        }
    }

    fn track(self, available: f32, tracks: usize) -> f32 {
        ((available - self.gap * (tracks - 1) as f32) / tracks as f32).floor()
    }

    fn edge(self, cols: usize, rows: usize) -> f32 {
        self.track(self.width, cols)
            .min(self.track(self.height, rows))
            .min(MAX_COVER_TILE)
    }

    // Compare complete rectangles by photo area, never by the space between photos.
    pub(crate) fn page_size(self) -> usize {
        let mut best = (MAX_COVER_PAGE_SIZE, 0.);
        for cols in 2..=MAX_COVER_COLUMNS {
            for rows in MIN_COVER_PAGE_SIZE.div_ceil(cols)..=MAX_COVER_PAGE_SIZE / cols {
                let edge = self.edge(cols, rows);
                let area = (cols * rows) as f32 * edge * edge;
                if edge >= MIN_COVER_TILE && area > best.1 {
                    best = (cols * rows, area);
                }
            }
        }
        best.0
    }

    // A short final page can use larger squares. Scroll rather than shrinking below 72px.
    pub(crate) fn metrics(self, count: usize) -> (usize, f32) {
        let count = count.max(1);
        let max_cols = count.min(MAX_COVER_COLUMNS);
        let mut best = (0, 0.);
        for cols in 1..=max_cols {
            let edge = self.edge(cols, count.div_ceil(cols));
            if edge >= MIN_COVER_TILE
                && (edge > best.1 || (edge == best.1 && count.is_multiple_of(cols)))
            {
                best = (cols, edge);
            }
        }
        if best.0 != 0 {
            return best;
        }
        let min_cols = if self.width >= 2. * MIN_COVER_TILE + self.gap {
            2.min(max_cols)
        } else {
            1
        };
        let cols = (((self.width + self.gap) / (FALLBACK_COVER_TILE + self.gap)).floor() as usize)
            .clamp(min_cols, max_cols);
        (cols, self.track(self.width, cols).clamp(0., MAX_COVER_TILE))
    }
}

pub(crate) const COVER_PREVIEW_IMAGE_SELECTOR: &str = "cover-preview-image";

fn current_cover_pill_labels(
    saved: &PickerCell,
    page: Option<usize>,
    unavailable: bool,
) -> (String, String) {
    let (pill_label, mut caption) = match page {
        Some(page) => (
            message("Selected cover · Page {}", &[&(page + 1)]),
            message(
                "Selected cover · Rank #{} on page {} (show page)",
                &[&saved.cell, &(page + 1)],
            ),
        ),
        None => (
            tr("Selected cover").to_owned(),
            message("Selected cover · {}", &[&saved.pid]),
        ),
    };
    if unavailable {
        caption.push_str(tr(" · preview unavailable"));
    }
    (pill_label, caption)
}

fn current_cover_thumbnail(
    thumbnail: Option<&Option<Arc<RenderImage>>>,
    opacity: f32,
    cx: &gpui::App,
) -> Div {
    let content = match thumbnail {
        Some(Some(image)) => div().child(
            img(Arc::clone(image))
                .opacity(opacity)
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

fn cover_grid_placeholder(available: CoverGrid, cx: &gpui::App) -> Div {
    let (columns, tile_edge) = available.metrics(available.page_size());
    let color = cx.theme().skeleton;
    div().w_full().child(
        album_read_status("cover-candidates-loading", tr("Loading cover candidates…"))
            .w_full()
            .overflow_hidden()
            .flex()
            .justify_center()
            .gap(px(available.gap))
            .children((0..columns).map(|column| {
                div()
                    .flex_none()
                    .size(px(tile_edge))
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
    opacity: f32,
    cx: &gpui::App,
) -> Div {
    let content = match thumbnail {
        Some(Some(image)) => div().child(
            img(Arc::clone(image))
                .opacity(opacity)
                .size_full()
                .aspect_square()
                .object_fit(ObjectFit::Cover)
                .rounded_lg()
                .debug_selector(|| COVER_PREVIEW_IMAGE_SELECTOR.to_owned()),
        ),
        Some(None) => div()
            .flex()
            .items_center()
            .justify_center()
            .child(tr("Image unavailable")),
        None => div().child(
            div()
                .id("cover-thumbnail-placeholder")
                .size_full()
                .rounded_lg()
                .when_else(
                    pulse,
                    |tile| {
                        tile.debug_selector(|| "cover-thumbnail-pulse".to_owned())
                            .child(Skeleton::new().size_full().rounded_lg())
                    },
                    |tile| tile.bg(cx.theme().skeleton),
                ),
        ),
    };
    content
        .size_full()
        .flex_none()
        .overflow_hidden()
        .rounded_lg()
        .text_center()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .bg(recessed_well_surface(cx))
}
