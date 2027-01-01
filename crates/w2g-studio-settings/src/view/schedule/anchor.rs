use gpui::{Context, Div, Window, div, prelude::*};
use gpui_component::{
    Disableable,
    date_picker::DatePicker,
    form::{Field, Form},
    h_flex,
};
use w2g_studio_core::{
    input::{modal_open, studio_input},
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
        let label = if index == 0 {
            "Sync start, local YYYY-MM-DD HH:mm (24-hour)"
        } else {
            "Cleanup start, local YYYY-MM-DD HH:mm (24-hour)"
        };
        let choose = if index == 0 {
            "Pick sync start date and time"
        } else {
            "Pick cleanup start date and time"
        };
        let editable = self.schedule_flags_editable();
        let inert = modal_open(window, cx);
        let input = studio_input(
            &self.anchors[index].input,
            label,
            "YYYY-MM-DD HH:mm",
            !editable,
            window,
            cx,
        );
        div().w_80().max_w_full().child(
            Form::new().child(
                Field::new()
                    .label(tr("Local start · YYYY-MM-DD HH:mm (24-hour)"))
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .debug_selector(move || format!("{id}-start-input"))
                                    .child(input),
                            )
                            .child(
                                div()
                                    .w_10()
                                    .flex_none()
                                    .debug_selector(move || format!("{id}-start-picker"))
                                    .when(!inert, |slot| {
                                        slot.child(
                                            DatePicker::new(&self.anchors[index].picker)
                                                .placeholder("")
                                                .accessibility_label(tr(choose))
                                                .accessibility_id(format!("{id}-start-picker"))
                                                .disabled(!editable),
                                        )
                                    }),
                            ),
                    ),
            ),
        )
    }
}
