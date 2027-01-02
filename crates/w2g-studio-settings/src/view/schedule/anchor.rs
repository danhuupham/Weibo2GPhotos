use gpui::{Context, Div, Role, Window, div, prelude::*};
use gpui_component::{
    Disableable,
    form::{Field, Form},
    time_field::TimeField,
};
use w2g_studio_core::{
    input::{SHORT_FIELD, modal_open},
    locale::tr,
};

use crate::SettingsPane;

impl SettingsPane {
    pub(super) fn anchor_editor(
        &self,
        index: usize,
        id: &'static str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let clock = &self.anchors[index].clock;
        let label = tr(if index == 0 {
            "Sync start time (HH:mm)"
        } else {
            "Cleanup start time (HH:mm)"
        });
        let input = if modal_open(window, cx) {
            div()
                .child(clock.read(cx).time().strftime("%H:%M").to_string())
                .into_any_element()
        } else {
            TimeField::new(clock)
                .disabled(!self.schedule_flags_editable())
                .into_any_element()
        };
        div().max_w_full().child(
            Form::new().w_auto().child(
                Field::new().label(tr("Start time · HH:mm")).child(
                    div()
                        .id(gpui::SharedString::from(format!("{id}-start-clock")))
                        .role(Role::Group)
                        .aria_label(label)
                        .w(SHORT_FIELD)
                        .max_w_full()
                        .debug_selector(move || format!("{id}-start-input"))
                        .child(input),
                ),
            ),
        )
    }
}
