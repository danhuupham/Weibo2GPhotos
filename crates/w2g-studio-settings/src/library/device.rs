//! Retain discovery independently of the draft: rescanning must never change what will be saved.
use super::Draft;
#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
use crate::Section;
use crate::SettingsPane;
use crate::view::{button, note, title, warning};
use gpui::{Context, Div, prelude::*};
use gpui_component::{h_flex, v_flex};
use w2g_core::config_profiles::InferenceDevice;
use w2g_desktop::config_service::ConfigGroup;
use w2g_studio_core::locale::{message, tr};

#[cfg(all(test, feature = "gpui-ui-test", debug_assertions))]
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
    pub(super) fn adapters(&self) -> &[(String, String)] {
        if let Self::Ready(list) = self {
            list
        } else {
            &[]
        }
    }

    pub(super) fn selectable(&self, choice: &InferenceDevice) -> bool {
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
        let demo = self.runtime.is_demo();
        let missing = !self.devices.selectable(selected);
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
        let caution = !demo
            && (matches!(self.devices, Devices::Failed)
                || (missing && matches!(self.devices, Devices::Ready(_))));
        let refresh = button(
            "inference-refresh",
            tr("Refresh GPU list"),
            !disabled && !matches!(self.devices, Devices::Checking),
            cx.listener(|pane, _, window, cx| {
                if pane.library_control_active(ConfigGroup::Performance, window, cx)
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
            .child(title(tr("Face screening device")))
            .child(note(gpui::text!(tr(
                "Automatic prefers a compatible GPU. Screening tries CPU if the GPU cannot be used."
            )), cx))
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(self.library_pickers.device(disabled))
                    .when(!demo, |row| row.child(refresh)),
            )
            .when(!demo, |panel| {
                let status = self.runtime.cached_inference_device().map_or_else(
                    || tr("Detector session: not reported").to_owned(),
                    |device| message("Detector session: {}", &[&device]),
                );
                panel.child(
                    note(gpui::text!(id = "inference-session-text", status), cx)
                        .id("inference-session-status")
                        .role(gpui::Role::Status),
                )
            })
            .when_some(info, |panel, text| {
                let text = gpui::text!(id = "inference-device-feedback", text);
                let status = if caution { warning(text, cx) } else { note(text, cx) };
                panel.child(status.id("inference-device-status").role(gpui::Role::Status))
            })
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
    fn faces_only_picker_preserves_the_legacy_mode_and_localizes_both_choices(
        cx: &mut gpui::TestAppContext,
    ) {
        let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        let original = "[screening]\nmode = 'portrait'\nsolo_only = false\n";
        std::fs::write(&path, original).unwrap();
        let runtime = DesktopRuntime::with_credential_store(
            tmp.path().into(),
            path.clone(),
            tmp.path().join("fixture.sqlite3"),
            Arc::new(MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        cx.update(w2g_studio_core::theme::init_kit);
        let (pane, cx) = cx.add_window_view(|window, cx| SettingsPane::new(runtime, window, cx));
        cx.simulate_resize(size(px(1160.), px(1600.)));
        cx.simulate_accessibility_activation();
        pane.update_in(cx, |pane, window, cx| {
            pane.open_section(Section::Library(ConfigGroup::Photos), window, cx);
        });
        draw(cx);
        for (language, faces, all) in [
            (Language::En, "Faces only", "All photos"),
            (
                Language::Vi,
                "Có khuôn mặt",
                Language::Vi.translate("All photos"),
            ),
        ] {
            cx.update(|window, app| {
                let mut style = Style::current(app);
                style.language = language;
                style.reduce_motion = true;
                w2g_studio_core::theme::update(app, style, window.appearance());
            });
            draw(cx);
            let tree = cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
            assert!(
                tree.contains(faces),
                "{language:?}: missing selected Faces only"
            );
            click("screening-mode", cx);
            let tree = cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
            assert!(tree.contains(faces) && tree.contains(all), "{language:?}");
            assert!(!tree.contains("Portraits") && !tree.contains("Ảnh chân dung"));
            cx.simulate_keystrokes("escape");
            draw(cx);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        }

        // Change modes through the actual translated picker. Unsaved choices do
        // not change disk; saving the Faces choice retains the established wire value.
        click("screening-mode", cx);
        click("library-option-Tất cả ảnh", cx);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        pane.update_in(cx, |pane, window, cx| pane.save(window, cx));
        draw(cx);
        assert!(
            !load_config_doc(&path)
                .unwrap()
                .screening
                .uses_face_screening()
        );
        click("screening-mode", cx);
        click("library-option-Có khuôn mặt", cx);
        pane.update_in(cx, |pane, window, cx| pane.save(window, cx));
        draw(cx);
        let saved = load_config_doc(&path).unwrap();
        assert!(saved.screening.uses_face_screening());
        assert!(!saved.screening.solo_only);
        assert_eq!(
            serde_json::to_value(&saved.screening).unwrap()["mode"],
            "portrait"
        );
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
                "Face screening device",
                "Saved GPU",
                "The saved GPU cannot be identified. Your choice is kept; screening will try CPU.",
            ] {
                assert!(
                    tree.contains(language.translate(label)),
                    "{language:?}: {label}"
                );
            }
            let status = language.translate("Detector session: not reported");
            let parsed: serde_json::Value = serde_json::from_str(&tree).unwrap();
            assert!(
                parsed["nodes"]
                    .as_object()
                    .unwrap()
                    .values()
                    .any(|node| ["label", "value"]
                        .iter()
                        .any(|key| node["aria"][*key].as_str() == Some(status))),
                "missing accessible session status in {language:?}"
            );
            click("inference-device", cx);
            let tree = cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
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
            cx.simulate_keystrokes("escape");
            draw(cx);
        }
        click("inference-device", cx);
        click("library-option-GPU đã lưu", cx);
        if cx.debug_bounds("library-option-CPU").is_some() {
            cx.simulate_keystrokes("escape");
            draw(cx);
        }
        pane.update(cx, |pane, _| assert!(!pane.is_dirty()));
        click("inference-device", cx);
        click("library-option-CPU", cx);
        click("library-revert", cx);
        pane.update(cx, |pane, _| assert!(!pane.is_dirty()));
        assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
        click("inference-device", cx);
        click("library-option-Fixture GPU [a102be4f]", cx);
        click("library-save", cx);
        let saved = load_config_doc(&config).unwrap().runtime;
        assert_eq!(
            saved.inference_device,
            InferenceDevice::Gpu("fixture-42".into())
        );
        assert_eq!(saved.cpu_threads, 3);
        click("inference-device", cx);
        click("library-option-CPU", cx);
        click("library-save", cx);
        assert_eq!(
            load_config_doc(&config).unwrap().runtime.inference_device,
            InferenceDevice::Cpu
        );
        click("inference-device", cx);
        click("library-option-Tự động", cx);
        click("library-save", cx);
        assert_eq!(
            load_config_doc(&config).unwrap().runtime.inference_device,
            InferenceDevice::Auto
        );
    }
}
