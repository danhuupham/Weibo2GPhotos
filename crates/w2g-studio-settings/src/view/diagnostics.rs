use crate::view::{button, note, pending_line, title};
use crate::{SettingsPane, show_notice};
use gpui::prelude::*;
use gpui::{App, Context, Div};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::{ActiveTheme, IconName, Sizable, h_flex, v_flex};
use w2g_studio_core::diagnostics::{DIAGNOSTICS_DISCLOSURE, diagnostics_clipboard};
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::notices::NoticeSource;

impl SettingsPane {
    pub(crate) fn storage_diagnostics(&self, cx: &Context<'_, Self>) -> Div {
        v_flex()
            .gap_4()
            .debug_selector(|| "settings-storage-content".to_owned())
            .child(local_path(
                tr("Local database"),
                "settings-db-path-pending",
                self.app.as_ref().map(|app| app.db_path.as_str()),
                cx,
            ))
            .child(
                v_flex()
                    .gap_1()
                    .child(local_path(
                        tr("Configuration file"),
                        "settings-config-path-pending",
                        self.app.as_ref().map(|app| app.config_path.as_str()),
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
                    .child(note(
                        gpui::text!(
                            id = "settings-diagnostics-disclosure",
                            tr(DIAGNOSTICS_DISCLOSURE)
                        ),
                        cx,
                    ))
                    .child(
                        h_flex().gap_2().child(
                            button(
                                "settings-copy-diagnostics",
                                tr("Copy diagnostics"),
                                self.app.is_some(),
                                cx.listener(|this, _, _, cx| {
                                    if let Some(app) = &this.app {
                                        cx.write_to_clipboard(diagnostics_clipboard(app));
                                        show_notice(
                                            NoticeSource::Diagnostics,
                                            "Diagnostics copied.",
                                            cx,
                                        );
                                    }
                                }),
                            )
                            .debug_selector(|| "settings-copy-diagnostics".to_owned()),
                        ),
                    ),
            )
    }
}

fn local_path(label: &str, id: &'static str, path: Option<&str>, cx: &App) -> Div {
    let row = v_flex().gap_2().child(title(label));
    if let Some(path) = path {
        let copy_path = path.to_owned();
        row.child(
            h_flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .p_2p5()
                .rounded_md()
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().secondary)
                .child(
                    note(gpui::text!(id = id, path.to_owned()), cx)
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal(),
                )
                .child(
                    Button::new(gpui::SharedString::from(format!("copy-path-{id}")))
                        .small()
                        .ghost()
                        .icon(IconName::Copy)
                        .label(tr("Copy"))
                        .accessibility_label(message("Copy {}", &[&label]))
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                copy_path.clone(),
                            ));
                        }),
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
