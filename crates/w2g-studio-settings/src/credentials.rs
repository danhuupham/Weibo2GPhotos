use crate::{SettingsPane, clear_notice};
use gpui::prelude::*;
use gpui::{Context, Entity, Window};
use gpui_component::input::InputState;
use w2g_desktop::types::{
    AuthStatusDto, ConnectionStatus, CredentialSource, CredentialsUpdateReq, CredentialsUpdateResp,
    JobText,
};
use w2g_studio_core::locale::{message, tr};
use w2g_studio_core::notices::{NoticeEvent, NoticeLevel, NoticeSource, NoticeText};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum Service {
    Weibo,
    GooglePhotos,
}

impl Service {
    pub const ALL: [Self; 2] = [Self::Weibo, Self::GooglePhotos];

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Weibo => "Weibo",
            Self::GooglePhotos => "Google Photos",
        }
    }

    #[must_use]
    pub fn placeholder(self) -> &'static str {
        match self {
            Self::Weibo => "Paste a Cookie header or SUB token",
            Self::GooglePhotos => "Paste GP_AUTH_DATA",
        }
    }

    pub(super) fn save_label(self) -> &'static str {
        match self {
            Self::Weibo => tr("Save Cookie"),
            Self::GooglePhotos => tr("Save Token"),
        }
    }

    pub(super) fn note(self) -> &'static str {
        match self {
            Self::Weibo => tr(
                "A personal cookie is required for Live Feed Watch and weibo-follow. Use Sign in with QR for an isolated session, or paste a Cookie header.",
            ),
            Self::GooglePhotos => tr(
                "Required for uploads and maintenance. Use Connect Google Photos to sign in with an Embedded Setup token, or paste GP_AUTH_DATA manually.",
            ),
        }
    }

    pub(super) fn index(self) -> usize {
        match self {
            Self::Weibo => 0,
            Self::GooglePhotos => 1,
        }
    }

    pub(super) fn state(self, auth: Option<&AuthStatusDto>) -> ConnectionView<'_> {
        let Some(auth) = auth else {
            return ConnectionView {
                status: ConnectionStatus::Checking,
                source: CredentialSource::Unset,
                detail: tr("Reading saved credentials…"),
                local_detail: None,
                has_keyring_entry: false,
            };
        };
        match self {
            Self::Weibo => ConnectionView {
                status: auth.weibo_status,
                source: auth.weibo_source,
                detail: &auth.weibo_detail,
                local_detail: auth.weibo_local_detail.as_ref(),
                has_keyring_entry: auth.weibo_keyring_configured,
            },
            Self::GooglePhotos => ConnectionView {
                status: auth.gp_auth_status,
                source: auth.gp_auth_source,
                detail: &auth.gp_auth_detail,
                local_detail: auth.gp_auth_local_detail.as_ref(),
                has_keyring_entry: auth.gp_auth_keyring_configured,
            },
        }
    }
}

pub(super) struct ConnectionView<'a> {
    pub(super) status: ConnectionStatus,
    pub(super) source: CredentialSource,
    pub(super) detail: &'a str,
    local_detail: Option<&'a JobText>,
    pub(super) has_keyring_entry: bool,
}

impl ConnectionView<'_> {
    pub(super) fn rendered_detail(&self, lookup: fn(&str) -> &str) -> String {
        self.local_detail.map_or_else(
            || lookup(self.detail).to_owned(),
            |text| text.render(lookup),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum CredentialEdit {
    Save(Service),
    Clear(Service),
}

pub(super) fn credential_req(
    writable: bool,
    edit: CredentialEdit,
    auth: Option<&AuthStatusDto>,
    drafts: [&str; 2],
) -> Option<CredentialsUpdateReq> {
    if !writable {
        return None;
    }
    let draft = |service: Service| {
        let text = drafts[service.index()];
        (!text.trim().is_empty()).then(|| text.to_owned())
    };
    let update = |service, value| match service {
        Service::Weibo => CredentialsUpdateReq {
            weibo_cookie: value,
            gp_auth_data: None,
        },
        Service::GooglePhotos => CredentialsUpdateReq {
            weibo_cookie: None,
            gp_auth_data: value,
        },
    };
    match edit {
        CredentialEdit::Save(service) => Some(update(service, Some(draft(service)?))),
        CredentialEdit::Clear(service) => service
            .state(auth)
            .has_keyring_entry
            .then(|| update(service, Some(String::new()))),
    }
}

#[doc(hidden)]
pub struct CredentialsForm {
    pub inputs: [Entity<InputState>; 2],
    pub dirty: bool,
    pub saving: bool,
    pub error: Option<String>,
}

impl std::fmt::Debug for CredentialsForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialsForm")
            .field("dirty", &self.dirty)
            .field("saving", &self.saving)
            .finish_non_exhaustive()
    }
}

impl SettingsPane {
    pub(super) fn reset_secret(
        form: &mut CredentialsForm,
        service: Service,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let i = service.index();
        form.inputs[i].update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.set_masked(true, window, cx);
        });
    }

    pub(super) fn update_credentials(
        &mut self,
        edit: CredentialEdit,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(form) = self.credentials.as_mut().filter(|c| !c.saving) else {
            return;
        };
        let draft_values = form.inputs.each_ref().map(|input| input.read(cx).value());
        let drafts = draft_values.each_ref().map(AsRef::as_ref);
        let Some(req) = credential_req(
            cfg!(windows),
            edit,
            self.app.as_ref().map(|a| &a.auth),
            drafts,
        ) else {
            return;
        };
        // For a destructive Clear this point is reached only after the prompt confirms.
        clear_notice(NoticeSource::Credentials, cx);
        form.saving = true;
        self.save_generation = self.save_generation.wrapping_add(1);
        form.error = None;
        for input in &form.inputs {
            input.update(cx, |input, cx| input.set_disabled(true, cx));
        }
        let runtime = self.runtime.clone();
        let task = cx.background_spawn(async move { runtime.update_credentials_sync(&req) });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.credentials_saved(edit, result, window, cx);
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn confirm_clear(
        &self,
        service: Service,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let question = message(
            "Clear the saved {} credential on this computer?",
            &[&service.name()],
        );
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            &question,
            Some(tr(
                "This removes the saved credential from this device. Reverting a draft cannot restore it.",
            )),
            &[
                gpui::PromptButton::cancel(tr("Cancel")),
                gpui::PromptButton::new(tr("Clear credential")),
            ],
            cx,
        );
        let generation = self.save_generation;
        cx.spawn_in(window, async move |this, cx| {
            if matches!(answer.await, Ok(1)) {
                let _ = this.update_in(cx, |pane, window, cx| {
                    if generation == pane.save_generation {
                        pane.update_credentials(CredentialEdit::Clear(service), window, cx);
                    }
                });
            }
        })
        .detach();
    }

    pub(super) fn credentials_saved(
        &mut self,
        edit: CredentialEdit,
        result: Result<CredentialsUpdateResp, w2g_desktop::types::BackendError>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(form) = self.credentials.as_mut() else {
            return;
        };
        form.saving = false;
        for input in &form.inputs {
            input.update(cx, |input, cx| input.set_disabled(false, cx));
        }
        match result {
            Ok(resp) => {
                if resp.updated_weibo_cookie {
                    Self::reset_secret(form, Service::Weibo, window, cx);
                }
                if resp.updated_gp_auth {
                    Self::reset_secret(form, Service::GooglePhotos, window, cx);
                }
                if let Some(app) = self.app.as_mut() {
                    app.auth = resp.auth;
                }
                if resp.updated_weibo_cookie || resp.updated_gp_auth {
                    show_credential_success(edit, cx);
                }
            }
            Err(err) => form.error = Some(err.message),
        }
        self.refresh_dirty(cx);
        self.refresh(window, cx);
        cx.notify();
    }
}

fn show_credential_success(edit: CredentialEdit, cx: &mut Context<'_, SettingsPane>) {
    // Never keep a provider's credential payload or identifying account details in a receipt.
    let receipt = match edit {
        CredentialEdit::Save(service) => NoticeText::CredentialSaved(service.name()),
        CredentialEdit::Clear(service) => NoticeText::CredentialCleared(service.name()),
    };
    cx.emit(NoticeEvent::Show(
        NoticeSource::Credentials,
        NoticeLevel::Success,
        receipt,
    ));
}
