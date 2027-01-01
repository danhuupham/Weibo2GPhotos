use super::{hint, photo_status_label, row};
use crate::PhotosPane;
use crate::masonry::Direction;
use crate::state::{PhotoKey, photo_key};
use gpui::prelude::*;
use gpui::{
    AnyElement, App, ClickEvent, Context, Div, ElementId, FontWeight, ObjectFit, Role,
    SharedString, Stateful, Window, div, img, point, px,
};
use gpui_component::alert::Alert;
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::skeleton::Skeleton;
use gpui_component::spinner::Spinner;
use gpui_component::{
    ActiveTheme as _, Disableable as _, ElementExt as _, Icon, IconName, Sizable as _, h_flex,
};
use std::sync::Arc;
use w2g_db::queries::{PhotoItem, PhotoSortOrder};
use w2g_studio_core::icons;
use w2g_studio_core::input::{COMPACT_RAIL_BREAKPOINT, STUDIO_RAIL_WIDTH, number};
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::motion::{self, HoverIconExt as _, MotionOffset};
use w2g_studio_core::theme::{
    empty_state, media_selection_mark, numeric_font_in, photo_caption_colors, photo_status_color,
    recessed_well_surface,
};

// Match the Studio toolbar's px_5 (1.25 rem), at every base text size.
pub(super) const PHOTO_GUTTER_REM: f32 = 1.25;
pub(super) const PHOTO_BOTTOM_INSET: f32 = 12.;
pub(super) const BACK_TO_TOP_SIZE: f32 = 44.;
pub(super) const GALLERY_IMAGE_FIT: ObjectFit = ObjectFit::Cover;

fn loading_photo_grid(columns: usize, card_width: f32, cx: &App) -> Stateful<Div> {
    let background = cx.theme().skeleton;
    let squares = (0..columns).map(|index| {
        let square = div()
            .id(("photos-loading-tile", index))
            .size(px(card_width))
            .flex_none()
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
        .gap_1()
        .children(squares)
}

pub(super) fn gallery_width(viewport_width: f32, rem_size: f32, fullscreen: bool) -> f32 {
    let rail = if fullscreen {
        0.
    } else if viewport_width < COMPACT_RAIL_BREAKPOINT {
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
    gallery_metrics_for(viewport_width, viewport_height, rem_size, false)
}

pub(crate) fn gallery_metrics_for(
    viewport_width: f32,
    viewport_height: f32,
    rem_size: f32,
    fullscreen: bool,
) -> (i64, i64, f32, bool) {
    let width = gallery_width(viewport_width, rem_size, fullscreen);
    // The SQL batch is only an estimate of one screen. Item heights do not
    // participate in query sizing, so decoding images cannot trigger a reload.
    let compact = width < 992. || viewport_height < 660.;
    // Hiding the rail gives each existing column more room; do not squeeze
    // in an extra column that could shrink photos on the same-size display.
    let normal_width = gallery_width(viewport_width, rem_size, false);
    let columns = ((normal_width / (rem_size * 11.)).floor() as i64).clamp(2, 5);
    let tile = ((width + rem_size * 0.25) / columns as f32 - rem_size * 0.25).floor();
    // Fullscreen removes the Studio header and status bar (about 5 rem).
    let chrome_rem = if fullscreen { 6. } else { 11. };
    let rows = (((viewport_height - chrome_rem * rem_size) / (tile + rem_size * 2.5)).ceil()
        as i64)
        .clamp(2, 6);
    (columns, rows, tile, compact)
}

impl PhotosPane {
    fn no_results(&self, cx: &Context<'_, Self>) -> Stateful<Div> {
        let (title, description) = if self.has_filters() {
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
            .when(!self.filters.note.trim().is_empty(), |panel| {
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
            })
    }

    pub(super) fn move_gallery_focus(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        if self.results_loading(cx)
            || self.busy
            || self.marquee.tracking()
            || self.tile_focus.is_empty()
            || self.tile_focus.len() != self.layout.tiles.len()
            || !self.accepts_rendered_action(self.workspace_generation, window, cx)
        {
            return false;
        }
        let top = -self.gallery_scroll.offset().y;
        let height = self.gallery_scroll.bounds().size.height;
        let current = self
            .tile_focus
            .iter()
            .position(|pair| pair.iter().any(|h| h.is_focused(window)));
        let target = if let Some(index) = current {
            self.layout.neighbour(index, direction)
        } else {
            // The shell forwards keys before the first Tab. Never take arrow
            // keys away from a filter or a toolbar control inside Photos.
            if !self.focus.is_focused(window) && self.focus.contains_focused(window, cx) {
                return false;
            }
            self.layout
                .tiles
                .iter()
                .position(|tile| tile.bottom() > top && tile.top() < top + height)
        };
        let max = self.gallery_scroll.max_offset().y;
        let Some(target) = target else {
            if current.is_some()
                && matches!(direction, Direction::Up | Direction::Down)
                && let Some(origin) = window.focused(cx)
            {
                // Keep focus on the origin until the new batch has been painted.
                self.pending_arrow = Some((origin, direction));
                self.extend_gallery(None, window, cx);
                if self.extending.is_none() {
                    self.pending_arrow = None;
                }
            }
            return true;
        };
        let tile = self.layout.tiles[target];
        let next = if tile.size.height > height {
            if direction == Direction::Up {
                tile.bottom() - height
            } else {
                tile.top()
            }
        } else {
            top.max(tile.bottom() - height).min(tile.top())
        }
        .clamp(px(0.), max);
        self.scroll_intent(top - next, cx);
        self.gallery_scroll.set_offset(point(px(0.), -next));
        self.tile_focus[target][0].focus(window, cx);
        cx.notify();
        true
    }

    pub(super) fn gallery(
        &mut self,
        columns: usize,
        card_width: f32,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        self.tile_focus.clear();
        let generation = self.workspace_generation;
        let query = self.query_id;
        let scroll = div()
            .id("photos-gallery")
            .debug_selector(|| "photos-gallery".to_owned())
            .role(Role::Region)
            .aria_label(tr("Photo results"))
            .size_full()
            .overflow_y_scroll()
            .on_scroll(cx.listener(|pane, event: &gpui::ScrollEvent, window, cx| {
                pane.scroll_intent(event.delta.pixel_delta(window.rem_size()).y, cx);
            }))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |pane, event, window, cx| {
                    if pane.query_id == query
                        && pane.accepts_rendered_action(generation, window, cx)
                    {
                        pane.begin_marquee(event, window, cx);
                    }
                }),
            )
            .track_scroll(&self.gallery_scroll);
        let overlay = self.marquee_overlay(cx);
        let wrap = |content: Stateful<Div>| {
            div()
                .debug_selector(|| "photos-body".to_owned())
                .relative()
                .flex_1()
                .w_full()
                .min_h_0()
                .child(content)
                .child(overlay)
                .vertical_scrollbar(&self.gallery_scroll)
        };
        if self.results_loading(cx)
            && !self.retaining_refresh_results(cx)
            && self.page_items().is_empty()
        {
            return wrap(scroll.child(loading_photo_grid(columns, card_width, cx)));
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
                                    .icon(icons::REFRESH)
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
        let pane = cx.weak_entity();
        let height = self.layout.height;
        let handle = self.gallery_scroll.clone();
        let may_extend = !self.loading
            && self.extension_failure.is_none()
            && !self.marquee.tracking()
            && self.extending.is_none()
            && !self.dialog_is_open()
            && self.workspace_active
            && !self.busy
            && !self.results_loading(cx)
            && !w2g_studio_core::input::modal_open(window, cx);
        let page = self.page.as_ref().expect("non-empty gallery");
        let edges = crate::feed::Edges::for_page(page, &self.layout);
        let lock = self.edge_lock;
        let mut handles = std::mem::take(&mut self.tile_focus);
        let grid = div()
            .relative()
            .w_full()
            .h(height)
            .flex_none()
            .when(may_extend && page.pages > 1, |grid| {
                grid.on_prepaint(move |_, window, _| {
                    let view = handle.bounds().size.height;
                    let top = -handle.offset().y;
                    if crate::feed::neighbour_batch(edges, height, view, top, lock).is_some() {
                        window.on_next_frame(move |window, cx| {
                            let _ =
                                pane.update(cx, |pane, cx| pane.extend_gallery(None, window, cx));
                        });
                    }
                })
            })
            .children(page.items.iter().zip(&self.layout.tiles).enumerate().map(
                |(index, (photo, frame))| {
                    let (tile, focus) = self.tile(
                        index,
                        (f32::from(frame.size.width), f32::from(frame.size.height)),
                        photo,
                        window,
                        cx,
                    );
                    handles.push(focus);
                    div()
                        .absolute()
                        .left(frame.left())
                        .top(frame.top())
                        .child(tile)
                },
            ));
        self.tile_focus = handles;
        // A new batch must be painted before its handles and scroll range are usable.
        if self.extending.is_none() && self.pending_arrow.is_some() {
            let pane = cx.weak_entity();
            window.on_next_frame(move |window, cx| {
                let _ = pane.update(cx, |pane, cx| {
                    if pane.query_id == query
                        && pane.workspace_generation == generation
                        && pane.extending.is_none()
                        && let Some((origin, direction)) = pane.pending_arrow.take()
                        && pane.extension_failure.is_none()
                        && origin.is_focused(window)
                        && !pane.dialog_is_open()
                    {
                        pane.move_gallery_focus(direction, window, cx);
                    }
                });
            });
        }
        wrap(scroll.child(grid)).when(
            self.show_back_to_top() && !self.results_loading(cx) && !self.busy,
            |body| {
                let label = tr("Back to top");
                body.child(
                    div()
                        .absolute()
                        .right(px(16.))
                        .bottom(px(PHOTO_BOTTOM_INSET))
                        .child(
                            Button::new("photos-back-to-top")
                                .debug_selector(|| "photos-back-to-top".to_owned())
                                .large()
                                .rounded_full()
                                .size(px(BACK_TO_TOP_SIZE))
                                .p_0()
                                .occlude()
                                .accessibility_label(label)
                                .icon_tooltip(format!("{label} (Home)"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if this.query_id == query
                                        && this.accepts_rendered_action(generation, window, cx)
                                    {
                                        this.back_to_top(window, cx);
                                    }
                                }))
                                .hover_icon(IconName::ArrowUp),
                        ),
                )
            },
        )
    }

    fn tile(
        &self,
        index: usize,
        size: (f32, f32),
        photo: &PhotoItem,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> (MotionOffset, [gpui::FocusHandle; 2]) {
        let key = photo_key(photo);
        let selected = self.marquee.selected(
            self.layout.tiles[index],
            self.selection.selected.contains_key(&key),
        );
        let enabled = !self.results_loading(cx) && !self.busy;
        let can_select = enabled && !self.marquee.tracking();
        let generation = self.workspace_generation;
        let query = self.query_id;
        let account = ElementId::from((ElementId::from("photo-tile"), key.0.clone()));
        // Keep both the focus handle and pending input state attached to the same photo.
        let tile_id = ElementId::from((account, key.1.clone()));
        let card_id = ElementId::from((tile_id.clone(), "card"));
        let hover_key = key.clone();
        let hovered = enabled
            && (self.hovered_photo.as_ref() == Some(&key)
                || self.hovered_select.as_ref() == Some(&key));
        let enter = if self.page_epoch == 0 || index >= motion::STAGGER_CAP_GRID {
            motion::SlideFadeSample::default()
        } else {
            motion::stagger_enter(
                format!("photo-tile-{}-{index}", self.page_epoch),
                index,
                motion::STAGGER_CAP_GRID,
                motion::STAGGER_STEP_GRID,
                point(px(0.), window.rem_size() * 0.25),
                motion::fast_enter_transition(cx),
                window,
                cx,
            )
        };
        // Align the painted tiles with their Masonry hit-test bounds during
        // a gesture, without dropping the retained entrance animation state.
        let enter = if self.marquee.active() {
            motion::SlideFadeSample::default()
        } else {
            enter
        };
        let selection_target = if selected { 1_f32 } else { 0. };
        let selection = if cx.reduce_motion() {
            selection_target
        } else {
            motion::spring(
                (tile_id.clone(), "selection"),
                selection_target,
                motion::spring_tactile(cx),
                window,
                cx,
            )
            .clamp(0., 1.)
        };
        let focus = window
            .use_keyed_state(tile_id.clone(), cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone()
            .tab_stop(enabled);
        let opener = focus.downgrade();
        let select_id = ElementId::from((tile_id.clone(), "select"));
        let select_focus = window
            .use_keyed_state((select_id.clone(), "focus"), cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone()
            .tab_stop(can_select);
        let keyboard_focused =
            enabled && focus.is_focused(window) && window.last_input_was_keyboard();
        let selection_focused = can_select && select_focus.is_focused(window);
        let caption_visible =
            hovered || keyboard_focused || (selection_focused && window.last_input_was_keyboard());
        let select_visible = selected || caption_visible || selection_focused;
        let thumbnail_state = self.thumbnails.get(&key);
        let media_surface = if thumbnail_state.is_some_and(Result::is_ok) {
            cx.theme().background
        } else {
            recessed_well_surface(cx)
        };
        let (preview, description) = match thumbnail_state {
            Some(Ok(render)) => {
                let opacity =
                    motion::thumb_fade_opacity((tile_id.clone(), "thumbnail"), window, cx);
                (thumbnail(render, size, opacity, index), None)
            }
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
        let title = if album.trim().is_empty() {
            identify
        } else {
            album
        };
        let flags = match (photo.is_favorite != 0, photo.live_video_url.is_some()) {
            (true, true) => " · ★ · Live",
            (true, false) => " · ★",
            (false, true) => " · Live",
            (false, false) => "",
        };
        let status = format!("{}{flags}", photo_status_label(&photo.status));
        let score = (self.filters.order == PhotoSortOrder::Score)
            .then(|| format!("{:.1}", photo.photo_score));
        let mut summary = status.clone();
        if let Some(value) = &score {
            summary.push_str(&format!(" · {}: {value}", tr("Photo score")));
        }
        if let Some(label) = description {
            summary.push_str(&format!(" · {label}"));
        }
        let select_label = if selected {
            tr("Deselect")
        } else {
            tr("Select")
        };
        let select_key = key.clone();
        let hover_select_key = key.clone();
        let (caption_surface, caption_ink) = photo_caption_colors(cx.theme());
        let select_hover_id = ElementId::from((select_id.clone(), "hover"));
        let select_button = Button::new(select_id)
            .track_focus(&select_focus)
            .ghost()
            .rounded_full()
            .size_8()
            .p_0()
            .toggled(selected)
            .disabled(!can_select)
            .accessibility_label(format!("{select_label} {identify}"))
            .tooltip(select_label)
            .debug_selector(|| format!("photos-select-{index}"))
            .child(if selection == 0. || selection == 1. {
                media_selection_mark(selection == 1., cx)
            } else {
                div()
                    .relative()
                    .size_5()
                    .child(media_selection_mark(false, cx))
                    .child(
                        media_selection_mark(true, cx)
                            .absolute()
                            .inset_0()
                            .opacity(selection),
                    )
            })
            .when(can_select, |el| {
                el.on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    if this.query_id == query
                        && !this.marquee.suppresses_click(event)
                        && this.accepts_rendered_action(generation, window, cx)
                    {
                        this.select_tile(&select_key, event.modifiers().shift, cx);
                    }
                }))
            });
        let range_target = key.clone();
        let open = div()
            .id(tile_id)
            .debug_selector(|| format!("photos-media-{index}"))
            .role(Role::Button)
            .aria_label(message("Inspect {} {}", &[&identify, &album]))
            .aria_description(summary)
            .relative()
            .size_full()
            .flex_none()
            .overflow_hidden()
            .bg(media_surface)
            .track_focus(&focus)
            .child(preview)
            .when(photo.status == "failed", |tile| {
                tile.child(
                    div()
                        .debug_selector(move || format!("photos-failed-{index}"))
                        .absolute()
                        .top_1()
                        .left_1()
                        .size_6()
                        .rounded_full()
                        .flex()
                        .justify_center()
                        .items_center()
                        .bg(cx.theme().background)
                        .text_color(cx.theme().danger)
                        .child(Icon::new(IconName::TriangleAlert).size_4()),
                )
            })
            .when_some(score, |tile, value| {
                tile.child(
                    numeric_font_in(div(), cx)
                        .debug_selector(move || format!("photos-score-{index}"))
                        .absolute()
                        .bottom_1()
                        .left_1()
                        .rounded_md()
                        .px_1()
                        .py_0p5()
                        .text_xs()
                        .whitespace_nowrap()
                        .bg(cx.theme().background.opacity(0.94))
                        .text_color(cx.theme().foreground)
                        .child(gpui::text!(id = "tile-score", value)),
                )
            })
            .when(caption_visible, |tile| {
                tile.child(
                    h_flex()
                        .debug_selector(move || format!("photos-caption-{index}"))
                        .absolute()
                        .left_0()
                        .right_0()
                        .when_else(
                            self.filters.order == PhotoSortOrder::Score,
                            Styled::bottom_8,
                            Styled::bottom_0,
                        )
                        .h_8()
                        .gap_1()
                        .overflow_hidden()
                        .bg(caption_surface)
                        .text_color(caption_ink)
                        .px_2()
                        // The selection button is its own hit target; text never runs underneath it.
                        .pr_8()
                        .child(
                            div()
                                .debug_selector(move || format!("photos-caption-title-{index}"))
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title.to_owned()),
                        )
                        .child(
                            h_flex()
                                .debug_selector(move || format!("photos-caption-status-{index}"))
                                .max_w(gpui::relative(0.45))
                                .min_w_0()
                                .gap_1()
                                .child(
                                    div()
                                        .size(px(6.))
                                        .flex_none()
                                        .rounded_full()
                                        .bg(photo_status_color(&photo.status, cx.theme())),
                                )
                                .child(div().min_w_0().truncate().text_xs().child(status)),
                        ),
                )
            })
            .when(selected, |tile| {
                tile.child(
                    div()
                        .absolute()
                        .inset_0()
                        .border_2()
                        .border_color(cx.theme().primary),
                )
            })
            .when(keyboard_focused, |el| {
                // A two-tone inset frame stays distinct from selection's accent
                // border and arbitrary image colors without changing tile layout.
                el.child(
                    div()
                        .debug_selector(|| format!("photos-focus-ring-{index}"))
                        .absolute()
                        .inset(px(1.))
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
                // GPUI synthesizes clicks only for unmodified Enter/Space. Keep those
                // as Inspect and expose the pointer's Shift range to the keyboard.
                el.on_key_down(
                    cx.listener(move |this, event: &gpui::KeyDownEvent, window, cx| {
                        if event.keystroke.key == "space"
                            && event.keystroke.modifiers == gpui::Modifiers::shift()
                            && !event.is_held
                            && this.query_id == query
                            && this.accepts_rendered_action(generation, window, cx)
                        {
                            this.select_tile(&range_target, true, cx);
                            cx.stop_propagation();
                        }
                    }),
                )
                .on_click(cx.listener(
                    move |this, event: &ClickEvent, window, cx| {
                        if this.query_id != query
                            || this.marquee.suppresses_click(event)
                            || !this.accepts_rendered_action(generation, window, cx)
                            || this.results_loading(cx)
                            || !this
                                .page_items()
                                .iter()
                                .any(|item| item.uid == key.0 && item.pid == key.1)
                        {
                            return;
                        }
                        let modifiers = event.modifiers();
                        if modifiers.shift || modifiers.control || modifiers.platform {
                            this.select_tile(&key, modifiers.shift, cx);
                            this.focus.focus(window, cx);
                        } else if !this.selection.selected.is_empty()
                            && !matches!(event, ClickEvent::Keyboard(_))
                        {
                            this.select_tile(&key, false, cx);
                        } else {
                            this.open_photo_from_tile(key.clone(), opener.clone(), window, cx);
                        }
                    },
                ))
            });
        let card = div()
            .id(card_id)
            .when(index + 1 == self.page_items().len(), |tile| {
                tile.debug_selector(|| "photos-tile-last".to_owned())
            })
            .on_hover(cx.listener(move |pane, inside: &bool, _, cx| {
                if !pane.workspace_active || pane.workspace_generation != generation {
                    return;
                }
                if *inside || pane.hovered_photo.as_ref() == Some(&hover_key) {
                    pane.hovered_photo = inside.then(|| hover_key.clone());
                    cx.notify();
                }
            }))
            .relative()
            .flex()
            .flex_col()
            .w(px(size.0))
            .h(px(size.1))
            .flex_none()
            .child(open)
            // Hidden controls must not leave invisible click targets over the image.
            .when(select_visible, |card| {
                card.child(
                    div()
                        .id(select_hover_id)
                        .absolute()
                        .bottom_0()
                        .right_0()
                        // Occlude the Inspect tile, not the Kit Button itself. The
                        // wrapper tracks the pointer as it leaves the card hitbox.
                        .occlude()
                        .on_hover(cx.listener(move |pane, inside: &bool, _, cx| {
                            if !pane.workspace_active || pane.workspace_generation != generation {
                                return;
                            }
                            if *inside || pane.hovered_select.as_ref() == Some(&hover_select_key) {
                                pane.hovered_select = inside.then(|| hover_select_key.clone());
                                cx.notify();
                            }
                        }))
                        .child(select_button),
                )
            });
        (
            MotionOffset::new(card.opacity(enter.opacity), enter.offset),
            [focus, select_focus],
        )
    }

    fn select_tile(&mut self, key: &PhotoKey, range: bool, cx: &mut Context<'_, Self>) {
        if self.results_loading(cx) || self.busy || self.marquee.tracking() {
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
        cx.notify();
    }

    pub(super) fn query_tools(&self, cx: &mut Context<'_, Self>) -> Div {
        let total = self.page.as_ref().map_or(0, |page| page.total);
        let load_failed = self.page_items().iter().any(|photo| {
            self.thumbnails
                .get(&photo_key(photo))
                .is_some_and(Result::is_err)
        });
        let pending = self.results_loading(cx);
        let retaining = self.retaining_refresh_results(cx) || self.extending.is_some();
        let summary: SharedString = format!("{}: {}", tr("Results"), number(total)).into();
        let announcement = if retaining {
            format!("{summary} · {}", tr("Loading photos…")).into()
        } else if pending {
            tr("Loading photos…").into()
        } else {
            summary.clone()
        };
        let placeholder = pending && !retaining;
        h_flex()
            .debug_selector(|| "photos-query-tools".to_owned())
            .w(gpui::rems(12.))
            .max_w_full()
            .h_8()
            .flex_none()
            .gap_1()
            .child(
                div()
                    .flex_1()
                    .id("photos-summary")
                    .debug_selector(|| "photos-summary".to_owned())
                    .min_w_0()
                    .role(Role::Status)
                    .aria_label(announcement)
                    .when(!placeholder, |el| {
                        let summary = summary.clone();
                        el.tooltip(move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(summary.clone()).build(window, cx)
                        })
                    })
                    .relative()
                    .flex()
                    .items_center()
                    .gap_1()
                    // Reserve the settled count's width and a small progress slot.
                    .child(
                        hint(summary, cx)
                            .min_w_0()
                            .truncate()
                            .when(placeholder, |label| label.opacity(0.)),
                    )
                    .child(
                        div()
                            .id("photos-refresh-indicator")
                            .size_3()
                            .flex_none()
                            .when(retaining, |slot| {
                                slot.debug_selector(|| "photos-refresh-loading".to_owned())
                                    .child(
                                        Spinner::new().xsmall().color(cx.theme().muted_foreground),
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
                                    .rounded(cx.theme().radius_tokens().sm)
                                    .bg(cx.theme().skeleton),
                            ),
                        )
                    }),
            )
            .when(self.extension_failure.is_some(), |el| {
                el.child(
                    Button::new("photos-retry-feed")
                        .debug_selector(|| "photos-retry-feed".to_owned())
                        .small()
                        .label(tr("Retry loading"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.retry_feed(window, cx);
                        })),
                )
            })
            .when(load_failed, |el| {
                el.child(
                    Button::new("photos-retry")
                        .debug_selector(|| "photos-retry".to_owned())
                        .accessibility_label(tr("Retry thumbnails"))
                        .on_click(cx.listener(|this, _, _, cx| this.retry_thumbnails(cx)))
                        .icon_tooltip(tr("Retry thumbnails"))
                        .hover_icon(icons::REFRESH),
                )
            })
    }
}

fn thumbnail_message(label: &'static str, cx: &App) -> AnyElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_1()
        .p_2()
        .text_center()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(Icon::new(IconName::GalleryVerticalEnd).size_5())
        .child(label)
        .into_any_element()
}

fn thumbnail(
    render: &Arc<gpui::RenderImage>,
    viewport: (f32, f32),
    opacity: f32,
    index: usize,
) -> AnyElement {
    // Layout uses stored dimensions; the actual oriented image may be quite different.
    img(Arc::clone(render))
        .opacity(opacity)
        .debug_selector(|| {
            let phase = if opacity == 0. {
                "start"
            } else if opacity < 1. {
                "fading"
            } else {
                "visible"
            };
            format!("photos-thumb-{index}-{phase}")
        })
        .size_full()
        // GPUI otherwise sizes this element to the intrinsic image ratio, before fitting.
        .aspect_ratio(viewport.0 / viewport.1)
        .object_fit(GALLERY_IMAGE_FIT)
        .into_any_element()
}
