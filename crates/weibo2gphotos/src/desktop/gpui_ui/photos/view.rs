use std::borrow::Cow;
use std::sync::Arc;

use crate::desktop::gpui_ui::locale::{message, tr};
use crate::desktop::gpui_ui::{
    COMPACT_RAIL_BREAKPOINT, STUDIO_RAIL_WIDTH, content_viewport, modal_open, number,
    preferences::Language,
    studio_input_with_inert,
    theme::{empty_state, eyebrow, language, numeric_font_in, paint_scope},
};
use gpui::{
    AnyElement, App, ClickEvent, ClipboardItem, Context, Div, ElementId, Entity, FocusHandle,
    Focusable as _, FontWeight, KeyDownEvent, ObjectFit, Role, SharedString, Stateful,
    Subscription, Window, div, img, prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, ElementExt as _, IconName, Selectable as _, Sizable as _,
    alert::Alert,
    button::{Button, ButtonVariants},
    combobox::{Combobox, ComboboxEvent, ComboboxState},
    description_list::{DescriptionItem, DescriptionList},
    dialog::{Dialog, DialogEntrance, DialogFooter},
    group_box::{GroupBox, GroupBoxVariants},
    pagination::Pagination,
    scroll::ScrollableElement as _,
    searchable_list::{SearchableListItem, SearchableVec},
    select::{Select, SelectEvent, SelectItem, SelectState},
    skeleton::Skeleton,
    spinner::Spinner,
};
use w2g_core::datetime::{format_weibo_datetime, parse_stored_datetime};
use w2g_core::text::{vietnamese_fold, vietnamese_sort_key};
use w2g_db::queries::{PhotoDetail, PhotoItem, PhotoSortOrder};
use w2g_sync::maint::photo_actions::{PhotoActionKind, PhotoActionOutcome};

use super::state::{Filters, PhotoKey, photo_key};
use super::{CleanupReview, PhotosPane, PickerChoices, STATUSES};

const GRID_GAP: f32 = 10.;
// Studio's rail and the Photos pane's two 20 px insets are outside the gallery.
const PHOTO_GUTTER: f32 = 20.;
const PHOTO_BOTTOM_INSET: f32 = 12.;
const TILE_FOOTER_HEIGHT: f32 = 46.;
const WIDE_CHROME_HEIGHT: f32 = 180.;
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
#[derive(Clone, Copy)]
enum Picker {
    Album,
    Account,
}

impl Picker {
    const ALL: [Self; 2] = [Self::Album, Self::Account];

    const fn index(self) -> usize {
        match self {
            Self::Album => 0,
            Self::Account => 1,
        }
    }

    const fn id(self) -> &'static str {
        match self {
            Self::Album => "photos-album",
            Self::Account => "photos-account",
        }
    }

    const fn field_label(self) -> &'static str {
        match self {
            Self::Album => "CHOOSE AN ALBUM",
            Self::Account => "CHOOSE AN ACCOUNT",
        }
    }

    const fn all_label(self) -> &'static str {
        match self {
            Self::Album => "All albums",
            Self::Account => "All accounts",
        }
    }

    const fn empty_label(self) -> &'static str {
        match self {
            Self::Album => "No configured albums yet.",
            Self::Account => "No configured accounts yet.",
        }
    }

    fn value(self, filters: &Filters) -> &str {
        match self {
            Self::Album => &filters.album,
            Self::Account => &filters.uid,
        }
    }
}

#[derive(Clone)]
struct PhotoChoice {
    value: Option<SharedString>,
    title: SharedString,
    row: SharedString,
    search: String,
}

impl PhotoChoice {
    fn new(value: Option<SharedString>, title: SharedString, row: SharedString) -> Self {
        let search = vietnamese_fold(&row);
        Self {
            value,
            title,
            row,
            search,
        }
    }
}

impl SearchableListItem for PhotoChoice {
    type Value = Option<SharedString>;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }

    fn matches(&self, query: &str) -> bool {
        let query = vietnamese_fold(query);
        self.value.as_ref().map_or(query.is_empty(), |value| {
            value.contains(&query) || self.search.contains(&query)
        })
    }

    fn disabled(&self) -> bool {
        self.value.is_none()
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let value = self.value.as_deref().unwrap_or_default();
        let identity = if self.value.is_some() {
            "photos-choice"
        } else {
            "photos-choice-hint"
        };
        div()
            .id((ElementId::from(identity), value.to_owned()))
            .when(self.value.is_some() && value.is_empty(), |row| {
                row.debug_selector(|| "photos-picker-all".to_owned())
            })
            .when(self.value.is_some() && !value.is_empty(), |row| {
                row.debug_selector(|| format!("photos-picker-choice-{value}"))
            })
            .truncate()
            .child(self.row.clone())
    }
}

type PhotoPickerList = SearchableVec<PhotoChoice>;

#[derive(Clone)]
struct StatusChoice {
    value: &'static str,
    label: &'static str,
}

impl SelectItem for StatusChoice {
    type Value = &'static str;

    fn title(&self) -> SharedString {
        self.label.into()
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let value = self.value;
        div()
            .debug_selector(move || {
                if value.is_empty() {
                    "photos-status-option-all".to_owned()
                } else {
                    format!("photos-status-option-{value}")
                }
            })
            .child(self.label)
    }
}

#[derive(Clone)]
struct SortChoice {
    value: PhotoSortOrder,
    label: &'static str,
}

impl SelectItem for SortChoice {
    type Value = PhotoSortOrder;

    fn title(&self) -> SharedString {
        self.label.into()
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let slug = match self.value {
            PhotoSortOrder::Newest => "newest",
            PhotoSortOrder::Oldest => "oldest",
            PhotoSortOrder::Uploads => "uploads",
            PhotoSortOrder::Score => "score",
        };
        div()
            .debug_selector(move || format!("photos-sort-option-{slug}"))
            .child(self.label)
    }
}

fn status_choices(lang: Language) -> Vec<StatusChoice> {
    STATUSES
        .iter()
        .map(|(value, label)| StatusChoice {
            value,
            label: lang.translate(label),
        })
        .collect()
}

fn sort_choices(lang: Language) -> Vec<SortChoice> {
    SORTS
        .iter()
        .map(|(value, label)| SortChoice {
            value: *value,
            label: lang.translate(label),
        })
        .collect()
}

#[derive(Clone, PartialEq, Eq)]
struct PickerSnapshot {
    album: String,
    choices: PickerChoices,
    revision: u64,
    language: Language,
}

pub(super) struct PhotoPickers {
    states: [Entity<ComboboxState<PhotoPickerList>>; 2],
    triggers: [FocusHandle; 2],
    scopes: [FocusHandle; 2],
    status: Entity<SelectState<Vec<StatusChoice>>>,
    status_trigger: FocusHandle,
    sort: Entity<SelectState<Vec<SortChoice>>>,
    sort_trigger: FocusHandle,
    select_language: Language,
    retry_focus: FocusHandle,
    snapshots: [Option<PickerSnapshot>; 2],
}

impl PhotoPickers {
    pub(super) fn new(
        window: &mut Window,
        cx: &mut Context<'_, PhotosPane>,
        subscriptions: &mut Vec<Subscription>,
    ) -> Self {
        let scopes: [FocusHandle; 2] = std::array::from_fn(|_| cx.focus_handle());
        let states = Picker::ALL.map(|picker| {
            let state = cx.new(|cx| {
                ComboboxState::new(SearchableVec::new(Vec::new()), Vec::new(), window, cx)
                    .searchable(true)
            });
            subscriptions.push(cx.subscribe_in(
                &state,
                window,
                move |pane, _, event: &ComboboxEvent<PhotoPickerList>, window, cx| {
                    if let ComboboxEvent::Change(values) = event
                        && let [Some(value)] = values.as_slice()
                    {
                        pane.apply_picker(picker, value, window, cx);
                    }
                },
            ));
            subscriptions.push(cx.observe_in(&state, window, move |pane, _, window, cx| {
                pane.sync_closed_picker(picker, window, cx);
            }));
            // Kit closes on blur during the focus phase, when GPUI won't deliver its notify.
            subscriptions.push(cx.on_focus_out(
                &scopes[picker.index()],
                window,
                move |_, _, window, cx| {
                    cx.defer_in(window, move |pane, window, cx| {
                        pane.sync_closed_picker(picker, window, cx);
                    });
                },
            ));
            state
        });
        let select_language = language();
        let status_select = cx.new(|cx| {
            let mut state = SelectState::new(status_choices(select_language), None, window, cx);
            state.set_selected_value(&"", window, cx);
            state
        });
        subscriptions.push(cx.subscribe_in(
            &status_select,
            window,
            |pane, _, event: &SelectEvent<Vec<StatusChoice>>, window, cx| {
                if let SelectEvent::Confirm(Some(next)) = event
                    && !pane.dialog_is_open()
                    && pane.filters.status != *next
                {
                    (*next).clone_into(&mut pane.filters.status);
                    pane.change_filter(window, cx);
                }
            },
        ));
        let sort_select = cx.new(|cx| {
            let mut state = SelectState::new(sort_choices(select_language), None, window, cx);
            state.set_selected_value(&PhotoSortOrder::Newest, window, cx);
            state
        });
        subscriptions.push(cx.subscribe_in(
            &sort_select,
            window,
            |pane, _, event: &SelectEvent<Vec<SortChoice>>, window, cx| {
                if let SelectEvent::Confirm(Some(next)) = event
                    && !pane.dialog_is_open()
                    && pane.filters.order != *next
                {
                    pane.filters.order = *next;
                    pane.change_filter(window, cx);
                }
            },
        ));
        let triggers = states
            .each_ref()
            .map(|state| state.read(cx).focus_handle(cx));
        let status_trigger = status_select.read(cx).focus_handle(cx);
        let sort_trigger = sort_select.read(cx).focus_handle(cx);
        Self {
            states,
            triggers,
            scopes,
            status: status_select,
            status_trigger,
            sort: sort_select,
            sort_trigger,
            select_language,
            retry_focus: cx.focus_handle().tab_stop(true),
            snapshots: [None, None],
        }
    }

    fn contains_popup_focus(&self, window: &Window, cx: &App) -> bool {
        let combobox_open = self
            .states
            .iter()
            .zip(&self.triggers)
            .any(|(state, trigger)| {
                let focus = state.read(cx).focus_handle(cx);
                // The open picker reports its list focus; otherwise it reports its trigger.
                focus != *trigger && focus.contains_focused(window, cx)
            });
        let select_open = [
            (self.status.read(cx).focus_handle(cx), &self.status_trigger),
            (self.sort.read(cx).focus_handle(cx), &self.sort_trigger),
        ]
        .into_iter()
        .any(|(focus, trigger)| focus != *trigger && focus.contains_focused(window, cx));
        combobox_open || select_open
    }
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

fn row() -> Div {
    div().flex().items_center().flex_wrap().gap_2()
}

fn hint(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

fn photo_status_label(status: &str) -> Cow<'_, str> {
    if status.is_empty() {
        return Cow::Borrowed("—");
    }
    STATUSES.iter().find(|(id, _)| *id == status).map_or_else(
        || Cow::Owned(status.replace('_', " ")),
        |(_, label)| Cow::Borrowed(tr(label)),
    )
}

fn gallery_width(viewport_width: f32) -> f32 {
    let rail = if viewport_width < COMPACT_RAIL_BREAKPOINT {
        f32::from(gpui_component::sidebar::COLLAPSED_WIDTH)
    } else {
        STUDIO_RAIL_WIDTH
    };
    (viewport_width - rail - 2. * PHOTO_GUTTER).max(300.)
}

pub(super) fn gallery_metrics(viewport_width: f32, viewport_height: f32) -> (i64, i64, f32, bool) {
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

fn fit_wide_tile(width: f32, height: f32, cols: i64, rows: i64, fallback: f32) -> f32 {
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
    fn panel_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<'_, Self>) {
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
        if key == "escape" {
            if self.dialog_is_open() || self.pickers.contains_popup_focus(window, cx) {
                return;
            }
            self.selection.clear();
            cx.stop_propagation();
            cx.notify();
        } else if key == "f5"
            && !event.is_held
            && event.keystroke.modifiers == gpui::Modifiers::none()
            && self.retry_picker_choices(window, cx)
        {
            cx.stop_propagation();
        } else if !self.dialog_is_open() && ctrl {
            match key {
                "f" => self.focus_search(window, cx),
                "left" => self.set_page(self.filters.page.saturating_sub(1), window, cx),
                "right" => self.set_page(self.filters.page.saturating_add(1), window, cx),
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

    fn filter_card(
        &self,
        compact: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> GroupBox {
        let mut spacing = div().px_3().py_2().when(compact, Styled::p_2);
        let modal_inert = self.dialog_is_open() || modal_open(window, cx);
        let note_input = studio_input_with_inert(
            &self.note,
            "Find by note…",
            "Find by note…",
            false,
            modal_inert,
            gpui_component::Size::Medium,
            window,
            cx,
        );
        let active_filters = self.has_filters() || self.filters.order != PhotoSortOrder::Newest;
        let items = self.page_items();
        let (visible, _) = self.selection.page_counts(items);
        let page_selected = !items.is_empty() && visible == items.len();
        GroupBox::new()
            .id("photos-filters")
            .outline()
            .content_style(spacing.style().clone())
            .flex_none()
            .child(
                row()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(if compact { 128. } else { 140. }))
                            .child(note_input),
                    )
                    .child(self.picker_control(Picker::Album, compact, modal_inert))
                    .child(self.picker_control(Picker::Account, compact, modal_inert))
                    .child(self.status_select_control(compact, modal_inert))
                    .child(self.sort_select_control(compact, modal_inert))
                    .child(self.picker_retry_control(modal_inert, cx))
                    .when(active_filters, |bar| {
                        bar.child(self.reset_filters_button(cx))
                    })
                    .child(self.select_page_button(page_selected, cx)),
            )
    }

    fn status_select_control(&self, compact: bool, disabled: bool) -> Div {
        let placeholder = if self.filters.status.is_empty() {
            tr("All statuses").to_owned()
        } else {
            photo_status_label(&self.filters.status).into_owned()
        };
        div()
            .w(px(if compact { 128. } else { 140. }))
            .max_w_full()
            .flex_none()
            .debug_selector(|| "photos-status".to_owned())
            .child(
                Select::new(&self.pickers.status)
                    .id("photos-status-select")
                    .w_full()
                    .menu_width(px(220.))
                    .placeholder(placeholder)
                    .disabled(disabled)
                    .accessibility_label(tr("Status")),
            )
    }

    fn sort_select_control(&self, compact: bool, disabled: bool) -> Div {
        div()
            .w(px(if compact { 132. } else { 144. }))
            .max_w_full()
            .flex_none()
            .debug_selector(|| "photos-sort".to_owned())
            .child(
                Select::new(&self.pickers.sort)
                    .id("photos-sort-select")
                    .w_full()
                    .menu_width(px(220.))
                    .disabled(disabled)
                    .accessibility_label(tr("Sort")),
            )
    }

    fn picker_retry_control(&self, disabled: bool, cx: &Context<'_, Self>) -> Div {
        // Keep the slot through loading and recovery, so filters and tiles never reflow.
        div()
            .size(px(32.))
            .flex_none()
            .debug_selector(|| "photos-picker-retry-slot".to_owned())
            .when(self.picker_choices == PickerChoices::Unavailable, |slot| {
                let label = tr("Retry choices");
                slot.child(
                    Button::new("photos-picker-retry")
                        .ghost()
                        .compact()
                        .size_full()
                        .icon(IconName::RefreshCw)
                        .accessibility_label(label)
                        .tooltip(format!("{label} (F5)"))
                        .track_focus(&self.pickers.retry_focus)
                        .disabled(disabled)
                        .debug_selector(|| "photos-picker-retry".to_owned())
                        .on_click(cx.listener(|this, _, window, cx| {
                            let _ = this.retry_picker_choices(window, cx);
                        })),
                )
            })
    }

    fn retry_picker_choices(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> bool {
        if self.dialog_is_open()
            || self.loading
            || self.picker_choices != PickerChoices::Unavailable
        {
            return false;
        }
        if self.pickers.retry_focus.is_focused(window) {
            // The Retry button disappears during the refresh. Return to a scope trigger.
            self.pickers.triggers[Picker::Album.index()].focus(window, cx);
        }
        self.refresh(window, cx);
        true
    }

    fn reset_filters_button(&self, cx: &Context<'_, Self>) -> Button {
        let generation = self.workspace_generation;
        Button::new("photos-reset")
            .outline()
            .label(tr("Reset filters"))
            .debug_selector(|| "photos-reset-filters".to_owned())
            .on_click(cx.listener(move |this, _, window, cx| {
                if !this.accepts_rendered_action(generation, window, cx) {
                    return;
                }
                this.reset(window, cx);
                // Reset unmounts this button; keep keyboard shortcuts attached to Photos.
                this.focus.focus(window, cx);
                // This changes the query even when a filtered page is still loading.
                this.load(true, window, cx);
            }))
    }

    fn picker_control(&self, picker: Picker, compact: bool, disabled: bool) -> Stateful<Div> {
        let state = &self.pickers.states[picker.index()];
        let choices = self.pickers.snapshots[picker.index()]
            .as_ref()
            .map_or(self.picker_choices, |snapshot| snapshot.choices);
        // Kit builds this popup after the Photos paint scope has ended.
        let empty_label = match choices {
            PickerChoices::Loading => tr("Loading local choices…"),
            PickerChoices::Unavailable => tr("Could not load local choices."),
            PickerChoices::Ready => tr("No matching choices."),
        };
        let id = picker.id();
        let selected = picker.value(&self.filters);
        let placeholder = if selected.is_empty() {
            tr(picker.all_label()).into()
        } else {
            SharedString::from(selected.to_owned())
        };
        div()
            .id((ElementId::from("photos-picker-host"), id.to_owned()))
            // The deferred Kit popup retains this key context. Typing a UID
            // must not trigger Studio's bare-number workspace shortcuts.
            .key_context("Input")
            .track_focus(&self.pickers.scopes[picker.index()])
            .debug_selector(move || id.to_owned())
            .role(Role::Group)
            .aria_label(tr(picker.field_label()))
            .w(px(if compact { 128. } else { 148. }))
            .max_w_full()
            .flex_none()
            .child(
                Combobox::new(state)
                    .w_full()
                    .menu_width(px(340.))
                    .menu_max_h(px(186.))
                    .disabled(disabled)
                    .placeholder(placeholder)
                    .search_placeholder(tr("Filter choices…"))
                    .empty(move |_, cx| {
                        let status = div()
                            .id("photos-picker-status")
                            .role(Role::Status)
                            .aria_label(empty_label)
                            .px_2()
                            .py_1();
                        if choices == PickerChoices::Loading {
                            status
                                .child(Skeleton::new().w(px(144.)).max_w_full().h_4().rounded_md())
                        } else {
                            status
                                .text_color(cx.theme().muted_foreground)
                                .child(empty_label)
                        }
                    }),
            )
    }

    fn picker_options(&self, picker: Picker) -> Vec<PhotoChoice> {
        if self.picker_choices != PickerChoices::Ready {
            return Vec::new();
        }
        let mut options: Vec<_> = match picker {
            Picker::Album => self
                .albums
                .iter()
                .map(|album| {
                    let title = SharedString::from(album.album_name.clone());
                    let row = format!("{} ({})", album.album_name, number(album.uploaded)).into();
                    PhotoChoice::new(Some(title.clone()), title, row)
                })
                .collect(),
            Picker::Account => self
                .users
                .iter()
                .filter(|user| {
                    self.filters.album.is_empty()
                        || user.album.as_deref() == Some(&self.filters.album)
                })
                .map(|user| {
                    let title = user
                        .screen_name
                        .as_deref()
                        .filter(|name| !name.is_empty())
                        .map_or_else(
                            || SharedString::from(user.uid.clone()),
                            |name| format!("{name} ({})", user.uid).into(),
                        );
                    PhotoChoice::new(Some(user.uid.clone().into()), title.clone(), title)
                })
                .collect(),
        };
        // Preserve the original Vietnamese sort and distinct user IDs, even for duplicate names.
        options.sort_by_cached_key(|option| vietnamese_sort_key(&option.row));
        if options.is_empty() {
            let empty = SharedString::from(tr(picker.empty_label()));
            options.push(PhotoChoice::new(None, empty.clone(), empty));
        }
        let all = SharedString::from(tr(picker.all_label()));
        options.insert(
            0,
            PhotoChoice::new(Some(SharedString::default()), all.clone(), all),
        );
        options
    }

    fn current_picker_value(&self, picker: Picker, value: &str) -> bool {
        value.is_empty()
            || match picker {
                Picker::Album => self.albums.iter().any(|album| album.album_name == value),
                Picker::Account => self.users.iter().any(|user| {
                    user.uid == value
                        && (self.filters.album.is_empty()
                            || user.album.as_deref() == Some(&self.filters.album))
                }),
            }
    }

    fn sync_closed_picker(
        &mut self,
        picker: Picker,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let index = picker.index();
        if self.pickers.states[index].read(cx).focus_handle(cx) == self.pickers.triggers[index] {
            let _palette = paint_scope(cx);
            self.sync_pickers(window, cx);
            cx.notify();
        }
    }

    fn sync_pickers(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let snapshot = PickerSnapshot {
            album: self.filters.album.clone(),
            choices: self.picker_choices,
            revision: self.picker_choices_revision,
            language: language(),
        };
        for picker in Picker::ALL {
            let index = picker.index();
            let rendered = self.pickers.snapshots[index].as_ref();
            let state = &self.pickers.states[index];
            // Kit reports the list handle while open, even when focus is in the search field.
            let open = state.read(cx).focus_handle(cx) != self.pickers.triggers[index];
            if open && rendered.is_some_and(|snapshot| snapshot.choices == PickerChoices::Ready) {
                // Kit uses row positions for clicks and the keyboard cursor. Don't rearrange
                // a live menu under a press or highlighted row; apply_picker checks the live scope.
                continue;
            }

            let changed = rendered != Some(&snapshot);
            let value = picker.value(&self.filters);
            let valid = self.picker_choices == PickerChoices::Ready
                && self.current_picker_value(picker, value);
            let expected = valid.then_some(value);
            let actual = state.read(cx).selected_value().flatten();
            let query = state.read(cx).query(cx);
            if !changed && actual.as_deref() == expected && (open || query.is_empty()) {
                continue;
            }

            let options = changed.then(|| SearchableVec::new(self.picker_options(picker)));
            if changed {
                self.pickers.snapshots[index] = Some(snapshot.clone());
            }
            state.update(cx, |state, cx| {
                if let Some(options) = options {
                    state.set_items(options, window, cx);
                }
                if state.selected_value().flatten().as_deref() != expected {
                    if let Some(value) = expected {
                        state.set_selected_values(
                            &[Some(SharedString::from(value.to_owned()))],
                            window,
                            cx,
                        );
                    } else {
                        state.set_selected_values(&[], window, cx);
                    }
                }
                if open && !query.is_empty() {
                    // An open Loading/Unavailable menu can get its first real options.
                    state.set_query(query, window, cx);
                } else if !open && !state.query(cx).is_empty() {
                    state.set_query("", window, cx);
                }
            });
        }
        let current_language = language();
        let lang_changed = self.pickers.select_language != current_language;
        if lang_changed {
            self.pickers.select_language = current_language;
        }
        let expected_status = STATUSES
            .iter()
            .find(|(id, _)| *id == self.filters.status)
            .map(|(id, _)| *id);
        if lang_changed || self.pickers.status.read(cx).selected_value().copied() != expected_status
        {
            self.pickers.status.update(cx, |state, cx| {
                if lang_changed {
                    state.set_items(status_choices(current_language), window, cx);
                }
                if state.selected_value().copied() != expected_status {
                    if let Some(status) = expected_status {
                        state.set_selected_value(&status, window, cx);
                    } else {
                        state.set_selected_index(None, window, cx);
                    }
                }
            });
        }
        let expected_sort = self.filters.order;
        if lang_changed
            || self.pickers.sort.read(cx).selected_value().copied() != Some(expected_sort)
        {
            self.pickers.sort.update(cx, |state, cx| {
                if lang_changed {
                    state.set_items(sort_choices(current_language), window, cx);
                }
                if state.selected_value().copied() != Some(expected_sort) {
                    state.set_selected_value(&expected_sort, window, cx);
                }
            });
        }
    }

    fn apply_picker(
        &mut self,
        picker: Picker,
        value: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.dialog_is_open()
            || self.picker_choices != PickerChoices::Ready
            || !self.current_picker_value(picker, value)
        {
            // A stock selection can complete after the backing scope changed.
            // Reproject the still-authoritative filter into the control.
            cx.notify();
            return;
        }
        if picker.value(&self.filters) == value {
            return;
        }
        match picker {
            Picker::Album => {
                value.clone_into(&mut self.filters.album);
                if !value.is_empty()
                    && self
                        .users
                        .iter()
                        .filter(|user| user.uid == self.filters.uid)
                        .all(|user| user.album.as_deref() != Some(value))
                {
                    self.filters.uid.clear();
                }
            }
            Picker::Account => value.clone_into(&mut self.filters.uid),
        }
        self.change_filter(window, cx);
    }

    fn select_page_button(&self, page_selected: bool, cx: &Context<'_, Self>) -> Button {
        let can_select = !self.loading && !self.busy && !self.page_items().is_empty();
        Button::new("photos-select-page")
            .outline()
            .label(if page_selected {
                tr("Deselect page")
            } else {
                tr("Select page")
            })
            .selected(page_selected)
            .disabled(!can_select)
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
        let generation = self.workspace_generation;
        let items = self.page_items();
        let (visible, uploaded) = self.selection.page_counts(items);
        let count = self.selection.selected.len();
        let selected_label = if count > visible {
            message(
                "{} selected ({} off this page)",
                &[&count, &(count - visible)],
            )
        } else {
            message("{} selected", &[&count])
        };
        let clear = Button::new("photos-clear")
            .small()
            .outline()
            .label(tr("Clear"))
            .accessibility_label(tr("Clear selection"))
            .debug_selector(|| "photos-clear".to_owned())
            .disabled(self.busy)
            .when(!self.busy, |el| {
                el.on_click(cx.listener(move |this, _, window, cx| {
                    if !this.accepts_rendered_action(generation, window, cx) {
                        return;
                    }
                    this.selection.clear();
                    // Clearing hides the selection bar; keep focus mounted on Photos.
                    this.focus.focus(window, cx);
                    cx.notify();
                }))
            });
        row()
            .flex_none()
            .flex_wrap()
            .justify_between()
            .px_3()
            .py_1p5()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().primary.opacity(0.35))
            .bg(cx.theme().list_active)
            .child(
                row()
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
                el.child(self.selection_action_controls(count, visible, uploaded, cx))
                    .when(uploaded == 0 && !self.busy, |el| {
                        el.child(hint(
                            tr("Select an uploaded photo on this page to review Archive or Trash."),
                            cx,
                        ))
                    })
            })
            .when(self.busy, |el| {
                el.child(
                    div()
                        .id("photos-working")
                        .role(Role::Status)
                        .child(hint(tr("Working…"), cx)),
                )
            })
    }

    fn selection_action_controls(
        &self,
        count: usize,
        visible: usize,
        uploaded: usize,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let page_ready = !self.results_loading(cx);
        let generation = self.workspace_generation;
        let actions = [
            (PhotoActionKind::Trash, tr("Review Trash")),
            (PhotoActionKind::Archive, tr("Review Archive")),
            (PhotoActionKind::Unarchive, tr("Unarchive")),
            (PhotoActionKind::Restore, tr("Restore")),
        ];
        let mut controls = row()
            .flex_wrap()
            .gap_1()
            .debug_selector(|| "photos-selection-actions".to_owned())
            .child(hint(tr("This page"), cx).mr_1());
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
                    hint(tr("All pages"), cx)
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
                Button::new(("photos-action", index))
                    .small()
                    .label(label)
                    .disabled(!enabled)
                    .debug_selector(move || text.to_owned())
                    .when(review, |el| {
                        let trigger = match kind {
                            PhotoActionKind::Trash => &self.cleanup_triggers[0],
                            _ => &self.cleanup_triggers[1],
                        };
                        el.track_focus(trigger).accessibility_label(message(
                            "{} for selected photos on this page",
                            &[&text],
                        ))
                    })
                    .when(enabled, |el| {
                        el.on_click(cx.listener(move |this, _, window, cx| {
                            if this.accepts_rendered_action(generation, window, cx) {
                                this.request_action(kind, window, cx);
                            }
                        }))
                    }),
            );
        }
        controls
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
                // Kit's vertical scrollbar hides itself when the grid fits without overflow,
                // and appears only if wrapped filters shrink the gallery.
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
                self.tile(index, card_width, photo, window, cx)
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
        if !self.selection.selected.is_empty() || self.busy {
            return gallery;
        }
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
        let select_button =
            Self::tile_select_button(index, key.clone(), identify, selected, enabled, cx);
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
                        this.select_tile(&key, modifiers.shift, cx);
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
                cx.theme().group_box
            })
            .border_1()
            .border_color(if selected {
                cx.theme().primary
            } else {
                cx.theme().border
            })
            .child(open)
            .child(Self::tile_footer(photo, select_button, cx))
    }

    fn tile_select_button(
        index: usize,
        select_key: (String, String),
        identify: &str,
        selected: bool,
        enabled: bool,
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
                    this.select_tile(&select_key, event.modifiers().shift, cx);
                }))
            })
    }

    fn tile_footer(
        photo: &PhotoItem,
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
            "uploaded" => cx.theme().success,
            "pending" => cx.theme().warning,
            "failed" => cx.theme().danger,
            _ => cx.theme().muted_foreground,
        };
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
            .gap_0p5()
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
                    .child(div().size_1p5().flex_none().rounded_full().bg(status_dot))
                    .child(numeric_font_in(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_xs()
                            .text_color(if photo.status == "failed" {
                                cx.theme().danger
                            } else {
                                cx.theme().muted_foreground
                            })
                            .child(gpui::text!(format!(
                                "{} · {flags}",
                                photo_status_label(&photo.status)
                            ))),
                        cx,
                    ))
                    .child(select_button),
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

    fn footer(&self, compact: bool, window: &mut Window, cx: &mut Context<'_, Self>) -> Div {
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
                                .small()
                                .label(tr("Retry thumbnails"))
                                .on_click(cx.listener(|this, _, _, cx| this.retry_thumbnails(cx))),
                        )
                    }),
            )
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
            gpui_component::Size::Small,
            window,
            cx,
        );
        row()
            .child(
                Pagination::new("photos-pages")
                    .current_page(usize::try_from(current).unwrap_or(1))
                    .total_pages(usize::try_from(pages).unwrap_or(1))
                    .small()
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
                    .small()
                    .outline()
                    .label(tr("Go"))
                    .accessibility_label(tr("Go to page"))
                    .debug_selector(|| "photos-page-go".into())
                    .on_click(cx.listener(|this, _, window, cx| this.jump_to_page(window, cx))),
            )
    }

    pub(super) fn jump_to_page(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let value = self.jump.read(cx).value().trim().parse::<i64>();
        if let Ok(page) = value {
            self.set_page(page, window, cx);
        }
        self.jump.update(cx, |input, cx| {
            input.set_value(self.filters.page.to_string(), window, cx);
        });
        cx.notify();
    }

    pub(super) fn cleanup_dialog(
        &self,
        dialog: Dialog,
        id: u64,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) -> Dialog {
        let _palette = paint_scope(cx);
        let Some(review) = self
            .cleanup_review
            .as_ref()
            .filter(|review| review.id == id)
        else {
            return dialog;
        };
        let name = tr(review.kind.display_label());
        let height = (content_viewport(window).height - px(120.)).clamp(px(160.), px(360.));
        let can_apply = !self.results_loading(cx)
            && review
                .result
                .as_ref()
                .and_then(|result| result.as_ref().ok())
                .is_some_and(|preview| preview.actionable_count() > 0);
        dialog
            .title(message("Review {} for this page", &[&name]))
            .w(px(680.))
            .centered()
            .entrance(DialogEntrance::None)
            .close_button(false)
            .overlay_closable(false)
            // Kit owns the Escape action. Our callback closes only this owned dialog.
            .on_ok(|_, _, _| false)
            .on_cancel({
                let cancel = cx.listener(move |this, _: &ClickEvent, window, cx| {
                    if this
                        .cleanup_review
                        .as_ref()
                        .is_some_and(|review| review.id == id)
                    {
                        this.close_review(window, cx);
                    }
                });
                move |event, window, cx| {
                    cancel(event, window, cx);
                    false
                }
            })
            .child(
                div()
                    .id("photos-cleanup-confirm")
                    .track_focus(&self.cleanup_focus)
                    .key_context("StudioPhotoDialog")
                    .on_key_down(cx.listener(Self::page_cleanup_review))
                    .debug_selector(|| "cleanup-modal-card".into())
                    .flex()
                    .flex_col()
                    .gap_2()
                    // Fixed geometry keeps the footer stable when review data settles.
                    .h(height)
                    .w_full()
                    .min_w_0()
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
                            message(
                                "Excluded by filters or on other pages · {}",
                                &[&review.hidden]
                            )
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
                    .child(self.cleanup_footer(review, can_apply, cx)),
            )
    }

    fn cleanup_footer(
        &self,
        review: &CleanupReview,
        can_apply: bool,
        cx: &mut Context<'_, Self>,
    ) -> DialogFooter {
        let id = review.id;
        let action_label = if review.kind == PhotoActionKind::Trash {
            tr("Move to Trash")
        } else {
            tr("Archive photos")
        };
        DialogFooter::new()
            .flex_none()
            .flex_wrap()
            .child(
                Button::new("photos-cleanup-cancel")
                    .label(tr("Cancel"))
                    .track_focus(&self.cleanup_cancel)
                    .debug_selector(|| "cleanup-cancel".into())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_review(window, cx);
                    })),
            )
            .child(
                Button::new("photos-cleanup-apply")
                    .label(action_label)
                    .disabled(!can_apply)
                    .debug_selector(|| "cleanup-apply".into())
                    .when(
                        review.kind == PhotoActionKind::Trash,
                        ButtonVariants::danger,
                    )
                    .when(can_apply, |el| {
                        el.on_click(cx.listener(move |this, _, window, cx| {
                            this.confirm_cleanup(id, window, cx);
                        }))
                    }),
            )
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

    pub(super) fn loupe_dialog(
        &self,
        dialog: Dialog,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) -> Dialog {
        let _palette = paint_scope(cx);
        let Some((uid, pid)) = self.loupe.target.as_ref() else {
            return dialog;
        };
        let title = self
            .loupe
            .detail
            .as_ref()
            .and_then(|detail| detail.item.filename.clone())
            .unwrap_or_else(|| format!("{uid} / {pid}"));
        let nav = [(-1, tr("Previous (←)")), (1, tr("Next (→)"))];
        let viewport = content_viewport(window);
        let max_height = (f32::from(viewport.height) * 0.78).max(180.);
        let dialog_width = (viewport.width - px(48.)).clamp(px(560.), px(1100.));
        dialog
            .title(tr("Photo preview"))
            .w(dialog_width)
            .centered()
            .entrance(DialogEntrance::None)
            .close_button(false)
            .overlay_closable(false)
            .on_ok(|_, _, _| false)
            .on_cancel({
                let cancel =
                    cx.listener(|this, _: &ClickEvent, window, cx| this.dismiss_loupe(window, cx));
                move |event, window, cx| {
                    cancel(event, window, cx);
                    false
                }
            })
            .child(
                div()
                    .id("photo-loupe")
                    .track_focus(&self.loupe_focus)
                    .key_context("StudioPhotoDialog")
                    .on_key_down(cx.listener(Self::loupe_key))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .w_full()
                    .min_w_0()
                    .child(
                        row()
                            .justify_between()
                            .child(
                                div().flex().flex_col().flex_1().min_w_0().gap_1().child(
                                    div()
                                        .id("photos-loupe-title")
                                        .role(Role::Heading)
                                        .aria_label(title.clone())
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
                                            Button::new(("photos-loupe-nav", index))
                                                .label(label)
                                                .disabled(!enabled)
                                                .when(enabled, |el| {
                                                    el.on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.step_loupe(delta, window, cx);
                                                        },
                                                    ))
                                                })
                                        },
                                    ))
                                    .child(
                                        Button::new("photos-loupe-close")
                                            .label(tr("Close"))
                                            .debug_selector(|| "photos-loupe-close".to_owned())
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.dismiss_loupe(window, cx);
                                            })),
                                    ),
                            ),
                    )
                    .child(self.loupe_body(max_height - 70., cx)),
            )
    }

    fn loupe_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<'_, Self>) {
        if event.keystroke.modifiers == gpui::Modifiers::none() {
            let delta = match event.keystroke.key.as_str() {
                "left" => -1,
                "right" => 1,
                _ => return,
            };
            self.step_loupe(delta, window, cx);
            cx.stop_propagation();
        }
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
                        cx,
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
                            .text_color(cx.theme().muted_foreground)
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
            .child(
                div()
                    .relative()
                    .w(px(320.))
                    .h_full()
                    .flex_none()
                    .child(self.loupe_details(detail, cx))
                    .vertical_scrollbar(&self.loupe_details_scroll.handle),
            )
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
            .gap_1p5()
            .overflow_y_scroll()
            .track_scroll(&scroll.handle)
            .size_full()
            .pl_2()
            .pr_4()
            .py_1()
            .child(eyebrow(tr("LOCAL RECORD"), cx));
        let Some(detail) = detail else {
            return if let Some(error) = &self.loupe.error {
                panel.child(
                    Alert::error("photos-loupe-details-error", error.clone())
                        .title(tr("Photo details unavailable"))
                        .small(),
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
        let weibo_url = w2g_desktop::formatting::format_weibo_url(detail);
        panel
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .mb_1()
                    .child(gpui::text!(format!(
                        "{} · {} · {}",
                        photo_status_label(&photo.status),
                        photo.album_name.as_deref().unwrap_or(tr("Unassigned")),
                        detail.screen_name.as_deref().unwrap_or(&photo.uid)
                    ))),
            )
            .child(
                row()
                    .mb_1()
                    .debug_selector(|| LOUPE_DETAILS_ACTIONS_SELECTOR.to_owned())
                    .child(
                        Button::new("photos-loupe-cover")
                            .small()
                            .outline()
                            .label(if self.loupe.cover_busy {
                                tr("Setting cover…")
                            } else {
                                tr("Set as cover")
                            })
                            .tooltip(tr("Saves locally and updates Google Photos."))
                            .disabled(!can_pick)
                            .track_focus(&scroll.actions[0])
                            .tab_stop(can_pick)
                            .when(can_pick, |el| {
                                el.on_click(cx.listener(|this, _, _, cx| this.pick_cover(cx)))
                            }),
                    )
                    .when(!self.runtime.is_demo(), |row| {
                        row.child(
                            Button::new("photos-loupe-weibo")
                                .small()
                                .outline()
                                .icon(IconName::ExternalLink)
                                .label(tr("Open on Weibo"))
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
                    .when_some(self.loupe.cover_result.as_ref(), |row, outcome| {
                        row.child(gpui::text!(outcome.text()))
                    })
                    .child(ledger_metadata(detail)),
            )
            .children(ledger_copy_rows(detail, &scroll.copies, cx))
            .children(ledger_tail(detail, cx))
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

fn loupe_media_well(
    preview: Option<&Arc<gpui::RenderImage>>,
    height: f32,
    loading: bool,
    cx: &App,
) -> Div {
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
        .border_color(cx.theme().border)
        .rounded_lg()
        .overflow_hidden()
        .bg(cx.theme().muted)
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

fn ledger_metadata(detail: &PhotoDetail) -> DescriptionList {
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
                .and_then(w2g_core::datetime::ArchiveTimestamp::in_local_zone)
                .map(w2g_core::datetime::ArchiveTimestamp::minute_label)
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
                &[
                    &match p.caption_status.as_str() {
                        "" => tr("Pending"),
                        "applied" => tr("Applied"),
                        "failed" => tr("Failed"),
                        unknown => unknown,
                    },
                    &detail.caption_attempts,
                ],
            ),
        ),
        (
            "pHash",
            detail.phash.clone().unwrap_or_else(|| none.to_owned()),
        ),
    ];
    DescriptionList::horizontal()
        .columns(1)
        .label_width(gpui::relative(0.40))
        .small()
        .children(
            metadata
                .into_iter()
                .enumerate()
                .map(|(index, (label, value))| {
                    DescriptionItem::new(
                        gpui::text!(id = ("loupe-metadata-label", index), label).into_any_element(),
                    )
                    .value(
                        gpui::text!(id = ("loupe-metadata-value", index), value).into_any_element(),
                    )
                }),
        )
}

fn ledger_copy_rows(
    detail: &PhotoDetail,
    handles: &[FocusHandle; 3],
    cx: &App,
) -> impl Iterator<Item = Button> {
    let muted = cx.theme().muted_foreground;
    let photo = &detail.item;
    [
        ("PID", Some(&photo.pid)),
        (tr("Post ID"), Some(&photo.post_id)),
        (tr("Media key"), detail.media_key.as_ref()),
    ]
    .into_iter()
    .zip(handles)
    .zip(LOUPE_COPY_SELECTORS)
    .filter_map(move |(((label, value), handle), selector)| {
        let value = value?.clone();
        Some(
            Button::new(SharedString::from(format!("photos-copy-{label}")))
                .small()
                .outline()
                .w_full()
                .icon(IconName::Copy)
                .track_focus(handle)
                .debug_selector(move || selector.to_owned())
                .accessibility_label(message("Copy {}: {}", &[&label, &value]))
                .label(message("Copy {}", &[&label]))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(muted)
                        .child(value.clone()),
                )
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
                }),
        )
    })
}

fn ledger_tail(detail: &PhotoDetail, cx: &App) -> impl Iterator<Item = Div> {
    let photo = &detail.item;
    let error = photo.last_error.as_ref().map(|error| {
        div()
            .mt_1()
            .p_2()
            .rounded_md()
            .bg(cx.theme().danger.opacity(0.10))
            .text_xs()
            .text_color(cx.theme().danger)
            .child(message(
                "Last error (attempt {}): {}",
                &[&photo.attempts, &error],
            ))
    });
    let border = cx.theme().border;
    let muted = cx.theme().muted_foreground;
    error
        .into_iter()
        .chain(detail.post_content.clone().map(move |post| {
            div()
                .mt_2()
                .pt_2()
                .border_t_1()
                .border_color(border)
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(muted)
                        .child(tr("Weibo post")),
                )
                .child(div().text_sm().whitespace_normal().child(post))
        }))
}

impl Render for PhotosPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let _palette = paint_scope(cx);
        let viewport = content_viewport(window);
        let width = f32::from(viewport.width);
        let (cols, rows, mut tile, compact) = gallery_metrics(width, f32::from(viewport.height));
        // Keep the page shape stable when the filter/selection rows wrap. The
        // last measured chrome also seeds the first frame of a window resize.
        if !compact && let Some(chrome) = self.wide_gallery_chrome {
            let height = f32::from(viewport.height - chrome);
            tile = fit_wide_tile(gallery_width(width), height, cols, rows, tile);
        }
        let columns = usize::try_from(cols).unwrap_or_default();
        if self.visible_columns != columns {
            self.visible_columns = columns;
            self.prefetch_first_row(cx);
        }
        if self.filters.resize_page(cols * rows) {
            self.load(false, window, cx);
        }
        self.sync_pickers(window, cx);
        let content = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .when(!compact, Styled::size_full)
            .child(self.filter_card(compact, window, cx))
            .child(self.gallery(columns, tile, compact, window, cx));
        let show_selection_bar = !self.selection.selected.is_empty() || self.busy;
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
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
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
                    .when(compact, |wrap| wrap.vertical_scrollbar(&self.body_scroll)),
            )
            .when(show_selection_bar, |pane| {
                pane.child(self.selection_bar(cx))
            })
            .child(self.footer(compact, window, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    mod scope_picker_tests {
        use super::*;
        use crate::desktop::gpui_ui::{StudioRoot, StudioRoute, Workspace};
        use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext, size};
        use w2g_core::config_profiles::AlbumEntry;
        use w2g_core::credentials::MemoryCredentialStore;
        use w2g_desktop::runtime::DesktopRuntime;

        const HANOI: &str = "Mùa thu A Hà Nội";
        const HUE: &str = "Mùa thu B Huế";
        const THIRD: &str = "Mùa thu C Sài Gòn";
        const DALAT: &str = "Vườn Đà Lạt";

        type PickerFixture<'a> = (
            tempfile::TempDir,
            Entity<StudioRoot>,
            Entity<PhotosPane>,
            &'a mut VisualTestContext,
        );

        fn fixture(cx: &mut TestAppContext) -> PickerFixture<'_> {
            let temp = tempfile::tempdir().expect("isolated Photos picker fixture");
            let path = temp.path().join("state.sqlite3");
            let db = w2g_db::SyncDatabase::open(&path).expect("create fixture db");
            for (title, uid) in [(HANOI, "31001"), (HUE, "31002"), (DALAT, "31003")] {
                db.albums
                    .upsert_album_entry(None, AlbumEntry::new(title, vec![uid.to_owned()]))
                    .expect("seed a configured album and account");
            }
            drop(db);
            let runtime = crate::desktop::gpui_ui::photos::offline_runtime(
                DesktopRuntime::with_credential_store(
                    temp.path().to_path_buf(),
                    temp.path().join("config.toml"),
                    path,
                    Arc::new(MemoryCredentialStore::default()),
                    Arc::new(|| {}),
                    Arc::new(|| {}),
                ),
            );
            cx.update(StudioRoot::init_kit);
            let (root, cx) =
                cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
            let studio = root
                .read_with(cx, |root, _| StudioRoot::entity(root))
                .expect("mount Studio inside Kit");
            cx.simulate_resize(size(px(1440.), px(800.)));
            cx.simulate_accessibility_activation();
            cx.update(|window, app| {
                window.activate_window();
                studio.update(app, |studio, cx| {
                    studio.navigate(StudioRoute::Workspace(Workspace::Photos), window, cx);
                });
            });
            cx.run_until_parked();
            let pane = studio.read_with(cx, |studio, _| {
                studio.photos.clone().expect("mount Photos with test data")
            });
            pane.read_with(cx, |pane, _| {
                assert_eq!(pane.picker_choices, PickerChoices::Ready);
            });
            (temp, studio, pane, cx)
        }

        fn open(cx: &mut VisualTestContext, picker: Picker) {
            let trigger = cx.debug_bounds(picker.id()).expect("render stock picker");
            cx.simulate_click(trigger.center(), Modifiers::default());
            cx.run_until_parked();
            cx.update(|window, app| window.draw(app).clear(app));
        }

        fn type_query(cx: &mut VisualTestContext, query: &str) {
            cx.simulate_input(query);
            cx.run_until_parked();
            cx.update(|window, app| window.draw(app).clear(app));
        }

        fn update_roster(
            pane: &Entity<PhotosPane>,
            cx: &mut VisualTestContext,
            edit: impl FnOnce(&mut PhotosPane),
        ) {
            pane.update(cx, |pane, cx| {
                edit(pane);
                pane.picker_choices_revision = pane.picker_choices_revision.wrapping_add(1);
                cx.notify();
            });
            cx.update(|window, app| window.draw(app).clear(app));
            cx.run_until_parked();
        }

        fn query(
            pane: &Entity<PhotosPane>,
            cx: &mut VisualTestContext,
            picker: Picker,
        ) -> SharedString {
            pane.read_with(cx, |pane, app| {
                pane.pickers.states[picker.index()].read(app).query(app)
            })
        }

        #[gpui::test]
        fn keyboard_keeps_the_highlighted_match_during_roster_refresh(cx: &mut TestAppContext) {
            let (_temp, studio, pane, cx) = fixture(cx);
            open(cx, Picker::Account);
            type_query(cx, "31003");
            assert_eq!(query(&pane, cx, Picker::Account).as_ref(), "31003");
            studio.read_with(cx, |studio, _| {
                assert_eq!(studio.page, Workspace::Photos);
            });
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            pane.read_with(cx, |pane, _| assert_eq!(pane.filters.uid, "31003"));
            let trigger = pane.read_with(cx, |pane, _| pane.pickers.triggers[1].clone());
            assert!(cx.update(|window, _| trigger.is_focused(window)));

            open(cx, Picker::Album);
            type_query(cx, "mua thu");
            assert!(
                cx.debug_bounds("photos-picker-choice-Mùa thu A Hà Nội")
                    .is_some()
            );
            assert!(
                cx.debug_bounds("photos-picker-choice-Mùa thu B Huế")
                    .is_some()
            );
            cx.simulate_keystrokes("down");
            update_roster(&pane, cx, |pane| {
                let mut extra = pane.albums[0].clone();
                THIRD.clone_into(&mut extra.album_name);
                pane.albums.push(extra);
            });
            assert_eq!(query(&pane, cx, Picker::Album).as_ref(), "mua thu");
            assert!(
                cx.debug_bounds("photos-picker-choice-Mùa thu C Sài Gòn")
                    .is_none()
            );

            // Enter must use the highlighted second match, not reset to the first.
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            pane.read_with(cx, |pane, _| {
                assert_eq!(pane.filters.album, HUE);
                assert!(
                    pane.filters.uid.is_empty(),
                    "clear accounts outside the chosen album"
                );
            });

            open(cx, Picker::Album);
            type_query(cx, "mua thu c");
            assert!(
                cx.debug_bounds("photos-picker-choice-Mùa thu C Sài Gòn")
                    .is_some()
            );
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            pane.read_with(cx, |pane, _| assert_eq!(pane.filters.album, HUE));
            let trigger = pane.read_with(cx, |pane, _| pane.pickers.triggers[0].clone());
            assert!(cx.update(|window, _| trigger.is_focused(window)));

            // The picker only excludes bare numbers while focused. The explicit
            // Alt shortcut still navigates, and bare numbers still work outside it.
            cx.simulate_keystrokes("alt-1");
            studio.read_with(cx, |studio, _| {
                assert_eq!(studio.page, Workspace::Dashboard);
            });
            cx.simulate_keystrokes("4");
            studio.read_with(cx, |studio, _| {
                assert_eq!(studio.page, Workspace::Photos);
            });
        }

        #[gpui::test]
        fn pointer_release_does_not_pick_the_replacement_row(cx: &mut TestAppContext) {
            let (_temp, _studio, pane, cx) = fixture(cx);
            open(cx, Picker::Account);
            type_query(cx, "3100");
            assert_eq!(query(&pane, cx, Picker::Account).as_ref(), "3100");
            let row = cx
                .debug_bounds("photos-picker-choice-31001")
                .expect("first match");
            let target = row.center();
            let modifiers = Modifiers::default();
            cx.simulate_mouse_move(target, None, modifiers);
            cx.simulate_mouse_down(target, MouseButton::Left, modifiers);
            update_roster(&pane, cx, |pane| {
                let mut extra = pane.users[0].clone();
                "31000".clone_into(&mut extra.uid);
                extra.screen_name = None;
                pane.users.push(extra);
            });
            assert_eq!(cx.debug_bounds("photos-picker-choice-31001"), Some(row));
            assert!(cx.debug_bounds("photos-picker-choice-31000").is_none());
            cx.simulate_mouse_up(target, MouseButton::Left, modifiers);
            cx.run_until_parked();
            pane.read_with(cx, |pane, _| assert_eq!(pane.filters.uid, "31001"));

            open(cx, Picker::Account);
            type_query(cx, "3100");
            assert!(cx.debug_bounds("photos-picker-choice-31000").is_some());
            let removed = cx
                .debug_bounds("photos-picker-choice-31002")
                .expect("visible match");
            let target = removed.center();
            cx.simulate_mouse_move(target, None, modifiers);
            cx.simulate_mouse_down(target, MouseButton::Left, modifiers);
            update_roster(&pane, cx, |pane| {
                pane.users.retain(|user| user.uid != "31002");
            });
            cx.simulate_mouse_up(target, MouseButton::Left, modifiers);
            cx.run_until_parked();
            pane.read_with(cx, |pane, _| assert_eq!(pane.filters.uid, "31001"));

            open(cx, Picker::Account);
            type_query(cx, "31002");
            assert_eq!(query(&pane, cx, Picker::Account).as_ref(), "31002");
            assert!(cx.debug_bounds("photos-picker-choice-31002").is_none());
            assert!(cx.debug_bounds("photos-picker-all").is_none());
        }

        #[gpui::test]
        fn focus_leaving_the_picker_discards_uncommitted_search(cx: &mut TestAppContext) {
            let (_temp, _studio, pane, cx) = fixture(cx);
            open(cx, Picker::Album);
            type_query(cx, "ha noi");
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            pane.read_with(cx, |pane, _| assert_eq!(pane.filters.album, HANOI));

            open(cx, Picker::Album);
            type_query(cx, "vuon da lat");
            assert_eq!(query(&pane, cx, Picker::Album).as_ref(), "vuon da lat");
            assert!(
                cx.debug_bounds("photos-picker-choice-Vườn Đà Lạt")
                    .is_some()
            );
            assert!(cx.debug_bounds("photos-picker-all").is_none());
            let (note, scope) = pane.read_with(cx, |pane, app| {
                (
                    gpui::Focusable::focus_handle(pane.note.read(app), app),
                    pane.pickers.scopes[0].clone(),
                )
            });
            assert!(cx.update(|window, app| scope.contains_focused(window, app)));
            cx.update(|window, app| {
                pane.update(app, |pane, cx| pane.focus_search(window, cx));
                // GPUI dispatches the stock control's blur on the next focused frame.
                window.draw(app).clear(app);
            });
            cx.run_until_parked();
            assert!(cx.update(|window, _| note.is_focused(window)));
            pane.read_with(cx, |pane, app| {
                let state = pane.pickers.states[0].read(app);
                assert_eq!(
                    gpui::Focusable::focus_handle(state, app),
                    pane.pickers.triggers[0]
                );
            });
            assert!(query(&pane, cx, Picker::Album).is_empty());
            pane.read_with(cx, |pane, _| assert_eq!(pane.filters.album, HANOI));

            open(cx, Picker::Album);
            assert!(query(&pane, cx, Picker::Album).is_empty());
            assert!(cx.debug_bounds("photos-picker-all").is_some());
            assert!(
                cx.debug_bounds("photos-picker-choice-Mùa thu B Huế")
                    .is_some()
            );
        }

        #[gpui::test]
        fn retry_choices_uses_one_stable_control_for_keyboard_and_pointer(cx: &mut TestAppContext) {
            use crate::desktop::gpui_ui::{locale, preferences::Style, theme};

            let _locale = locale::lock_component_locale_for_test();
            let (_temp, _studio, pane, cx) = fixture(cx);
            cx.simulate_resize(size(px(960.), px(560.)));
            cx.update(|window, app| {
                let mut style = Style::current(app);
                style.language = Language::Vi;
                style.size = 18;
                theme::update(app, style, window.appearance());
                app.refresh_windows();
            });
            cx.run_until_parked();
            let bounds = |cx: &mut VisualTestContext| {
                ["photos-album", "photos-account", "photos-picker-retry-slot"]
                    .map(|id| cx.debug_bounds(id).expect("stable filter geometry"))
            };
            let settled = bounds(cx);
            let (album, account, retry) = pane.read_with(cx, |pane, _| {
                (
                    pane.pickers.triggers[0].clone(),
                    pane.pickers.triggers[1].clone(),
                    pane.pickers.retry_focus.clone(),
                )
            });

            for input in ["enter", "f5", "click"] {
                update_roster(&pane, cx, |pane| {
                    pane.picker_choices = PickerChoices::Unavailable;
                });
                assert_eq!(bounds(cx), settled);
                let before = pane.read_with(cx, |pane, _| pane.query_id);
                cx.update(|window, app| account.focus(window, app));
                if input == "enter" {
                    open(cx, Picker::Account);
                    cx.simulate_keystrokes("escape");
                    cx.run_until_parked();
                    assert!(cx.update(|window, _| account.is_focused(window)));
                    // Reach Retry with ordinary traversal after leaving the failed popup.
                    for _ in 0..3 {
                        cx.simulate_keystrokes("tab");
                        if cx.update(|window, _| retry.is_focused(window)) {
                            break;
                        }
                    }
                    assert!(cx.update(|window, _| retry.is_focused(window)));
                    cx.simulate_keystrokes("enter");
                    cx.simulate_event(gpui::KeyUpEvent {
                        keystroke: gpui::Keystroke::parse("enter").expect("valid Enter event"),
                    });
                } else if input == "f5" {
                    cx.simulate_keystrokes("f5");
                } else {
                    let retry = cx
                        .debug_bounds("photos-picker-retry")
                        .expect("clickable Retry");
                    cx.simulate_click(retry.center(), Modifiers::none());
                }
                cx.run_until_parked();
                pane.read_with(cx, |pane, _| {
                    assert_eq!(pane.query_id, before.wrapping_add(1));
                    assert_eq!(pane.picker_choices, PickerChoices::Ready);
                });
                assert_eq!(bounds(cx), settled);
                assert!(cx.debug_bounds("photos-picker-retry").is_none());
                if input == "enter" {
                    assert!(cx.update(|window, _| album.is_focused(window)));
                }
            }
        }

        #[gpui::test]
        fn deferred_picker_feedback_uses_the_studio_language(cx: &mut TestAppContext) {
            use crate::desktop::gpui_ui::{locale, preferences::Style, theme};

            let _locale = locale::lock_component_locale_for_test();
            let (_temp, _studio, pane, cx) = fixture(cx);
            cx.update(|window, app| {
                let mut style = Style::current(app);
                style.language = Language::Vi;
                theme::update(app, style.clone(), window.appearance());
                style.language = Language::En;
                theme::update(app, style.clone(), window.appearance());
                // Leave English as the thread's fallback while this App paints in Vietnamese.
                let _outside_photos = paint_scope(app);
                style.language = Language::Vi;
                theme::update(app, style, window.appearance());
                app.refresh_windows();
            });
            let tree = |cx: &mut VisualTestContext| {
                assert_eq!(language(), Language::En);
                cx.update(|window, app| {
                    window.draw(app).clear(app);
                    window.debug_a11y_tree_json().expect("read picker labels")
                })
            };

            open(cx, Picker::Album);
            type_query(cx, "no such album");
            let empty = tree(cx);
            assert!(empty.contains("Không có lựa chọn phù hợp."));
            assert!(!empty.contains("No matching choices."));

            cx.update(|window, app| pane.update(app, |pane, cx| pane.focus_search(window, cx)));
            pane.read_with(cx, |pane, _| {
                let snapshot = pane.pickers.snapshots[0]
                    .as_ref()
                    .expect("closed picker snapshot");
                assert_eq!(snapshot.language, Language::Vi);
            });
            update_roster(&pane, cx, |pane| {
                pane.picker_choices = PickerChoices::Unavailable;
            });
            let toolbar = tree(cx);
            assert!(toolbar.contains("Thử tải lại"));
            assert!(!toolbar.contains("Retry choices"));
            open(cx, Picker::Album);
            let failed = tree(cx);
            assert!(failed.contains("Không tải được lựa chọn."));
            assert!(!failed.contains("Could not load local choices."));
        }
    }

    #[test]
    fn gallery_tracks_fit_the_remainder_beside_the_workspace_rail() {
        for (width, height, expected_columns, expected_rows) in [
            (960., 560., 4, 2),
            (1024., 768., 5, 3),
            (1280., 720., 5, 2),
            (1440., 900., 6, 3),
            (1600., 900., 7, 3),
            (1920., 1080., 9, 4),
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
    fn wide_tiles_fit_the_measured_height_without_repaginating() {
        let (cols, rows, estimate, compact) = gallery_metrics(1280., 720.);
        assert_eq!((cols, rows, compact), (5, 2, false));
        assert_eq!(px(estimate), px(200.));
        let width = gallery_width(1280.);
        let measured = 480.0;
        let fitted = fit_wide_tile(width, measured, cols, rows, estimate);
        assert_eq!(px(fitted), px(189.));
        assert!(rows as f32 * (fitted + TILE_FOOTER_HEIGHT) + GRID_GAP <= measured);
        assert!(fit_wide_tile(width, measured - 28., cols, rows, estimate) < fitted);
        assert_eq!(
            px(fit_wide_tile(width, 0., cols, rows, estimate)),
            px(estimate)
        );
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
