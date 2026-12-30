//! Retain discovery independently of the draft: rescanning must never change what will be saved.
use super::Draft;
use crate::search::SectionExt as _;
use crate::view::{button, note, title, warning};
use crate::{Section, SettingsPane};
use gpui::{Context, Div, SharedString, prelude::*};
use gpui_component::radio::{Radio, RadioGroup};
use gpui_component::{h_flex, v_flex};
use w2g_core::config_profiles::InferenceDevice;
use w2g_desktop::config_service::ConfigGroup;
use w2g_studio_core::input::modal_open;
use w2g_studio_core::locale::tr;

const PAGE: Section = Section::Library(ConfigGroup::Performance);

#[derive(Default)]
pub(crate) enum Devices {
    #[default]
    Unknown,
    Checking,
    Ready(Vec<(String, String)>),
    Failed,
}

impl Devices {
    fn adapters(&self) -> &[(String, String)] {
        if let Self::Ready(list) = self {
            list
        } else {
            &[]
        }
    }

    fn selectable(&self, choice: &InferenceDevice) -> bool {
        match choice {
            InferenceDevice::Auto | InferenceDevice::Cpu => true,
            InferenceDevice::Gpu(key) => self.adapters().iter().any(|(id, _)| id == key),
        }
    }
}

impl SettingsPane {
    pub(crate) fn discover_inference_devices(
        &mut self,
        refresh_detector: bool,
        cx: &mut Context<'_, Self>,
    ) {
        if self.runtime.is_demo() || !matches!(self.devices, Devices::Unknown) {
            return;
        }
        self.devices = Devices::Checking;
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move { runtime.inference_adapters(refresh_detector) });
        cx.spawn(async move |view, cx| {
            let devices = match task.await {
                Ok(list) => Devices::Ready(list),
                Err(_) => Devices::Failed,
            };
            let _ = view.update(cx, |pane, cx| {
                pane.devices = devices;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn inference_settings(
        &self,
        draft: &Draft,
        disabled: bool,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let selected = &draft.values.runtime.inference_device;
        let mut choices = vec![InferenceDevice::Auto, InferenceDevice::Cpu];
        let mut group = RadioGroup::vertical("inference-device")
            .child(
                Radio::new("inference-auto")
                    .label(tr("Automatic"))
                    .debug_selector(|| "inference-auto".into()),
            )
            .child(
                Radio::new("inference-cpu")
                    .label("CPU")
                    .debug_selector(|| "inference-cpu".into()),
            );
        for (key, name) in self.devices.adapters() {
            choices.push(InferenceDevice::Gpu(key.clone()));
            let selector = format!("inference-{key}");
            group = group.child(
                Radio::new(SharedString::from(format!("inference-gpu-{key}")))
                    .label(SharedString::from(name.clone()))
                    .debug_selector(move || selector.clone()),
            );
        }
        let demo = self.runtime.is_demo();
        let missing = !self.devices.selectable(selected);
        if missing {
            choices.push(selected.clone());
            group = group.child(
                Radio::new("inference-saved-gpu")
                    .label(tr("Saved GPU"))
                    .debug_selector(|| "inference-saved-gpu".into())
                    .disabled(true),
            );
        }
        let choice_index = choices.iter().position(|choice| choice == selected);
        let info = match &self.devices {
            _ if demo => Some(tr(
                "The offline demo does not check this computer for GPUs.",
            )),
            Devices::Unknown | Devices::Checking => Some(tr("Checking for compatible GPUs…")),
            Devices::Failed => Some(tr(
                "Could not list compatible GPUs. Check the runtime and drivers, then refresh.",
            )),
            Devices::Ready(_) if missing => Some(tr(
                "The saved GPU cannot be identified. Your choice is kept; screening will try CPU.",
            )),
            Devices::Ready(list) if list.is_empty() => Some(tr(
                "No GPU can be selected individually. Automatic and CPU are still available.",
            )),
            Devices::Ready(_) => None,
        };
        let picker = group
            .selected_index(choice_index)
            .disabled(disabled)
            .on_change(cx.listener(move |pane, index, window, cx| {
                if pane.inference_controls_active(window, cx)
                    && let Some(choice) = choices.get(*index)
                    && pane.devices.selectable(choice)
                {
                    pane.edit_library(
                        ConfigGroup::Performance,
                        |draft| draft.values.runtime.inference_device = choice.clone(),
                        cx,
                    );
                }
            }));
        let caution = !demo
            && (matches!(self.devices, Devices::Failed)
                || (missing && matches!(self.devices, Devices::Ready(_))));
        let refresh = button(
            "inference-refresh",
            tr("Refresh GPU list"),
            !disabled && !matches!(self.devices, Devices::Checking),
            cx.listener(|pane, _, window, cx| {
                if pane.inference_controls_active(window, cx)
                    && !matches!(pane.devices, Devices::Checking)
                {
                    pane.devices = Devices::Unknown;
                    pane.discover_inference_devices(true, cx);
                }
            }),
        );
        v_flex()
            .gap_2()
            .w_full()
            .child(title(tr("Portrait screening device")))
            .child(note(gpui::text!(tr(
                "Automatic prefers a compatible GPU. Screening tries CPU if the GPU cannot be used."
            )), cx))
            .child(picker)
            .child(note(gpui::text!(tr(
                "A saved GPU identifies a model at its system-reported location, not a physical serial number. A same-model replacement there may be recognized as the same GPU. Compatible GPUs without a stable location can only be used in Automatic mode."
            )), cx))
            .when_some(info, |panel, text| {
                let text = gpui::text!(id = "inference-device-feedback", text);
                let status = if caution { warning(text, cx) } else { note(text, cx) };
                panel.child(status.id("inference-device-status").role(gpui::Role::Status))
            })
            .when(!demo, |panel| panel.child(h_flex().child(refresh)))
    }

    fn inference_controls_active(
        &self,
        window: &mut gpui::Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        !modal_open(window, cx)
            && self.visible_page.get() == Some(PAGE)
            && self.settings.read(cx).selected_index().page_ix == PAGE.index().page_ix
            && self.library_editable(ConfigGroup::Performance)
    }
}

#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
mod tests {
    use super::*;
    use gpui::{Modifiers, VisualTestContext, px, size};
    use std::sync::Arc;
    use w2g_core::{config::load_config_doc, credentials::MemoryCredentialStore};
    use w2g_desktop::runtime::DesktopRuntime;
    use w2g_studio_core::preferences::{Language, Style};

    fn draw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }

    fn click(id: &'static str, cx: &mut VisualTestContext) {
        let bounds = cx
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("missing {id}"));
        cx.simulate_click(bounds.center(), Modifiers::none());
        draw(cx);
    }

    #[gpui::test]
    fn missing_gpu_is_retained_until_another_choice_is_saved(cx: &mut gpui::TestAppContext) {
        let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config.toml");
        let original = "[runtime]\ninference_device = 'gpu:unplugged'\ncpu_threads = 3\n";
        std::fs::write(&config, original).unwrap();
        let runtime = DesktopRuntime::with_credential_store(
            home.path().to_owned(),
            config.clone(),
            home.path().join("state.sqlite3"),
            Arc::new(MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        cx.update(gpui_component::init);
        let (pane, cx) = cx.add_window_view(|window, cx| {
            let mut style = Style::current(cx);
            style.language = Language::Vi;
            style.reduce_motion = true;
            w2g_studio_core::theme::update(cx, style, window.appearance());
            SettingsPane::new(runtime, window, cx)
        });
        cx.simulate_resize(size(px(1200.), px(1400.)));
        cx.simulate_accessibility_activation();
        draw(cx);
        pane.update_in(cx, |pane, window, cx| {
            // Deliberately inject an inventory, not an OS probe or a real GPU.
            pane.devices = Devices::Ready(vec![
                ("fixture-42".into(), "Fixture GPU [a102be4f]".into()),
                ("fixture-99".into(), "Fixture GPU [e9123bd0]".into()),
            ]);
            pane.open_section(PAGE, window, cx);
        });
        draw(cx);
        assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
        for language in [Language::En, Language::Vi] {
            cx.update(|window, cx| {
                let mut style = Style::current(cx);
                style.language = language;
                w2g_studio_core::theme::update(cx, style, window.appearance());
            });
            draw(cx);
            let tree = cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
            for label in [
                "Portrait screening device",
                "Saved GPU",
                "A saved GPU identifies a model at its system-reported location, not a physical serial number. A same-model replacement there may be recognized as the same GPU. Compatible GPUs without a stable location can only be used in Automatic mode.",
                "The saved GPU cannot be identified. Your choice is kept; screening will try CPU.",
            ] {
                assert!(
                    tree.contains(language.translate(label)),
                    "{language:?}: {label}"
                );
            }
            // Debug tree IDs identify the controls, but only aria labels/values
            // can be presented by assistive technology.
            let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
            let nodes = tree["nodes"].as_object().unwrap();
            let labels: Vec<_> = nodes
                .values()
                .filter_map(|node| node["aria"]["label"].as_str())
                .collect();
            assert!(labels.contains(&"Fixture GPU [a102be4f]"));
            assert!(labels.contains(&"Fixture GPU [e9123bd0]"));
            for node in nodes.values() {
                for text in ["label", "description", "value"]
                    .into_iter()
                    .filter_map(|field| node["aria"][field].as_str())
                {
                    assert!(!text.contains("fixture-42"));
                    assert!(!text.contains("fixture-99"));
                }
            }
        }
        click("inference-saved-gpu", cx);
        pane.update(cx, |pane, _| assert!(!pane.is_dirty()));
        click("inference-cpu", cx);
        click("library-revert", cx);
        pane.update(cx, |pane, _| assert!(!pane.is_dirty()));
        assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
        click("inference-fixture-42", cx);
        click("library-save", cx);
        let saved = load_config_doc(&config).unwrap().runtime;
        assert_eq!(
            saved.inference_device,
            InferenceDevice::Gpu("fixture-42".into())
        );
        assert_eq!(saved.cpu_threads, 3);
        click("inference-cpu", cx);
        click("library-save", cx);
        assert_eq!(
            load_config_doc(&config).unwrap().runtime.inference_device,
            InferenceDevice::Cpu
        );
        click("inference-auto", cx);
        click("library-save", cx);
        assert_eq!(
            load_config_doc(&config).unwrap().runtime.inference_device,
            InferenceDevice::Auto
        );
    }
}
