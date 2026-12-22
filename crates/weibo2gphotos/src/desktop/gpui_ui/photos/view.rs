use std::sync::Arc;

use crate::desktop::gpui_ui::locale::{message, tr};
use crate::desktop::gpui_ui::{
    COMPACT_RAIL_BREAKPOINT, STUDIO_RAIL_WIDTH, content_viewport, number,
    theme::{FontRole, Tone, card, empty_state, eyebrow, paint_scope, tone, with_role_font},
};
use gpui::{
    AnyElement, ClickEvent, ClipboardItem, Context, Div, ElementId, Focusable as _, FontWeight,
    KeyDownEvent, ObjectFit, Role, SharedString, Stateful, Window, div, img, prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, FocusTrapElement as _, IconName, Selectable as _,
    button::{Button, ButtonVariants},
    popover::Popover,
    scroll::ScrollableElement as _,
    skeleton::Skeleton,
};
use w2g_core::datetime::{format_weibo_datetime, parse_stored_datetime};
use w2g_core::text::{vietnamese_fold, vietnamese_sort_key};
use w2g_db::queries::{PhotoDetail, PhotoItem, PhotoSortOrder};
use w2g_sync::maint::photo_actions::{PhotoActionKind, PhotoActionOutcome};

use super::state::{PhotoKey, photo_key};
use super::{CleanupReview, PhotosPane, PickerChoices, STATUSES};

const GRID_GAP: f32 = 10.;
// Studio's rail and the Photos pane's two 20 px insets are outside the gallery.
const PHOTO_GUTTER: f32 = 20.;
const PHOTO_BOTTOM_INSET: f32 = 12.;
const TILE_FOOTER_HEIGHT: f32 = 46.;
const WIDE_CHROME_HEIGHT: f32 = 268.;
const WIDE_MIN_TILE: f32 = 148.;
const WIDE_MAX_TILE: f32 = 224.;
const GRID_IMAGE_FIT: ObjectFit = ObjectFit::Cover;
const LOUPE_IMAGE_FIT: ObjectFit = ObjectFit::Contain;
const LOUPE_STATUS_HEIGHT: f32 = 26.;
pub(super) const LOUPE_WELL_SELECTOR: &str = "photos-loupe-well";
pub(super) const LOUPE_IMAGE_SELECTOR: &str = "photos-loupe-image";
pub(super) const LOUPE_WELL_LOADING_SELECTOR: &str = "photos-loupe-well-loading";
pub(super) const LOUPE_PREVIEW_LOADING_SELECTOR: &str = "photos-loupe-preview-loading";
pub(super) const LOUPE_PREVIEW_ERROR_SELECTOR: &str = "photos-loupe-preview-error";
pub(super) const LOUPE_DETAILS_LOADING_SELECTOR: &str = "photos-loupe-details-loading";
pub(super) const LOUPE_DETAILS_SELECTOR: &str = "photos-loupe-details";
pub(super) const LOUPE_DETAILS_ACTIONS_SELECTOR: &str = "photos-loupe-details-actions";
pub(super) const LOUPE_COPY_SELECTORS: [&str; 3] = [
    "photos-loupe-pid",
    "photos-loupe-post-id",
    "photos-loupe-media-key",
];

const SORTS: &[(PhotoSortOrder, &str)] = &[
    (PhotoSortOrder::Newest, "Newest taken"),
    (PhotoSortOrder::Oldest, "Oldest taken"),
    (PhotoSortOrder::Uploads, "Latest uploaded"),
    (PhotoSortOrder::Score, "Highest score"),
];
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Picker {
    Album,
    Account,
}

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

fn loading_photo_grid(
    columns: usize,
    card_width: f32,
    compact: bool,
    cx: &gpui::App,
) -> Stateful<Div> {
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

fn row() -> Div {
    div().flex().items_center().flex_wrap().gap_2()
}

fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
    active: bool,
) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.clone())
        .focusable()
        .tab_stop(enabled)
        .rounded_md()
        .min_h(px(34.))
        .border_1()
        .border_color(tone(if active { Tone::Accent } else { Tone::Border }))
        .bg(tone(if active {
            Tone::Selected
        } else {
            Tone::Surface
        }))
        .flex()
        .items_center()
        .px_3()
        .py_1()
        .text_sm()
        .text_color(tone(if !enabled {
            Tone::Disabled
        } else if active {
            Tone::Accent
        } else {
            Tone::Text
        }))
        .when(enabled, |el| {
            el.cursor_pointer()
                .hover(|el| el.bg(tone(Tone::Hover)))
                .focus_visible(move |el| {
                    el.border_color(tone(if active { Tone::Text } else { Tone::Accent }))
                })
        })
        .child(label)
}

fn hint(text: impl Into<SharedString>) -> Div {
    div()
        .text_sm()
        .text_color(tone(Tone::Muted))
        .child(text.into())
}

fn status_message(title: &str, description: String, color: Tone) -> Div {
    card()
        .w_full()
        .max_w(px(680.))
        .gap_1()
        .child(
            div()
                .text_color(tone(color))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.to_owned()),
        )
        .child(hint(description))
}

fn selection_label(label: &str, selected: bool) -> String {
    if selected {
        message("{}, selected", &[&label])
    } else {
        label.to_owned()
    }
}

fn gallery_width(viewport_width: f32) -> f32 {
    let rail = if viewport_width < COMPACT_RAIL_BREAKPOINT {
        f32::from(gpui_component::sidebar::COLLAPSED_WIDTH)
    } else {
        STUDIO_RAIL_WIDTH
    };
    (viewport_width - rail - 2. * PHOTO_GUTTER).max(300.)
}

fn gallery_metrics(viewport_width: f32, viewport_height: f32) -> (i64, i64, f32, bool) {
    let width = gallery_width(viewport_width);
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
        let visible_height = (viewport_height - 236.).max(180.);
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

impl PhotosPane {
    fn panel_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<'_, Self>) {
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
        if key == "escape" {
            if self.cleanup_review.is_some() {
                self.close_review(cx);
            } else if self.loupe.target.is_some() {
                self.dismiss_loupe(window, cx);
            } else if self.picker.take().is_none() {
                self.selection.clear();
            }
            cx.stop_propagation();
            cx.notify();
        } else if self.cleanup_review.is_none() && self.loupe.target.is_some() {
            let delta = match key {
                "left" => -1,
                "right" => 1,
                _ => 0,
            };
            if delta != 0 {
                self.step_loupe(delta, window, cx);
                cx.stop_propagation();
            }
        } else if self.cleanup_review.is_none() && ctrl {
            match key {
                "f" => self.focus_search(window, cx),
                "left" => self.set_page(self.filters.page.saturating_sub(1), cx),
                "right" => self.set_page(self.filters.page.saturating_add(1), cx),
                _ => return,
            }
            cx.stop_propagation();
        }
    }

    fn has_filters(&self) -> bool {
        !self.filters.album.is_empty()
            || !self.filters.uid.is_empty()
            || !self.filters.status.is_empty()
            || !self.filters.note.trim().is_empty()
    }

    fn filter_card(&self, compact: bool, cx: &mut Context<'_, Self>) -> Div {
        card()
            .px_3()
            .py_2()
            .gap_1p5()
            .when(compact, |filters| filters.p_2().gap_1())
            .flex_none()
            .child(
                row()
                    .justify_between()
                    .child(
                        self.filter_scope_row(compact, cx)
                            .flex_1()
                            .min_w(px(if compact { 240. } else { 380. })),
                    )
                    .when(!compact || self.compact_filters_open, |el| {
                        el.child(self.sort_row(cx))
                    }),
            )
            .when(!compact || self.compact_filters_open, |filters| {
                filters.child(
                    row()
                        .justify_between()
                        .child(self.status_row(cx))
                        .child(Self::reset_filters_button(cx)),
                )
            })
    }

    fn filter_scope_row(&self, compact: bool, cx: &mut Context<'_, Self>) -> Div {
        let album = SharedString::from(if self.filters.album.is_empty() {
            tr("All albums")
        } else {
            self.filters.album.as_str()
        });
        let account = SharedString::from(if self.filters.uid.is_empty() {
            tr("All accounts").to_owned()
        } else {
            self.users
                .iter()
                .find(|user| user.uid == self.filters.uid)
                .and_then(|user| user.screen_name.as_deref())
                .map_or_else(
                    || self.filters.uid.clone(),
                    |name| format!("{name} ({})", self.filters.uid),
                )
        });
        row()
            .child(
                div()
                    .flex_1()
                    .min_w(px(if compact { 128. } else { 160. }))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        if event.keystroke.key == "enter" {
                            this.search_id = this.search_id.wrapping_add(1);
                            let value = this.note.read(cx).text().trim().to_owned();
                            if this.filters.note.trim() != value.as_str() {
                                this.filters.note = value;
                                this.change_filter(cx);
                            }
                        }
                    }))
                    .child(self.note.clone()),
            )
            .child(self.picker_button(Picker::Album, album, compact, cx))
            .child(self.picker_button(Picker::Account, account, compact, cx))
            .when(compact, |el| el.child(self.compact_filters_button(cx)))
    }

    fn compact_filters_button(&self, cx: &mut Context<'_, Self>) -> Stateful<Div> {
        let open = self.compact_filters_open;
        let changed =
            !self.filters.status.is_empty() || self.filters.order != PhotoSortOrder::Newest;
        let label = match (open, changed) {
            (true, _) => tr("Fewer filters"),
            (false, true) => tr("More filters · active"),
            (false, false) => tr("More filters"),
        };
        button("photos-more-filters", label, true, open || changed)
            .debug_selector(|| "photos-more-filters".to_owned())
            .aria_expanded(open)
            .on_click(cx.listener(|pane, _, _, cx| {
                pane.compact_filters_open = !pane.compact_filters_open;
                cx.notify();
            }))
    }

    fn reset_filters_button(cx: &mut Context<'_, Self>) -> Stateful<Div> {
        button("photos-reset", tr("Reset filters"), true, false)
            .min_h(px(26.))
            .px_2()
            .text_xs()
            .debug_selector(|| "photos-reset-filters".to_owned())
            .on_click(cx.listener(|this, _, _, cx| {
                this.reset(cx);
                // This changes the query even when a filtered page is still loading.
                this.load(true, cx);
            }))
    }

    fn sort_row(&self, cx: &mut Context<'_, Self>) -> Div {
        row()
            .gap_0p5()
            .p_0p5()
            .rounded_md()
            .bg(tone(Tone::Inset))
            .children(SORTS.iter().enumerate().map(|(index, (order, label))| {
                let order = *order;
                let selected = order == self.filters.order;
                button(("photos-sort", index), tr(label), true, selected)
                    .min_h(px(30.))
                    .px_2()
                    .when(!selected, |el| {
                        el.bg(gpui::transparent_black())
                            .border_color(gpui::transparent_black())
                    })
                    .aria_label(selection_label(tr(label), selected))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.filters.order != order {
                            this.filters.order = order;
                            this.change_filter(cx);
                        }
                    }))
            }))
    }

    fn status_row(&self, cx: &mut Context<'_, Self>) -> Div {
        row()
            .gap_1()
            .child(eyebrow(tr("STATUS")).mr_1())
            .children(STATUSES.iter().enumerate().map(|(index, (status, text))| {
                let status = *status;
                let selected = status == self.filters.status;
                button(("photos-status", index), tr(text), true, selected)
                    .rounded_full()
                    .px_2()
                    .py_0p5()
                    .min_h(px(26.))
                    .text_xs()
                    .when(!selected, |el| {
                        el.border_color(gpui::transparent_black())
                            .text_color(tone(Tone::Muted))
                    })
                    .aria_label(selection_label(tr(text), selected))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.filters.status != status {
                            status.clone_into(&mut this.filters.status);
                            this.change_filter(cx);
                        }
                    }))
            }))
    }

    fn picker_button(
        &self,
        picker: Picker,
        label: SharedString,
        compact: bool,
        cx: &mut Context<'_, Self>,
    ) -> Popover {
        let (id, active) = match picker {
            Picker::Album => ("photos-album", !self.filters.album.is_empty()),
            Picker::Account => ("photos-account", !self.filters.uid.is_empty()),
        };
        let open = self.picker == Some(picker);
        let trigger = Button::new(id)
            .outline()
            .debug_selector(move || id.to_owned())
            .selected(active)
            .aria_expanded(open)
            .accessibility_label(label.clone())
            .child(
                div()
                    .max_w(px(if compact { 108. } else { 190. }))
                    .truncate()
                    .child(label.clone()),
            )
            .when(active, |el| el.tooltip(label))
            .dropdown_caret(true);
        Popover::new((ElementId::from("photos-filter"), id))
            .anchor(gpui::Anchor::TopRight)
            .open(open)
            .trigger(trigger)
            .track_focus(&self.picker_search.focus_handle(cx))
            .on_open_change(cx.listener(move |pane, open, _, cx| {
                if *open {
                    pane.picker = Some(picker);
                    pane.picker_search
                        .update(cx, |input, cx| input.set_text("", cx));
                } else if pane.picker == Some(picker) {
                    pane.picker = None;
                }
                cx.notify();
            }))
            .w(px(380.))
            .when(open, |popover| popover.child(self.picker_panel(picker, cx)))
    }

    fn picker_options(&self, picker: Picker) -> Vec<(String, String)> {
        let mut options: Vec<_> = match picker {
            Picker::Album => self
                .albums
                .iter()
                .map(|album| {
                    (
                        album.album_name.clone(),
                        format!("{} ({})", album.album_name, number(album.uploaded)),
                    )
                })
                .collect(),
            Picker::Account => self
                .users
                .iter()
                .filter(|user| {
                    self.filters.album.is_empty()
                        || user.albums.as_deref() == Some(&self.filters.album)
                })
                .map(|user| {
                    (
                        user.uid.clone(),
                        user.screen_name
                            .as_deref()
                            .filter(|name| !name.is_empty())
                            .map_or_else(
                                || user.uid.clone(),
                                |name| format!("{name} ({})", user.uid),
                            ),
                    )
                })
                .collect(),
        };
        options.sort_by_cached_key(|(_, label)| vietnamese_sort_key(label));
        options.insert(
            0,
            (
                String::new(),
                match picker {
                    Picker::Album => tr("All albums"),
                    Picker::Account => tr("All accounts"),
                }
                .to_owned(),
            ),
        );
        options
    }

    fn apply_picker(
        &mut self,
        picker: Picker,
        value: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.picker = None;
        match picker {
            Picker::Album if self.filters.album != value => {
                value.clone_into(&mut self.filters.album);
                if !value.is_empty()
                    && self
                        .users
                        .iter()
                        .filter(|user| user.uid == self.filters.uid)
                        .all(|user| user.albums.as_deref() != Some(value))
                {
                    self.filters.uid.clear();
                }
            }
            Picker::Account => value.clone_into(&mut self.filters.uid),
            Picker::Album => {}
        }
        self.focus.focus(window, cx);
        self.change_filter(cx);
    }

    fn picker_panel(&self, picker: Picker, cx: &mut Context<'_, Self>) -> AnyElement {
        let panel = div()
            .id("photos-picker")
            .debug_selector(|| "photos-picker".to_owned())
            .flex()
            .flex_col()
            .gap_2()
            .child(eyebrow(match picker {
                Picker::Album => tr("CHOOSE AN ALBUM"),
                Picker::Account => tr("CHOOSE AN ACCOUNT"),
            }))
            .child(self.picker_search.clone());
        match self.picker_choices {
            PickerChoices::Loading => {
                return panel
                    .child(
                        div()
                            .id("photos-picker-status")
                            .role(Role::Status)
                            .aria_label(tr("Loading local choices…"))
                            .child(div().w(px(144.)).h_4().rounded_md().bg(cx.theme().skeleton)),
                    )
                    .into_any_element();
            }
            PickerChoices::Unavailable => {
                return panel
                    .child(
                        div()
                            .id("photos-picker-status")
                            .role(Role::Status)
                            .child(hint(tr("Could not load local choices."))),
                    )
                    .child(
                        row().child(
                            button("photos-picker-retry", tr("Retry choices"), true, false)
                                .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                        ),
                    )
                    .into_any_element();
            }
            PickerChoices::Ready => {}
        }
        let query = vietnamese_fold(self.picker_search.read(cx).text());
        let active = match picker {
            Picker::Album => &self.filters.album,
            Picker::Account => &self.filters.uid,
        };
        let mut options = self.picker_options(picker);
        let configured_empty = options.len() == 1;
        options.retain(|(value, label)| {
            query.is_empty() || value.contains(&query) || vietnamese_fold(label).contains(&query)
        });
        panel
            .when(options.is_empty(), |el| {
                el.child(hint(tr("No matching choices.")))
            })
            .when(configured_empty && query.is_empty(), |el| {
                el.child(hint(match picker {
                    Picker::Album => tr("No configured albums yet."),
                    Picker::Account => tr("No configured accounts yet."),
                }))
            })
            .child(
                div()
                    .id("photos-picker-options")
                    .overflow_y_scroll()
                    .max_h(px(186.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(
                        options
                            .into_iter()
                            .enumerate()
                            .map(|(index, (value, label))| {
                                let selected = &value == active;
                                button(("photos-picker-choice", index), label, true, selected)
                                    .flex_none()
                                    .when(!selected, |row| {
                                        row.border_color(gpui::transparent_black())
                                    })
                                    .on_click(cx.listener(move |this, _, win, cx| {
                                        this.apply_picker(picker, &value, win, cx);
                                    }))
                            }),
                    ),
            )
            .into_any_element()
    }

    fn select_page_button(&self, page_selected: bool, cx: &Context<'_, Self>) -> Stateful<Div> {
        let can_select = !self.loading && !self.busy && !self.page_items().is_empty();
        button(
            "photos-select-page",
            if page_selected {
                tr("Deselect page")
            } else {
                tr("Select page")
            },
            can_select,
            page_selected,
        )
        .min_h(px(30.))
        .when(can_select, |el| {
            el.on_click(cx.listener(|this, _, _, cx| {
                if let Some(page) = &this.page {
                    this.selection.toggle_page(&page.items);
                }
                cx.notify();
            }))
        })
    }

    fn selection_bar(&self, cx: &mut Context<'_, Self>) -> Div {
        let items = self.page_items();
        let (visible, uploaded) = self.selection.page_counts(items);
        let page_selected = !items.is_empty() && visible == items.len();
        let count = self.selection.selected.len();
        let selected_label = if count > visible {
            message(
                "{} selected ({} off this page)",
                &[&count, &(count - visible)],
            )
        } else {
            message("{} selected", &[&count])
        };
        let select = self.select_page_button(page_selected, cx);
        if count == 0 && !self.busy {
            return row().flex_none().child(select).child(hint(tr(
                "Click a photo to inspect it. Shift-click to select a range.",
            )));
        }
        let clear = button("photos-clear", tr("Clear"), !self.busy, false)
            .min_h(px(30.))
            .aria_label(tr("Clear selection"))
            .when(!self.busy, |el| {
                el.on_click(cx.listener(|this, _, _, cx| {
                    this.selection.clear();
                    cx.notify();
                }))
            });
        let page_ready = !self.results_loading(cx);
        let actions = [
            (PhotoActionKind::Trash, tr("Review Trash")),
            (PhotoActionKind::Archive, tr("Review Archive")),
            (PhotoActionKind::Unarchive, tr("Unarchive")),
            (PhotoActionKind::Restore, tr("Restore")),
        ];
        row()
            .flex_none()
            .flex_wrap()
            .justify_between()
            .child(
                row()
                    .child(select)
                    .child(
                        div()
                            .id("photos-selection-count")
                            .role(Role::Status)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_sm()
                            .child(selected_label),
                    )
                    .when(count > 0, |el| el.child(clear)),
            )
            .when(count > 0, |el| {
                let mut controls = row()
                    .flex_wrap()
                    .gap_1()
                    .debug_selector(|| "photos-selection-actions".to_owned())
                    .child(hint(tr("This page")).mr_1());
                let mut show_scope = count > visible;
                for (index, (kind, text)) in actions.into_iter().enumerate() {
                    let review = matches!(kind, PhotoActionKind::Archive | PhotoActionKind::Trash);
                    let eligible = if review {
                        uploaded
                    } else {
                        self.selection.targets(kind).count()
                    };
                    if !review && eligible == 0 {
                        continue;
                    }
                    if !review && show_scope {
                        controls = controls.child(
                            hint(tr("All pages"))
                                .ml_3()
                                .debug_selector(|| "photos-all-pages".to_owned()),
                        );
                        show_scope = false;
                    }
                    let ready = if review { page_ready } else { !self.loading };
                    let enabled = ready && !self.busy && eligible > 0;
                    let label = if review {
                        text.to_owned()
                    } else {
                        format!("{text} ({eligible})")
                    };
                    controls = controls.child(
                        button(("photos-action", index), label, enabled, false)
                            .min_h(px(30.))
                            .debug_selector(move || text.to_owned())
                            .px_2()
                            .when(review, |el| {
                                el.aria_label(message(
                                    "{} for selected photos on this page",
                                    &[&text],
                                ))
                            })
                            .when(enabled, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    this.request_action(kind, cx);
                                }))
                            }),
                    );
                }
                el.child(controls).when(uploaded == 0 && !self.busy, |el| {
                    el.child(hint(tr(
                        "Select an uploaded photo on this page to review Archive or Trash.",
                    )))
                })
            })
            .when(self.busy, |el| {
                el.child(
                    div()
                        .id("photos-working")
                        .role(Role::Status)
                        .child(hint(tr("Working…"))),
                )
            })
    }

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
            ))
            .when(
                !out_of_range && !self.filters.note.trim().is_empty(),
                |panel| {
                    panel.child(
                        button("clear-note", tr("Clear note search"), true, false)
                            .debug_selector(|| "clear-note".into())
                            .on_click(cx.listener(|pane, _, _, cx| {
                                pane.search_id = pane.search_id.wrapping_add(1);
                                pane.note.update(cx, |input, cx| input.set_text("", cx));
                                pane.filters.note.clear();
                                pane.change_filter(cx);
                            })),
                    )
                },
            )
    }

    fn gallery(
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
                gallery
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.gallery_scroll)
            });
        let wrap = |content: Stateful<Div>| {
            if compact {
                div().w_full().flex_none().child(content)
            } else {
                // Kit's vertical scrollbar hides itself when the grid fits without overflow,
                // and appears only if transient notices or wrapped filters shrink the gallery.
                div()
                    .relative()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .child(content)
                    .vertical_scrollbar(&self.gallery_scroll)
            }
        };
        if self.results_loading(cx) && self.page_items().is_empty() {
            return wrap(scroll.child(loading_photo_grid(columns, card_width, compact, cx)));
        }
        if let Some(error) = &self.error {
            return wrap(
                scroll.child(
                    div().id("photos-state").role(Role::Status).child(
                        status_message(tr("Could not load photos"), error.clone(), Tone::Danger)
                            .child(
                                row().child(
                                    button(
                                        "photos-retry-load",
                                        tr("Retry loading"),
                                        !self.loading,
                                        false,
                                    )
                                    .when(
                                        !self.loading,
                                        |el| {
                                            el.on_click(
                                                cx.listener(|this, _, _, cx| this.refresh(cx)),
                                            )
                                        },
                                    ),
                                ),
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
                self.tile(index, card_width, photo, window, cx)
                    .when(index == last_index, |tile| {
                        tile.debug_selector(|| "photos-tile-last".to_owned())
                    })
            },
        ));
        wrap(scroll.child(div().w_full().flex().justify_center().child(grid)))
    }

    fn tile(
        &self,
        index: usize,
        size: f32,
        photo: &PhotoItem,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let key = photo_key(photo);
        let selected = self.selection.selected.contains_key(&key);
        let enabled = !self.loading && !self.busy;
        let account = ElementId::from((ElementId::from("photo-tile"), key.0.clone()));
        // Keep both the focus handle and pending input state attached to the same photo.
        let tile_id = ElementId::from((account, key.1.clone()));
        let focus = window
            .use_keyed_state(tile_id.clone(), cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone()
            .tab_stop(enabled);
        let opener = focus.downgrade();
        // The card and media each have a 1 px border. The footer is separate:
        // the image's inner width and height must both be size minus both borders.
        let media_side = size - 2.;
        let image_side = media_side - 2.;
        let (preview, description) = match self.thumbnails.get(&key) {
            Some(Ok(render)) => (thumbnail(render, image_side, photo), None),
            Some(Err(_)) => {
                let label = tr("Thumbnail unavailable");
                (thumbnail_message(label), Some(label))
            }
            None => (
                div().size_full().bg(cx.theme().skeleton).into_any_element(),
                Some(tr("Loading thumbnail…")),
            ),
        };
        let identify = photo.filename.as_deref().unwrap_or(&photo.pid);
        let album = photo.album_name.as_deref().unwrap_or_default();
        let open = div()
            .id(tile_id)
            .debug_selector(|| format!("photos-media-{index}"))
            .role(Role::Button)
            .aria_label(message("Inspect {} {}", &[&identify, &album]))
            .when_some(description, StatefulInteractiveElement::aria_description)
            .size(px(media_side))
            .flex_none()
            .overflow_hidden()
            .border_1()
            .border_color(tone(Tone::Inset))
            .bg(tone(Tone::Inset))
            .track_focus(&focus)
            .child(preview)
            .when(enabled, |el| {
                el.cursor_pointer()
                    .focus_visible(|el| el.border_color(tone(Tone::Accent)))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        let modifiers = event.modifiers();
                        if modifiers.shift || modifiers.control || modifiers.platform {
                            this.select_tile(&key, modifiers.shift, cx);
                            this.focus.focus(window, cx);
                        } else {
                            this.open_photo_from_tile(key.clone(), opener.clone(), cx);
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
            .bg(tone(if selected {
                Tone::Selected
            } else {
                Tone::Surface
            }))
            .border_1()
            .border_color(tone(if selected { Tone::Accent } else { Tone::Border }))
            .child(open)
            .child(Self::tile_footer(index, photo, enabled, selected, cx))
    }

    fn tile_footer(
        index: usize,
        photo: &PhotoItem,
        enabled: bool,
        selected: bool,
        cx: &mut Context<'_, Self>,
    ) -> Stateful<Div> {
        let identify = photo.filename.as_deref().unwrap_or(&photo.pid);
        let title = photo
            .album_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(identify);
        let label = if selected {
            tr("Deselect")
        } else {
            tr("Select")
        };
        let key = photo_key(photo);
        let footer_id = ElementId::from((
            ElementId::from((ElementId::from("photo-tile-footer"), key.0.clone())),
            key.1.clone(),
        ));
        let flags = format!(
            "{:.1}{}{}",
            photo.photo_score,
            if photo.is_favorite != 0 {
                " · ★"
            } else {
                ""
            },
            if photo.live_video_url.is_some() {
                " · Live"
            } else {
                ""
            },
        );
        div()
            .id(footer_id)
            .flex()
            .h(px(TILE_FOOTER_HEIGHT))
            .flex_none()
            .flex_col()
            .justify_center()
            .px_1p5()
            .child(
                div()
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(gpui::text!(title.to_owned())),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .min_w_0()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_xs()
                            .text_color(tone(if photo.status == "failed" {
                                Tone::Danger
                            } else {
                                Tone::Muted
                            }))
                            .child(format!("{} · {flags}", photo.status.replace('_', " "))),
                    )
                    .child(
                        button(("photos-checkbox", index), label, enabled, selected)
                            .debug_selector(|| format!("photos-select-{index}"))
                            .flex_none()
                            .min_h(px(22.))
                            .py_0()
                            .px_1p5()
                            .text_xs()
                            .aria_label(format!("{label} {identify}"))
                            .aria_toggled(selected.into())
                            .when(enabled, |el| {
                                el.on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                                    this.select_tile(&key, event.modifiers().shift, cx);
                                }))
                            }),
                    ),
            )
    }

    fn select_tile(&mut self, key: &PhotoKey, range: bool, cx: &mut Context<'_, Self>) {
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
        cx.notify();
    }

    fn footer(&self, cx: &mut Context<'_, Self>) -> Div {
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
        let summary: SharedString = message(
            if total == 1 {
                "{} photo · Page {} of {}"
            } else {
                "{} photos · Page {} of {}"
            },
            &[&number(total), &number(current), &number(pages)],
        )
        .into();
        let announcement = if pending {
            tr("Loading photos…").into()
        } else {
            summary.clone()
        };
        let nav = [
            (tr("First"), 1, current > 1),
            (tr("Previous"), current.saturating_sub(1), current > 1),
            (tr("Next"), current.saturating_add(1), current < pages),
            (tr("Last"), pages, current < pages),
        ];
        row()
            .debug_selector(|| "photos-pagination".to_owned())
            .justify_between()
            .flex_none()
            .min_w_0()
            .pt_1p5()
            .border_t_1()
            .border_color(tone(Tone::Border))
            .child(
                row()
                    .child(
                        div()
                            .id("photos-page-summary")
                            .role(Role::Status)
                            .aria_label(announcement)
                            .relative()
                            // Reserve the settled count's width, including in translated layouts.
                            .child(hint(summary).when(pending, |label| label.opacity(0.)))
                            .when(pending, |summary| {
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
                            button("photos-retry", tr("Retry thumbnails"), true, false)
                                .on_click(cx.listener(|this, _, _, cx| this.retry_thumbnails(cx))),
                        )
                    }),
            )
            .child(
                row()
                    .children(
                        nav.into_iter()
                            .enumerate()
                            .map(|(id, (label, page, enabled))| {
                                button(("photos-page", id), label, enabled, false)
                                    .min_h(px(30.))
                                    .when(enabled, |el| {
                                        el.on_click(cx.listener(move |this, _, _, cx| {
                                            this.set_page(page, cx);
                                        }))
                                    })
                            }),
                    )
                    .child(
                        div()
                            .w(px(75.))
                            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                                if event.keystroke.key == "enter" {
                                    this.jump_to_page(cx);
                                }
                            }))
                            .child(self.jump.clone()),
                    )
                    .child(
                        button("photos-page-go", tr("Go"), true, false)
                            .debug_selector(|| "photos-page-go".into())
                            .min_h(px(30.))
                            .aria_label(tr("Go to page"))
                            .on_click(cx.listener(|this, _, _, cx| this.jump_to_page(cx))),
                    ),
            )
    }

    fn jump_to_page(&mut self, cx: &mut Context<'_, Self>) {
        let value = self.jump.read(cx).text().trim().parse::<i64>();
        if let Ok(page) = value {
            self.set_page(page, cx);
        }
        self.jump.update(cx, |input, cx| {
            input.set_text(&self.filters.page.to_string(), cx);
        });
        cx.notify();
    }

    fn cleanup_dialog(&self, review: &CleanupReview, cx: &mut Context<'_, Self>) -> AnyElement {
        let name = tr(review.kind.display_label());
        let id = review.id;
        let can_apply = !self.results_loading(cx)
            && review
                .result
                .as_ref()
                .and_then(|result| result.as_ref().ok())
                .is_some_and(|preview| preview.actionable_count() > 0);
        let action_label = if review.kind == PhotoActionKind::Trash {
            tr("Move to Trash")
        } else {
            tr("Archive photos")
        };
        modal("photos-cleanup-overlay")
            .child(
                card()
                    .focus_trap("photos-cleanup-confirm", &self.cleanup_focus)
                    .key_context("StudioPhotoDialog")
                    .on_key_down(cx.listener(Self::page_cleanup_review))
                    .debug_selector(|| "cleanup-modal-card".into())
                    // Keep the shell centered and the action bar fixed as the review settles.
                    .h_full()
                    .max_h(px(440.))
                    .w_full()
                    .min_w_0()
                    .max_w(px(680.))
                    .role(Role::Dialog)
                    .aria_label(message("Review {}", &[&name]))
                    .child(
                        div()
                            .flex_none()
                            .text_xl()
                            .child(gpui::text!(
                                id = "cleanup-review-heading",
                                message("Review {} for this page", &[&name])
                            )),
                    )
                    .child(div().flex_none().child(gpui::text!(
                        id = "cleanup-library-warning",
                        tr("This changes the Google Photos library item, not just its album.")
                    )))
                    .child(div().flex_none().child(gpui::text!(
                        id = "cleanup-preview-scope",
                        tr("The preview shows albums tracked by this app.")
                    )))
                    .when(review.hidden > 0, |el| {
                        el.child(div().flex_none().child(gpui::text!(
                            id = "cleanup-excluded-count",
                            message("Excluded by filters or on other pages · {}", &[&review.hidden])
                        )))
                    })
                    .child(
                        div()
                            .debug_selector(|| "cleanup-content-viewport".into())
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .child(
                                div()
                                    .id(("cleanup-content", id))
                                    .size_full()
                                    .overflow_x_hidden()
                                    .overflow_y_scroll()
                                    .track_scroll(&review.scroll)
                                    .pr_3()
                                    .child(cleanup_preview_content(review)),
                            )
                            .vertical_scrollbar(&review.scroll),
                    )
                    .child(
                        row()
                            .flex_none()
                            .flex_wrap()
                            .child(
                                Button::new("photos-cleanup-cancel")
                                    .outline()
                                    .label(tr("Cancel"))
                                    .track_focus(&self.cleanup_cancel)
                                    .debug_selector(|| "cleanup-cancel".into())
                                    .on_click(cx.listener(|this, _, _, cx| this.close_review(cx))),
                            )
                            .child(
                                Button::new("photos-cleanup-apply")
                                    .outline()
                                    .label(action_label)
                                    .disabled(!can_apply)
                                    .debug_selector(|| "cleanup-apply".into())
                                    .when(
                                        review.kind == PhotoActionKind::Trash,
                                        ButtonVariants::danger,
                                    )
                                    .when(can_apply, |el| {
                                        el.on_click(cx.listener(move |this, _, _, cx| {
                                            this.confirm_cleanup(id, cx);
                                        }))
                                    }),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn page_cleanup_review(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(review) = &self.cleanup_review else {
            return;
        };
        if event.keystroke.modifiers != gpui::Modifiers::none() {
            return;
        }
        let page = review.scroll.bounds().size.height;
        let delta = match event.keystroke.key.as_str() {
            "pageup" => page,
            "pagedown" => -page,
            _ => return,
        };
        let offset = review.scroll.offset();
        let y = (offset.y + delta).clamp(-review.scroll.max_offset().y, px(0.));
        if y != offset.y {
            review.scroll.set_offset(gpui::point(offset.x, y));
            window.refresh();
        }
        cx.stop_propagation();
    }

    fn loupe(&self, target: &PhotoKey, window: &Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let (uid, pid) = target;
        let title = self
            .loupe
            .detail
            .as_ref()
            .and_then(|detail| detail.item.filename.clone())
            .unwrap_or_else(|| format!("{uid} / {pid}"));
        let nav = [(-1, tr("Previous (←)")), (1, tr("Next (→)"))];
        let max_height = f32::from(window.viewport_size().height) * 0.75;
        modal("photos-preview-overlay")
            .child(
                card()
                    .focus_trap("photo-loupe", &self.loupe_focus)
                    .key_context("StudioPhotoDialog")
                    .role(Role::Dialog)
                    .aria_label(tr("Photo preview"))
                    .w_full()
                    .max_w(px(1100.))
                    .max_h(px(max_height + 75.))
                    .child(
                        row()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(eyebrow(tr("PHOTO DETAILS")))
                                    .child(
                                        with_role_font(div(), FontRole::Headings)
                                            .id("photos-loupe-title")
                                            .role(Role::Heading)
                                            .text_xl()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .truncate()
                                            .child(title),
                                    ),
                            )
                            .child(
                                row()
                                    .children(nav.into_iter().enumerate().map(
                                        |(index, (delta, label))| {
                                            let enabled = self.neighbour(delta).is_some();
                                            button(
                                                ("photos-loupe-nav", index),
                                                label,
                                                enabled,
                                                false,
                                            )
                                            .when(
                                                enabled,
                                                |el| {
                                                    el.on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.step_loupe(delta, window, cx);
                                                        },
                                                    ))
                                                },
                                            )
                                        },
                                    ))
                                    .child(
                                        button("photos-loupe-close", tr("Close"), true, false)
                                            .aria_keyshortcuts("Escape")
                                            .debug_selector(|| "photos-loupe-close".to_owned())
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.dismiss_loupe(window, cx);
                                            })),
                                    ),
                            ),
                    )
                    .child(self.loupe_body(max_height - 70., cx)),
            )
            .into_any_element()
    }

    fn loupe_body(&self, height: f32, cx: &mut Context<'_, Self>) -> Div {
        let detail = self.loupe.detail.as_ref();
        let preview = self
            .loupe
            .preview
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .or_else(|| {
                self.thumbnails
                    .get(self.loupe.target.as_ref()?)
                    .and_then(|result| result.as_ref().ok())
            });
        let (loading_label, preview_error) = match (detail, &self.loupe.preview) {
            (None, _) if self.loupe.error.is_none() => (Some(tr("Loading photo details…")), None),
            (Some(_), None) => (Some(tr("Loading preview…")), None),
            (Some(_), Some(Err(_))) => (None, Some(tr("Full preview unavailable from Sina CDN"))),
            _ => (None, None),
        };

        // The dialog is centered. Detail and preview updates must not resize it.
        div()
            .flex()
            .gap_3()
            .min_h_0()
            .h(px(height))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(loupe_media_well(
                        preview,
                        height - LOUPE_STATUS_HEIGHT,
                        loading_label.is_some(),
                    ))
                    .child(
                        div()
                            .id("photos-loupe-preview-status")
                            .role(Role::Status)
                            .h(px(LOUPE_STATUS_HEIGHT))
                            .flex_none()
                            .flex()
                            .items_center()
                            .text_sm()
                            .text_color(tone(Tone::Muted))
                            .when_some(loading_label, StatefulInteractiveElement::aria_label)
                            .when(loading_label.is_some() && preview.is_some(), |slot| {
                                slot.child(
                                    div()
                                        .id(LOUPE_PREVIEW_LOADING_SELECTOR)
                                        .debug_selector(|| {
                                            LOUPE_PREVIEW_LOADING_SELECTOR.to_owned()
                                        })
                                        .w_16()
                                        .child(Skeleton::new().h_2().rounded_full()),
                                )
                            })
                            .when_some(preview_error, |slot, label| {
                                slot.aria_label(label).child(
                                    div()
                                        .debug_selector(|| LOUPE_PREVIEW_ERROR_SELECTOR.to_owned())
                                        .min_w_0()
                                        .truncate()
                                        .child(label),
                                )
                            }),
                    ),
            )
            .child(self.loupe_details(detail, cx))
    }

    fn loupe_details(
        &self,
        detail: Option<&PhotoDetail>,
        cx: &mut Context<'_, Self>,
    ) -> Stateful<Div> {
        let scroll = &self.loupe_details_scroll;
        let panel = div()
            .id(LOUPE_DETAILS_SELECTOR)
            .debug_selector(|| LOUPE_DETAILS_SELECTOR.to_owned())
            .flex()
            .flex_col()
            .gap_1()
            .overflow_y_scroll()
            .track_scroll(&scroll.handle)
            .w(px(300.))
            .h_full()
            .p_2()
            .child(eyebrow(tr("LOCAL RECORD")).mb_1());
        let Some(detail) = detail else {
            return if let Some(error) = &self.loupe.error {
                panel.child(
                    status_message(tr("Photo details unavailable"), error.clone(), Tone::Danger)
                        .id("photos-loupe-details-error")
                        .role(Role::Alert)
                        .aria_label(tr("Photo details unavailable")),
                )
            } else {
                let color = cx.theme().skeleton;
                panel.child(
                    div()
                        .debug_selector(|| LOUPE_DETAILS_LOADING_SELECTOR.to_owned())
                        .flex()
                        .flex_col()
                        .gap_2()
                        .py_2()
                        .children([164., 112., 198.].map(|width| {
                            div()
                                .w(px(width))
                                .max_w_full()
                                .h_2()
                                .rounded_full()
                                .bg(color)
                        })),
                )
            };
        };
        let photo = &detail.item;
        let can_pick = !self.loupe.cover_busy && self.loupe.cover_slot.is_some();
        let weibo_url = crate::cli::photo::format_weibo_url(detail);
        panel
            .child(
                hint(format!(
                    "{} · {} · {}",
                    photo.status.replace('_', " "),
                    photo.album_name.as_deref().unwrap_or(tr("Unassigned")),
                    detail.screen_name.as_deref().unwrap_or(&photo.uid)
                ))
                .mb_1(),
            )
            .child(
                row()
                    .mb_1()
                    .debug_selector(|| LOUPE_DETAILS_ACTIONS_SELECTOR.to_owned())
                    .child(
                        button(
                            "photos-loupe-cover",
                            if self.loupe.cover_busy {
                                tr("Setting cover…")
                            } else {
                                tr("Set as cover")
                            },
                            can_pick,
                            false,
                        )
                        .track_focus(&scroll.actions[0].clone().tab_stop(can_pick))
                        .when(can_pick, |el| {
                            el.on_click(cx.listener(|this, _, _, cx| this.pick_cover(cx)))
                        }),
                    )
                    .when(!self.runtime.is_demo(), |row| {
                        row.child(
                            button("photos-loupe-weibo", tr("Open on Weibo"), true, false)
                                .track_focus(&scroll.actions[1])
                                .on_click(move |_, _, cx| cx.open_url(&weibo_url)),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .when_some(self.loupe.cover_result.clone(), ParentElement::child)
                    .child(ledger_metadata(detail)),
            )
            .children(ledger_copy_rows(detail, &scroll.copies))
            .children(ledger_tail(detail))
    }
}

fn thumbnail_message(label: &'static str) -> AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .p_2()
        .text_xs()
        .text_color(tone(Tone::Muted))
        .child(label)
        .into_any_element()
}

fn thumbnail(render: &Arc<gpui::RenderImage>, square_edge: f32, photo: &PhotoItem) -> AnyElement {
    let source = render.size(0);
    let source_dimensions = (source.width.0 as f32, source.height.0 as f32);
    let Some((left, top, width, height)) = photo.face_box_norm.and_then(|focus| {
        super::faces::cover_geometry(source_dimensions, (square_edge, square_edge), focus)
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

fn loupe_media_well(preview: Option<&Arc<gpui::RenderImage>>, height: f32, loading: bool) -> Div {
    let image = preview.map(|image| {
        // Pin the loaded child to this viewport before Contain uses the source ratio.
        // An in-flow Img can acquire its intrinsic ratio and overflow the well.
        img(Arc::clone(image))
            .absolute()
            .inset_0()
            .size_full()
            .max_w_full()
            .max_h_full()
            .object_fit(LOUPE_IMAGE_FIT)
            .debug_selector(|| LOUPE_IMAGE_SELECTOR.to_owned())
    });
    div()
        .relative()
        .h(px(height))
        .border_1()
        .border_color(tone(Tone::Border))
        .rounded_lg()
        .overflow_hidden()
        .bg(tone(Tone::Inset))
        .debug_selector(|| LOUPE_WELL_SELECTOR.to_owned())
        .children(image)
        .when(loading && preview.is_none(), |well| {
            well.child(
                div()
                    .id(LOUPE_WELL_LOADING_SELECTOR)
                    .debug_selector(|| LOUPE_WELL_LOADING_SELECTOR.to_owned())
                    .absolute()
                    .inset_0()
                    .p_3()
                    .child(Skeleton::new().secondary().size_full().rounded_md()),
            )
        })
}

fn cleanup_preview_content(review: &CleanupReview) -> Div {
    match &review.result {
        None => div().child(gpui::text!(
            id = "cleanup-preview-pending",
            tr("Reading selected photos locally…")
        )),
        Some(Err(message)) => div().w_full().min_w_0().child(
            div()
                .id("cleanup-preview-error")
                .role(Role::Alert)
                .aria_label(message.clone())
                .debug_selector(|| "cleanup-preview-end".into())
                .w_full()
                .min_w_0()
                .whitespace_normal()
                .child(gpui::text!(
                    id = "cleanup-preview-error-label",
                    message.clone()
                )),
        ),
        Some(Ok(preview)) => div()
            .w_full()
            .min_w_0()
            .child(gpui::text!(
                id = "cleanup-preview-summary",
                message(
                    if preview.actionable_count() == 1 {
                        "{} distinct Google Photos item can be changed."
                    } else {
                        "{} distinct Google Photos items can be changed."
                    },
                    &[&preview.actionable_count()]
                )
            ))
            .child(div().id("cleanup-photo-list").w_full().min_w_0().children(
                preview.items().iter().enumerate().map(|(index, item)| {
                    let album = item.album.as_deref().unwrap_or(tr("Unknown album"));
                    let uid = item.uid.as_deref().unwrap_or("?");
                    let pid = item.pid.as_deref().unwrap_or("?");
                    let label = if item.outcome == PhotoActionOutcome::DryRunEligible {
                        tr("Ready")
                    } else {
                        item.reason.as_deref().unwrap_or(tr("Blocked"))
                    };
                    div()
                        .w_full()
                        .min_w_0()
                        .py_1()
                        .text_sm()
                        .whitespace_normal()
                        .when(index + 1 == preview.items().len(), |row| {
                            row.debug_selector(|| "cleanup-preview-end".into())
                        })
                        .child(gpui::text!(
                            id = ("cleanup-preview-row", index),
                            format!("{album} · {uid}:{pid} · {label}")
                        ))
                }),
            )),
    }
}

fn modal(id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .occlude()
        .absolute()
        .inset_0()
        .bg(gpui::rgba(0x0000_00bf))
        .flex()
        .items_center()
        .justify_center()
        .p_4()
}

fn ledger_metadata(detail: &PhotoDetail) -> Div {
    let p = &detail.item;
    let none = "—";
    let metadata = vec![
        (tr("Photo score"), format!("{:.1}", p.photo_score)),
        (
            tr("Face confidence"),
            p.face_confidence
                .map_or_else(|| none.to_owned(), |v| format!("{:.1}%", v * 100.0)),
        ),
        (
            tr("Face count"),
            detail
                .face_count
                .map_or_else(|| none.to_owned(), |v| v.to_string()),
        ),
        (
            tr("Dimensions"),
            p.width
                .zip(p.height)
                .map_or_else(|| none.to_owned(), |(w, h)| format!("{w} × {h}")),
        ),
        (
            tr("File bytes"),
            p.final_bytes.map_or_else(|| none.to_owned(), number),
        ),
        (
            tr("Taken (UTC+8)"),
            p.taken_at
                .as_deref()
                .and_then(format_weibo_datetime)
                .or_else(|| p.taken_at.clone())
                .unwrap_or_else(|| none.to_owned()),
        ),
        (
            tr("Uploaded (local)"),
            p.uploaded_at
                .as_deref()
                .and_then(parse_stored_datetime)
                .map(|stamp| {
                    stamp
                        .with_timezone(&chrono::Local)
                        .format("%Y-%m-%d %H:%M")
                        .to_string()
                })
                .or_else(|| p.uploaded_at.clone())
                .unwrap_or_else(|| none.to_owned()),
        ),
        (
            tr("Post frame"),
            format!("{} / {} ({})", p.pic_idx, p.total_pics, p.ext),
        ),
        (
            tr("Caption"),
            message(
                if detail.caption_attempts == 1 {
                    "{} ({} attempt)"
                } else {
                    "{} ({} attempts)"
                },
                &[&p.caption_status, &detail.caption_attempts],
            ),
        ),
        (
            "pHash",
            detail.phash.clone().unwrap_or_else(|| none.to_owned()),
        ),
    ];
    div().flex().flex_col().gap_1().children(
        metadata
            .into_iter()
            .map(|(label, value)| div().child(format!("{label}: {value}"))),
    )
}

fn ledger_copy_rows(
    detail: &PhotoDetail,
    handles: &[gpui::FocusHandle; 3],
) -> impl Iterator<Item = Stateful<Div>> {
    let photo = &detail.item;
    [
        ("PID", Some(&photo.pid)),
        (tr("Post ID"), Some(&photo.post_id)),
        (tr("Media key"), detail.media_key.as_ref()),
    ]
    .into_iter()
    .zip(handles)
    .zip(LOUPE_COPY_SELECTORS)
    .filter_map(|(((label, value), handle), selector)| {
        let value = value?.clone();
        Some(
            button(
                SharedString::from(format!("photos-copy-{label}")),
                message("Copy {}", &[&label]),
                true,
                false,
            )
            .track_focus(handle)
            .debug_selector(move || selector.to_owned())
            .aria_label(message("Copy {}: {}", &[&label, &value]))
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(tone(Tone::Muted))
                    .child(value.clone()),
            )
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
            }),
        )
    })
}

fn ledger_tail(detail: &PhotoDetail) -> impl Iterator<Item = Div> {
    let photo = &detail.item;
    let error = photo.last_error.as_ref().map(|error| {
        div().text_color(tone(Tone::Danger)).child(message(
            "Last error (attempt {}): {}",
            &[&photo.attempts, &error],
        ))
    });
    error.into_iter().chain(
        detail
            .post_content
            .clone()
            .map(|post| div().p_2().child(post)),
    )
}

impl Render for PhotosPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        self.sync_field_availability(cx);
        if std::mem::take(&mut self.focus_cleanup_review) {
            if self.cleanup_review.is_some() {
                self.cleanup_opener = window.focused(cx).map(|handle| handle.downgrade());
                self.cleanup_cancel.focus(window, cx);
            } else {
                self.cleanup_opener
                    .take()
                    .and_then(|handle| handle.upgrade())
                    .filter(|handle| handle.is_rendered(window))
                    .as_ref()
                    .unwrap_or(&self.focus)
                    .focus(window, cx);
            }
        } else if std::mem::take(&mut self.focus_loupe) {
            self.loupe_focus.focus(window, cx);
        }
        let viewport = content_viewport(window);
        let (cols, rows, tile, compact) =
            gallery_metrics(f32::from(viewport.width), f32::from(viewport.height));
        let columns = usize::try_from(cols).unwrap_or_default();
        if self.visible_columns != columns {
            self.visible_columns = columns;
            self.prefetch_first_row(cx);
        }
        if self.filters.resize_page(cols * rows) {
            self.load(false, cx);
        }
        let content = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .when(!compact, Styled::size_full)
            .child(self.filter_card(compact, cx))
            .when(
                !self.page_items().is_empty() || !self.selection.selected.is_empty() || self.busy,
                |content| content.child(self.selection_bar(cx)),
            )
            .child(self.gallery(columns, tile, compact, window, cx));
        div()
            .id("photos-pane")
            .track_focus(&self.focus)
            .role(Role::Region)
            .aria_label(tr("Photos"))
            .on_key_down(cx.listener(Self::panel_key))
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .gap_2()
            .px(px(PHOTO_GUTTER))
            .pt_1()
            .pb(px(PHOTO_BOTTOM_INSET))
            .bg(tone(Tone::Canvas))
            .text_color(tone(Tone::Text))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("photos-body")
                            .debug_selector(|| "photos-body".to_owned())
                            .size_full()
                            .when(compact, |body| {
                                body.overflow_y_scroll().track_scroll(&self.body_scroll)
                            })
                            .child(content),
                    )
                    .when(compact, |wrap| wrap.vertical_scrollbar(&self.body_scroll))
                    .when(!self.dialog_is_open(), |body| body.children(self.notices.clone())),
            )
            .child(self.footer(cx))
            // Closed overlays must not contribute to the parent's flex gaps.
            .when_some(self.loupe.target.as_ref(), |pane, target| {
                pane.child(self.loupe(target, window, cx))
            })
            .when_some(self.cleanup_review.as_ref(), |pane, review| {
                pane.child(self.cleanup_dialog(review, cx))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gallery_tracks_fit_the_remainder_beside_the_workspace_rail() {
        for (width, height, expected_columns, expected_rows) in [
            (960., 560., 4, 2),
            (1024., 768., 5, 3),
            (1280., 720., 6, 2),
            (1440., 900., 7, 3),
            (1600., 900., 8, 3),
            (1920., 1080., 7, 3),
        ] {
            let (columns, rows, tile, compact) = gallery_metrics(width, height);
            assert_eq!(
                (columns, rows),
                (expected_columns, expected_rows),
                "{width}x{height}"
            );
            let gallery = gallery_width(width);
            assert!(tile * columns as f32 + GRID_GAP * (columns - 1) as f32 <= gallery);
            if !compact {
                let visible_height = (height - WIDE_CHROME_HEIGHT).max(200.);
                let grid_height =
                    rows as f32 * (tile + TILE_FOOTER_HEIGHT) + (rows - 1) as f32 * GRID_GAP;
                assert!(
                    grid_height <= visible_height + 0.01,
                    "{width}x{height}: grid {grid_height} overflows {visible_height}"
                );
            }
        }
    }

    #[test]
    fn grid_covers_a_square_while_loupe_keeps_all_of_the_source_in_view() {
        use gpui::{Bounds, DevicePixels, point, size};

        let square = Bounds::new(point(px(0.), px(0.)), size(px(240.), px(240.)));
        for ((width, height), (fit_width, fit_height)) in [
            ((120, 180), (160., 240.)),
            ((150, 200), (180., 240.)),
            ((180, 120), (240., 160.)),
        ] {
            let source = size(DevicePixels(width), DevicePixels(height));
            let grid = GRID_IMAGE_FIT.get_bounds(square, source);
            assert!(grid.size.width >= square.size.width && grid.size.height >= square.size.height);
            assert!(grid.size.width > square.size.width || grid.size.height > square.size.height);
            let loupe = LOUPE_IMAGE_FIT.get_bounds(square, source);
            assert!((f32::from(loupe.size.width) - fit_width).abs() < 0.01);
            assert!((f32::from(loupe.size.height) - fit_height).abs() < 0.01);
            assert_eq!(loupe.center(), square.center());
        }
    }
}
