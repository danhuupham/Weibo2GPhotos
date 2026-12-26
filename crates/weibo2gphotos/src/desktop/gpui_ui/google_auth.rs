//! Google Photos Option 1 (Embedded Setup) sign-in modal state and driver seam for Studio Settings.

use std::rc::Rc;

use gpui::{App, ClickEvent, Entity, Subscription, Window, div, prelude::*, rems};
use gpui_component::{
    ActiveTheme, Disableable, Icon, IconName, Sizable, StyledExt,
    button::{Button, ButtonVariants},
    dialog::{Dialog, DialogFooter, DialogId},
    h_flex,
    link::Link,
    spinner::Spinner,
    v_flex,
};
use w2g_core::credentials::CredentialBaseline;
use w2g_core::shutdown::StopEvent;
use w2g_gphotos::embedded_auth::{
    EMBEDDED_SETUP_URL, VerifiedGooglePhotosAuth, connect_embedded_setup,
};
use w2g_gphotos::error::RpcError;

use super::input::Input;
use super::locale::{message, tr};
use super::theme::{Tone, tone};

/// Exchange and verification abstraction so UI integration tests can drive every state offline.
pub(super) trait GoogleAuthDriver: Send + Sync {
    fn connect(
        &self,
        oauth_token: &str,
        stop_event: &StopEvent,
    ) -> Result<VerifiedGooglePhotosAuth, RpcError>;
}

pub(super) struct LiveGoogleAuthDriver;

impl GoogleAuthDriver for LiveGoogleAuthDriver {
    fn connect(
        &self,
        oauth_token: &str,
        stop_event: &StopEvent,
    ) -> Result<VerifiedGooglePhotosAuth, RpcError> {
        connect_embedded_setup(oauth_token, "", Some(stop_event))
    }
}

/// Active phase of the Connect Google Photos modal.
#[derive(Clone)]
pub(super) enum GoogleAuthDialogPhase {
    Input {
        error: Option<String>,
    },
    Verifying,
    Confirming {
        verified: VerifiedGooglePhotosAuth,
        existing_email: Option<String>,
        baseline: CredentialBaseline,
    },
    Saving,
}

/// Retained state for an open Connect Google Photos dialog owned by `SettingsPane`.
pub(super) struct GoogleSignInFlow {
    pub(super) dialog_id: DialogId,
    pub(super) generation: u64,
    pub(super) token_input: Entity<Input>,
    pub(super) revealed: bool,
    pub(super) phase: GoogleAuthDialogPhase,
    pub(super) stop_event: StopEvent,
    pub(super) task: Option<gpui::Task<()>>,
    pub(super) _input_sub: Subscription,
}

impl Drop for GoogleSignInFlow {
    fn drop(&mut self) {
        self.stop_event.set();
        drop(self.task.take());
    }
}

/// Click/close callback signature for the Connect Google Photos modal.
pub(super) type GoogleDialogAction = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// Callbacks wired from `SettingsPane` into the Connect Google Photos dialog.
pub(super) struct GoogleDialogActions {
    pub(super) toggle_reveal: GoogleDialogAction,
    pub(super) verify: GoogleDialogAction,
    pub(super) back: GoogleDialogAction,
    pub(super) confirm: GoogleDialogAction,
    pub(super) cancel: GoogleDialogAction,
    pub(super) close: GoogleDialogAction,
}

/// Render the Connect Google Photos modal for the active [`GoogleAuthDialogPhase`].
pub(super) fn render_google_auth_dialog(
    dialog: Dialog,
    phase: &GoogleAuthDialogPhase,
    token_input: &Entity<Input>,
    revealed: bool,
    actions: GoogleDialogActions,
    window: &Window,
    cx: &App,
) -> Dialog {
    let _palette = super::theme::paint_scope(cx);
    let busy = matches!(
        phase,
        GoogleAuthDialogPhase::Verifying | GoogleAuthDialogPhase::Saving
    );
    let has_token = !token_input.read(cx).text().trim().is_empty();

    let body = match phase {
        GoogleAuthDialogPhase::Input { error } => render_input_body(
            token_input,
            revealed,
            error.as_deref(),
            actions.toggle_reveal,
            cx,
        ),
        GoogleAuthDialogPhase::Verifying => render_working_body(
            "google-auth-verifying-frame",
            tr("Exchanging token and verifying Google Photos access…").to_owned(),
            cx,
        ),
        GoogleAuthDialogPhase::Confirming {
            verified,
            existing_email,
            ..
        } => render_confirm_body(verified.email(), existing_email.as_deref(), cx),
        GoogleAuthDialogPhase::Saving => render_working_body(
            "google-auth-saving-frame",
            tr("Saving Google Photos connection…").to_owned(),
            cx,
        ),
    };

    let cancel_btn = Button::new("google-auth-cancel")
        .debug_selector(|| "google-auth-cancel".to_owned())
        .label(tr("Cancel"))
        .outline()
        .on_click(move |event, window, cx| (actions.cancel)(event, window, cx));

    let footer = match phase {
        GoogleAuthDialogPhase::Input { .. } | GoogleAuthDialogPhase::Verifying => {
            let verify_btn = Button::new("google-auth-verify")
                .debug_selector(|| "google-auth-verify".to_owned())
                .label(tr("Verify account"))
                .primary()
                .disabled(busy || !has_token)
                .on_click(move |event, window, cx| (actions.verify)(event, window, cx));
            DialogFooter::new().child(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(cancel_btn)
                    .child(verify_btn),
            )
        }
        GoogleAuthDialogPhase::Confirming {
            verified,
            existing_email,
            ..
        } => {
            let replacing_different = existing_email
                .as_deref()
                .is_some_and(|prev| !prev.eq_ignore_ascii_case(verified.email()));
            let confirm_label = if replacing_different {
                tr("Replace account")
            } else {
                tr("Save connection")
            };
            let back_btn = Button::new("google-auth-back")
                .debug_selector(|| "google-auth-back".to_owned())
                .label(tr("Back"))
                .outline()
                .on_click(move |event, window, cx| (actions.back)(event, window, cx));
            let confirm_btn = Button::new("google-auth-confirm")
                .debug_selector(|| "google-auth-confirm".to_owned())
                .label(confirm_label)
                .primary()
                .on_click(move |event, window, cx| (actions.confirm)(event, window, cx));
            DialogFooter::new().child(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(back_btn)
                    .child(cancel_btn)
                    .child(confirm_btn),
            )
        }
        GoogleAuthDialogPhase::Saving => {
            DialogFooter::new().child(h_flex().w_full().justify_end().gap_2().child(cancel_btn))
        }
    };

    dialog
        .title(tr("Connect Google Photos"))
        .centered()
        .w(rems(30.).to_pixels(window.rem_size()))
        .keyboard(true)
        .overlay_closable(true)
        .close_button(true)
        .on_ok(|_, _, _| false)
        .on_close(move |event, window, cx| (actions.close)(event, window, cx))
        .child(body)
        .footer(footer)
}

fn render_input_body(
    token_input: &Entity<Input>,
    revealed: bool,
    error: Option<&str>,
    on_toggle_reveal: GoogleDialogAction,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    let border = cx.theme().border;
    let secondary_bg = cx.theme().secondary;
    let open_signin_btn = Button::new("google-auth-open-signin")
        .debug_selector(|| "google-auth-open-signin".to_owned())
        .label(tr("Open Google sign-in"))
        .outline()
        .on_click(|_, _, cx| cx.open_url(EMBEDDED_SETUP_URL));

    let reveal_btn = Button::new("google-auth-toggle-reveal")
        .debug_selector(|| "google-auth-toggle-reveal".to_owned())
        .label(if revealed { tr("Hide") } else { tr("Show") })
        .outline()
        .on_click(move |event, window, cx| on_toggle_reveal(event, window, cx));

    v_flex()
        .id("google-auth-dialog-body")
        .debug_selector(|| "google-auth-dialog-body".to_owned())
        .w_full()
        .gap_3()
        .py_2()
        .child(
            v_flex()
                .w_full()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .font_semibold()
                        .text_color(cx.theme().foreground)
                        .child(tr("1. Sign in to Google in your browser")),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .child(open_signin_btn)
                        .child(
                            Link::new("google-auth-setup-url")
                                .href(EMBEDDED_SETUP_URL)
                                .text_xs()
                                .child(EMBEDDED_SETUP_URL),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .p_3()
                        .rounded_md()
                        .border_1()
                        .border_color(border)
                        .bg(secondary_bg)
                        .text_xs()
                        .text_color(tone(Tone::Muted))
                        .whitespace_normal()
                        .child(tr(
                            "Sign in and select I agree (the page may stay on a spinner). Open browser DevTools → Application (or Storage) → Cookies → accounts.google.com, then copy the oauth_token cookie value.",
                        )),
                ),
        )
        .child(
            v_flex()
                .w_full()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .font_semibold()
                        .text_color(cx.theme().foreground)
                        .child(tr("2. Paste the oauth_token cookie value")),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .debug_selector(|| "google-auth-token-input".to_owned())
                                .child(token_input.clone()),
                        )
                        .child(reveal_btn),
                ),
        )
        .when_some(error, |body, err| {
            body.child(
                div()
                    .id("google-auth-error")
                    .debug_selector(|| "google-auth-error".to_owned())
                    .role(gpui::Role::Status)
                    .aria_label(err.to_owned())
                    .w_full()
                    .text_sm()
                    .text_color(tone(Tone::Danger))
                    .whitespace_normal()
                    .child(err.to_owned()),
            )
        })
}

fn render_working_body(
    frame_id: &'static str,
    status_text: String,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    v_flex()
        .id("google-auth-dialog-body")
        .debug_selector(|| "google-auth-dialog-body".to_owned())
        .w_full()
        .items_center()
        .gap_3()
        .py_6()
        .child(
            div()
                .id(frame_id)
                .debug_selector(move || frame_id.to_owned())
                .p_4()
                .rounded_lg()
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().secondary)
                .child(Spinner::new().large()),
        )
        .child(
            div()
                .id("google-auth-status")
                .debug_selector(|| "google-auth-status".to_owned())
                .role(gpui::Role::Status)
                .aria_label(status_text.clone())
                .w_full()
                .text_center()
                .text_sm()
                .text_color(tone(Tone::Muted))
                .whitespace_normal()
                .child(status_text),
        )
}

fn render_confirm_body(
    verified_email: &str,
    existing_email: Option<&str>,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    let border = cx.theme().border;
    let secondary_bg = cx.theme().secondary;
    let verified_text = message("Verified Google Photos access for {}.", &[&verified_email]);
    let replacing_different =
        existing_email.filter(|prev| !prev.eq_ignore_ascii_case(verified_email));
    let same_account = existing_email.is_some() && replacing_different.is_none();

    v_flex()
        .id("google-auth-dialog-body")
        .debug_selector(|| "google-auth-dialog-body".to_owned())
        .w_full()
        .gap_3()
        .py_2()
        .child(
            h_flex()
                .id("google-auth-verified-card")
                .debug_selector(|| "google-auth-verified-card".to_owned())
                .w_full()
                .items_start()
                .gap_3()
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(border)
                .bg(secondary_bg)
                .child(
                    Icon::new(IconName::CircleCheck).text_color(tone(Tone::Success)),
                )
                .child(
                    div()
                        .id("google-auth-verified-status")
                        .flex_1()
                        .min_w_0()
                        .role(gpui::Role::Status)
                        .aria_label(verified_text.clone())
                        .text_sm()
                        .text_color(cx.theme().foreground)
                        .whitespace_normal()
                        .child(verified_text),
                ),
        )
        .when_some(replacing_different, |body, previous| {
            let warning_text = message(
                "This replaces the currently connected account ({}). Existing album bindings, pending queue, and local library stay unchanged; verify album destinations before syncing.",
                &[&previous],
            );
            body.child(
                h_flex()
                    .id("google-auth-mismatch-warning")
                    .debug_selector(|| "google-auth-mismatch-warning".to_owned())
                    .role(gpui::Role::Alert)
                    .aria_label(warning_text.clone())
                    .w_full()
                    .items_start()
                    .gap_3()
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_color(tone(Tone::Warning))
                    .child(
                        Icon::new(IconName::TriangleAlert).text_color(tone(Tone::Warning)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .text_color(tone(Tone::Warning))
                            .whitespace_normal()
                            .child(warning_text),
                    ),
            )
        })
        .when(replacing_different.is_none(), |body| {
            let note_text = if same_account {
                tr("This refreshes the saved credentials for this Google account.")
            } else {
                tr("Credentials will be saved to your OS keyring.")
            };
            body.child(
                div()
                    .w_full()
                    .text_sm()
                    .text_color(tone(Tone::Muted))
                    .whitespace_normal()
                    .child(note_text),
            )
        })
}
