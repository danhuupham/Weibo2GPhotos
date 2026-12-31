//! Retained single-choice controls; the library draft, not a row index, owns each preference.
use super::{Draft, device::Devices};
use crate::search::SectionExt as _;
use crate::{Section, SettingsPane};
use gpui::{App, Context, Div, Entity, SharedString, Subscription, Window, div, prelude::*};
use gpui_component::select::{Select, SelectEvent, SelectItem, SelectState};
use w2g_core::config_profiles::{InferenceDevice, MetadataMode, ScreeningMode};
use w2g_desktop::config_service::ConfigGroup;
use w2g_studio_core::input::modal_open;
use w2g_studio_core::locale::tr;
use w2g_studio_core::preferences::Language;

#[derive(Clone)]
struct Choice<T> {
    value: T,
    label: SharedString,
    disabled: bool,
}

impl<T: Clone + PartialEq> SelectItem for Choice<T> {
    type Value = T;
    fn value(&self) -> &T {
        &self.value
    }
    fn title(&self) -> SharedString {
        self.label.clone()
    }
    fn disabled(&self) -> bool {
        self.disabled
    }
    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let label = self.label.clone();
        div()
            .debug_selector(move || format!("library-option-{label}"))
            .child(self.label.clone())
    }
}

struct Picker<T: Clone + PartialEq + 'static>(Entity<SelectState<Vec<Choice<T>>>>);

impl<T: Clone + PartialEq + 'static> Picker<T> {
    fn new(
        group: ConfigGroup,
        apply: fn(&mut SettingsPane, &T, &mut Context<'_, SettingsPane>),
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
        subscriptions: &mut Vec<Subscription>,
    ) -> Self {
        let state = cx.new(|cx| SelectState::new(Vec::new(), None, window, cx));
        subscriptions.push(cx.subscribe_in(
            &state,
            window,
            move |pane, _, event: &SelectEvent<Vec<Choice<T>>>, window, cx| {
                if let SelectEvent::Confirm(Some(next)) = event {
                    if pane.library_control_active(group, window, cx) {
                        apply(pane, next, cx);
                    }
                    cx.notify();
                }
            },
        ));
        Self(state)
    }
    fn sync(
        &self,
        items: Option<Vec<Choice<T>>>,
        current: &T,
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
    ) {
        if items.is_some() || self.0.read(cx).selected_value() != Some(current) {
            self.0.update(cx, |state, cx| {
                if let Some(items) = items {
                    state.set_items(items, window, cx);
                }
                state.set_selected_value(current, window, cx);
            });
        }
    }
    fn render(&self, id: &'static str, label: &'static str, disabled: bool) -> Div {
        div()
            .w_80()
            .max_w_full()
            .min_w_0()
            .debug_selector(move || id.into())
            .child(
                Select::new(&self.0)
                    .id(id)
                    .w_full()
                    .disabled(disabled)
                    .accessibility_label(tr(label)),
            )
    }
}

pub(crate) struct LibraryPickers {
    screening: Picker<ScreeningMode>,
    metadata: Picker<MetadataMode>,
    device: Picker<InferenceDevice>,
    photo_language: Option<Language>,
    device_language: Option<Language>,
    adapters: Vec<(String, String)>,
    missing: Option<InferenceDevice>,
}

fn choices<T, const N: usize>(pairs: [(T, &'static str); N], language: Language) -> Vec<Choice<T>> {
    pairs
        .into_iter()
        .map(|(value, label)| Choice {
            value,
            label: language.translate(label).into(),
            disabled: false,
        })
        .collect()
}

impl LibraryPickers {
    pub(crate) fn new(
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
        subscriptions: &mut Vec<Subscription>,
    ) -> Self {
        use ConfigGroup::{Performance, Photos};
        Self {
            screening: Picker::new(
                Photos,
                |pane, next, cx| pane.edit_library(Photos, |d| d.values.screening.mode = *next, cx),
                window,
                cx,
                subscriptions,
            ),
            metadata: Picker::new(
                Photos,
                |pane, next, cx| pane.edit_library(Photos, |d| d.values.metadata.mode = *next, cx),
                window,
                cx,
                subscriptions,
            ),
            device: Picker::new(
                Performance,
                |pane, next, cx| {
                    if pane.devices.selectable(next) {
                        pane.edit_library(
                            Performance,
                            |d| d.values.runtime.inference_device.clone_from(next),
                            cx,
                        );
                    }
                },
                window,
                cx,
                subscriptions,
            ),
            photo_language: None,
            device_language: None,
            adapters: Vec::new(),
            missing: None,
        }
    }
    pub(crate) fn sync(
        &mut self,
        drafts: &[Draft],
        devices: &Devices,
        language: Language,
        window: &mut Window,
        cx: &mut Context<'_, SettingsPane>,
    ) {
        if let Some(d) = drafts.iter().find(|d| d.group == ConfigGroup::Photos) {
            let localize = self.photo_language.replace(language) != Some(language);
            self.screening.sync(
                localize.then(|| {
                    choices(
                        [
                            (ScreeningMode::AllPhotos, "All photos"),
                            (ScreeningMode::Portrait, "Portraits"),
                        ],
                        language,
                    )
                }),
                &d.values.screening.mode,
                window,
                cx,
            );
            self.metadata.sync(
                localize.then(|| {
                    choices(
                        [
                            (MetadataMode::Original, "Original metadata"),
                            (MetadataMode::Weibo, "Weibo metadata"),
                        ],
                        language,
                    )
                }),
                &d.values.metadata.mode,
                window,
                cx,
            );
        }
        if let Some(d) = drafts.iter().find(|d| d.group == ConfigGroup::Performance) {
            let selected = &d.values.runtime.inference_device;
            let missing = (!devices.selectable(selected)).then_some(selected);
            let rebuild = self.device_language.replace(language) != Some(language)
                || self.missing.as_ref() != missing
                || self.adapters != devices.adapters();
            let items = rebuild.then(|| {
                self.adapters = devices.adapters().to_vec();
                self.missing = missing.cloned();
                let mut items = choices([(InferenceDevice::Auto, "Automatic")], language);
                items.push(Choice {
                    value: InferenceDevice::Cpu,
                    label: "CPU".into(),
                    disabled: false,
                });
                items.extend(self.adapters.iter().map(|(key, name)| Choice {
                    value: InferenceDevice::Gpu(key.clone()),
                    label: name.clone().into(),
                    disabled: false,
                }));
                if let Some(value) = missing {
                    items.push(Choice {
                        value: value.clone(),
                        label: language.translate("Saved GPU").into(),
                        disabled: true,
                    });
                }
                items
            });
            self.device.sync(items, selected, window, cx);
        }
    }
    pub(super) fn device(&self, disabled: bool) -> Div {
        self.device
            .render("inference-device", "Portrait screening device", disabled)
    }
    pub(super) fn screening(&self, disabled: bool) -> Div {
        self.screening
            .render("screening-mode", "Screening", disabled)
    }
    pub(super) fn metadata(&self, disabled: bool) -> Div {
        self.metadata.render("metadata-mode", "Metadata", disabled)
    }
}

impl SettingsPane {
    pub(super) fn library_control_active(
        &self,
        group: ConfigGroup,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let page = Section::Library(group);
        !modal_open(window, cx)
            && self.visible_page.get() == Some(page)
            && self.settings.read(cx).selected_index().page_ix == page.index().page_ix
            && self.library_editable(group)
    }
}
