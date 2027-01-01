use super::{photo_status_label, row};
use crate::state::Filters;
use crate::{PhotosPane, PickerChoices, STATUSES};
use gpui::prelude::*;
use gpui::{
    App, Context, Div, ElementId, Entity, FocusHandle, Focusable as _, Role, SharedString,
    Stateful, Subscription, Window, div, px, rems,
};
use gpui_component::button::Button;
use gpui_component::combobox::{Combobox, ComboboxEvent, ComboboxState};
use gpui_component::group_box::GroupBox;
use gpui_component::searchable_list::{SearchableListItem, SearchableVec};
use gpui_component::select::{Select, SelectEvent, SelectItem, SelectState};
use gpui_component::skeleton::Skeleton;
use gpui_component::{ActiveTheme as _, Disableable as _, IconName, Sizable as _};
use w2g_core::text::{vietnamese_fold, vietnamese_sort_key};
use w2g_db::queries::PhotoSortOrder;
use w2g_studio_core::icons;
use w2g_studio_core::input::{modal_open, number, studio_input_with_inert};
use w2g_studio_core::locale::tr;
use w2g_studio_core::motion::HoverIconExt as _;
use w2g_studio_core::preferences::Language;
use w2g_studio_core::theme::{language, paint_scope, shortcut_tooltip};

// Kit measures even offscreen variable rows, in batches of 24 per frame.
const MAX_WRAPPED_CHOICES: usize = 48;

// The native window maximize/restore glyphs are not fullscreen controls.
fn fullscreen_presentation(
    native: bool,
    desired: bool,
    waiting: bool,
    unconfirmed: bool,
) -> (&'static str, IconName) {
    if (!native && !desired && unconfirmed) || (waiting && unconfirmed) {
        ("Fullscreen change not confirmed", icons::EXIT_FULLSCREEN)
    } else if waiting {
        ("Waiting to exit fullscreen", icons::EXIT_FULLSCREEN)
    } else if !native && desired {
        ("Cancel fullscreen request", icons::EXIT_FULLSCREEN)
    } else if native {
        ("Exit fullscreen", icons::EXIT_FULLSCREEN)
    } else {
        ("Fullscreen", icons::ENTER_FULLSCREEN)
    }
}

const SORTS: &[(PhotoSortOrder, &str)] = &[
    (PhotoSortOrder::Newest, "Newest taken"),
    (PhotoSortOrder::Oldest, "Oldest taken"),
    (PhotoSortOrder::Uploads, "Latest uploaded"),
    (PhotoSortOrder::Score, "Highest score"),
];
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum Picker {
    Album,
    Account,
}

impl Picker {
    const ALL: [Self; 2] = [Self::Album, Self::Account];

    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Album => 0,
            Self::Account => 1,
        }
    }

    #[must_use]
    pub const fn id(self) -> &'static str {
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

#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct PhotoChoice {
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
            .min_w_0()
            .child(self.row.clone())
    }
}

#[doc(hidden)]
pub type PhotoPickerList = SearchableVec<PhotoChoice>;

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

#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct PickerSnapshot {
    album: String,
    choices: PickerChoices,
    revision: u64,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub language: Language,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    language: Language,
}

#[doc(hidden)]
pub struct PhotoPickers {
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub states: [Entity<ComboboxState<PhotoPickerList>>; 2],
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    states: [Entity<ComboboxState<PhotoPickerList>>; 2],
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub triggers: [FocusHandle; 2],
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    triggers: [FocusHandle; 2],
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub scopes: [FocusHandle; 2],
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    scopes: [FocusHandle; 2],
    wrap_rows: [bool; 2],
    status: Entity<SelectState<Vec<StatusChoice>>>,
    status_trigger: FocusHandle,
    sort: Entity<SelectState<Vec<SortChoice>>>,
    sort_trigger: FocusHandle,
    select_language: Language,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub retry_focus: FocusHandle,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    retry_focus: FocusHandle,
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub snapshots: [Option<PickerSnapshot>; 2],
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    snapshots: [Option<PickerSnapshot>; 2],
}

impl std::fmt::Debug for PhotoPickers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PhotoPickers")
            .field("select_language", &self.select_language)
            .finish_non_exhaustive()
    }
}

impl PhotoPickers {
    pub(crate) fn new(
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
            wrap_rows: [false; 2],
            status: status_select,
            status_trigger,
            sort: sort_select,
            sort_trigger,
            select_language,
            retry_focus: cx.focus_handle().tab_stop(true),
            snapshots: [None, None],
        }
    }

    pub(super) fn contains_popup_focus(&self, window: &Window, cx: &App) -> bool {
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

impl PhotosPane {
    pub(super) fn has_filters(&self) -> bool {
        !self.filters.album.is_empty()
            || !self.filters.uid.is_empty()
            || !self.filters.status.is_empty()
            || !self.filters.note.trim().is_empty()
    }

    fn can_reset_filters(&self, cx: &App) -> bool {
        self.has_filters()
            || self.filters.order != PhotoSortOrder::Newest
            || !self.note.read(cx).value().trim().is_empty()
    }

    pub(super) fn filter_bar(
        &self,
        compact: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> GroupBox {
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
        GroupBox::new()
            .id("photos-filters")
            .content_style(gpui::StyleRefinement::default().py_2())
            .flex_none()
            .child(
                row()
                    .when(compact, Styled::gap_1p5)
                    .child(
                        div()
                            .debug_selector(|| "photos-note-search".to_owned())
                            .flex_1()
                            .min_w(px(if compact { 128. } else { 140. }))
                            .child(note_input),
                    )
                    .child(self.picker_control(Picker::Album, compact, modal_inert))
                    .child(self.picker_control(Picker::Account, compact, modal_inert))
                    .child(self.status_select_control(compact, modal_inert))
                    .child(self.sort_select_control(compact, modal_inert))
                    .child(self.reset_filters_button(modal_inert, cx))
                    .child(self.picker_retry_control(modal_inert, cx))
                    .child(self.query_tools(cx))
                    .child(self.fullscreen_button(window, modal_inert, compact, cx)),
            )
    }

    fn fullscreen_button(
        &self,
        window: &Window,
        disabled: bool,
        compact: bool,
        cx: &Context<'_, Self>,
    ) -> Button {
        let native = window.is_fullscreen();
        let request = self.fullscreen_request;
        let desired = self.fullscreen_desired(window);
        let wanted = !desired;
        let generation = self.workspace_generation;
        let waiting = self.waiting_to_exit_fullscreen(window);
        let unconfirmed = self.fullscreen_change_unconfirmed();
        let inactive = !native && !desired && unconfirmed;
        let (label_key, icon) = fullscreen_presentation(native, desired, waiting, unconfirmed);
        let label = tr(label_key);
        // Kit remembers pending presses by element identity across paints. A
        // replacement route or target must not inherit an old button press; the
        // explicit focus handle still retains keyboard focus through a toggle.
        Button::new(format!(
            "photos-fullscreen-{generation}-{}-{native}-{desired}",
            self.fullscreen_epoch
        ))
        .track_focus(&self.fullscreen_focus)
        .small()
        .h_8()
        .accessibility_label(label)
        .when_else(
            waiting || unconfirmed,
            |button| {
                button.icon_tooltip(if unconfirmed {
                    tr("Fullscreen change not confirmed")
                } else {
                    label
                })
            },
            |button| shortcut_tooltip(button, "F11", label),
        )
        .debug_selector(|| "photos-fullscreen".to_owned())
        .disabled(disabled || waiting || inactive || self.marquee.tracking())
        .when(!compact, |button| button.label(label))
        .icon(icon)
        .on_click(cx.listener(move |pane, _, window, cx| {
            if !waiting
                && !inactive
                && pane.accepts_rendered_action(generation, window, cx)
                && window.is_fullscreen() == native
                && pane.fullscreen_request == request
                && !pane.pickers.contains_popup_focus(window, cx)
                && !pane.marquee.tracking()
            {
                pane.request_gallery_fullscreen(wanted, window, cx);
            }
        }))
    }

    fn status_select_control(&self, compact: bool, disabled: bool) -> Div {
        let placeholder = if self.filters.status.is_empty() {
            tr("All statuses").to_owned()
        } else {
            photo_status_label(&self.filters.status).into_owned()
        };
        div()
            .w(px(if compact { 128. } else { 140. }))
            .min_w(rems(8.))
            .max_w_full()
            .flex_none()
            .debug_selector(|| "photos-status".to_owned())
            .child(
                Select::new(&self.pickers.status)
                    .id("photos-status-select")
                    .small()
                    .h_8()
                    .w_full()
                    .menu_width(rems(12.))
                    .placeholder(placeholder)
                    .disabled(disabled)
                    .accessibility_label(tr("Status")),
            )
    }

    fn sort_select_control(&self, compact: bool, disabled: bool) -> Div {
        div()
            .w(px(if compact { 132. } else { 144. }))
            .min_w(rems(8.25))
            .max_w_full()
            .flex_none()
            .debug_selector(|| "photos-sort".to_owned())
            .child(
                Select::new(&self.pickers.sort)
                    .id("photos-sort-select")
                    .small()
                    .h_8()
                    .w_full()
                    .menu_width(rems(10.5))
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
                        .compact()
                        .size_full()
                        .accessibility_label(label)
                        .map(|button| shortcut_tooltip(button, "F5", label))
                        .track_focus(&self.pickers.retry_focus)
                        .disabled(disabled)
                        .debug_selector(|| "photos-picker-retry".to_owned())
                        .on_click(cx.listener(|this, _, window, cx| {
                            let _ = this.retry_picker_choices(window, cx);
                        }))
                        .hover_icon(icons::REFRESH),
                )
            })
    }

    pub(super) fn retry_picker_choices(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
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

    fn reset_filters_button(&self, inert: bool, cx: &Context<'_, Self>) -> Button {
        let generation = self.workspace_generation;
        Button::new("photos-reset")
            .label(tr("Reset filters"))
            .icon(IconName::RefreshCw)
            .h_8()
            .flex_none()
            .disabled(inert || !self.can_reset_filters(cx))
            .debug_selector(|| "photos-reset-filters".to_owned())
            .on_click(cx.listener(move |this, _, window, cx| {
                if !this.accepts_rendered_action(generation, window, cx)
                    || this.dialog_is_open()
                    || !this.can_reset_filters(cx)
                {
                    return;
                }
                this.reset(window, cx);
                // Reset disables this button; keep keyboard shortcuts attached to Photos.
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
            PickerChoices::Loading => tr("Loading filter options…"),
            PickerChoices::Unavailable => tr("Could not load filter options."),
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
            .min_w(rems(8.))
            .max_w_full()
            .flex_none()
            .child(
                Combobox::new(state)
                    // Compact menu rows, but keep the trigger level with note search.
                    .small()
                    .h_8()
                    .w_full()
                    .menu_width(rems(14.))
                    .menu_max_h(rems(10.5))
                    .variable_item_height(self.pickers.wrap_rows[picker.index()])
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

    pub(super) fn sync_pickers(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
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

            let options = changed.then(|| self.picker_options(picker));
            if let Some(options) = &options {
                self.pickers.wrap_rows[index] = options.len() <= MAX_WRAPPED_CHOICES;
                self.pickers.snapshots[index] = Some(snapshot.clone());
            }
            state.update(cx, |state, cx| {
                if let Some(options) = options {
                    state.set_items(SearchableVec::new(options), window, cx);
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_component::IconNamed as _;

    #[test]
    fn fullscreen_uses_corner_glyphs_for_enter_exit_and_pending_states() {
        for ((native, desired, waiting, unconfirmed), label, expected) in [
            (
                (false, false, false, false),
                "Fullscreen",
                "icons/maximize.svg",
            ),
            (
                (true, true, false, false),
                "Exit fullscreen",
                "icons/minimize.svg",
            ),
            (
                (false, true, false, false),
                "Cancel fullscreen request",
                "icons/minimize.svg",
            ),
            (
                (true, false, true, false),
                "Waiting to exit fullscreen",
                "icons/minimize.svg",
            ),
            (
                (true, false, true, true),
                "Fullscreen change not confirmed",
                "icons/minimize.svg",
            ),
            (
                (false, false, false, true),
                "Fullscreen change not confirmed",
                "icons/minimize.svg",
            ),
        ] {
            let (actual_label, icon) =
                fullscreen_presentation(native, desired, waiting, unconfirmed);
            assert_eq!(actual_label, label);
            assert_eq!(icon.path().as_ref(), expected);
        }
        for icon in [icons::ENTER_FULLSCREEN, icons::EXIT_FULLSCREEN] {
            use gpui::AssetSource as _;
            let svg = icons::StudioAssets.load(&icon.path()).unwrap().unwrap();
            assert!(svg.starts_with(b"<svg"));
        }
    }
}
