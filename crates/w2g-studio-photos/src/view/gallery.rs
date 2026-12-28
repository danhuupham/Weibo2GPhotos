use super::{hint, photo_status_label, row};
use crate::PhotosPane;
use crate::state::{PhotoKey, photo_key};
use gpui::prelude::*;
use gpui::{
    AnyElement, App, ClickEvent, Context, Div, ElementId, FontWeight, ObjectFit, Role,
    SharedString, Stateful, Window, div, img, px,
};
use gpui_component::alert::Alert;
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::pagination::Pagination;
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::skeleton::Skeleton;
use gpui_component::spinner::Spinner;
use gpui_component::{
    ActiveTheme as _, Disableable as _, ElementExt as _, IconName, Selectable as _, Sizable as _,
};
use std::sync::Arc;
use w2g_db::queries::{PhotoItem, PhotoSortOrder};
use w2g_studio_core::input::{
    COMPACT_RAIL_BREAKPOINT, STUDIO_RAIL_WIDTH, content_viewport, modal_open, number,
    studio_input_with_inert,
};
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::theme::{empty_state, numeric_font_in};

pub(super) const GRID_GAP: f32 = 10.;
// Match the Studio toolbar's px_5 (1.25 rem), at every base text size.
pub(super) const PHOTO_GUTTER_REM: f32 = 1.25;
pub(super) const PHOTO_BOTTOM_INSET: f32 = 12.;
pub(super) const TILE_FOOTER_HEIGHT: f32 = 46.;
pub(super) const WIDE_CHROME_HEIGHT: f32 = 180.;
const WIDE_MIN_TILE: f32 = 148.;
const WIDE_MAX_TILE: f32 = 224.;
pub(super) const GRID_IMAGE_FIT: ObjectFit = ObjectFit::Cover;

fn photo_grid(columns: usize, card_width: f32, compact: bool) -> Div {
    let grid_width = columns as f32 * card_width + columns.saturating_sub(1) as f32 * GRID_GAP;
    div()
        .w(px(grid_width))
        .max_w_full()
        .when(compact, Styled::pb_1)
        .flex()
        .flex_wrap()
        .gap(px(GRID_GAP))
}

fn loading_photo_grid(columns: usize, card_width: f32, compact: bool, cx: &App) -> Stateful<Div> {
    let background = cx.theme().skeleton;
    let squares = (0..columns).map(|index| {
        let square = div()
            .id(("photos-loading-tile", index))
            .size(px(card_width))
            .flex_none()
            .rounded_lg()
            .overflow_hidden();
        // One Kit pulse is enough. Other cells use the same theme color without animating.
        if index == 0 {
            square
                .debug_selector(|| "photos-loading-square".to_owned())
                .child(Skeleton::new().size_full())
        } else {
            square.bg(background)
        }
    });
    div()
        .id("photos-state")
        .role(Role::Status)
        .aria_label(tr("Loading photos"))
        .w_full()
        .flex()
        .justify_center()
        .child(photo_grid(columns, card_width, compact).children(squares))
}

pub(super) fn gallery_width(viewport_width: f32, rem_size: f32) -> f32 {
    let rail = if viewport_width < COMPACT_RAIL_BREAKPOINT {
        f32::from(gpui_component::sidebar::COLLAPSED_WIDTH)
    } else {
        STUDIO_RAIL_WIDTH
    };
    (viewport_width - rail - 2. * PHOTO_GUTTER_REM * rem_size).max(300.)
}

#[must_use]
pub fn gallery_metrics(
    viewport_width: f32,
    viewport_height: f32,
    rem_size: f32,
) -> (i64, i64, f32, bool) {
    let width = gallery_width(viewport_width, rem_size);
    // Compact filters scroll with results, but leave room for a full initial
    // square plus the selection footer even inside the client-drawn frame.
    // The search controls and the sort group share a row above this width.
    let compact = width < 992. || viewport_height < 660.;
    if compact {
        let first_row_budget = (viewport_height - 300.).max(180.);
        let columns = ((width / 176.).floor() as i64).clamp(2, 10);
        let max_tile =
            (first_row_budget - TILE_FOOTER_HEIGHT - 2. * GRID_GAP).clamp(130., WIDE_MAX_TILE);
        let tile = ((width - GRID_GAP * (columns as f32 - 1.)) / columns as f32)
            .floor()
            .clamp(130., max_tile);
        let visible_height = (viewport_height - 176.).max(180.);
        let row_stride = tile + TILE_FOOTER_HEIGHT + GRID_GAP;
        let rows = ((visible_height / row_stride).ceil() as i64).clamp(2, 10);
        return (columns, rows, tile, true);
    }
    let visible_height = (viewport_height - WIDE_CHROME_HEIGHT).max(200.);
    // Choose complete (columns, rows) that fit entirely inside the gallery without
    // scrolling while maximizing filled card area across standard desktop windows.
    let mut best: Option<(i64, i64, f32, f32)> = None;
    for rows in 1_i64..=6 {
        let tile_h = ((visible_height - GRID_GAP * (rows - 1) as f32) / rows as f32
            - TILE_FOOTER_HEIGHT)
            .floor();
        if tile_h < WIDE_MIN_TILE {
            continue;
        }
        for cols in 2_i64..=10 {
            let tile_w = ((width - GRID_GAP * (cols - 1) as f32) / cols as f32).floor();
            let tile = tile_w.min(tile_h).min(WIDE_MAX_TILE);
            if tile < WIDE_MIN_TILE {
                continue;
            }
            let filled = (cols * rows) as f32 * tile * (tile + TILE_FOOTER_HEIGHT);
            if best.is_none_or(|(_, _, _, best_filled)| filled > best_filled) {
                best = Some((cols, rows, tile, filled));
            }
        }
    }
    best.map_or((2, 1, WIDE_MIN_TILE, false), |(cols, rows, tile, _)| {
        (cols, rows, tile, false)
    })
}

pub(super) fn fit_wide_tile(width: f32, height: f32, cols: i64, rows: i64, fallback: f32) -> f32 {
    let tile_w = (width - GRID_GAP * (cols - 1) as f32) / cols as f32;
    let tile_h = (height - GRID_GAP * (rows - 1) as f32) / rows as f32 - TILE_FOOTER_HEIGHT;
    let tile = tile_w.min(tile_h).min(WIDE_MAX_TILE).floor();
    // Extremely short viewports still scroll rather than crushing the image.
    if tile < TILE_FOOTER_HEIGHT {
        fallback
    } else {
        tile
    }
}

impl PhotosPane {
    fn no_results(&self, cx: &Context<'_, Self>) -> Stateful<Div> {
        let out_of_range = self.page.as_ref().is_some_and(|page| page.total > 0);
        let (title, description) = if out_of_range {
            (
                tr("This page is empty"),
                tr("Go back to the first page to see available photos."),
            )
        } else if self.has_filters() {
            (
                tr("No photos match these filters"),
                tr("Try fewer filters or a different search."),
            )
        } else {
            (
                tr("No photos yet"),
                tr("Photos collected from Weibo appear here."),
            )
        };
        div()
            .id("photos-state")
            .role(Role::Status)
            .aria_label(title)
            .pt_6()
            .flex()
            .flex_col()
            .items_center()
            .child(empty_state(
                IconName::GalleryVerticalEnd,
                title,
                description,
                cx,
            ))
            .when(
                !out_of_range && !self.filters.note.trim().is_empty(),
                |panel| {
                    panel.child(
                        Button::new("clear-note")
                            .label(tr("Clear note search"))
                            .debug_selector(|| "clear-note".into())
                            .on_click(cx.listener(|pane, _, window, cx| {
                                pane.search_id = pane.search_id.wrapping_add(1);
                                pane.note
                                    .update(cx, |input, cx| input.set_value("", window, cx));
                                pane.filters.note.clear();
                                pane.change_filter(window, cx);
                            })),
                    )
                },
            )
    }

    pub(super) fn gallery(
        &self,
        columns: usize,
        card_width: f32,
        compact: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let scroll = div()
            .id("photos-gallery")
            .debug_selector(|| "photos-gallery".to_owned())
            .role(Role::Region)
            .aria_label(tr("Photo results"))
            .w_full()
            .when_else(compact, Styled::flex_none, |gallery| {
                self.observe_gallery_height(
                    gallery
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&self.gallery_scroll),
                    window,
                    cx,
                )
            });
        let wrap = |content: Stateful<Div>| {
            if compact {
                div().w_full().flex_none().child(content)
            } else {
                // Keep scrolling available if the window is too short to fit usable tiles.
                div()
                    .relative()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .child(content)
                    .vertical_scrollbar(&self.gallery_scroll)
            }
        };
        if self.results_loading(cx)
            && !self.retaining_refresh_results(cx)
            && self.page_items().is_empty()
        {
            return wrap(scroll.child(loading_photo_grid(columns, card_width, compact, cx)));
        }
        if let Some(error) = &self.error {
            return wrap(
                scroll.child(
                    div()
                        .id("photos-state")
                        .flex()
                        .flex_col()
                        .gap_2()
                        .w_full()
                        .max_w(px(680.))
                        .child(
                            Alert::error("photos-load-error", error.clone())
                                .title(tr("Could not load photos")),
                        )
                        .child(
                            row().child(
                                Button::new("photos-retry-load")
                                    .label(tr("Retry loading"))
                                    .disabled(self.loading)
                                    .when(!self.loading, |el| {
                                        el.on_click(cx.listener(|this, _, window, cx| {
                                            this.refresh(window, cx);
                                        }))
                                    }),
                            ),
                        ),
                ),
            );
        }
        if self.page_items().is_empty() {
            return wrap(scroll.child(self.no_results(cx)));
        }
        let items = self.page_items();
        let last_index = items.len().saturating_sub(1);
        let grid = photo_grid(columns, card_width, compact).children(items.iter().enumerate().map(
            |(index, photo)| {
                let last_compact_row = compact && index / columns == last_index / columns;
                self.tile(index, card_width, photo, last_compact_row, window, cx)
                    .when(index == last_index, |tile| {
                        tile.debug_selector(|| "photos-tile-last".to_owned())
                    })
            },
        ));
        wrap(scroll.child(div().w_full().flex().justify_center().child(grid)))
    }

    fn observe_gallery_height(
        &self,
        gallery: Stateful<Div>,
        window: &Window,
        cx: &Context<'_, Self>,
    ) -> Stateful<Div> {
        let prior = self.wide_gallery_chrome;
        let viewport = content_viewport(window);
        let pane = cx.weak_entity();
        gallery.on_prepaint(move |bounds, window, _| {
            let chrome = viewport.height - bounds.size.height;
            if bounds.size.height <= px(0.) || prior == Some(chrome) {
                return;
            }
            // Kit drops notifications during prepaint. Apply the sample
            // outside drawing, only if no newer sample has replaced it.
            window.on_next_frame(move |window, cx| {
                if content_viewport(window) == viewport {
                    let _ = pane.update(cx, |pane, cx| {
                        if pane.wide_gallery_chrome == prior {
                            pane.wide_gallery_chrome = Some(chrome);
                            cx.notify();
                        }
                    });
                }
            });
        })
    }

    pub(super) fn tile(
        &self,
        index: usize,
        size: f32,
        photo: &PhotoItem,
        last_compact_row: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let key = photo_key(photo);
        let selected = self.selection.selected.contains_key(&key);
        let enabled = !self.loading && !self.busy;
        let generation = self.workspace_generation;
        let account = ElementId::from((ElementId::from("photo-tile"), key.0.clone()));
        // Keep both the focus handle and pending input state attached to the same photo.
        let tile_id = ElementId::from((account, key.1.clone()));
        let focus = window
            .use_keyed_state(tile_id.clone(), cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone()
            .tab_stop(enabled);
        let opener = focus.downgrade();
        let keyboard_focused =
            enabled && focus.is_focused(window) && window.last_input_was_keyboard();
        // The card and media each have a 1 px border. The footer is separate:
        // the image's inner width and height must both be size minus both borders.
        let media_side = size - 2.;
        let image_side = media_side - 2.;
        let (preview, description) = match self.thumbnails.get(&key) {
            Some(Ok(render)) => (thumbnail(render, image_side, photo), None),
            Some(Err(_)) => {
                let label = tr("Thumbnail unavailable");
                (thumbnail_message(label, cx), Some(label))
            }
            None => (
                div().size_full().bg(cx.theme().skeleton).into_any_element(),
                Some(tr("Loading thumbnail…")),
            ),
        };
        let identify = photo.filename.as_deref().unwrap_or(&photo.pid);
        let album = photo.album_name.as_deref().unwrap_or_default();
        let select_button = Self::tile_select_button(
            index,
            key.clone(),
            identify,
            selected,
            enabled,
            last_compact_row,
            cx,
        );
        let open = div()
            .id(tile_id)
            .debug_selector(|| format!("photos-media-{index}"))
            .role(Role::Button)
            .aria_label(message("Inspect {} {}", &[&identify, &album]))
            .when_some(description, StatefulInteractiveElement::aria_description)
            .relative()
            .size(px(media_side))
            .flex_none()
            .overflow_hidden()
            .border_1()
            .border_color(cx.theme().muted)
            .bg(cx.theme().muted)
            .track_focus(&focus)
            .child(preview)
            .when(keyboard_focused, |el| {
                // A two-tone inset frame stays distinct from selection's accent
                // border and arbitrary image colors without changing tile layout.
                el.child(
                    div()
                        .debug_selector(|| format!("photos-focus-ring-{index}"))
                        .absolute()
                        .inset_0()
                        .border_2()
                        .border_color(cx.theme().foreground)
                        .child(
                            div()
                                .debug_selector(|| format!("photos-focus-contrast-{index}"))
                                .size_full()
                                .border_1()
                                .border_color(cx.theme().background),
                        ),
                )
            })
            .when(enabled, |el| {
                el.on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    if !this.accepts_rendered_action(generation, window, cx) {
                        return;
                    }
                    let modifiers = event.modifiers();
                    if modifiers.shift || modifiers.control || modifiers.platform {
                        this.select_tile(&key, modifiers.shift, last_compact_row, cx);
                        this.focus.focus(window, cx);
                    } else {
                        this.open_photo_from_tile(key.clone(), opener.clone(), window, cx);
                    }
                }))
            });
        div()
            .flex()
            .flex_col()
            .w(px(size))
            .flex_none()
            .overflow_hidden()
            .rounded_lg()
            .bg(if selected {
                cx.theme().list_active
            } else {
                cx.theme().background
            })
            .border_1()
            .border_color(if selected {
                cx.theme().list_highlight_foreground
            } else {
                gpui::transparent_black()
            })
            .child(open)
            .child(Self::tile_footer(
                index,
                photo,
                self.filters.order,
                select_button,
                cx,
            ))
    }

    fn tile_select_button(
        index: usize,
        select_key: (String, String),
        identify: &str,
        selected: bool,
        enabled: bool,
        last_compact_row: bool,
        cx: &mut Context<'_, Self>,
    ) -> Button {
        let select_label = if selected {
            tr("Deselect")
        } else {
            tr("Select")
        };
        Button::new(("photos-checkbox", index))
            .xsmall()
            .compact()
            .rounded_full()
            .when(selected, |btn| btn.icon(IconName::Check))
            .selected(selected)
            .toggled(selected)
            .disabled(!enabled)
            .when_else(selected, ButtonVariants::primary, Button::outline)
            .accessibility_label(format!("{select_label} {identify}"))
            .tooltip(select_label)
            .debug_selector(|| format!("photos-select-{index}"))
            .when(enabled, |el| {
                el.on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                    this.select_tile(&select_key, event.modifiers().shift, last_compact_row, cx);
                }))
            })
    }

    fn tile_footer(
        index: usize,
        photo: &PhotoItem,
        order: PhotoSortOrder,
        select_button: Button,
        cx: &mut Context<'_, Self>,
    ) -> Stateful<Div> {
        let identify = photo.filename.as_deref().unwrap_or(&photo.pid);
        let title = photo
            .album_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(identify);
        let key = photo_key(photo);
        let footer_id = ElementId::from((
            ElementId::from((ElementId::from("photo-tile-footer"), key.0)),
            key.1,
        ));
        let status_dot = match photo.status.as_str() {
            "uploaded" => cx.theme().blue,
            "pending" => cx.theme().warning,
            "failed" => cx.theme().danger,
            _ => cx.theme().muted_foreground,
        };
        let status = photo_status_label(&photo.status);
        let mut details = status.to_string();
        let short_status = match photo.status.as_str() {
            "no_face" => tr("No face found"),
            "multi_face" => tr("Many faces"),
            "trashed" => tr("Trash"),
            _ => status.as_ref(),
        };
        if photo.is_favorite != 0 {
            details.push_str(" · ★");
        }
        if photo.live_video_url.is_some() {
            details.push_str(" · Live");
        }
        let scored = order == PhotoSortOrder::Score;
        let dot = || div().size_1p5().flex_none().rounded_full().bg(status_dot);
        let color = if photo.status == "failed" {
            cx.theme().danger
        } else {
            cx.theme().muted_foreground
        };
        // Score sorting reserves the metadata row for the value and Select,
        // while the title row prioritizes an explicit status over the album
        // name. The complete album, status and flags remain in the tooltip.
        let metadata = if scored {
            let value = format!("{:.1}", photo.photo_score);
            let summary = format!("{title} · {details} · {}: {value}", tr("Photo score"));
            div()
                .id("score-summary")
                .role(Role::Group)
                .aria_label(summary.clone())
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(summary.clone()).build(window, cx)
                })
                .debug_selector(move || format!("photos-score-{index}"))
                .flex()
                .items_center()
                .flex_1()
                .min_w_0()
                .gap_1()
                .text_xs()
                .text_color(color)
                .child(
                    div()
                        .debug_selector(move || format!("photos-score-label-{index}"))
                        .min_w_0()
                        .truncate()
                        .child(tr("Score")),
                )
                .child(numeric_font_in(
                    div()
                        .debug_selector(move || format!("photos-score-value-{index}"))
                        .flex_none()
                        .whitespace_nowrap()
                        .child(gpui::text!(value)),
                    cx,
                ))
                .into_any_element()
        } else {
            numeric_font_in(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_xs()
                    .text_color(color)
                    .child(gpui::text!(details)),
                cx,
            )
            .into_any_element()
        };
        div()
            .id(footer_id)
            .flex()
            .h(px(TILE_FOOTER_HEIGHT))
            .flex_none()
            .flex_col()
            .justify_center()
            .gap_0p5()
            .px_1p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .when(scored, |header| {
                        header.child(
                            div()
                                .debug_selector(move || format!("photos-score-status-{index}"))
                                .flex_none()
                                .max_w_full()
                                .truncate()
                                .text_xs()
                                .text_color(color)
                                .child(gpui::text!(short_status.to_owned())),
                        )
                    })
                    .child(
                        // Secondary context may shrink or elide on small tiles,
                        // so it cannot squeeze the status below its text width.
                        div()
                            .flex()
                            .items_center()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .when(scored, |context| context.pl_1().gap_1())
                            .child(
                                div()
                                    .debug_selector(move || format!("photos-album-title-{index}"))
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(gpui::text!(title.to_owned())),
                            )
                            .when(scored && photo.is_favorite != 0, |context| {
                                context.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .text_color(color)
                                        .child("★"),
                                )
                            })
                            .when(scored && photo.live_video_url.is_some(), |context| {
                                context.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .text_color(color)
                                        .child("Live"),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .min_w_0()
                    .when(!scored, |row| row.child(dot()))
                    .child(metadata)
                    .child(select_button),
            )
    }

    fn select_tile(
        &mut self,
        key: &PhotoKey,
        range: bool,
        last_compact_row: bool,
        cx: &mut Context<'_, Self>,
    ) {
        if self.loading || self.busy {
            return;
        }
        if let Some(page) = &self.page {
            if range {
                self.selection.range(&page.items, key);
            } else if let Some(photo) = page
                .items
                .iter()
                .find(|photo| photo.uid == key.0 && photo.pid == key.1)
            {
                self.selection.toggle(photo);
            }
        }
        // A page that fits is also at the bottom until the selection bar appears.
        if last_compact_row && self.body_scroll.offset().y <= -self.body_scroll.max_offset().y {
            self.body_scroll.scroll_to_bottom();
        }
        cx.notify();
    }

    pub(super) fn footer(
        &self,
        compact: bool,
        selection: Option<Div>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let (pages, total) = self
            .page
            .as_ref()
            .map_or((1, 0), |page| (page.pages.max(1), page.total));
        let current = self.filters.page;
        let load_failed = self.page_items().iter().any(|photo| {
            self.thumbnails
                .get(&photo_key(photo))
                .is_some_and(Result::is_err)
        });
        let pending = self.results_loading(cx);
        let retaining = self.retaining_refresh_results(cx);
        let summary: SharedString = message(
            if total == 1 {
                "{} photo · Page {} of {}"
            } else {
                "{} photos · Page {} of {}"
            },
            &[&number(total), &number(current), &number(pages)],
        )
        .into();
        let announcement = if retaining {
            format!("{summary} · {}", tr("Loading photos…")).into()
        } else if pending {
            tr("Loading photos…").into()
        } else {
            summary.clone()
        };
        let placeholder = pending && !retaining;
        row()
            .debug_selector(|| "photos-pagination".to_owned())
            .justify_between()
            .flex_none()
            .min_w_0()
            .pt_1p5()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                row()
                    .child(
                        div()
                            .id("photos-page-summary")
                            .role(Role::Status)
                            .aria_label(announcement)
                            .relative()
                            .flex()
                            .items_center()
                            .gap_1()
                            // Reserve the settled count's width and a small progress slot.
                            .child(hint(summary, cx).when(placeholder, |label| label.opacity(0.)))
                            .child(
                                div()
                                    .id("photos-refresh-indicator")
                                    .size_3()
                                    .flex_none()
                                    .when(retaining, |slot| {
                                        slot.debug_selector(|| "photos-refresh-loading".to_owned())
                                            .child(
                                                Spinner::new()
                                                    .xsmall()
                                                    .color(cx.theme().muted_foreground),
                                            )
                                    }),
                            )
                            .when(placeholder, |summary| {
                                summary.child(
                                    div().absolute().inset_0().flex().items_center().child(
                                        div()
                                            .debug_selector(|| "photos-pending-summary".to_owned())
                                            .w_full()
                                            .h_2()
                                            .rounded_full()
                                            .bg(cx.theme().skeleton),
                                    ),
                                )
                            }),
                    )
                    .when(load_failed, |el| {
                        el.child(
                            Button::new("photos-retry")
                                .label(tr("Retry thumbnails"))
                                .on_click(cx.listener(|this, _, _, cx| this.retry_thumbnails(cx))),
                        )
                    }),
            )
            .children(selection)
            .child(self.pagination_controls(current, pages, compact, window, cx))
    }

    fn pagination_controls(
        &self,
        current: i64,
        pages: i64,
        compact: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let modal_inert = self.dialog_is_open() || modal_open(window, cx);
        let jump_input = studio_input_with_inert(
            &self.jump,
            "Page",
            "Page",
            false,
            modal_inert,
            gpui_component::Size::Medium,
            window,
            cx,
        );
        row()
            .child(
                Pagination::new("photos-pages")
                    .current_page(usize::try_from(current).unwrap_or(1))
                    .total_pages(usize::try_from(pages).unwrap_or(1))
                    .p_0()
                    .when(compact, Pagination::compact)
                    .disabled(modal_inert)
                    .on_click(cx.listener(|this, page: &usize, window, cx| {
                        if let Ok(page) = i64::try_from(*page) {
                            this.set_page(page, window, cx);
                        }
                    })),
            )
            .child(div().w(px(72.)).child(jump_input))
            .child(
                Button::new("photos-page-go")
                    .label(tr("Go"))
                    .accessibility_label(tr("Go to page"))
                    .debug_selector(|| "photos-page-go".into())
                    .on_click(cx.listener(|this, _, window, cx| this.jump_to_page(window, cx))),
            )
    }

    pub(crate) fn jump_to_page(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let value = self.jump.read(cx).value().trim().parse::<i64>();
        if let Ok(page) = value {
            self.set_page(page, window, cx);
        }
        self.jump.update(cx, |input, cx| {
            input.set_value(self.filters.page.to_string(), window, cx);
        });
        cx.notify();
    }
}

fn thumbnail_message(label: &'static str, cx: &App) -> AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .p_2()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(label)
        .into_any_element()
}

pub(super) fn thumbnail(
    render: &Arc<gpui::RenderImage>,
    square_edge: f32,
    photo: &PhotoItem,
) -> AnyElement {
    let source = render.size(0);
    let source_dimensions = (source.width.0 as f32, source.height.0 as f32);
    let Some((left, top, width, height)) = photo.face_box_norm.and_then(|focus| {
        crate::faces::cover_geometry(source_dimensions, (square_edge, square_edge), focus)
    }) else {
        return img(Arc::clone(render))
            .size_full()
            .object_fit(GRID_IMAGE_FIT)
            .into_any_element();
    };
    div()
        .relative()
        .size_full()
        .overflow_hidden()
        .child(
            img(Arc::clone(render))
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(width))
                .h(px(height))
                .object_fit(ObjectFit::Fill),
        )
        .into_any_element()
}
