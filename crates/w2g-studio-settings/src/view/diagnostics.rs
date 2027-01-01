use crate::view::{feedback, note, pending_line, title};
use crate::{Section, SettingsPane, show_notice};
use gpui::prelude::*;
use gpui::{Context, Div, Window};
use gpui_component::button::Button;
use gpui_component::{Disableable, h_flex, v_flex};
use w2g_studio_core::diagnostics::{
    DIAGNOSTICS_DISCLOSURE, copy_diagnostics_button, diagnostics_clipboard,
};
use w2g_studio_core::icons;
use w2g_studio_core::input::modal_open;
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::motion::HoverIconExt as _;
use w2g_studio_core::notices::NoticeSource;

impl SettingsPane {
    pub(crate) fn storage_diagnostics(
        &self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let inert = modal_open(window, cx);
        v_flex()
            .gap_6()
            .debug_selector(|| "settings-storage-content".to_owned())
            .child(local_path(
                tr("Library database"),
                "settings-db-path-pending",
                self.app.as_ref().map(|app| app.db_path.as_str()),
                inert,
                cx,
            ))
            .child(
                v_flex()
                    .gap_1()
                    .child(local_path(
                        tr("Configuration file"),
                        "settings-config-path-pending",
                        self.app.as_ref().map(|app| app.config_path.as_str()),
                        inert,
                        cx,
                    ))
                    .child(note(
                        gpui::text!(
                            id = "settings-config-note",
                            tr("Quit Studio before editing it.")
                        ),
                        cx,
                    )),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(title(tr("Diagnostics")))
                    .children(feedback(
                        "settings-diagnostics-note",
                        Some(note(
                            gpui::text!(
                                id = "settings-diagnostics-disclosure",
                                tr(DIAGNOSTICS_DISCLOSURE)
                            ),
                            cx,
                        )),
                        window,
                        cx,
                    ))
                    .child(
                        h_flex().gap_2().child(
                            copy_diagnostics_button("settings-copy-diagnostics")
                                .disabled(inert || self.app.is_none())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if this.visible_page.get() == Some(Section::Storage)
                                        && !modal_open(window, cx)
                                        && let Some(app) = &this.app
                                    {
                                        cx.write_to_clipboard(diagnostics_clipboard(app));
                                        show_notice(
                                            NoticeSource::Diagnostics,
                                            "Diagnostics copied.",
                                            cx,
                                        );
                                    }
                                }))
                                .hover_icon(icons::COPY),
                        ),
                    ),
            )
    }
}

fn local_path(
    label: &str,
    id: &'static str,
    path: Option<&str>,
    inert: bool,
    cx: &Context<'_, SettingsPane>,
) -> Div {
    let row = v_flex().gap_2().child(title(label));
    if let Some(path) = path {
        let copy_path = path.to_owned();
        row.child(
            h_flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    note(gpui::text!(id = id, path.to_owned()), cx)
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal(),
                )
                .child(
                    Button::new(gpui::SharedString::from(format!("copy-path-{id}")))
                        .label(tr("Copy"))
                        .accessibility_label(message("Copy {}", &[&label]))
                        .debug_selector(move || format!("copy-{id}"))
                        .disabled(inert)
                        .on_click(cx.listener(move |pane, _, window, cx| {
                            if pane.visible_page.get() != Some(Section::Storage)
                                || pane.app.is_none()
                                || modal_open(window, cx)
                            {
                                return;
                            }
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                copy_path.clone(),
                            ));
                            show_notice(NoticeSource::Diagnostics, "Path copied.", cx);
                        }))
                        .hover_icon(icons::COPY),
                ),
        )
    } else {
        row.child(pending_line(
            id,
            180.,
            Some(tr("Checking Studio status…")),
            cx,
        ))
    }
}
