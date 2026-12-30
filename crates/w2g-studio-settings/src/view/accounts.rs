use crate::credentials::{CredentialEdit, CredentialsForm, Service};
use crate::view::{FORM_WIDTH, button, feedback, note, pending_line, title, warning};
use crate::{READ_ONLY, SettingsPane};
use gpui::prelude::*;
use gpui::{Context, Div, Window, div};
use gpui_component::form::{Field, Form};
use gpui_component::{ActiveTheme, h_flex, v_flex};
use w2g_desktop::types::{ConnectionStatus, CredentialSource};
use w2g_studio_core::input::{inert_text_mirror, modal_open, secret_input};
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::motion;

impl SettingsPane {
    pub(crate) fn account_description(&self) -> String {
        let auth = self.app.as_ref().map(|app| &app.auth);
        let backend = auth
            .map(|a| a.keyring_backend.as_str())
            .filter(|b| !b.is_empty())
            .unwrap_or(if cfg!(windows) {
                tr("OS keyring")
            } else {
                tr("Mounted credentials")
            });
        if self.runtime.is_demo() {
            tr("Offline demo. Studio does not use credentials or contact Weibo or Google Photos.")
                .to_owned()
        } else {
            message(
                "{} · Credentials on this device; service access is not tested here",
                &[&backend],
            )
        }
    }

    pub(crate) fn connection(
        &self,
        service: Service,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let auth = self.app.as_ref().map(|app| &app.auth);
        let status = service.state(auth);
        let checking =
            status.status == ConnectionStatus::Checking && (auth.is_some() || self.refreshing);
        let mut section = v_flex()
            .gap_2()
            .when(matches!(service, Service::GooglePhotos), Styled::pt_2)
            .when(matches!(service, Service::Weibo), |section| {
                section
                    .debug_selector(|| "settings-connections-content".to_owned())
                    .when(
                        self.credentials.is_none() && !self.runtime.is_demo(),
                        |section| section.child(note(tr(READ_ONLY), cx).max_w(FORM_WIDTH)),
                    )
            })
            .child(
                h_flex()
                    .gap_2()
                    .max_w(FORM_WIDTH)
                    .flex_wrap()
                    .child(title(service.name()))
                    .when(checking, |row| {
                        row.child(motion::live_pulse_dot(
                            ("settings-auth-pulse", service.index()),
                            true,
                            cx.theme().primary,
                            cx,
                        ))
                    })
                    .when(auth.is_some(), |row| {
                        row.child(
                            note(
                                format!(
                                    "{}{}",
                                    tr(status.status.label()),
                                    if status.source == CredentialSource::Unset {
                                        String::new()
                                    } else {
                                        format!(" · {}", tr(status.source.label()))
                                    }
                                ),
                                cx,
                            )
                            .when(status.status == ConnectionStatus::Configured, |label| {
                                label.text_color(cx.theme().success)
                            }),
                        )
                    }),
            )
            .when_else(
                auth.is_some(),
                |section| {
                    section.child(
                        note(
                            gpui::text!(
                                id = ("settings-connection-detail", service.index()),
                                status.rendered_detail(tr)
                            ),
                            cx,
                        )
                        .max_w(FORM_WIDTH),
                    )
                },
                |section| {
                    let (id, announcement) = match service {
                        Service::Weibo => ("settings-weibo-pending", Some(status.detail)),
                        Service::GooglePhotos => ("settings-google-pending", None),
                    };
                    section.child(pending_line(id, 160., announcement, cx))
                },
            );
        if let Some(form) = self.credentials.as_ref() {
            let i = service.index();
            let input = if modal_open(window, cx) {
                let value = form.inputs[i].read(cx).value();
                inert_text_mirror(
                    value.as_ref(),
                    tr(service.placeholder()),
                    true,
                    form.saving,
                    gpui_component::Size::Medium,
                    None,
                    cx,
                )
            } else {
                secret_input(
                    &form.inputs[i],
                    service.name(),
                    service.placeholder(),
                    form.saving,
                    window,
                    cx,
                )
            };
            section = section.child(
                Form::new()
                    .max_w(FORM_WIDTH)
                    .child(Field::new().child(input).description(service.note()))
                    .footer(
                        self.credential_actions(service, status.has_keyring_entry, form, cx)
                            .w_full(),
                    ),
            );
            if matches!(service, Service::GooglePhotos) {
                section = section
                    .children(feedback(
                        "credentials-saving",
                        form.saving.then(|| note(tr("Saving credentials…"), cx)),
                        window,
                        cx,
                    ))
                    .children(feedback(
                        "credentials-error",
                        form.error.as_ref().map(|error| warning(error.clone(), cx)),
                        window,
                        cx,
                    ));
            }
        }
        section
    }

    fn credential_actions(
        &self,
        service: Service,
        has_keyring_entry: bool,
        form: &CredentialsForm,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let i = service.index();
        h_flex()
            .gap_2()
            .flex_wrap()
            .when(matches!(service, Service::Weibo), |row| {
                row.child(
                    button(
                        "weibo-qr-signin",
                        tr("Sign in with QR…"),
                        !form.saving && self.qr_signin.is_none() && self.google_signin.is_none(),
                        cx.listener(|this, _, window, cx| {
                            this.open_qr_signin(window, cx);
                        }),
                    )
                    .track_focus(&self.qr_trigger_focus)
                    .debug_selector(|| "weibo-qr-signin".to_owned()),
                )
            })
            .when(matches!(service, Service::GooglePhotos), |row| {
                row.child(
                    button(
                        "google-photos-signin",
                        tr("Connect Google Photos…"),
                        !form.saving && self.qr_signin.is_none() && self.google_signin.is_none(),
                        cx.listener(|this, _, window, cx| {
                            this.open_google_signin(window, cx);
                        }),
                    )
                    .track_focus(&self.google_trigger_focus)
                    .debug_selector(|| "google-photos-signin".to_owned()),
                )
            })
            .child(button(
                ("credential-save", i),
                service.save_label(),
                !form.saving && !form.inputs[i].read(cx).value().trim().is_empty(),
                cx.listener(move |this, _, window, cx| {
                    this.update_credentials(CredentialEdit::Save(service), window, cx);
                }),
            ))
            .child(div().flex_1())
            .child(
                button(
                    ("credential-clear", i),
                    match service {
                        Service::Weibo => tr("Clear Weibo cookie…"),
                        Service::GooglePhotos => tr("Clear Google Photos token…"),
                    },
                    !form.saving && has_keyring_entry,
                    cx.listener(move |this, _, window, cx| {
                        this.confirm_clear(service, window, cx);
                    }),
                )
                .debug_selector(move || format!("clear-credential-{i}"))
                .when(has_keyring_entry && !form.saving, |button| {
                    button.text_color(cx.theme().danger)
                }),
            )
    }
}
