use crate::{SettingsPane, TimerField, clear_notice};
use gpui::prelude::*;
use gpui::{App, Context, Entity, IntoElement, Subscription, Window, div};
use gpui_component::select::{SearchableVec, SelectEvent, SelectItem, SelectState};
use w2g_desktop::types::{CleanupScheduleSnapshot, ScheduleDto, ScheduledCleanup};
use w2g_platform::desktop_config::CleanupModeSettings;
use w2g_studio_core::appearance::{DarkTheme, LightTheme, ThemeVariant};
use w2g_studio_core::notices::NoticeSource;
use w2g_studio_core::preferences::{FontCatalog, Language, Style, Typeface, WindowSizePreset};
use w2g_studio_core::theme::Preference;

const TEXT_SIZES: [(u8, &str); 3] = [(14, "14 px"), (16, "16 px (default)"), (18, "18 px")];

#[derive(Clone)]
pub(super) struct PickerItem<T> {
    value: T,
    label: &'static str,
}

impl<T: Copy + PartialEq> SelectItem for PickerItem<T> {
    type Value = T;

    fn title(&self) -> gpui::SharedString {
        self.label.into()
    }

    fn value(&self) -> &T {
        &self.value
    }

    fn render(&self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        self.render_highlighted("", window, cx)
    }

    fn render_highlighted(
        &self,
        query: &str,
        window: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement {
        let label = self.label;
        div()
            .debug_selector(move || format!("style-option-{label}"))
            .child(label.render_highlighted(query, window, cx))
    }
}

/// A saved legacy schedule deliberately has no selection until the user chooses.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum ScheduleClock {
    Daily,
    Interval,
}

impl SelectItem for ScheduleClock {
    type Value = Self;

    fn title(&self) -> gpui::SharedString {
        w2g_studio_core::locale::tr(match self {
            Self::Daily => "Daily times",
            Self::Interval => "Repeating interval",
        })
        .into()
    }

    fn value(&self) -> &Self {
        self
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let key = match self {
            Self::Daily => "schedule-clock-daily",
            Self::Interval => "schedule-clock-interval",
        };
        div().debug_selector(move || key.into()).child(self.title())
    }
}

type SchemeList = Vec<PickerItem<Preference>>;
type AppearanceList<T> = SearchableVec<PickerItem<T>>;
type FontList = SearchableVec<FontItem>;
#[doc(hidden)]
pub type CleanupModeList = Vec<CleanupModeItem>;

#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct CleanupModeItem {
    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    pub value: ScheduledCleanup,
    #[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
    value: ScheduledCleanup,
    label: &'static str,
}

impl SelectItem for CleanupModeItem {
    type Value = ScheduledCleanup;

    fn title(&self) -> gpui::SharedString {
        self.label.into()
    }

    fn value(&self) -> &ScheduledCleanup {
        &self.value
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let value = self.value;
        div()
            .debug_selector(move || format!("cleanup-mode-option-{}", value.as_str()))
            .child(self.label)
    }
}

fn cleanup_mode_items(language: Language) -> CleanupModeList {
    [
        (ScheduledCleanup::SearchAndTrash, "Search & Trash"),
        (ScheduledCleanup::ArchiveToTrash, "Archive to Trash"),
        (ScheduledCleanup::Both, "Search & Trash + Archive to Trash"),
    ]
    .map(|(value, label)| CleanupModeItem {
        value,
        label: language.translate(label),
    })
    .to_vec()
}

pub(super) fn saved_cleanup(dto: &ScheduleDto) -> CleanupScheduleSnapshot {
    CleanupScheduleSnapshot {
        mode: dto
            .cleanup_scope
            .map_or_else(CleanupModeSettings::default, |scope| CleanupModeSettings {
                mode: scope.configured_mode,
                archive_allowed: scope.archive_allowed,
            }),
        enabled: dto.auto_trash_enabled,
        times: dto.auto_trash_times.clone(),
        interval_hours: dto.auto_trash_interval_hours,
        interval_start: dto.auto_trash_interval_start.clone(),
    }
}

#[derive(Clone)]
pub(super) struct FontItem {
    value: Typeface,
    label: gpui::SharedString,
    unavailable: bool,
}

impl SelectItem for FontItem {
    type Value = Typeface;

    fn title(&self) -> gpui::SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Typeface {
        &self.value
    }

    fn disabled(&self) -> bool {
        self.unavailable
    }
}

pub(super) struct AppearancePickers {
    pub(super) light_theme: Entity<SelectState<AppearanceList<LightTheme>>>,
    pub(super) dark_theme: Entity<SelectState<AppearanceList<DarkTheme>>>,
    pub(super) scheme: Entity<SelectState<SchemeList>>,
    pub(super) interface_language: Entity<SelectState<AppearanceList<Language>>>,
    pub(super) text_size: Entity<SelectState<AppearanceList<u8>>>,
    pub(super) window_size: Entity<SelectState<AppearanceList<WindowSizePreset>>>,
    pub(super) font: FontPicker,
    pub(super) language: Language,
}

pub(super) struct FontPicker {
    pub(super) state: Entity<SelectState<FontList>>,
    pub(super) missing: Option<Typeface>,
}

impl FontPicker {
    fn new(style: &Style, window: &mut Window, cx: &mut Context<'_, SettingsPane>) -> Self {
        let catalog = FontCatalog::get(cx);
        let current = catalog.selected(&style.font);
        let missing = missing_font(catalog, &current);
        let items = font_items(style.language.resolved(), catalog, missing.as_ref());
        let state = cx.new(|cx| {
            let mut state = SelectState::new(items, None, window, cx).searchable(true);
            state.set_selected_value(&current, window, cx);
            state
        });
        Self { state, missing }
    }

    fn sync(
        &mut self,
        style: &Style,
        language_changed: bool,
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
    ) {
        let catalog = FontCatalog::get(cx);
        let current = catalog.selected(&style.font);
        let missing = missing_font(catalog, &current);
        if language_changed || self.missing != missing {
            let items = font_items(style.language.resolved(), catalog, missing.as_ref());
            self.missing = missing;
            self.state
                .update(cx, |state, cx| state.set_items(items, window, cx));
        }
        // Kit clears the search query on programmatic selection, so leave it alone unless changed.
        if self.state.read(cx).selected_value() != Some(&current) {
            self.state.update(cx, |state, cx| {
                state.set_selected_value(&current, window, cx);
            });
        }
    }
}

fn missing_font(catalog: &FontCatalog, value: &Typeface) -> Option<Typeface> {
    value.unavailable(catalog).then(|| value.clone())
}

fn font_items(language: Language, catalog: &FontCatalog, missing: Option<&Typeface>) -> FontList {
    let installed = catalog.choices().map(|value| {
        let label = match &value {
            Typeface::System => language.translate("System").into(),
            _ => value.family(),
        };
        FontItem {
            value,
            label,
            unavailable: false,
        }
    });
    let missing = missing.map(|font| FontItem {
        value: font.clone(),
        label: language
            .translate("Missing font: {} (using System)")
            .replacen("{}", font.family().as_str(), 1)
            .into(),
        unavailable: true,
    });
    SearchableVec::new(installed.chain(missing).collect::<Vec<_>>())
}

fn scheme_items(language: Language) -> SchemeList {
    [
        (Preference::System, "System"),
        (Preference::Light, "Light"),
        (Preference::Dark, "Dark"),
    ]
    .map(|(value, label)| PickerItem {
        value,
        label: language.translate(label),
    })
    .to_vec()
}

fn theme_items<T: Copy + PartialEq>(
    default: T,
    variants: &[ThemeVariant<T>],
    language: Language,
) -> AppearanceList<T> {
    let default = PickerItem {
        value: default,
        label: language.translate("Default"),
    };
    let items = std::iter::once(default)
        .chain(variants.iter().map(|variant| PickerItem {
            value: variant.id,
            label: variant.name,
        }))
        .collect::<Vec<_>>();
    SearchableVec::new(items)
}

fn appearance_items<T: Copy + PartialEq>(
    options: &[(T, &'static str)],
    language: Language,
) -> AppearanceList<T> {
    SearchableVec::new(
        options
            .iter()
            .map(|&(value, label)| PickerItem {
                value,
                label: language.translate(label),
            })
            .collect::<Vec<_>>(),
    )
}

fn window_size_items(language: Language) -> AppearanceList<WindowSizePreset> {
    appearance_items(
        &WindowSizePreset::ALL.map(|preset| (preset, preset.label())),
        language,
    )
}

fn new_appearance_picker<T: Copy + PartialEq + 'static>(
    items: AppearanceList<T>,
    selected: T,
    field: fn(&mut Style) -> &mut T,
    window: &mut Window,
    cx: &mut Context<'_, SettingsPane>,
    subscriptions: &mut Vec<Subscription>,
) -> Entity<SelectState<AppearanceList<T>>> {
    let picker = cx.new(|cx| {
        let mut state = SelectState::new(items, None, window, cx).searchable(true);
        state.set_selected_value(&selected, window, cx);
        state
    });
    subscriptions.push(cx.subscribe(
        &picker,
        move |pane, _, event: &SelectEvent<AppearanceList<T>>, cx| {
            if let SelectEvent::Confirm(Some(next)) = event {
                let mut style = Style::current(cx);
                let selected = field(&mut style);
                if *selected != *next {
                    *selected = *next;
                    pane.preview(style, cx);
                }
            }
        },
    ));
    picker
}

fn sync_appearance_picker<T: Copy + PartialEq + 'static>(
    picker: &Entity<SelectState<AppearanceList<T>>>,
    value: T,
    translated: Option<AppearanceList<T>>,
    window: &mut Window,
    cx: &mut Context<'_, SettingsPane>,
) {
    if translated.is_some() || picker.read(cx).selected_value() != Some(&value) {
        picker.update(cx, |state, cx| {
            if let Some(items) = translated {
                state.set_items(items, window, cx);
            }
            if state.selected_value() != Some(&value) {
                state.set_selected_value(&value, window, cx);
            }
        });
    }
}

impl AppearancePickers {
    pub(super) fn new(
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
        subscriptions: &mut Vec<Subscription>,
    ) -> Self {
        let style = Style::current(cx);
        let language = style.language.resolved();
        let scheme = cx.new(|cx| {
            let mut state = SelectState::new(scheme_items(language), None, window, cx);
            state.set_selected_value(&style.color_scheme, window, cx);
            state
        });
        let light_theme = new_appearance_picker(
            theme_items(LightTheme::Default, LightTheme::VARIANTS, language),
            style.light_theme,
            |style| &mut style.light_theme,
            window,
            cx,
            subscriptions,
        );
        let dark_theme = new_appearance_picker(
            theme_items(DarkTheme::Default, DarkTheme::VARIANTS, language),
            style.dark_theme,
            |style| &mut style.dark_theme,
            window,
            cx,
            subscriptions,
        );
        let interface_language = new_appearance_picker(
            appearance_items(Language::CHOICES, language),
            style.language,
            |style| &mut style.language,
            window,
            cx,
            subscriptions,
        );
        let text_size = new_appearance_picker(
            appearance_items(&TEXT_SIZES, language),
            style.size,
            |style| &mut style.size,
            window,
            cx,
            subscriptions,
        );
        let window_size = new_appearance_picker(
            window_size_items(language),
            style.window_size,
            |style| &mut style.window_size,
            window,
            cx,
            subscriptions,
        );
        let font = FontPicker::new(&style, window, cx);
        subscriptions.push(cx.subscribe(
            &scheme,
            |pane, _, event: &SelectEvent<SchemeList>, cx| {
                if let SelectEvent::Confirm(Some(next)) = event {
                    let mut style = Style::current(cx);
                    if style.color_scheme != *next {
                        style.color_scheme = *next;
                        pane.preview(style, cx);
                    }
                }
            },
        ));
        subscriptions.push(cx.subscribe(
            &font.state,
            |pane, _, event: &SelectEvent<FontList>, cx| {
                if let SelectEvent::Confirm(Some(next)) = event {
                    let mut style = Style::current(cx);
                    if style.font != *next {
                        style.font = next.clone();
                        pane.preview(style, cx);
                    }
                }
            },
        ));
        Self {
            light_theme,
            dark_theme,
            scheme,
            interface_language,
            text_size,
            window_size,
            font,
            language,
        }
    }

    pub(super) fn sync(
        &mut self,
        style: &Style,
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
    ) {
        let language = style.language.resolved();
        let language_changed = self.language != language;
        if language_changed {
            self.language = language;
            self.scheme.update(cx, |state, cx| {
                state.set_items(scheme_items(language), window, cx);
            });
        }
        // set_selected_value clears a Kit search. Do not call it on passive renders.
        if self.scheme.read(cx).selected_value() != Some(&style.color_scheme) {
            self.scheme.update(cx, |state, cx| {
                state.set_selected_value(&style.color_scheme, window, cx);
            });
        }
        sync_appearance_picker(
            &self.light_theme,
            style.light_theme,
            language_changed
                .then(|| theme_items(LightTheme::Default, LightTheme::VARIANTS, language)),
            window,
            cx,
        );
        sync_appearance_picker(
            &self.dark_theme,
            style.dark_theme,
            language_changed
                .then(|| theme_items(DarkTheme::Default, DarkTheme::VARIANTS, language)),
            window,
            cx,
        );
        sync_appearance_picker(
            &self.interface_language,
            style.language,
            language_changed.then(|| appearance_items(Language::CHOICES, language)),
            window,
            cx,
        );
        sync_appearance_picker(
            &self.text_size,
            style.size,
            language_changed.then(|| appearance_items(&TEXT_SIZES, language)),
            window,
            cx,
        );
        sync_appearance_picker(
            &self.window_size,
            style.window_size,
            language_changed.then(|| window_size_items(language)),
            window,
            cx,
        );
        self.font.sync(style, language_changed, window, cx);
    }
}

impl SettingsPane {
    pub(super) fn clock_selects(
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        subscriptions: &mut Vec<Subscription>,
    ) -> [Entity<SelectState<Vec<ScheduleClock>>>; 2] {
        std::array::from_fn(|index| {
            let state = cx.new(|cx| {
                SelectState::new(
                    vec![ScheduleClock::Daily, ScheduleClock::Interval],
                    None,
                    window,
                    cx,
                )
            });
            subscriptions.push(cx.subscribe_in(
                &state,
                window,
                move |pane, _, event: &SelectEvent<Vec<ScheduleClock>>, window, cx| {
                    if let SelectEvent::Confirm(Some(clock)) = event {
                        let (times, hours) = if index == 0 {
                            (TimerField::SyncTimes, TimerField::SyncHours)
                        } else {
                            (TimerField::CleanupTimes, TimerField::CleanupHours)
                        };
                        pane.choose_clock(
                            index,
                            times,
                            hours,
                            *clock == ScheduleClock::Interval,
                            window,
                            cx,
                        );
                    }
                },
            ));
            state
        })
    }

    pub(super) fn new_cleanup_mode_picker(
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        subscriptions: &mut Vec<Subscription>,
    ) -> (Entity<SelectState<CleanupModeList>>, Language) {
        let cleanup_mode_language = Style::current(cx).language.resolved();
        let cleanup_mode_choice = ScheduledCleanup::default();
        let cleanup_mode_select = cx.new(|cx| {
            let mut state =
                SelectState::new(cleanup_mode_items(cleanup_mode_language), None, window, cx);
            state.set_selected_value(&cleanup_mode_choice, window, cx);
            state
        });
        subscriptions.push(cx.subscribe(
            &cleanup_mode_select,
            |pane, _, event: &SelectEvent<CleanupModeList>, cx| {
                if let SelectEvent::Confirm(Some(next)) = event {
                    if pane.schedule_flags_editable() {
                        let confirm_archive = *next == pane.cleanup_saved.mode.mode
                            && next.includes_archive()
                            && !pane.cleanup_saved.mode.archive_allowed;
                        if pane.cleanup_mode_choice != *next
                            || pane.confirm_archive_mode != confirm_archive
                        {
                            pane.cleanup_mode_choice = *next;
                            pane.confirm_archive_mode = confirm_archive;
                            pane.refresh_dirty(cx);
                            pane.schedule_error = None;
                            clear_notice(NoticeSource::Schedule, cx);
                            cx.notify();
                        }
                    } else {
                        // Snap the Select widget back to the accepted draft mode on the next render.
                        cx.notify();
                    }
                }
            },
        ));
        (cleanup_mode_select, cleanup_mode_language)
    }

    pub(super) fn sync_cleanup_mode_picker(
        &mut self,
        style: &Style,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let language = style.language.resolved();
        if self.cleanup_mode_language != language {
            self.cleanup_mode_language = language;
            self.cleanup_mode_select.update(cx, |state, cx| {
                state.set_items(cleanup_mode_items(language), window, cx);
            });
        }
        if self.cleanup_mode_select.read(cx).selected_value() != Some(&self.cleanup_mode_choice) {
            let selected = self.cleanup_mode_choice;
            self.cleanup_mode_select.update(cx, |state, cx| {
                state.set_selected_value(&selected, window, cx);
            });
        }
    }
}
